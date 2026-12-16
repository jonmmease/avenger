//! Engine-independent validation and Arrow transfer for Avenger Wasm functions.
pub use avenger_sql_external_functions::{Kind, Parameter, ValueType};
pub use avenger_wasm_abi as abi;
use datafusion::common::{exec_err, DataFusionError, Result};
use sha2::{Digest, Sha256};
use std::sync::Arc;
pub mod frame;
mod validate;
pub use validate::validate;

pub type Metadata = abi::Metadata<Kind, ValueType>;
pub type Signature = abi::Signature<Kind, ValueType>;

#[derive(Clone)]
pub struct Module {
    bytes: Arc<[u8]>,
    digest: [u8; 32],
    metadata: Metadata,
    memory: (u64, u64),
}
impl Module {
    pub fn parse(bytes: Arc<[u8]>) -> Result<Self> {
        let (metadata, memory) = validate::inspect(&bytes)?;
        Ok(Self {
            digest: Sha256::digest(&bytes).into(),
            bytes,
            metadata,
            memory,
        })
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
    pub fn memory_pages(&self) -> (u64, u64) {
        self.memory
    }
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }
    pub fn entry(&self, name: &str) -> Result<(usize, &Signature)> {
        self.metadata
            .functions
            .iter()
            .enumerate()
            .find(|(_, f)| f.name == name)
            .ok_or_else(|| DataFusionError::Execution(format!("Unknown Wasm entry_point '{name}'")))
    }
    pub fn check(
        &self,
        entry: &str,
        kind: Kind,
        params: &[Parameter],
        output: &ValueType,
    ) -> Result<()> {
        let (_, m) = self.entry(entry)?;
        if m.kind != kind
            || !same(&m.output, output)
            || m.inputs.len() != params.len()
            || m.inputs
                .iter()
                .zip(params)
                .any(|(a, b)| a.constant != b.constant || !same(&a.ty, &b.ty))
        {
            return exec_err!("Wasm metadata does not match the SQL signature");
        }
        Ok(())
    }
}
fn same(a: &ValueType, b: &ValueType) -> bool {
    use ValueType::*;
    match (a, b) {
        (Array(x), Array(y)) => same(x, y),
        (Struct(x), Struct(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|((n, t), (m, u))| n.eq_ignore_ascii_case(m) && same(t, u))
        }
        _ => a == b,
    }
}
fn invalid() -> DataFusionError {
    DataFusionError::Execution("Invalid Wasm frame or transfer limit exceeded".into())
}

mod lifecycle;
pub use lifecycle::*;
mod call;
pub use call::*;
