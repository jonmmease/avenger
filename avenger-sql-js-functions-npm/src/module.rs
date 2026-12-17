use anyhow::{Context, Result, bail, ensure};
use avenger_lock::module_id;
use oxc_ast::AstKind;
use std::collections::BTreeSet;

pub(crate) fn target(spec: &str) -> Result<&str> {
    let path = spec
        .strip_prefix("https://cdn.jsdelivr.net")
        .unwrap_or(spec);
    let id = path
        .strip_prefix("/npm/")
        .and_then(|s| s.strip_suffix("/+esm"))
        .with_context(|| format!("Unsupported jsDelivr import {spec}"))?;
    module_id(id).map_err(anyhow::Error::msg)?;
    Ok(id)
}

pub(crate) fn imports(src: &str) -> Result<Vec<String>> {
    let arena = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&arena, src, oxc_span::SourceType::mjs()).parse();
    ensure!(parsed.diagnostics.is_empty(), "Invalid ESM source");
    let checked = oxc_semantic::SemanticBuilder::new_compiler()
        .with_build_nodes(true)
        .build(&parsed.program);
    ensure!(checked.diagnostics.is_empty(), "Invalid JavaScript module");
    let mut imports = BTreeSet::new();
    for node in checked.semantic.nodes().iter() {
        let (source, attributes) = match node.kind() {
            AstKind::ImportExpression(_) | AstKind::ImportMeta(_) => {
                bail!("Dynamic import and import.meta are unavailable")
            }
            AstKind::ImportDeclaration(d) => (&d.source, d.with_clause.is_some()),
            AstKind::ExportFromDeclaration(d) => (&d.source, d.with_clause.is_some()),
            AstKind::ExportAllDeclaration(d) => (&d.source, d.with_clause.is_some()),
            _ => continue,
        };
        ensure!(!attributes, "Import attributes are unavailable");
        {
            imports.insert(target(source.value.as_str())?.to_owned());
            ensure!(
                imports.len() <= avenger_lock::MAX_MODULES,
                "Too many jsDelivr imports"
            );
        }
    }
    let globals = checked.semantic.scoping().root_unresolved_references();
    for name in ["require", "exports", "module", "__dirname", "__filename"] {
        ensure!(
            !globals.contains_key(name),
            "CommonJS is unavailable ({name})"
        )
    }
    Ok(imports.into_iter().collect())
}

#[test]
fn canonical_imports_only() {
    assert_eq!(imports("import '/npm/a@1.0.0/+esm'; export * from 'https://cdn.jsdelivr.net/npm/@s/a@1.0.0/sub.mjs/+esm'; export {x} from '/npm/a@1.0.0/+esm'").unwrap(),["@s/a@1.0.0/sub.mjs","a@1.0.0"]);
    for s in [
        "./x",
        "/npm/a@1/+esm",
        "https://other/npm/a@1.0.0/+esm",
        "https://cdn.jsdelivr.net:443/npm/a@1.0.0/+esm",
        "/npm/a@1.0.0/+esm?x",
        "/npm/a@1.0.0/%2e/+esm",
    ] {
        assert!(target(s).is_err(), "{s}");
    }
    for s in [
        "import('a')",
        "import.meta.url",
        "require('a')",
        "import '/npm/a@1.0.0/+esm' with {}",
        "export * from '/npm/a@1.0.0/+esm' with {}",
        "export {x} from '/npm/a@1.0.0/+esm' with {}",
    ] {
        assert!(imports(s).is_err(), "{s}");
    }
}
