//! The runtime of the interactive charts of Quarto 2 pages. The binary embeds two WebAssembly
//! libraries as gzip, each with its glue: avenger-chart-web's, which draws charts, and
//! avenger-query-web's, which holds avenger-chart-web's library too and runs the documents'
//! graphs. A page loads one of them: avenger-query-web's when a chart of its document runs again
//! in the page, and the smaller avenger-chart-web's otherwise. With them, the binary embeds
//! avenger-chart-web's `<avenger-chart>` element and avenger-query-web's client and worker. The runtime
//! script builds one snapshot. The engine writes it with the faces of `avenger-fonts` as gzip
//! to a project's `_avenger/runtime/`, which q2 copies to the output with the project's resources.
//! A page's header holds the loader and the page's configuration, and imports the runtime when its
//! first chart nears the screen, with the runtime's hash in each URL, so a browser never reads a
//! cached file of another build, and a page that an older avenger rendered reads the newest
//! runtime.

pub(crate) mod publication;
use std::{
    io::Write,
    path::{Component, Path, PathBuf},
};

use avenger_style::ColorScheme;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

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

/// The library of the runtime that a page loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Library {
    /// avenger-chart-web's, which draws the charts of a page that runs no graph.
    Chart,
    /// avenger-query-web's, which also runs the graph of a page.
    Query,
}

impl Library {
    /// The name of the library's files in the runtime's folder, before `.js` and `_bg.wasm.gz`.
    fn name(self) -> &'static str {
        match self {
            Library::Chart => "avenger_chart_web",
            Library::Query => "avenger_query_web",
        }
    }
}

/// The loader that a page's header holds.
const LOADER: &str = include_str!("../quarto2/loader.js");

/// The folder of the runtime in a project, which `quarto2-init` adds to the project's resources.
pub(crate) const FOLDER: &str = "_avenger";

/// The folder of `_avenger/` that holds the runtime, of the newest build that wrote it.
const RUNTIME: &str = "runtime";

/// The file of the runtime's folder that holds its hash, which the runtime's files write before.
const HASH_FILE: &str = "HASH";

/// The hash of the runtime: the first 16 hexadecimal digits of the SHA-256 of its files and its
/// fonts.
pub(crate) fn hash() -> &'static str {
    static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HASH.get_or_init(|| {
        let mut hasher = Sha256::new();
        for (name, bytes) in FILES.iter().chain(avenger_fonts::FACES) {
            hasher.update(name.as_bytes());
            hasher.update(bytes);
        }
        let digest = hasher.finalize();
        digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    })
}

/// Writes the runtime to `<project>/_avenger/runtime/`, unless the folder holds the runtime of this
/// build already, and returns the folder. It never rewrites a current folder, since
/// `q2 preview --static` renders again on every change of the project's files. The files go to a
/// folder of a temporary name that takes the place of the folder of another build, so engines that
/// q2 runs at once for several documents never leave or read a folder half written. It removes
/// only the hash-named runtime folders of older builds.
pub(crate) fn write(project: &Path) -> Result<PathBuf, String> {
    let error = |error: std::io::Error| format!("the runtime of interactive charts: {error}");
    let root = project.join(FOLDER);
    let folder = root.join(RUNTIME);
    if root.is_symlink() || folder.is_symlink() {
        return Err("the runtime folder cannot be a symbolic link".into());
    }
    let hash = hash();
    let current = |folder: &Path| {
        std::fs::read_to_string(folder.join(HASH_FILE)).is_ok_and(|text| text.trim() == hash)
    };
    if !current(&folder) {
        let id = std::process::id();
        let temporary = root.join(format!(".{RUNTIME}-{id}"));
        let _ = std::fs::remove_dir_all(&temporary);
        std::fs::create_dir_all(temporary.join("fonts")).map_err(error)?;
        for (name, bytes) in FILES {
            std::fs::write(temporary.join(name), bytes).map_err(error)?;
        }
        for (name, face) in avenger_fonts::FACES {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            encoder
                .write_all(&avenger_fonts::decompress(face))
                .map_err(error)?;
            let gzip = encoder.finish().map_err(error)?;
            std::fs::write(temporary.join("fonts").join(format!("{name}.gz")), gzip)
                .map_err(error)?;
        }
        std::fs::write(temporary.join(HASH_FILE), hash).map_err(error)?;
        // The folder of another build moves aside, and this one takes its place.
        let aside = root.join(format!(".old-{id}"));
        let moved = std::fs::rename(&folder, &aside).is_ok();
        let placed = std::fs::rename(&temporary, &folder);
        if moved {
            let _ = std::fs::remove_dir_all(&aside);
        }
        if placed.is_err() {
            let _ = std::fs::remove_dir_all(&temporary);
            // Another engine put the folder in place first.
            if !current(&folder) {
                return Err(format!(
                    "the runtime of interactive charts: {} did not write",
                    folder.display()
                ));
            }
        }
    }
    for entry in std::fs::read_dir(&root).map_err(error)?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.len() == 16
            && name.bytes().all(|b| b.is_ascii_hexdigit())
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    Ok(folder)
}

/// The folder of the documents' graphs in `_avenger/`, beside the runtime.
const GRAPHS: &str = "graphs";

/// Writes the file `bytes` of a document's baked graph to `<project>/_avenger/graphs/`, under a
/// name of its content, unless the file is there, and returns the name. A file of the same name
/// holds the same graph, so `q2 preview --static`, which renders again on every change of the
/// project's files, finds the file in place.
pub(crate) fn write_graph(project: &Path, bytes: &[u8]) -> Result<String, String> {
    let error = |error: std::io::Error| format!("the graph of the page: {error}");
    let folder = project.join(FOLDER).join(GRAPHS);
    let digest = Sha256::digest(bytes);
    let name: String = digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = format!("{name}.graph");
    let file = folder.join(&name);
    if !file.exists() {
        std::fs::create_dir_all(&folder).map_err(error)?;
        let temporary = folder.join(format!(".{name}-{}", std::process::id()));
        std::fs::write(&temporary, bytes).map_err(error)?;
        std::fs::rename(&temporary, &file).map_err(error)?;
    }
    Ok(name)
}

/// The header of the page of the document at `document`, whose runtime is at `folder`: the page's
/// configuration, with the runtime's hash as its version, and the loader. `library` is the library
/// that the page loads, `schemes` are the color schemes of the document's themes, and `styles` the
/// project's stylesheets, `{ entry, files }`, or none.
pub(crate) fn header(
    document: &Path,
    folder: &Path,
    images: &Path,
    library: Library,
    schemes: &[ColorScheme],
    styles: Option<Value>,
) -> String {
    let from = document.parent().unwrap_or(Path::new(""));
    let config = json!({
        "imageBaseUrl": format!("{}/", relative_url(from, images)),
        "runtime": format!("{}/", relative_url(from, folder)),
        "version": hash(),
        "library": library.name(),
        "fonts": (avenger_fonts::FACES.iter()).map(|(name, _)| *name).collect::<Vec<_>>(),
        "styles": styles,
        "colorSchemes": (schemes.iter())
            .map(|scheme| match scheme {
                ColorScheme::Light => "light",
                ColorScheme::Dark => "dark",
            })
            .collect::<Vec<_>>(),
    });
    // A stylesheet's text could end the script, so `</` is escaped, which JSON reads the same.
    let config = config.to_string().replace("</", "<\\/");
    format!(
        "<script type=\"application/json\" id=\"avenger-runtime\">{config}</script>\n\
         <script type=\"module\">\n{LOADER}</script>\n"
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The Git trees of the libraries, of the crates that decode and run a page's graph, and of
    /// the crates that evaluate and draw a chart, which the runtime's build saw, the version of DataFusion whose plans its graphs hold, and
    /// the chart format's version that its library reads.
    const RUNTIME: &str = include_str!("../quarto2/runtime/RUNTIME");

    /// The bindings generator, its pinned dependencies and the crates in the runtime: the library, the crates that read the
    /// graphs that this avenger writes and run their events, and the crates that evaluate and draw
    /// a chart, its widgets, its maps, and its images.
    const TREES: [&str; 26] = [
        "avenger-cli/quarto2/scripts/bindings.mjs",
        "avenger-cli/quarto2/package-lock.json",
        "avenger-chart-web",
        "avenger-query-web",
        "avenger-query-graph",
        "avenger-js",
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
        for name in TREES {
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
