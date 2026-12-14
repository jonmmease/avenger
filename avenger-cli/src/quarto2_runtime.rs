//! Each interactive page loads the drawing library or the query library that
//! includes it. Pages share immutable assets under `_avenger/published/`.
mod publication;
use avenger_query_graph::javascript::Modules;
use avenger_style::ColorScheme;
use publication::store;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Component, Path},
};

/// The files of the runtime, by their names in its folder.
const FILES: &[(&str, &[u8])] = &[
    (
        "avenger_chart_web_bg.wasm.gz",
        include_bytes!("../quarto2/runtime/avenger_chart_web_bg.wasm.gz"),
    ),
    (
        "avenger_chart_web.js",
        include_bytes!("../quarto2/runtime/avenger_chart_web.js"),
    ),
    (
        "avenger_query_web_bg.wasm.gz",
        include_bytes!("../quarto2/runtime/avenger_query_web_bg.wasm.gz"),
    ),
    (
        "avenger_query_web.js",
        include_bytes!("../quarto2/runtime/avenger_query_web.js"),
    ),
    (
        "avenger-chart.js",
        include_bytes!("../quarto2/runtime/avenger-chart.js"),
    ),
    (
        "avenger-views.js",
        include_bytes!("../quarto2/runtime/avenger-views.js"),
    ),
    (
        "avenger-query.js",
        include_bytes!("../quarto2/runtime/avenger-query.js"),
    ),
    (
        "avenger-query-worker.js",
        include_bytes!("../quarto2/runtime/avenger-query-worker.js"),
    ),
];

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
        let (_, bytes) = FILES
            .iter()
            .find(|(file, _)| *file == name)
            .expect("embedded runtime asset");
        write(
            "assets",
            if name.ends_with(".js") {
                "js"
            } else {
                "wasm.gz"
            },
            bytes,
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

/// The project's stylesheets, as the page gives them to the element: the entry stylesheet, and
/// the text of each stylesheet that it reaches through its imports, by its path relative to the
/// project's root, or none for a project without a stylesheet.
pub(crate) fn styles(
    root: &Path,
    entry: &str,
    stylesheet: &avenger_sql_project::ProjectStylesheet,
) -> Option<Value> {
    stylesheet.sheet.as_ref()?;
    let mut files: serde_json::Map<String, Value> = (stylesheet.sources.iter())
        .filter(|path| !stylesheet.unreached.contains(path))
        .filter_map(|path| {
            let text = std::fs::read_to_string(root.join(path)).ok()?;
            Some((path.clone(), Value::String(text)))
        })
        .collect();
    let entry = if let Some((path, css)) = &stylesheet.script_entry {
        files.insert(path.clone(), Value::String(css.clone()));
        path.as_str()
    } else {
        entry
    };
    Some(json!({ "entry": entry, "files": files }))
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

    /// The Git trees of the libraries, of the crates that decode and run a page's graph, and of
    /// the crates that evaluate and draw a chart, which the runtime's build saw, the version of DataFusion whose plans its graphs hold, and
    /// the chart format's version that its library reads.
    const RUNTIME: &str = include_str!("../quarto2/runtime/RUNTIME");

    /// The crates whose sources the runtime's build records: the library, the crates that read the
    /// graphs that this avenger writes and run their events, and the crates that evaluate and draw
    /// a chart, its widgets, its maps, and its images.
    const TREES: &[&str] = &[
        "avenger-chart-web",
        "avenger-query-web",
        "avenger-query-graph",
        "avenger-sql-js-functions",
        "avenger-sql-external-functions",
        "avenger-sql-wasm-functions-interface",
        "avenger-sql-wasm-functions",
        "avenger-sql-wasm-functions-browser",
        "avenger-lock",
        "avenger-streaming",
        "avenger-chart-datafusion",
        "avenger-selection",
        "avenger-selection-datafusion",
        "avenger-datafusion-shared",
        "avenger-datafusion-recursive",
        "avenger-datafusion-if",
        "avenger-datafusion-group-rows",
        "avenger-datafusion-transforms",
        "avenger-sql",
        "avenger-chart",
        "avenger-chart-eval",
        "avenger-layout",
        "avenger-coords",
        "avenger-guides",
        "avenger-scales",
        "avenger-chart-app",
        "avenger-style",
        "avenger-widgets",
        "avenger-geo",
        "avenger-guides-geo",
        "avenger-image",
        "avenger-wgpu",
    ];

    #[test]
    fn the_runtime_is_a_build_of_the_libraries_of_this_checkout() {
        for (directory, name) in [
            ("avenger-chart-web/element", "avenger-chart.js"),
            ("avenger-chart-web/element", "avenger-views.js"),
            ("avenger-query-web/runtime", "avenger-query.js"),
            ("avenger-query-web/runtime", "avenger-query-worker.js"),
        ] {
            let (_, embedded) = FILES.iter().find(|(file, _)| *file == name).unwrap();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join(directory)
                .join(name);
            assert!(
                std::fs::read(path).is_ok_and(|bytes| bytes == *embedded),
                "{name} changed: run quarto2/scripts/build-runtime.sh"
            );
        }
        // The build saw the committed sources of the library, of the graphs' readers, and of the
        // chart's evaluation. A checkout without Git skips it.
        for &name in TREES {
            let recorded = RUNTIME
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{name} ")))
                .unwrap_or_else(|| panic!("the runtime records the tree of {name}"));
            let Ok(output) = std::process::Command::new("git")
                .args(["rev-parse", &format!("HEAD:{name}")])
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .output()
            else {
                return;
            };
            if output.status.success() {
                let tree = String::from_utf8_lossy(&output.stdout);
                assert_eq!(
                    recorded,
                    tree.trim(),
                    "{name} changed since the runtime's build: run quarto2/scripts/build-runtime.sh"
                );
            }
        }
        // The plans of the graphs that this avenger writes are DataFusion's of its version.
        let datafusion = RUNTIME
            .lines()
            .find_map(|line| line.strip_prefix("datafusion "))
            .expect("the runtime records DataFusion's version");
        assert_eq!(
            datafusion,
            datafusion::DATAFUSION_VERSION,
            "run quarto2/scripts/build-runtime.sh"
        );
    }

    #[test]
    fn the_runtime_reads_the_chart_format_of_this_avenger() {
        let format = RUNTIME
            .lines()
            .find_map(|line| line.strip_prefix("format "))
            .and_then(|version| version.trim().parse::<u32>().ok());
        assert_eq!(format, Some(avenger_chart::FORMAT_VERSION), "{RUNTIME}");
        // The module is gzip, not a pointer file of Git LFS.
        let (_, module) = FILES[0];
        assert_eq!(&module[..2], &[0x1f, 0x8b]);
    }

    #[test]
    fn a_url_relative_to_a_folder_climbs_to_the_common_folder() {
        let url = |from: &str, to: &str| relative_url(Path::new(from), Path::new(to));
        assert_eq!(url("/p", "/p/_avenger/abc"), "_avenger/abc");
        assert_eq!(url("/p/docs/a", "/p/_avenger/abc"), "../../_avenger/abc");
    }
}
