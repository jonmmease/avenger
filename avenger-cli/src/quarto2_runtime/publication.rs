//! Publish the query runtime and trusted functions together for one document.
use super::{relative_url, FILES, FOLDER, LOADER};
use avenger_query_graph::javascript::{digest, Modules};
use avenger_style::ColorScheme;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(crate) struct Publication {
    dir: PathBuf,
    functions: BTreeMap<String, Value>,
}

pub(crate) fn publish(
    project: &Path,
    modules: &Modules,
    graph: &[u8],
) -> Result<Publication, String> {
    if crate::ALLOW_JS.get() != Some(&true) {
        return Err("Publishing trusted JavaScript requires AVENGER_ALLOW_JS=1".into());
    }
    let root = project.join(FOLDER);
    let dir = root.join("published");
    if root.is_symlink() || dir.is_symlink() {
        return Err("Invalid publication directory".into());
    }
    let mut contents = BTreeMap::new();
    let mut write = |path: &str, bytes: &[u8]| {
        contents.insert(path.to_owned(), bytes.to_vec());
    };
    for &(name, data) in FILES {
        if matches!(
            name,
            "avenger-query.js"
                | "avenger-chart.js"
                | "avenger-views.js"
                | "avenger-query-worker.js"
                | "avenger_query_web.js"
                | "avenger_query_web_bg.wasm.gz"
        ) {
            write(name, data);
        }
    }
    for (name, face) in avenger_fonts::FACES {
        write(&format!("fonts/{name}"), &avenger_fonts::decompress(face));
    }
    write("loader.js", LOADER.as_bytes());
    let bridge = format!("export default {};\n", avenger_js::BRIDGE);
    write("bridge.js", bridge.as_bytes());
    let mut functions = BTreeMap::new();
    for (id, def) in modules {
        avenger_js_analysis::check(def).map_err(|e| e.message)?;
        let (source, _) = def.module_source();
        write(&format!("functions/{id}.js"), source.as_bytes());
        functions.insert(
            id.clone(),
            json!({"definition":def, "signature":def.descriptor()}),
        );
    }
    write("document.graph", graph);
    let hashes: BTreeMap<_, _> = contents
        .iter()
        .map(|(path, bytes)| (path, digest(bytes)))
        .collect();
    let id = digest(json!(hashes).to_string().as_bytes());
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stage = tempfile::tempdir_in(&dir).map_err(|e| e.to_string())?;
    for (path, data) in &contents {
        let file = stage.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(file, data).map_err(|e| e.to_string())?;
    }
    let dir = dir.join(&id);
    if let Err(e) = fs::rename(stage.path(), &dir) {
        if !dir.is_dir() {
            return Err(e.to_string());
        }
    }
    for (path, data) in contents {
        let file = dir.join(path);
        if dir.is_symlink()
            || file.parent().unwrap().is_symlink()
            || file.is_symlink()
            || fs::read(file).map_err(|e| e.to_string())? != data
        {
            return Err("Publication verification failed".into());
        }
    }
    Ok(Publication { dir, functions })
}

impl Publication {
    pub(crate) fn header(
        &self,
        file: &Path,
        images: &Path,
        schemes: &[ColorScheme],
        styles: Option<Value>,
    ) -> String {
        let from = file.parent().unwrap_or(Path::new(""));
        let base = relative_url(from, &self.dir);
        let mut functions = self.functions.clone();
        for (id, entry) in &mut functions {
            entry["url"] = json!(format!("{base}/functions/{id}.js"));
        }
        let config = json!({
            "runtime":format!("{base}/avenger-query.js"),
            "glue":format!("{base}/avenger_query_web.js"),
            "worker":format!("{base}/avenger-query-worker.js"),
            "wasm":format!("{base}/avenger_query_web_bg.wasm.gz"),
            "graphs":format!("{base}/"),
            "fonts":avenger_fonts::FACES.iter().map(|(name,_)|format!("{base}/fonts/{name}")).collect::<Vec<_>>(),
            "javascript":{"bridge":format!("{base}/bridge.js"),"functions":functions},
            "imageBaseUrl":format!("{}/",relative_url(from, images)), "styles":styles,
            "colorSchemes":schemes.iter().map(|s|match s{ColorScheme::Light=>"light",ColorScheme::Dark=>"dark"}).collect::<Vec<_>>()
        });
        let safe = config.to_string().replace('<', "\\u003c");
        let base = base
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        format!(
            r#"<script type="application/json" id="avenger-runtime">{safe}</script>
<script type="module" src="{base}/loader.js"></script>"#,
        )
    }
}
