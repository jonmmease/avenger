//! A publication is immutable. The host pins the manifest before loading
//! the worker and no graph supplies executable text.
use super::{relative_url, CLASSIC, FILES, FOLDER, LOADER};
use avenger_query_graph::javascript::{digest, Modules};
use avenger_style::ColorScheme;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) struct Publication {
    dir: PathBuf,
    origin: String,
    digest: String,
}

fn approved_origin(s: &str) -> bool {
    let Ok(url) = url::Url::parse(s) else {
        return false;
    };
    url.origin().ascii_serialization() == s
        && (url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
}

fn worker(modules: &Modules) -> Result<String, String> {
    let mut factories = Vec::new();
    let mut defs = BTreeMap::new();
    for (id, def) in modules {
        let factory = avenger_js_analysis::factory(def).map_err(|e| e.message)?;
        factories.push(format!("['{id}',{factory}]"));
        defs.insert(id, def.as_ref());
    }
    let source = include_str!("../../quarto2/runtime/avenger-query-worker.js");
    let body = source
        .strip_suffix("export {};\nrunWorker(self, null);\n")
        .ok_or("unexpected worker bootstrap")?;
    // Guest factories are siblings of the trusted closure, never its children.
    let mut out =
        String::from("\"use strict\";\n(function(factories, definitions, signatures) {\n");
    out.push_str(body);
    out.push_str("\nconst library = ");
    out.push_str(CLASSIC);
    out.push_str(";\nconst bind = ");
    out.push_str(avenger_js::BRIDGE);
    out.push_str(
        r#";
    const functions = new Map();
    for (const [id, factory] of factories) {
        let module;
        const invoke = bind(signatures[id]);
        functions.set(id, input => {
            module ??= factory();
            return invoke(module, input);
        });
    }
    const hash = library.digest;
    self.onmessage = event => {
        if (event.data !== 1 || event.ports.length !== 1) return self.close();
        self.onmessage = null;
        runWorker(event.ports[0], { library, definitions, functions, hash });
    };
})(["#,
    );
    out.push_str(&factories.join(",\n"));
    out.push_str("],JSON.parse(");
    out.push_str(&json!(serde_json::to_string(&defs).map_err(|e| e.to_string())?).to_string());
    out.push_str("),");
    let signatures: BTreeMap<_, _> = modules.iter().map(|(id, d)| (id, d.descriptor())).collect();
    out.push_str(&json!(signatures).to_string());
    out.push_str(");\n");
    Ok(out)
}

fn info(bytes: &[u8]) -> Value {
    json!({"digest":digest(bytes),"length":bytes.len()})
}

pub(crate) fn publish(
    project: &Path,
    modules: &Modules,
    graph: &[u8],
    slots: usize,
    writes: BTreeSet<&str>,
) -> Result<Publication, String> {
    let origin = std::env::var("AVENGER_JS_PUBLISH_ORIGIN").unwrap_or_default();
    if crate::ALLOW_JS.get() != Some(&true) || !approved_origin(&origin) {
        return Err("Live JavaScript requires AVENGER_ALLOW_JS=1 and a canonical HTTPS or loopback AVENGER_JS_PUBLISH_ORIGIN".into());
    }
    let mut files = BTreeMap::<String, Vec<u8>>::new();
    let mut raw = Vec::new();
    for &(path, data) in FILES {
        if matches!(
            path,
            "avenger-query.js"
                | "avenger-chart.js"
                | "avenger_query_web.js"
                | "avenger_query_web_bg.wasm.gz"
        ) {
            if path.ends_with("wasm.gz") {
                flate2::read::GzDecoder::new(data)
                    .read_to_end(&mut raw)
                    .map_err(|e| e.to_string())?;
            }
            files.insert(path.into(), data.to_vec());
        }
    }
    let mut fonts = Vec::new();
    for (name, face) in avenger_fonts::FACES {
        let path = format!("fonts/{name}");
        files.insert(path.clone(), avenger_fonts::decompress(face).to_vec());
        fonts.push(path);
    }
    files.insert("loader.js".into(), LOADER.as_bytes().to_vec());
    files.insert("worker.js".into(), worker(modules)?.into_bytes());
    files.insert("document.graph".into(), graph.to_vec());
    let records = files
        .iter()
        .map(|(k, v)| (k, info(v)))
        .collect::<BTreeMap<_, _>>();
    let manifest = json!({"abi":1,"origin":origin,"raw":info(&raw),"files":records,
        "fonts":fonts,"graphs":[{"digest":digest(graph),"slots":slots,"writes":writes,
        "ids":modules.keys().collect::<Vec<_>>()}]})
    .to_string();
    let id = digest(manifest.as_bytes());
    files.insert("manifest.json".into(), manifest.into_bytes());
    let root = project.join(FOLDER);
    let sandbox = root.join("sandbox");
    let dir = sandbox.join(&id);
    if root.is_symlink() || sandbox.is_symlink() {
        return Err("Invalid publication directory".into());
    }
    let io = |e: std::io::Error| e.to_string();
    fs::create_dir_all(&sandbox).map_err(io)?;
    let stage = tempfile::Builder::new()
        .prefix(".build-")
        .tempdir_in(&sandbox)
        .map_err(io)?;
    fs::create_dir(stage.path().join("fonts")).map_err(io)?;
    for (path, data) in &files {
        fs::write(stage.path().join(path), data).map_err(io)?;
    }
    if let Err(e) = fs::rename(stage.path(), &dir) {
        if !dir.is_dir() {
            return Err(io(e));
        }
    }
    if dir.is_symlink() || dir.join("fonts").is_symlink() {
        return Err("Invalid publication directory".into());
    }
    for (path, data) in files {
        let path = dir.join(path);
        if path.is_symlink() || fs::read(&path).map_err(io)? != data {
            return Err("Publication verification failed".into());
        }
    }
    Ok(Publication {
        dir,
        origin,
        digest: id,
    })
}

impl Publication {
    pub(crate) fn header(
        &self,
        file: &Path,
        schemes: &[ColorScheme],
        styles: Option<Value>,
    ) -> String {
        let base = relative_url(file.parent().unwrap_or(Path::new("")), &self.dir);
        let config = json!({"runtime":format!("{base}/"),"version":self.digest,
            "publication":{"manifest":format!("{base}/manifest.json"),"digest":self.digest,"origin":self.origin},
            "styles":styles,"colorSchemes":schemes.iter().map(|s|match s{ColorScheme::Light=>"light",ColorScheme::Dark=>"dark"}).collect::<Vec<_>>()});
        let safe = config.to_string().replace('<', "\\u003c");
        let base = base
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        format!(
            r#"<script type="application/json" id="avenger-runtime">{safe}</script>
<script type="module" src="{base}/loader.js"></script>"#
        )
    }
}
#[cfg(test)]
mod tests {
    use super::approved_origin;
    #[test]
    fn publication_requires_a_canonical_origin() {
        for good in [
            "https://example.org",
            "http://127.0.0.1:8080",
            "http://localhost:3000",
        ] {
            assert!(approved_origin(good))
        }
        for bad in [
            "http://example.org",
            "https://example.org/",
            "https://user@example.org",
            "https://example.org?q",
            "null",
            "file:///",
        ] {
            assert!(!approved_origin(bad))
        }
    }
}
