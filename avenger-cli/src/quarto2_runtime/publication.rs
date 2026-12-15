//! A publication is immutable. The host pins the manifest before loading
//! the worker and no graph supplies executable text.
use super::{relative_url, FILES, FOLDER, LOADER};
use avenger_query_graph::javascript::{digest, Modules};
use avenger_style::ColorScheme;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(crate) struct Publication {
    dir: PathBuf,
    origin: String,
    manifest: Asset,
    loader: String,
    element: String,
    query: String,
    pub graph: String,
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

// Each file is an expression, not an import. The client joins the verified
// expressions outside the trusted worker closure, without eval or network access.
fn function(id: &str, def: &avenger_js::Definition) -> Result<String, String> {
    let factory = avenger_js_analysis::factory(def).map_err(|e| e.message)?;
    let descriptor = serde_json::to_string(&def.published()).map_err(|e| e.to_string())?;
    Ok(format!(
        "[{},\n{factory},\nJSON.parse({}),{}]",
        json!(id),
        json!(descriptor),
        json!(def.descriptor())
    ))
}

fn worker() -> Result<String, String> {
    let source = include_str!("../../quarto2/runtime/avenger-query-worker.js");
    let body = source
        .strip_suffix("export {};\nrunWorker(self, null);\n")
        .ok_or("unexpected worker bootstrap")?;
    // Guest factories are siblings of the trusted closure, never its children.
    let mut out = String::from("\"use strict\";\n(function(library, entries) {\n");
    out.push_str(body);
    out.push_str("\nconst bind = ");
    out.push_str(avenger_js::BRIDGE);
    out.push_str(
        r#";
    const functions = new Map();
    const definitions = Object.create(null);
    for (const [id, factory, definition, signature] of entries) {
        definitions[id] = definition;
        let module;
        const invoke = bind(signature);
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
})"#,
    );
    Ok(out)
}

#[derive(serde::Serialize)]
struct Asset {
    path: String,
    digest: String,
    length: usize,
}

// Publish each immutable file once. Concurrent chapter renders can race to
// create the same file. Accept an existing file only if all its bytes match.
fn store(root: &Path, folder: &str, suffix: &str, bytes: &[u8]) -> io::Result<Asset> {
    let digest = digest(bytes);
    let path = format!("{folder}/{digest}.{suffix}");
    let dir = root.join(folder);
    let target = root.join(&path);
    if dir.is_symlink() {
        return Err(io::Error::other("Invalid publication directory"));
    }
    fs::create_dir_all(&dir)?;
    if !target.try_exists()? {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o644));
        }
        let mut temp = builder.tempfile_in(&dir)?;
        temp.write_all(bytes)?;
        if let Err(e) = temp.persist_noclobber(&target) {
            if e.error.kind() != io::ErrorKind::AlreadyExists {
                return Err(e.error);
            }
        }
    }
    let meta = fs::symlink_metadata(&target)?;
    if !meta.is_file() || meta.len() != bytes.len() as u64 || fs::read(&target)? != bytes {
        return Err(io::Error::other("Publication verification failed"));
    }
    Ok(Asset {
        path,
        digest,
        length: bytes.len(),
    })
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
    let root = project.join(FOLDER);
    let dir = root.join("sandbox");
    if root.is_symlink() || dir.is_symlink() {
        return Err("Invalid publication directory".into());
    }
    let write = |folder, suffix, bytes: &[u8]| {
        store(&dir, folder, suffix, bytes).map_err(|e| e.to_string())
    };
    let mut files = BTreeMap::new();
    let mut raw = Vec::new();
    for &(name, data) in FILES {
        let suffix = match name {
            "avenger-query.js" | "avenger-chart.js" | "avenger-views.js" => "js",
            "avenger_query_web.js" => {
                // Split only the boundary emitted by scripts/bindings.mjs.
                let (factory, _) = std::str::from_utf8(data)
                    .ok()
                    .and_then(|s| s.split_once("\n// ES module exports\n"))
                    .ok_or("unexpected query bindings")?;
                files.insert(name, write("assets", "js", factory.as_bytes())?);
                continue;
            }
            "avenger_query_web_bg.wasm.gz" => {
                flate2::read::GzDecoder::new(data)
                    .read_to_end(&mut raw)
                    .map_err(|e| e.to_string())?;
                "wasm.gz"
            }
            _ => continue,
        };
        files.insert(name, write("assets", suffix, data)?);
    }
    let mut fonts = Vec::new();
    for (name, face) in avenger_fonts::FACES {
        let suffix = name.rsplit_once('.').expect("font extension").1;
        fonts.push(write("assets", suffix, &avenger_fonts::decompress(face))?);
    }
    files.insert("loader.js", write("assets", "js", LOADER.as_bytes())?);
    files.insert("worker.js", write("assets", "js", worker()?.as_bytes())?);
    // Match publicationAssets in avenger-query.js so the engine never emits
    // a manifest or set of factories too large for the browser to accept.
    let mut remaining = 32usize << 20;
    let mut functions = BTreeMap::new();
    for (id, def) in modules {
        let entry = function(id, def)?;
        remaining = remaining
            .checked_sub(entry.len())
            .ok_or("Published JavaScript functions exceed 32 MiB")?;
        functions.insert(id, write("functions", "js", entry.as_bytes())?);
    }
    let graph = write("graphs", "graph", graph)?;
    let manifest = json!({
        "version":0, "origin":origin, "raw":{"digest":digest(&raw),"length":raw.len()},
        "files":files, "fonts":fonts, "functions":functions,
        "graphs":[{"digest":graph.digest, "path":graph.path, "length":graph.length,
            "slots":slots,"writes":writes,"ids":functions.keys().collect::<Vec<_>>()}]
    });
    // Write the manifest last so published URLs always refer to complete files.
    let manifest = manifest.to_string();
    if manifest.len() > 1 << 20 {
        return Err("JavaScript publication manifest exceeds 1 MiB".into());
    }
    let manifest = write("manifests", "json", manifest.as_bytes())?;
    Ok(Publication {
        dir,
        origin,
        manifest,
        graph: graph.path,
        loader: files["loader.js"].path.clone(),
        element: files["avenger-chart.js"].path.clone(),
        query: files["avenger-query.js"].path.clone(),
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
        let config = json!({"runtime":format!("{base}/"),"element":self.element,"query":self.query,
            "publication":{"manifest":format!("{base}/{}",self.manifest.path),"digest":self.manifest.digest,"origin":self.origin},
            "styles":styles,"colorSchemes":schemes.iter().map(|s|match s{ColorScheme::Light=>"light",ColorScheme::Dark=>"dark"}).collect::<Vec<_>>()});
        let safe = config.to_string().replace('<', "\\u003c");
        let base = base
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        format!(
            r#"<script type="application/json" id="avenger-runtime">{safe}</script>
<script type="module" src="{base}/{}"></script>"#,
            self.loader
        )
    }
}
#[cfg(test)]
mod tests {
    use super::{approved_origin, store};
    use std::fs;

    #[test]
    fn reuse_requires_matching_contents() {
        let dir = tempfile::tempdir().unwrap();
        let write = || store(dir.path(), "functions", "js", b"one");
        let path = dir.path().join(write().unwrap().path);
        fs::write(&path, b"two").unwrap();
        assert!(write().is_err());
        assert_eq!(fs::read(path).unwrap(), b"two");
    }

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
