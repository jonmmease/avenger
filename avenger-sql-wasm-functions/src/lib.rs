//! SQL bindings for synchronous WebAssembly component functions.
use avenger_sql_external_functions::{codec, option_bytes};
pub use avenger_sql_external_functions::{Kind, Parameter, ValueType};
pub use avenger_sql_wasm_functions_interface::{Checked, Function, Interface, Type};
use datafusion::common::{exec_err, DataFusionError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

mod lifecycle;
mod shape;
pub mod transfer;
pub use lifecycle::*;

fn invalid() -> DataFusionError {
    DataFusionError::Execution("Invalid Wasm component call or value".into())
}
pub fn error(e: impl std::fmt::Display) -> DataFusionError {
    DataFusionError::Execution(format!("Wasm component: {e}"))
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Instance {
    #[default]
    Reuse,
    Fresh,
}

/// The SQL contract and exact selected signatures travel with a publication.
/// Native authorization additionally requires a checked snapshot.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub name: String,
    pub module: Option<String>,
    pub path: String,
    pub kind: Kind,
    pub params: Vec<Parameter>,
    pub output: ValueType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<avenger_sql_external_functions::table::Signature>,
    pub order_required: Option<bool>,
    pub instance: Instance,
    pub entry_point: String,
    pub digest: [u8; 32],
    pub functions: Vec<Function>,
    #[serde(skip)]
    pub artifact: Option<Arc<Checked>>,
}

impl PartialEq for Definition {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}
impl Eq for Definition {}
impl std::hash::Hash for Definition {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.id().hash(h)
    }
}

#[derive(Clone, Debug)]
pub struct BindingPlan {
    definition: Arc<Definition>,
    id: String,
}
impl BindingPlan {
    pub fn definition(&self) -> &Definition {
        &self.definition
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn function(&self, op: Op) -> Result<&Function> {
        let i = match (self.definition.kind, op) {
            (Kind::Scalar, Op::Scalar)
            | (Kind::Table, Op::Table)
            | (Kind::Window, Op::Partition)
            | (Kind::Aggregate, Op::Initialize) => 0,
            (Kind::Aggregate, Op::Update) => 1,
            (Kind::Aggregate, Op::Merge) => 2,
            (Kind::Aggregate, Op::Finalize) => 3,
            _ => return Err(invalid()),
        };
        Ok(&self.definition.functions[i])
    }
    pub fn path(&self, op: Op) -> Result<String> {
        self.function(op)?;
        let entry = &self.definition.entry_point;
        Ok(match op.phase() {
            Some(name) => format!("{entry}#{name}"),
            None => entry.clone(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Table,
    Scalar,
    Partition,
    Initialize,
    Update,
    Merge,
    Finalize,
}
impl Op {
    pub fn phase(self) -> Option<&'static str> {
        Some(match self {
            Self::Initialize => "initialize",
            Self::Update => "update",
            Self::Merge => "merge",
            Self::Finalize => "finalize",
            _ => return None,
        })
    }
}
impl Definition {
    pub fn id(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"avenger-sql-component\0");
        h.update(serde_json::to_vec(self).expect("serializable SQL and WIT types"));
        format!("{:x}", h.finalize())
    }

    pub fn signatures(interface: &Interface, kind: Kind, entry: &str) -> Result<Vec<Function>> {
        let aggregate = kind == Kind::Aggregate;
        interface.select(aggregate, Some(entry)).map_err(error)?;
        Ok(if aggregate {
            avenger_sql_wasm_functions_interface::PHASES
                .iter()
                .map(|op| interface.functions[&format!("{entry}#{op}")].clone())
                .collect()
        } else {
            vec![interface.functions[entry].clone()]
        })
    }

    pub fn checked(&self) -> Result<&Checked> {
        let m = self
            .artifact
            .as_deref()
            .ok_or_else(|| error("missing component snapshot"))?;
        let int = m.interface();
        if self.digest != int.digest
            || Self::signatures(int, self.kind, &self.entry_point)? != self.functions
        {
            return exec_err!("Wasm component snapshot does not match binding");
        }
        Ok(m)
    }

    pub fn bind(self: &Arc<Self>) -> Result<BindingPlan> {
        self.validate()?;
        if self.artifact.is_some() {
            self.checked()?;
        }
        Ok(BindingPlan {
            definition: self.clone(),
            id: self.id(),
        })
    }
    pub fn validate(&self) -> Result<()> {
        if let Some(table) = &self.table {
            if self.kind != Kind::Table
                || self.entry_point.is_empty()
                || !self.params.is_empty()
                || self.output != ValueType::Struct(table.outputs.clone())
                || self.order_required.is_some()
            {
                return Err(invalid());
            }
            table.validate(true)?;
            return shape::validate(self);
        }
        if self.kind == Kind::Table {
            return Err(invalid());
        }
        let mut left = 1024;
        self.output.validate(1, &mut left)?;
        for p in &self.params {
            p.ty.validate(1, &mut left)?;
        }
        let mut names = std::collections::HashSet::new();
        if self.entry_point.is_empty()
            || self.params.len() >= 1024
            || (self.kind != Kind::Scalar && self.params.iter().all(|p| p.constant))
            || (self.kind != Kind::Window && self.order_required.is_some())
        {
            return exec_err!("Invalid Wasm function signature");
        }
        for (i, p) in self.params.iter().enumerate() {
            if p.name.is_empty()
                || !names.insert(p.name.to_ascii_lowercase())
                || (p.constant
                    && (self.kind == Kind::Scalar
                        || (self.kind == Kind::Aggregate && i + 1 != self.params.len())))
            {
                return exec_err!("Invalid Wasm parameter");
            }
            if let Some(allowed) = &p.allowed {
                let mut seen = std::collections::HashSet::new();
                if allowed.is_empty() {
                    return exec_err!("Empty Wasm option list");
                }
                for bytes in allowed {
                    let mut rest = bytes.as_slice();
                    let value = codec::decode(&mut rest, &p.ty)?;
                    if value.is_null()
                        || !rest.is_empty()
                        || !seen.insert(bytes)
                        || option_bytes(&value)? != *bytes
                    {
                        return exec_err!("Invalid Wasm option");
                    }
                }
            }
        }
        shape::validate(self)
    }
}

#[cfg(test)]
mod tests;

mod call;
pub use call::*;
