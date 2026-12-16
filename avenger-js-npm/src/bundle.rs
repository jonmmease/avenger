//! Rolldown sees only verified module bodies and the generated entry.
//! Every resolve/load hook returns a module or an error. Falling through
//! to the filesystem or the host's node_modules is never an option.
use crate::Resolved;
use anyhow::{Context, Result, bail, ensure};
use avenger_sql_js_functions::{Definition, Definitions, Source};
use rolldown::{
    Bundler, BundlerOptions, OutputFormat,
    plugin::{
        HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput,
        HookResolveIdReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
    },
};

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

const ENTRY: &str = "avenger:inline.mjs";
const PREFIX: &str = "avenger:jsdelivr/";
#[derive(Debug)]
struct Inline {
    graph: Arc<Resolved>,
    roots: BTreeMap<String, String>,
    entry: String,
    notices: Arc<Mutex<BTreeMap<String, Vec<String>>>>,
}

fn location(id: &str) -> Result<&str> {
    id.strip_prefix(PREFIX)
        .and_then(|s| s.strip_suffix(".mjs"))
        .context("Unknown jsDelivr module")
}

impl Inline {
    fn resolve(&self, importer: &str, spec: &str) -> Result<String> {
        let id = if importer == ENTRY {
            self.roots
                .get(spec)
                .with_context(|| format!("Undeclared library {spec}"))?
                .as_str()
        } else {
            let parent = location(importer)?;
            let id = crate::module::target(spec)?;
            let pin = self
                .graph
                .pins
                .modules
                .get(parent)
                .context("Unknown importer")?;
            ensure!(
                pin.imports.iter().any(|s| s == id),
                "Undeclared edge from {parent} to {id}"
            );
            id
        };
        ensure!(
            self.graph.modules.contains_key(id),
            "Missing verified module {id}"
        );
        Ok(format!("{PREFIX}{id}.mjs"))
    }

    fn source(&self, id: &str) -> Result<String> {
        let raw = if id == ENTRY {
            &self.entry
        } else {
            let key = location(id)?;
            self.graph
                .modules
                .get(key)
                .with_context(|| format!("Missing module {key}"))?
                .as_ref()
        };
        let (code, comments) = strip_directives(raw)?;
        self.notices.lock().unwrap().insert(id.to_owned(), comments);
        Ok(code)
    }
}

// Collect notices before tree shaking. Replace only comment spans and
// preserve line breaks, including those that affect semicolon insertion.
fn strip_directives(raw: &str) -> Result<(String, Vec<String>)> {
    let arena = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&arena, raw, oxc_span::SourceType::mjs()).parse();
    ensure!(parsed.diagnostics.is_empty(), "Invalid ESM source");
    let mut out = String::with_capacity(raw.len());
    let mut start = 0;
    let mut notices = Vec::new();
    for comment in &parsed.program.comments {
        let span = comment.span;
        let text = &raw[span.start as usize..span.end as usize];
        let body = text[2..].trim_start();
        let lower = body.to_ascii_lowercase();
        let legal = body.starts_with('!')
            || ["@license", "@preserve", "copyright", "spdx-"]
                .iter()
                .any(|s| lower.contains(s));
        let map = body
            .strip_prefix(['#', '@'])
            .is_some_and(|s| s.trim_start().starts_with("sourceMappingURL="));
        if !legal && !map {
            continue;
        }
        if legal && !map {
            notices.push(text.to_string());
        }
        out.push_str(&raw[start..span.start as usize]);
        out.push(' ');
        out.extend(
            text.chars()
                .filter(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')),
        );
        start = span.end as usize;
    }
    out.push_str(&raw[start..]);
    Ok((out, notices))
}

impl Plugin for Inline {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        "avenger-inline".into()
    }
    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load
    }
    async fn resolve_id(
        &self,
        _: &PluginContext,
        a: &HookResolveIdArgs<'_>,
    ) -> HookResolveIdReturn {
        let id = match a.importer {
            None if a.specifier == ENTRY => ENTRY.into(),
            Some(parent) => self.resolve(parent, a.specifier)?,
            None => return Err(std::io::Error::other("Unknown entry point").into()),
        };
        Ok(Some(HookResolveIdOutput::from_id(id)))
    }
    async fn load(&self, _: SharedLoadPluginContext, a: &HookLoadArgs<'_>) -> HookLoadReturn {
        Ok(Some(HookLoadOutput {
            code: self.source(a.id)?.into(),
            ..Default::default()
        }))
    }
}

async fn generate(graph: Arc<Resolved>, def: &Definition) -> Result<Definition> {
    let Source::Pending(requests) = &def.origin else {
        bail!("Expected an inline declaration with libraries")
    };
    let mut roots = BTreeMap::new();
    for req in requests {
        let (name, _) = avenger_lock::specifier(req).map_err(anyhow::Error::msg)?;
        let id = graph
            .pins
            .specifiers
            .get(req)
            .with_context(|| format!("Missing pin for {req}"))?;
        ensure!(
            roots.insert(name.into(), id.clone()).is_none(),
            "Duplicate library {name}"
        );
    }
    let entry = avenger_js_analysis::entry(def)
        .map_err(|p| anyhow::anyhow!("At byte {}: {}", p.offset, p.message))?;
    let notices = Arc::new(Mutex::default());
    let mut bundler = Bundler::with_plugins(
        BundlerOptions {
            input: Some(vec![String::from(ENTRY).into()]),
            format: Some(OutputFormat::Esm),
            cwd: Some(std::path::PathBuf::from("/avenger")),
            ..Default::default()
        },
        vec![Plugin::new_shared(Inline {
            graph: graph.clone(),
            roots,
            entry,
            notices: notices.clone(),
        })],
    )
    .map_err(|e| anyhow::anyhow!("Starting bundler: {e:?}"))?;
    let result = bundler
        .generate()
        .await
        .map_err(|e| anyhow::anyhow!("Bundling {requests:?} failed: {e:?}"))?;
    ensure!(
        result.warnings.is_empty() && result.assets.len() == 1,
        "Expected one self-contained ES module. {:?}",
        result.warnings
    );
    let mut source = String::new();
    let mut seen = BTreeSet::new();
    let banners = notices.lock().unwrap();
    for text in banners.values().flatten() {
        if seen.insert(text) {
            source.push_str(text);
            source.push('\n');
        }
    }
    source.push_str(std::str::from_utf8(result.assets[0].content_as_bytes())?);
    ensure!(
        source.len() <= avenger_sql_js_functions::SOURCE_LIMIT,
        "Bundled JavaScript exceeds {} KiB",
        avenger_sql_js_functions::SOURCE_LIMIT / 1024
    );
    let module = Definition {
        source: source.into(),
        origin: Source::Bundle,
        ..def.clone()
    };
    avenger_js_analysis::check(&module).map_err(|e| {
        anyhow::anyhow!("Invalid bundled module at byte {}: {}", e.offset, e.message)
    })?;
    Ok(module)
}

/// Compile only the pending declarations discovered for this run.
/// Publication also checks the combined inventory, including FILE modules.
pub async fn build(graph: Arc<Resolved>, functions: &Definitions) -> Result<Definitions> {
    let mut out = Definitions::new();
    let mut left = avenger_sql_js_functions::PROJECT_LIMIT;
    for (id, def) in functions {
        let module = generate(graph.clone(), def)
            .await
            .with_context(|| format!("Bundling function {}", def.name))?;
        left = left
            .checked_sub(module.source.byte_len())
            .context("Combined JavaScript size limit exceeded")?;
        out.insert(id.clone(), Arc::new(module));
    }
    Ok(out)
}
#[tokio::test]
async fn verified_imports_and_notices() -> Result<()> {
    use avenger_sql_js_functions::ValueType::Float64;
    use avenger_sql_js_functions::{Kind, Parameter};
    let dir = tempfile::tempdir()?;
    let p = crate::Project {
        cache: Some(dir.path().join("cache")),
        root: dir.path().into(),
        vendor: false,
        locked: false,
        offline: false,
    };
    let roots = BTreeSet::from(["@s/a@1.0.0".into(), "b@2.0.0".into()]);
    let c = crate::tests::client(&[
        (
            "https://cdn.jsdelivr.net/npm/@s/a@1.0.0/+esm",
            "/*! notice */ export {foo as default} from '/npm/c@1.0.0/pre.mjs/+esm';",
        ),
        (
            "https://cdn.jsdelivr.net/npm/b@2.0.0/+esm",
            "//! notice2\nexport const bar=10;",
        ),
        (
            "https://cdn.jsdelivr.net/npm/c@1.0.0/pre.mjs/+esm",
            "/*! notice */ export const foo=3;\n//# sourceMappingURL=/bad.map",
        ),
    ]);
    let graph = p
        .transaction(&roots, crate::Action::Prepare, async |g| Ok(g), &c)
        .await?;
    let mut def = Definition {
        name: "test".into(),
        module: None,
        kind: Kind::Scalar,
        output: Float64,
        params: vec![Parameter {
            name: "x".into(),
            ty: Float64,
            constant: false,
            allowed: None,
        }],
        order_required: None,
        origin: Source::Pending(roots.into_iter().collect()),
        source: r#"/*! entry */ return libraries["@s/a"].default*x + libraries["b"].bar;"#.into(),
    };
    let first = generate(graph.clone(), &def).await?;
    assert_eq!(first.id(), generate(graph.clone(), &def).await?.id());
    let source = avenger_js_analysis::entry(&first).unwrap();
    for notice in ["/*! notice */", "//! notice2", "/*! entry */"] {
        assert_eq!(source.matches(notice).count(), 1, "{source}");
    }
    assert!(!source.contains("sourceMappingURL"));
    def.source = r#"export default apply;
        const offset = await Promise.resolve(libraries["b"].bar);
        function apply(x) { return libraries["@s/a"].default*x + offset; }"#
        .into();
    let bundled = generate(graph.clone(), &def).await?;
    assert!(
        avenger_js_analysis::entry(&bundled)
            .unwrap()
            .contains("await")
    );
    let avenger_sql_js_functions::Body::Text(source) = &mut def.source else {
        unreachable!()
    };
    *source = source.replace(".bar", ".missing");
    assert!(generate(graph, &def).await.is_err());
    Ok(())
}
#[cfg(test)]
pub(super) async fn smoke(graph: Arc<Resolved>) -> Result<()> {
    use avenger_sql_js_functions::ValueType::Float64;
    use avenger_sql_js_functions::{Kind, Parameter};
    let def = Definition {
        name: "test".into(),
        module: None,
        kind: Kind::Scalar,
        output: Float64,
        params: vec![Parameter {
            name: "x".into(),
            ty: Float64,
            constant: false,
            allowed: None,
        }],
        order_required: None,
        origin: Source::Pending(graph.pins.specifiers.keys().cloned().collect()),
        source: r#"
            const { scaleLinear: scale } = libraries["d3-scale"];
            return scale().domain([0,100])(x);
        "#
        .into(),
    };
    let first = generate(graph.clone(), &def).await?;
    assert!(
        first.source.byte_len() < 85000,
        "{} bytes",
        first.source.byte_len()
    );
    assert_eq!(first.id(), generate(graph.clone(), &def).await?.id());
    let mut other = def.clone();
    other.source = r#"
        return libraries["@turf/distance"].default([0,0],[x,0])
            + libraries["d3-polygon"].polygonArea([[0,0],[1,1],[0,1]]);
    "#
    .into();
    generate(graph.clone(), &other).await?;
    other.source = r#"return new libraries["fft.js"].default(x).size;"#.into();
    generate(graph.clone(), &other).await?;
    other.source = r#"return libraries["d3-scale"].nonexistent(x)"#.into();
    assert!(generate(graph, &other).await.is_err());
    Ok(())
}
#[tokio::test]
#[ignore = "contacts jsDelivr"]
async fn public_jsdelivr() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let p = crate::Project {
        cache: Some(dir.path().join("cache")),
        root: dir.path().into(),
        vendor: false,
        locked: false,
        offline: false,
    };
    let roots = [
        "@turf/distance@7.2.0",
        "d3-scale@4",
        "d3-polygon@3",
        "fft.js@4.0.4",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    p.prepare(&roots, crate::Action::Prepare, async |graph| {
        smoke(graph).await
    })
    .await
}
