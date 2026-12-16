use super::*;
use wasmparser::{
    types::EntityType, ConstExpr, DataKind, ElementItems, ElementKind, Operator, Parser, Payload,
    RefType, ValType, Validator, WasmFeatures,
};

fn malformed(e: impl std::fmt::Display) -> DataFusionError {
    DataFusionError::Execution(format!("Invalid Wasm module (Avenger ABI 0): {e}"))
}

pub fn validate(bytes: &[u8]) -> Result<Metadata> {
    inspect(bytes).map(|(m, _)| m)
}
pub(crate) fn inspect(bytes: &[u8]) -> Result<(Metadata, (u64, u64))> {
    let types = Validator::new_with_features(WasmFeatures::WASM2)
        .validate_all(bytes)
        .map_err(malformed)?;
    let t = types.as_ref();
    if t.memory_count() != 1 {
        return Err(malformed("expected one memory"));
    }
    let mem = t.memory_at(0);
    if mem.maximum.is_none_or(|max| max > abi::MEMORY_PAGES) {
        return Err(malformed("declare a memory maximum of at most 256 MiB"));
    }
    for i in 0..t.table_count() {
        if t.table_at(i).element_type != RefType::FUNCREF {
            return Err(malformed("expected a function table"));
        }
    }
    let mut metadata = None;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(malformed)? {
            Payload::ImportSection(s) if s.count() != 0 => {
                return Err(malformed("imports are unavailable"))
            }
            Payload::StartSection { .. } => {
                return Err(malformed("use _initialize instead of a start function"))
            }
            Payload::CustomSection(s) if s.name() == abi::SECTION => {
                if metadata.is_some() || s.data().len() > abi::METADATA_LIMIT {
                    return Err(malformed("duplicate or oversized avenger:function"));
                }
                let m: Metadata = serde_json::from_slice(s.data()).map_err(malformed)?;
                if m.abi != abi::ABI {
                    return Err(malformed(format!("unsupported ABI {}", m.abi)));
                }
                if m.functions.is_empty() {
                    return Err(malformed("expected at least one entry point"));
                }
                let mut names = std::collections::HashSet::new();
                for m in &m.functions {
                    if m.name.is_empty() || !names.insert(&m.name) {
                        return Err(malformed("empty or duplicate entry point"));
                    }
                    let mut left = 1024;
                    m.output.validate(1, &mut left)?;
                    for p in &m.inputs {
                        if m.kind == Kind::Scalar && p.constant {
                            return Err(malformed("scalar arguments are columns"));
                        }
                        p.ty.validate(1, &mut left)?;
                    }
                }
                metadata = Some(m);
            }
            Payload::DataSection(s) => {
                for d in s {
                    let d = d.map_err(malformed)?;
                    if let DataKind::Active { offset_expr, .. } = d.kind {
                        segment(offset_expr, d.data.len() as u64, mem.initial * 65536)?;
                    }
                }
            }
            Payload::ElementSection(s) => {
                for e in s {
                    let e = e.map_err(malformed)?;
                    if let ElementKind::Active {
                        table_index,
                        offset_expr,
                    } = e.kind
                    {
                        let len = match e.items {
                            ElementItems::Functions(f) => f.count(),
                            ElementItems::Expressions(_, f) => f.count(),
                        };
                        segment(
                            offset_expr,
                            len.into(),
                            t.table_at(table_index.unwrap_or(0)).initial,
                        )?;
                    }
                }
            }
            _ => {}
        }
    }
    let m = metadata.ok_or_else(|| malformed("missing avenger:function"))?;
    let exports = t
        .core_exports()
        .ok_or_else(|| malformed("expected a core module"))?
        .collect::<std::collections::BTreeMap<_, _>>();
    if !matches!(exports.get("memory"), Some(EntityType::Memory(_))) {
        return Err(malformed("export memory"));
    }
    for (name, required, word) in [
        ("av_alloc", true, true),
        ("av_call", true, true),
        ("_initialize", false, false),
        ("av_release", m.lifetime == abi::Lifetime::Reusable, false),
    ] {
        let sig: &[_] = if word { &[ValType::I32] } else { &[] };
        match exports.get(name) {
            Some(EntityType::Func(id))
                if t[*id].unwrap_func().params() == sig
                    && t[*id].unwrap_func().results() == sig => {}
            None if !required => {}
            _ => return Err(malformed(format!("missing or mistyped export {name}"))),
        }
    }
    Ok((m, (mem.initial, mem.maximum.unwrap())))
}

fn segment(expr: ConstExpr<'_>, len: u64, bound: u64) -> Result<()> {
    match expr.get_operators_reader().read().map_err(malformed)? {
        Operator::I32Const { value } if u64::from(value as u32) + len <= bound => Ok(()),
        _ => Err(malformed("active segment out of bounds")),
    }
}
