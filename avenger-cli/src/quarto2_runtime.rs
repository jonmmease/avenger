//! Each interactive page loads the drawing library or the query library that
//! includes it. Pages share immutable assets under `_avenger/published/`.
mod publication;
use avenger_query_graph::javascript::Modules;
use avenger_style::ColorScheme;
use publication::store;
use serde_json::{json, Value};
#[cfg(any(not(feature = "embed-runtime"), test))]
use std::path::PathBuf;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::Write,
    path::{Component, Path},
};

/// Plain JavaScript runtime files embedded directly from their source directories.
const JS_FILES: &[(&str, &[u8])] = &[
    (
        "avenger-chart.js",
        include_bytes!("../../avenger-chart-web/element/avenger-chart.js"),
    ),
    (
        "avenger-views.js",
        include_bytes!("../../avenger-chart-web/element/avenger-views.js"),
    ),
    (
        "avenger-query.js",
        include_bytes!("../../avenger-query-web/runtime/avenger-query.js"),
    ),
    (
        "avenger-query-worker.js",
        include_bytes!("../../avenger-query-web/runtime/avenger-query-worker.js"),
    ),
];

/// Compiled Wasm runtime artifacts embedded when built with `--features embed-runtime`.
#[cfg(feature = "embed-runtime")]
const EMBEDDED_WASM_FILES: &[(&str, &[u8])] = &[
    (
        "avenger_chart_web_bg.wasm.gz",
        include_bytes!(env!("AVENGER_EMBEDDED_CHART_WASM")),
    ),
    (
        "avenger_chart_web.js",
        include_bytes!(env!("AVENGER_EMBEDDED_CHART_JS")),
    ),
    (
        "avenger_query_web_bg.wasm.gz",
        include_bytes!(env!("AVENGER_EMBEDDED_QUERY_WASM")),
    ),
    (
        "avenger_query_web.js",
        include_bytes!(env!("AVENGER_EMBEDDED_QUERY_JS")),
    ),
];

const RUNTIME_DIR_ENV: &str = "AVENGER_QUARTO2_RUNTIME_DIR";

fn read_from_dir(dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    let path = dir.join(name);
    std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(any(not(feature = "embed-runtime"), test))]
fn load_compiled_asset_from(name: &str, dirs: &[PathBuf]) -> Result<Vec<u8>, String> {
    for dir in dirs {
        let path = dir.join(name);
        if path.is_file() {
            return std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()));
        }
    }
    let searched = if dirs.is_empty() {
        "(none)".to_string()
    } else {
        dirs.iter()
            .map(|dir| dir.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(format!(
        "Quarto 2 Wasm runtime asset `{name}` not found (searched: {searched}). \
Set {RUNTIME_DIR_ENV}, run avenger-cli/quarto2/scripts/fetch-runtime.sh to download the nightly build, \
or run avenger-cli/quarto2/scripts/build-runtime.sh to build it locally into target/quarto2-runtime/."
    ))
}

#[cfg(not(feature = "embed-runtime"))]
fn user_cache_runtime_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("avenger/quarto2-runtime"));
    }
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|base| PathBuf::from(base).join("avenger/quarto2-runtime"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".cache/avenger/quarto2-runtime"))
    }
}

#[cfg(not(feature = "embed-runtime"))]
fn default_runtime_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("quarto2-runtime"));
            if let Some(parent) = exe_dir.parent() {
                dirs.push(parent.join("quarto2-runtime"));
            }
        }
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/quarto2-runtime"));
    if let Some(cache) = user_cache_runtime_dir() {
        dirs.push(cache);
    }
    dirs
}

#[cfg(all(test, not(feature = "embed-runtime")))]
fn test_stub_asset(name: &str) -> Option<Vec<u8>> {
    let gzip = |bytes: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    };
    match name {
        "avenger_chart_web.js" => Some(b"export default async function () {};\n".to_vec()),
        "avenger_chart_web_bg.wasm.gz" => Some(gzip(b"avenger-chart-web-stub")),
        "avenger_query_web.js" => {
            Some(b"export default async function () {};\n// query\n".to_vec())
        }
        "avenger_query_web_bg.wasm.gz" => Some(gzip(b"avenger-query-web-stub")),
        _ => None,
    }
}

fn load_asset(name: &str) -> Result<Cow<'static, [u8]>, String> {
    if let Some((_, bytes)) = JS_FILES.iter().find(|(file, _)| *file == name) {
        return Ok(Cow::Borrowed(bytes));
    }
    if let Some(dir) = std::env::var_os(RUNTIME_DIR_ENV).filter(|v| !v.is_empty()) {
        return read_from_dir(Path::new(&dir), name).map(Cow::Owned);
    }
    #[cfg(feature = "embed-runtime")]
    {
        if let Some((_, bytes)) = EMBEDDED_WASM_FILES.iter().find(|(file, _)| *file == name) {
            return Ok(Cow::Borrowed(bytes));
        }
        Err(format!("unknown embedded runtime asset `{name}`"))
    }
    #[cfg(not(feature = "embed-runtime"))]
    {
        match load_compiled_asset_from(name, &default_runtime_dirs()) {
            Ok(bytes) => Ok(Cow::Owned(bytes)),
            Err(err) => {
                #[cfg(test)]
                if let Some(stub) = test_stub_asset(name) {
                    return Ok(Cow::Owned(stub));
                }
                Err(err)
            }
        }
    }
}

pub(crate) enum Library {
    Chart,
    Query {
        graph: String,
        javascript: Modules,
        wasm: avenger_query_graph::wasm::Modules,
    },
}

impl Library {
    pub(crate) fn has_functions(&self) -> bool {
        match self {
            Self::Chart => false,
            Self::Query {
                javascript, wasm, ..
            } => !javascript.is_empty() || !wasm.is_empty(),
        }
    }
}

const LOADER: &str = include_str!("../quarto2/loader.js");

/// The folder of the runtime in a project, which `quarto2-init` adds to the project's resources.
pub(crate) const FOLDER: &str = "_avenger";

pub(crate) fn write_graph(project: &Path, bytes: &[u8]) -> Result<String, String> {
    store(project, "graphs", "graph", bytes).map_err(|e| e.to_string())
}

/// Publish only the assets this page needs. URLs resolve against the document,
/// including when the document is in a subdirectory of a book.
pub(crate) fn header(
    document: &Path,
    project: &Path,
    images: &Path,
    library: &Library,
    schemes: &[ColorScheme],
    styles: Option<Value>,
) -> Result<String, String> {
    let from = document.parent().unwrap_or(Path::new(""));
    let base = relative_url(from, &project.join(FOLDER).join("published"));
    let write = |folder, suffix, bytes: &[u8]| {
        store(project, folder, suffix, bytes)
            .map(|name| format!("{base}/{folder}/{name}"))
            .map_err(|e| format!("the runtime of interactive charts: {e}"))
    };
    let asset = |name: &str| {
        let bytes = load_asset(name)?;
        write(
            "assets",
            if name.ends_with(".js") {
                "js"
            } else {
                "wasm.gz"
            },
            &bytes,
        )
    };
    let (glue, wasm) = match library {
        Library::Chart => ("avenger_chart_web.js", "avenger_chart_web_bg.wasm.gz"),
        Library::Query { .. } => ("avenger_query_web.js", "avenger_query_web_bg.wasm.gz"),
    };
    let mut fonts = Vec::new();
    for (_, face) in avenger_fonts::FACES {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder
            .write_all(&avenger_fonts::decompress(face))
            .map_err(|e| e.to_string())?;
        fonts.push(write(
            "assets",
            "gz",
            &encoder.finish().map_err(|e| e.to_string())?,
        )?);
    }
    let mut config = json!({
        "element":asset("avenger-chart.js")?,
        "glue":asset(glue)?,
        "wasm":asset(wasm)?,
        "views":asset("avenger-views.js")?,
        "fonts":fonts,
        "imageBaseUrl":format!("{}/",relative_url(from, images)),
        "styles":styles,
        "colorSchemes": schemes.iter().map(|scheme| match scheme {
            ColorScheme::Light=>"light", ColorScheme::Dark=>"dark",
        }).collect::<Vec<_>>(),
    });
    if let Library::Query {
        graph,
        javascript: modules,
        wasm,
    } = library
    {
        #[cfg(not(feature = "component-publisher"))]
        let _ = graph;
        config["graphs"] = json!(format!("{base}/graphs/"));
        config["runtime"] = json!(asset("avenger-query.js")?);
        config["worker"] = json!(asset("avenger-query-worker.js")?);
        if !modules.is_empty() {
            if crate::ALLOW_JS.get() != Some(&true) {
                return Err("Publishing trusted JavaScript requires AVENGER_ALLOW_JS=1".into());
            }
            let bridge = format!("export default {};\n", avenger_sql_js_functions::BRIDGE);
            let mut functions = BTreeMap::new();
            for (id, def) in modules {
                let source =
                    avenger_sql_js_functions_analysis::entry(def).map_err(|e| e.message)?;
                let url = write("functions", "js", source.as_bytes())?;
                functions.insert(
                    id,
                    json!({"url":url,"definition":def.published(),"signature":def.descriptor()}),
                );
            }
            let javascript =
                json!({"bridge":write("assets","js",bridge.as_bytes())?,"functions":functions});
            if javascript.to_string().len() > 1 << 20 {
                return Err("JavaScript configuration exceeds 1 MiB".into());
            }
            config["javascript"] = javascript;
        }
        if !wasm.is_empty() {
            if crate::WASM.get().is_none() {
                return Err("Publishing Wasm requires AVENGER_ALLOW_WASM=1".into());
            }
            #[cfg(not(feature = "component-publisher"))]
            return Err(
                "Publishing component functions requires the component-publisher feature".into(),
            );
            #[cfg(feature = "component-publisher")]
            let mut binding = json!({"wasm":publish_components(wasm,write)?});
            #[cfg(feature = "component-publisher")]
            {
                if let Some(js) = config.as_object_mut().unwrap().remove("javascript") {
                    binding["javascript"] = js;
                }
                if binding.to_string().len() > 1 << 20 {
                    return Err("Graph function configuration exceeds 1 MiB".into());
                }
                config["graphBindings"] = json!({(graph):binding});
            }
        }
    }
    let loader = write("assets", "js", LOADER.as_bytes())?;
    // Styles and function metadata may contain an HTML closing tag.
    let safe = config.to_string().replace('<', "\\u003c");
    Ok(format!(
        r#"<script type="application/json" id="avenger-runtime">{safe}</script>
<script type="module" src="{loader}"></script>"#
    ))
}

/// The URL of the path `to` relative to the folder `from`, both absolute, with `/` between its
/// names.
fn relative_url(from: &Path, to: &Path) -> String {
    let names = |path: &Path| -> Vec<String> {
        (path.components())
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    };
    let (from, to) = (names(from), names(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); from.len() - common];
    parts.extend(to[common..].iter().cloned());
    parts.join("/")
}

/// The project's stylesheets, as the page gives them to the element: the entry stylesheet,
/// module/component default stylesheets, and the text of each stylesheet that they reach through
/// imports, or none for a project without a stylesheet or component CSS.
pub(crate) fn styles(
    root: &Path,
    entry: &str,
    stylesheet: &avenger_sql_project::ProjectStylesheet,
) -> Option<Value> {
    if stylesheet.sheet.is_none() && stylesheet.component_sheets.is_empty() {
        return None;
    }
    let mut files: serde_json::Map<String, Value> = (stylesheet.sources.iter())
        .filter(|path| !stylesheet.unreached.contains(path))
        .filter_map(|path| {
            let text = std::fs::read_to_string(root.join(path)).ok()?;
            Some((path.clone(), Value::String(text)))
        })
        .collect();
    let components: Vec<Value> = stylesheet
        .component_sheets
        .iter()
        .map(|sheet| {
            if let Some(text) = &sheet.embedded {
                files.insert(sheet.entry.clone(), Value::String(text.clone()));
            }
            json!({
                "module": sheet.module,
                "component": sheet.component,
                "isTool": sheet.is_tool,
                "entry": sheet.entry,
            })
        })
        .collect();
    let entry = if stylesheet.sheet.is_none() {
        ""
    } else if let Some((path, css)) = &stylesheet.script_entry {
        files.insert(path.clone(), Value::String(css.clone()));
        path.as_str()
    } else {
        entry
    };
    Some(json!({ "entry": entry, "components": components, "files": files }))
}

#[cfg(feature = "component-publisher")]
fn publish_components(
    wasm: &avenger_query_graph::wasm::Modules,
    write: impl Fn(&'static str, &'static str, &[u8]) -> Result<String, String>,
) -> Result<Value, String> {
    let mut functions = BTreeMap::new();
    let mut components = BTreeMap::new();
    for (id, def) in wasm {
        let snapshot = def.checked().map_err(|e| e.to_string())?;
        let info = snapshot.interface();
        let digest = info
            .digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if let std::collections::btree_map::Entry::Vacant(item) = components.entry(digest.clone()) {
            let transpiled = crate::wasm::transpile::transpile(snapshot)
                .map_err(|e| format!("Cannot publish {}: {e:#}", def.path))?;
            let mut cores = BTreeMap::new();
            for (name, core) in transpiled.cores {
                let mut gz = flate2::GzBuilder::new()
                    .mtime(0)
                    .operating_system(255)
                    .write(Vec::new(), flate2::Compression::best());
                gz.write_all(&core.bytes).map_err(|e| e.to_string())?;
                let url = write(
                    "functions",
                    "wasm.gz",
                    &gz.finish().map_err(|e| e.to_string())?,
                )?;
                cores.insert(name, json!({"url": url, "memories": core.memories}));
            }
            let url = write("functions", "js", &transpiled.module)?;
            item.insert(json!({"url":url,"cores":cores,"bindings":transpiled.bindings}));
        }
        functions.insert(id, json!({"digest":digest,"definition":def}));
    }
    Ok(json!({"components":components,"functions":functions}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_js_runtime_files_are_embedded_directly_from_source() {
        assert_eq!(JS_FILES.len(), 4);
        for (name, bytes) in JS_FILES {
            assert!(!bytes.is_empty(), "{name} should not be empty");
        }
    }

    #[test]
    fn compiled_assets_load_from_candidate_dirs() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::write(second.path().join("avenger_chart_web.js"), b"stub").unwrap();
        let dirs = [first.path().to_path_buf(), second.path().to_path_buf()];
        assert_eq!(
            load_compiled_asset_from("avenger_chart_web.js", &dirs).unwrap(),
            b"stub"
        );
    }

    #[test]
    fn missing_compiled_asset_explains_how_to_obtain_it() {
        let empty = tempfile::tempdir().unwrap();
        let err = load_compiled_asset_from(
            "avenger_chart_web_bg.wasm.gz",
            &[empty.path().to_path_buf()],
        )
        .unwrap_err();
        assert!(err.contains("fetch-runtime.sh"), "{err}");
        assert!(err.contains("build-runtime.sh"), "{err}");
        assert!(err.contains(RUNTIME_DIR_ENV), "{err}");
    }

    #[test]
    fn a_url_relative_to_a_folder_climbs_to_the_common_folder() {
        let url = |from: &str, to: &str| relative_url(Path::new(from), Path::new(to));
        assert_eq!(url("/p", "/p/_avenger/abc"), "_avenger/abc");
        assert_eq!(url("/p/docs/a", "/p/_avenger/abc"), "../../_avenger/abc");
    }
}
