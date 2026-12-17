//! Static interface for a SQL function component.
//! Only inspection of guest bytes needs the binary parser.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[cfg(feature = "inspect")]
mod inspect;
#[cfg(feature = "inspect")]
pub use inspect::inspect;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Type {
    Bool,
    U8,
    U32,
    U64,
    S32,
    S64,
    F64,
    String,
    List(Box<Type>),
    Option(Box<Type>),
    Record(Vec<(String, Type)>),
    Result {
        ok: Option<Box<Type>>,
        err: Option<Box<Type>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Function {
    pub params: Vec<(String, Type)>,
    pub result: Option<Type>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interface {
    pub digest: [u8; 32],
    pub functions: BTreeMap<String, Function>,
}

/// An inspection result cannot be constructed by deserializing a graph.
#[derive(Clone, Debug)]
pub struct Checked {
    interface: Interface,
    bytes: std::sync::Arc<[u8]>,
}

impl Checked {
    pub fn interface(&self) -> &Interface {
        &self.interface
    }
    pub fn bytes(&self) -> &std::sync::Arc<[u8]> {
        &self.bytes
    }
}

pub const PHASES: [&str; 4] = ["initialize", "update", "merge", "finalize"];

impl Interface {
    pub fn entries(&self, aggregate: bool) -> Vec<&str> {
        let mut names = Vec::new();
        for path in self.functions.keys() {
            if let Some((interface, name)) = path.split_once('#') {
                if PHASES.contains(&name)
                    && PHASES
                        .iter()
                        .all(|op| self.functions.contains_key(&format!("{interface}#{op}")))
                {
                    if aggregate && name == PHASES[0] {
                        names.push(interface);
                    }
                    continue;
                }
            }
            if !aggregate {
                names.push(path.as_str());
            }
        }
        names
    }

    /// Resolve the SQL selector before applying SQL type or arity checks.
    pub fn select(&self, aggregate: bool, selector: Option<&str>) -> Result<&str> {
        let names = self.entries(aggregate);
        if let Some(path) = selector {
            if let Some(found) = names.iter().find(|&&n| n == path) {
                return Ok(found);
            }
        } else if let [only] = names.as_slice() {
            return Ok(only);
        }
        let kind = if aggregate { "aggregate" } else { "function" };
        let available = if names.is_empty() {
            "none".into()
        } else {
            names.join(", ")
        };
        match selector {
            Some(path) => {
                bail!("Unknown Wasm {kind} entry_point {path:?}. Available entries: {available}")
            }
            None => bail!("Specify one Wasm {kind} entry_point. Available entries: {available}"),
        }
    }
}
