//! Transpile a WebAssembly component into core Wasm modules
//! and JavaScript bindings for browser execution.
use anyhow::{ensure, Context, Result};
use avenger_sql_wasm_functions_interface::{Checked, Type};
use heck::ToLowerCamelCase;
use js_component_bindgen::{InstantiationMode, TranspileOpts};
use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions, CommentOptions};
use oxc_minifier::{Minifier, MinifierOptions};
use oxc_parser::Parser;
use oxc_span::SourceType;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Core {
    pub bytes: Vec<u8>,
    pub memories: u32,
}

impl Core {
    fn new(bytes: Vec<u8>) -> Result<Self> {
        use wasmparser::{Parser, Payload};
        ensure!(Parser::is_core_wasm(&bytes), "invalid transpiled core");
        // Only defined memories allocate storage. Imported memories belong
        // to another instance and may appear in several modules' exports.
        let mut memories = 0;
        for payload in Parser::new(0).parse_all(&bytes) {
            match payload? {
                Payload::MemorySection(section) => {
                    memories = section.count();
                    break;
                }
                Payload::CodeSectionStart { .. } => break,
                _ => {}
            }
        }
        Ok(Self { bytes, memories })
    }
}

pub(crate) struct TranspiledComponent {
    pub module: Vec<u8>,
    pub cores: BTreeMap<String, Core>,
    pub bindings: BTreeMap<String, Vec<String>>,
}

pub(crate) fn transpile(snapshot: &Checked) -> Result<TranspiledComponent> {
    let result = js_component_bindgen::transpile(
        snapshot.bytes(),
        TranspileOpts {
            name: "guest".into(),
            no_typescript: true,
            instantiation_mode: Some(InstantiationMode::Sync),
            base64_cutoff: 0,
            nodejs_compat_disabled: true,
            no_component_error_wrapping: true,
            supports_wasm_exnref: true,
            ..Default::default()
        },
    )?;
    ensure!(result.imports.is_empty(), "component needs host imports");
    let mut cores = BTreeMap::new();
    let mut module = None;
    for (name, bytes) in result.files {
        if name == "guest.js" {
            ensure!(
                module.replace(String::from_utf8(bytes)?).is_none(),
                "duplicate module"
            );
        } else {
            ensure!(
                name.starts_with("guest.core")
                    && name.ends_with(".wasm")
                    && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.')
                    && cores.insert(name, Core::new(bytes)?).is_none(),
                "invalid transpiled core"
            );
        }
    }
    let roots: BTreeSet<_> = result.exports.into_iter().map(|(name, _)| name).collect();
    let mut bindings = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (path, func) in &snapshot.interface().functions {
        for (_, ty) in &func.params {
            check_fields(ty)?
        }
        if let Some(ty) = &func.result {
            check_fields(ty)?
        }
        // jco preserves qualified interface IDs and camel-cases local WIT names.
        // It reports only root exports. The worker resolves members on the instance.
        let keys = if let Some((interface, name)) = path.split_once('#') {
            let key = if interface.contains(':') {
                interface.to_owned()
            } else {
                interface.to_lower_camel_case()
            };
            vec![key, name.to_lower_camel_case()]
        } else {
            vec![path.to_lower_camel_case()]
        };
        ensure!(roots.contains(&keys[0]), "missing export for {path}");
        ensure!(used.insert(keys.clone()), "colliding export {path}");
        bindings.insert(path.clone(), keys);
    }
    Ok(TranspiledComponent {
        module: minify(&module.context("missing component module")?)?,
        cores,
        bindings,
    })
}

fn minify(text: &str) -> Result<Vec<u8>> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, text, SourceType::mjs()).parse();
    ensure!(
        parsed.diagnostics.is_empty(),
        "invalid generated JavaScript"
    );
    let mut program = parsed.program;
    let m = Minifier::new(MinifierOptions::default()).minify(&allocator, &mut program);
    let code = Codegen::new()
        .with_options(CodegenOptions {
            minify: true,
            comments: CommentOptions::disabled(),
            ..Default::default()
        })
        .with_scoping(m.scoping)
        .build(&program)
        .code;
    Ok(code.into_bytes())
}

fn check_fields(ty: &Type) -> Result<()> {
    match ty {
        Type::Record(fields) => {
            let mut keys = BTreeSet::new();
            for (name, field) in fields {
                let key = name.to_lower_camel_case();
                ensure!(
                    !key.is_empty() && key != "__proto__" && keys.insert(key),
                    "ambiguous record key {name}"
                );
                check_fields(field)?;
            }
        }
        Type::Option(inner) | Type::List(inner) => check_fields(inner)?,
        Type::Result { ok, err } => {
            for ty in ok.iter().chain(err) {
                check_fields(ty)?
            }
        }
        _ => (),
    }
    Ok(())
}

#[test]
fn demo_bindings() -> Result<()> {
    let guest = avenger_sql_wasm_functions_interface::inspect(
        include_bytes!("../../../avenger-sql-wasm-functions-interface/tests/fixtures/demo.wasm")
            .to_vec(),
    )?;
    let output = transpile(&guest)?;
    assert_eq!(
        output.bindings["avenger:demo/functions#square"],
        ["avenger:demo/functions", "square"]
    );
    assert_eq!(
        output.bindings["avenger:demo/grouped-sum#merge"],
        ["avenger:demo/grouped-sum", "merge"]
    );
    assert!(!output.module.is_empty());
    assert_eq!(output.cores.values().map(|c| c.memories).sum::<u32>(), 1);
    Ok(())
}
