//! Admission for the numeric JavaScript interface. Direct SQL guests use ABI 0.
use wasmparser::{
    types::EntityType, Operator, Parser, Payload, RefType, ValType, Validator, WasmFeatures,
};

pub(super) fn inspect(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.len() > super::MAX_BINARY || !Parser::is_core_wasm(bytes) {
        return None;
    }
    let mut indices = vec![];
    let mut operators = 0;
    let mut branches = 0;
    for part in Parser::new(0).parse_all(bytes) {
        match part.ok()? {
            Payload::StartSection { .. } => return None,
            Payload::ImportSection(s) if s.count() > 128 => return None,
            Payload::TypeSection(s) => {
                if s.count() > 1024 {
                    return None;
                }
                for ty in s.into_iter_err_on_gc_types() {
                    let ty = ty.ok()?;
                    if ty.params().len() > 128 || ty.results().len() > 32 {
                        return None;
                    }
                }
            }
            Payload::FunctionSection(s) if s.count() > 4096 => return None,
            Payload::GlobalSection(s) if s.count() > 1024 => return None,
            Payload::ElementSection(s) if s.count() > 1024 => return None,
            Payload::DataSection(s) if s.count() > 1024 => return None,
            Payload::ExportSection(s) => {
                if s.count() > 1024 {
                    return None;
                }
                for e in s {
                    indices.push(e.ok()?.index)
                }
            }
            Payload::CodeSectionEntry(body) => {
                if body.range().len() > 256 << 10 {
                    return None;
                }
                let mut locals = 0u32;
                for decl in body.get_locals_reader().ok()? {
                    locals = locals.checked_add(decl.ok()?.0)?;
                    if locals > 1024 {
                        return None;
                    }
                }
                let mut depth = 0i32;
                for op in body.get_operators_reader().ok()? {
                    operators += 1;
                    if operators > 1_000_000 {
                        return None;
                    }
                    match op.ok()? {
                        Operator::BrTable { targets } => {
                            branches += targets.len();
                            if branches > 65_536 {
                                return None;
                            }
                        }
                        Operator::Block { .. } | Operator::Loop { .. } | Operator::If { .. } => {
                            depth += 1;
                            if depth > 512 {
                                return None;
                            }
                        }
                        Operator::End => depth -= 1,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let types = Validator::new_with_features(WasmFeatures::WASM2)
        .validate_all(bytes)
        .ok()?;
    let t = types.as_ref();
    if t.memory_count() > 1
        || (t.memory_count() == 1 && t.memory_at(0).initial > 256)
        || t.table_count() > 1
    {
        return None;
    }
    if t.table_count() == 1 {
        let table = t.table_at(0);
        if table.element_type != RefType::FUNCREF || table.initial > 65536 {
            return None;
        }
    }
    let numeric =
        |v: &ValType| matches!(v, ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64);
    if t.core_imports()?
        .any(|(_, _, item)| !matches!(item, EntityType::Func(_)))
    {
        return None;
    }
    for item in t
        .core_imports()?
        .map(|(_, _, item)| item)
        .chain(t.core_exports()?.map(|(_, item)| item))
    {
        match item {
            EntityType::Func(id) => {
                let f = t[id].unwrap_func();
                if f.params().len() > 32
                    || f.results().len() > 1
                    || !f.params().iter().chain(f.results()).all(numeric)
                {
                    return None;
                }
            }
            EntityType::Memory(_) => {}
            EntityType::Global(g) if numeric(&g.content_type) => {}
            _ => return None,
        }
    }
    Some(indices)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_is_independent_of_direct_abi() {
        let memory = b"\0asm\x01\0\0\0\x05\x03\x01\0\x01";
        assert!(inspect(memory).is_some());
        assert!(avenger_wasm::validate(memory).is_err());
        assert!(inspect(b"\0asm\x01\0\0\0\x05\x04\x01\0\x81\x02").is_none());
        assert!(inspect(&vec![0; super::super::MAX_BINARY + 1]).is_none());
    }
}
