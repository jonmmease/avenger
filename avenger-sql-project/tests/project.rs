//! Projects over embedded files and a directory on disk: the manifest, the file source and the
//! session that reads it, the roles of files, and the entry stylesheet.

use avenger_sql::data::{file_table, CsvOptions, Files, Format};
use avenger_sql_project::{
    FileSource, Manifest, ManifestError, ModuleFile, ProjectError, ProjectFiles, Role, SourceError,
    FORMAT,
};
use avenger_style::SourceId;
use datafusion::prelude::SessionContext;

const MANIFEST: &str = "[project]\nname = \"sales\"\n";

/// The project of the files `files`, each a path relative to the root and its text, with the
/// manifest `MANIFEST` unless `files` has one.
async fn project(files: &[(&str, &str)]) -> Result<ProjectFiles, ProjectError> {
    ProjectFiles::open(source(files).await).await
}

async fn source(files: &[(&str, &str)]) -> FileSource {
    let mut files: Vec<(String, String)> = (files.iter())
        .map(|(path, text)| (path.to_string(), text.to_string()))
        .collect();
    if !files.iter().any(|(path, _)| path == "avenger.toml") {
        files.push(("avenger.toml".into(), MANIFEST.into()));
    }
    FileSource::embedded("sales", files).await.unwrap()
}

fn manifest_error(text: &str) -> ManifestError {
    Manifest::parse(text).unwrap_err()
}

fn strings(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

/// The table of the CSV file at `uri`, relative to the root, as a data script reads it in a
/// session where `source` is registered, and its rows.
async fn read_csv(source: &FileSource, uri: &str) -> usize {
    let ctx = SessionContext::new();
    source.register(&ctx);
    let files = Files {
        format: Format::Csv,
        uris: vec![uri.into()],
        columns: None,
        csv: Some(CsvOptions {
            header: true,
            delimiter: b',',
            quote: b'"',
            quoted_newlines: false,
        }),
        compression: None,
        hive_partition_uri_prefix: None,
        partitions: None,
    };
    let table = file_table(&ctx.state(), &files, source.base().as_str())
        .await
        .unwrap();
    let batches = ctx.read_table(table).unwrap().collect().await.unwrap();
    batches.iter().map(|batch| batch.num_rows()).sum()
}

// The manifest.

#[test]
fn manifest_defaults() {
    let manifest = Manifest::parse(MANIFEST).unwrap();
    assert_eq!(manifest, Manifest::new("sales"));
    assert_eq!(manifest.project.format, FORMAT);
    assert_eq!(manifest.data.root, "data");
    assert_eq!(manifest.images.root, "images");

    assert_eq!(manifest.style.root, "styles");
    assert_eq!(manifest.style.stylesheet, "main.css");
    assert_eq!(manifest.style.entry(), "styles/main.css");
    assert_eq!(manifest.modules.root, "modules");
}

#[test]
fn smallest_manifest() {
    assert_eq!(Manifest::smallest("sales"), MANIFEST);
    for name in [
        "my sales",
        "say \"hi\"",
        "back\\slash",
        "tab\tand line\n",
        "ünïcode",
    ] {
        let text = Manifest::smallest(name);
        assert_eq!(Manifest::parse(&text), Ok(Manifest::new(name)), "{text}");
    }
}

#[test]
fn manifest_every_field() {
    let text = r#"
[project]
name = "finance"
format = 1

[data]
root = "./files/"

[images]
root = "./assets//photos/"

[style]
root = "./css/"
stylesheet = "./themes//app.css"

[modules]
root = "lib/"
"#;
    let manifest = Manifest::parse(text).unwrap();
    assert_eq!(manifest.project.name, "finance");
    // The data root is a directory, which the URIs of files are relative to.
    assert_eq!(manifest.data.root, "files");
    assert_eq!(manifest.images.root, "assets/photos");
    assert_eq!(
        manifest.data.under_root("files/2025/sales.csv"),
        Some("2025/sales.csv")
    );
    assert_eq!(manifest.data.under_root("files2/sales.csv"), None);
    assert_eq!(
        manifest.data.from_root("2025/sales.csv"),
        "files/2025/sales.csv"
    );
    // The entry stylesheet is a path under the styles root.
    assert_eq!(manifest.style.root, "css");
    assert_eq!(manifest.style.stylesheet, "themes/app.css");
    assert_eq!(manifest.style.entry(), "css/themes/app.css");
    assert_eq!(manifest.modules.root, "lib");
    // `.` as the data root is the project's root, where every file is under the data root.
    let root = Manifest::parse("[project]\nname = \"a\"\n[data]\nroot = \".\"\n").unwrap();
    assert_eq!(root.data.root, "");
    assert_eq!(
        root.data.under_root("data/sales.csv"),
        Some("data/sales.csv")
    );
    assert_eq!(root.data.from_root("sales.csv"), "sales.csv");
    let range = manifest.style.range.clone().unwrap();
    assert_eq!(&text[range], "\"./themes//app.css\"");
    assert_eq!(
        text.lines().nth(manifest.style.line.unwrap() - 1),
        Some(r#"stylesheet = "./themes//app.css""#)
    );
    assert_eq!(Manifest::new("a").style.range, None);
    // A styles root that is the project's root.
    let root = Manifest::parse("[project]\nname = \"a\"\n[style]\nroot = \".\"\n").unwrap();
    assert_eq!(root.style.root, "");
    assert_eq!(root.style.entry(), "main.css");
}

#[test]
fn manifest_errors() {
    for root in [
        "",
        ".",
        "././",
        "/outside",
        "C:/outside",
        "../private",
        ".hidden",
    ] {
        let error = manifest_error(&format!("[images]\nroot = '{root}'"));
        assert_eq!(error.line, Some(2), "{error}");
    }
    // An unknown key, at its line.
    let error =
        manifest_error("[project]\nname = \"sales\"\n\n[data]\nroot = \"raw\"\nextra = 1\n");
    assert_eq!(error.line, Some(6), "{error}");
    assert!(error.message.contains("unknown field `extra`"), "{error}");
    // An unknown section.
    let error = manifest_error("[project]\nname = \"sales\"\n\n[data]\n\n[deploy]\nhost = \"x\"\n");
    assert_eq!(error.line, Some(6), "{error}");
    assert!(error.message.contains("unknown field `deploy`"), "{error}");
    // An unknown key of `[project]`.
    let error = manifest_error("[project]\nname = \"sales\"\nversion = 2\n");
    assert_eq!(error.line, Some(3), "{error}");
    // A format that this crate doesn't read.
    let error = manifest_error("[project]\nname = \"sales\"\nformat = 2\n");
    assert_eq!(error.line, Some(3), "{error}");
    assert!(error.message.contains("project format 2"), "{error}");
    assert_eq!(
        error.to_string(),
        "avenger.toml:3: the project format 2 is not one that this avenger reads, which is 1"
    );
    // A value of the wrong type.
    let error = manifest_error("[project]\nname = \"sales\"\nformat = \"1\"\n");
    assert_eq!(error.line, Some(3), "{error}");
    // An empty name, at its value.
    let error = manifest_error("[project]\nname = \"\"\n");
    assert_eq!(error.line, Some(2), "{error}");
    assert_eq!(
        error.to_string(),
        "avenger.toml:2: the name of the project is empty"
    );
    // A path that leaves the project.
    let error =
        manifest_error("[project]\nname = \"sales\"\n[style]\nstylesheet = \"../main.css\"\n");
    assert_eq!(error.line, Some(4), "{error}");
    assert!(error.message.contains("relative to the styles root"));
    let error = manifest_error("[project]\nname = \"sales\"\n[modules]\nroot = \"/usr/lib\"\n");
    assert_eq!(error.line, Some(4), "{error}");
    let error = manifest_error("[project]\nname = \"sales\"\n[style]\nroot = \"../styles\"\n");
    assert_eq!(error.line, Some(4), "{error}");
    // An entry stylesheet that names no file under the styles root.
    let error = manifest_error("[project]\nname = \"sales\"\n[style]\nstylesheet = \"./\"\n");
    assert_eq!(error.line, Some(4), "{error}");
    assert_eq!(
        error.message,
        "the entry stylesheet is a file, not the styles root"
    );
    // A modules root that is the project's root, whose scripts would all be modules.
    for root in ["", ".", "./"] {
        let text = format!("[project]\nname = \"sales\"\n[modules]\nroot = \"{root}\"\n");
        let error = manifest_error(&text);
        assert_eq!(error.line, Some(4), "{root}: {error}");
        assert_eq!(&text[error.range.clone().unwrap()], format!("\"{root}\""));
        assert_eq!(
            error.message,
            "the modules root is a directory under the project's root, not the root, whose \
             scripts would all be modules"
        );
    }
    // Text that is not TOML.
    let error = manifest_error("[project\nname = \"sales\"\n");
    assert_eq!(error.line, Some(1), "{error}");
}

// The file source.

#[tokio::test]
async fn embedded_source() {
    let source = source(&[
        ("data/sales.csv", "region,revenue\neast,10\nwest,20\n"),
        ("data/[raw]/x?.csv", "a\n1\n"),
        ("charts/a.av.sql", "FROM sales"),
    ])
    .await;
    assert_eq!(source.base().as_str(), "memory://sales/");
    assert_eq!(
        source.read_text("charts/a.av.sql").await.unwrap(),
        "FROM sales"
    );
    assert_eq!(
        source.list("data").await.unwrap().paths,
        ["data/[raw]/x?.csv", "data/sales.csv"]
    );
    let listing = source.list("").await.unwrap();
    assert_eq!(
        listing.paths,
        [
            "avenger.toml",
            "charts/a.av.sql",
            "data/[raw]/x?.csv",
            "data/sales.csv"
        ]
    );
    assert!(listing.skipped.is_empty());
    assert!(source.list("styles").await.unwrap().paths.is_empty());
    assert!(matches!(
        source.list("../x").await,
        Err(SourceError::Path(_))
    ));
    assert!(matches!(
        source.read("charts/b.av.sql").await,
        Err(SourceError::NotFound(path)) if path == "charts/b.av.sql"
    ));
    // A path reads without its `.` names and its empty names, by the manifest's rules.
    for path in ["./charts/a.av.sql", "charts//a.av.sql", "charts/./a.av.sql"] {
        assert_eq!(
            source.read_text(path).await.unwrap(),
            "FROM sales",
            "{path}"
        );
    }
    for path in [
        "",
        ".",
        "/charts/a.av.sql",
        "charts/../a.av.sql",
        "charts\\a.av.sql",
    ] {
        assert!(
            matches!(source.read(path).await, Err(SourceError::Path(_))),
            "{path}"
        );
    }
    assert_eq!(
        source.url("data/sales.csv").unwrap().as_str(),
        "memory://sales/data/sales.csv"
    );
    // A session where the source is registered reads the files at their URIs.
    assert_eq!(read_csv(&source, "data/sales.csv").await, 2);
    assert_eq!(read_csv(&source, "data/*.csv").await, 2);
    // A name of the base URL is a host name.
    assert!(matches!(
        FileSource::embedded("a/b", [("x", "y")]).await,
        Err(SourceError::Base(_))
    ));
}

// Roles.

#[tokio::test]
async fn roles() {
    let project = project(&[
        ("data/sources.av.sql", ""),
        ("data/finance/derived.av.sql", ""),
        ("data/sales.csv", ""),
        ("data/notes.txt", ""),
        ("charts/revenue.av.sql", ""),
        ("charts/regions/by-month.av.sql", ""),
        ("scratch.av.sql", ""),
        ("styles/main.css", ""),
        ("styles/brand.css", ""),
        ("modules/stats.av.sql", ""),
        ("modules/geo/projections.av.sql", ""),
        ("charts/.hidden.av.sql", ""),
        (".git/HEAD", ""),
        (".git/refs/main.css", ""),
        ("data/.cache/stale.av.sql", ""),
        ("reports/overview.av.qmd", ""),
        ("index.av.qmd", ""),
        (".quarto/cached.av.qmd", ""),
    ])
    .await
    .unwrap();
    assert_eq!(
        project.chart_scripts(),
        [
            "charts/regions/by-month.av.sql",
            "charts/revenue.av.sql",
            "data/finance/derived.av.sql",
            "data/sources.av.sql",
            "scratch.av.sql"
        ]
    );
    assert_eq!(
        project.modules(),
        [
            ModuleFile {
                path: "modules/geo/projections.av.sql".into(),
                names: strings(&["geo", "projections"]),
            },
            ModuleFile {
                path: "modules/stats.av.sql".into(),
                names: strings(&["stats"]),
            },
        ]
    );
    assert_eq!(
        project.stylesheets(),
        ["styles/brand.css", "styles/main.css"]
    );
    // A `.av.qmd` file is a document, unless it is hidden.
    assert_eq!(
        project.documents(),
        ["index.av.qmd", "reports/overview.av.qmd"]
    );
    assert_eq!(project.files().len(), 14);
    // Hidden files and directories are not listed, so they have no role.
    assert!(!(project.files().iter()).any(|path| path.contains("/.") || path.starts_with('.')));
    let manifest = project.manifest();
    assert_eq!(manifest.role("data/sales.csv"), None);
    assert_eq!(manifest.role("scratch.av.sql"), Some(Role::ChartScript));
    assert_eq!(manifest.role("data/new.av.sql"), Some(Role::ChartScript));
    // A `.av.sql` file under the modules root is a module, whose path names it, and one under
    // a directory whose name only starts with the root's is not.
    assert_eq!(
        manifest.role("modules/geo/albers/usa.av.sql"),
        Some(Role::Module(strings(&["geo", "albers", "usa"])))
    );
    assert_eq!(
        manifest.role("modules2/stats.av.sql"),
        Some(Role::ChartScript)
    );
    // A plain `.sql` file has no role, wherever it is.
    assert_eq!(manifest.role("data/new.sql"), None);
    assert_eq!(manifest.role("charts/new.sql"), None);
    assert_eq!(manifest.role("modules/stats.sql"), None);
    // A `.css` file is a stylesheet and a `.av.qmd` file a document, among the data too.
    assert_eq!(manifest.role("data/report.css"), Some(Role::Stylesheet));
    assert_eq!(manifest.role("reports/new.av.qmd"), Some(Role::Document));
    assert_eq!(manifest.role("data/notes.av.qmd"), Some(Role::Document));
    // A hidden file, or a file under a hidden directory, has no role.
    for path in [
        "charts/.hidden.av.sql",
        ".git/refs/main.css",
        "data/.cache/stale.av.sql",
        "modules/.cache/stats.av.sql",
        ".styles/main.css",
        ".quarto/cached.av.qmd",
    ] {
        assert_eq!(manifest.role(path), None, "{path}");
    }
    // The patterns match with case.
    assert_eq!(
        manifest.role("Charts/revenue.av.sql"),
        Some(Role::ChartScript)
    );
    assert_eq!(
        manifest.role("DATA/sources.av.sql"),
        Some(Role::ChartScript)
    );
}

#[tokio::test]
async fn empty_manifest_and_project_roles() {
    let embedded = project(&[
        ("avenger.toml", ""),
        ("sales.av.sql", ""),
        ("reports/plot.av.sql", ""),
        ("modules/shop/orders.av.sql", ""),
        ("data/import.av.sql", ""),
        ("index.av.qmd", ""),
        ("other.qmd", ""),
        ("data/inside.csv", ""),
        ("outside.csv", ""),
    ])
    .await
    .unwrap();
    assert_eq!(embedded.manifest(), &Manifest::new("project"));
    assert_eq!(
        embedded.chart_scripts(),
        ["data/import.av.sql", "reports/plot.av.sql", "sales.av.sql"]
    );
    assert_eq!(embedded.documents(), ["index.av.qmd"]);
    assert_eq!(embedded.data_paths(), ["import.av.sql", "inside.csv"]);
    assert_eq!(embedded.modules()[0].names, ["shop", "orders"]);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("shop");
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("avenger.toml"), "").unwrap();
    let files = ProjectFiles::find(root.join("reports")).await.unwrap();
    assert_eq!(files.manifest().project.name, "shop");
    assert_eq!(
        Manifest::parse("[project]\nformat = 1").unwrap(),
        Manifest::new("project")
    );
    assert!(manifest_error("[charts]\nscripts = []")
        .message
        .contains("unknown field"));
}

#[test]
fn data_paths_no_longer_classify_sql_or_exclude_files() {
    for key in ["scripts", "exclude"] {
        let text = format!("[data]\n{key}=['**/*.av.sql']");
        assert!(manifest_error(&text).message.contains(key));
    }
    let project = Manifest::parse("[modules]\nroot='data/lib'").unwrap();
    assert_eq!(
        project.role("data/lib/x.av.sql"),
        Some(Role::Module(vec!["x".into()]))
    );
    assert_eq!(project.role("data/x.av.sql"), Some(Role::ChartScript));
}

#[tokio::test]
async fn modules_of_one_module_path() {
    let error = project(&[
        ("modules/geo/States.av.sql", ""),
        ("modules/Geo/states.av.sql", ""),
        ("modules/geo/states.av.sql", ""),
    ])
    .await
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "the modules 'modules/geo/States.av.sql' and 'modules/Geo/states.av.sql' have the same module \
         path, which ignores case\nthe modules 'modules/geo/states.av.sql' and \
         'modules/Geo/states.av.sql' have the same module path, which ignores case"
    );
    // A module path finds its module without regard to case.
    let files = project(&[("modules/geo/States.av.sql", "")]).await.unwrap();
    let names = ["GEO".to_string(), "states".to_string()];
    assert_eq!(
        files.module(&names).unwrap().path,
        "modules/geo/States.av.sql"
    );
}

#[tokio::test]
async fn a_module_path_under_avenger_is_the_standard_librarys() {
    let error = project(&[
        ("modules/Avenger/stack.av.sql", ""),
        ("modules/avenger.av.sql", ""),
        ("modules/avengers.av.sql", ""),
    ])
    .await
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "the module 'modules/Avenger/stack.av.sql' has a module path that starts with avenger, \
         which names the modules of the standard library\nthe module 'modules/avenger.av.sql' has \
         a module path that starts with avenger, which names the modules of the standard library"
    );
}

#[tokio::test]
async fn no_manifest() {
    let source = FileSource::embedded("sales", [("charts/a.av.sql", "")])
        .await
        .unwrap();
    let error = ProjectFiles::open(source).await.unwrap_err();
    assert!(matches!(error, ProjectError::NoManifest), "{error}");
    let error = project(&[("avenger.toml", "[project]\nname = 1\n")])
        .await
        .unwrap_err();
    assert!(matches!(error, ProjectError::Manifest(_)), "{error}");
}

// The entry stylesheet.

#[tokio::test]
async fn stylesheet_imports() {
    let project = project(&[
        (
            "styles/main.css",
            "@import 'std:base.css';\n@import 'brand.css' layer(brand);\n@import './charts/bars.css';\nchart { background: white; }\n",
        ),
        ("styles/brand.css", "@import '../shared/colors.css';\nmark { fill: teal; }\n"),
        ("shared/colors.css", ":root { --accent: teal; }\n"),
        ("styles/charts/bars.css", "mark[type=bar] { corner-radius: 2; }\n"),
        ("styles/unused.css", "mark { fill: red; }\n"),
    ])
    .await
    .unwrap();
    let style = project.load_stylesheet().await.unwrap();
    assert!(style.diagnostics.is_empty(), "{:#?}", style.diagnostics);
    let sheet = style.sheet.as_ref().unwrap();
    assert_eq!(sheet.imports().len(), 3);
    assert_eq!(sheet.imports()[1].imports().len(), 1);
    assert_eq!(sheet.imports()[1].imports()[0].stylesheet().rules.len(), 1);
    assert_eq!(style.unreached, ["styles/unused.css"]);
    assert_eq!(
        style.sources,
        [
            "shared/colors.css",
            "styles/brand.css",
            "styles/charts/bars.css",
            "styles/main.css",
            "styles/unused.css",
        ]
    );
    assert_eq!(style.path(SourceId(3)), Some("styles/main.css"));
}

#[tokio::test]
async fn stylesheet_errors() {
    let project = project(&[
        (
            "styles/main.css",
            "@import 'missing.css';\n@import 'a.css';\n@import '../../outside.css';\n@import 'https://example.com/x.css';\n@import 'c.css';\n@import 'a\\\\b.css';\n",
        ),
        ("styles/a.css", "@import 'b.css';\n"),
        ("styles/b.css", "@import 'a.css';\n"),
        ("styles/c.css", "@import 'main.css';\n"),
    ])
    .await
    .unwrap();
    let style = project.load_stylesheet().await.unwrap();
    let messages: Vec<(Option<&str>, &str)> = (style.diagnostics.iter())
        .map(|d| (style.path(d.span.source), d.message.as_str()))
        .collect();
    let main = Some("styles/main.css");
    let b = Some("styles/b.css");
    assert!(
        messages.contains(&(
            main,
            "cannot load `missing.css`: the project has no stylesheet 'styles/missing.css'"
        )),
        "{messages:#?}"
    );
    assert!(
        messages.contains(&(
            b,
            "`styles/a.css` imports itself: styles/a.css → styles/b.css → styles/a.css"
        )),
        "{messages:#?}"
    );
    assert!(
        messages.contains(&(
            main,
            "cannot load `../../outside.css`: the path goes above the project root"
        )),
        "{messages:#?}"
    );
    assert!(
        messages.contains(&(
            main,
            "cannot load `https://example.com/x.css`: an import is a path relative to the \
             stylesheet that holds it"
        )),
        "{messages:#?}"
    );
    // An import whose path holds `\` is not a path relative to the stylesheet.
    assert!(
        messages.contains(&(
            main,
            "cannot load `a\\b.css`: an import is a path relative to the stylesheet that holds it"
        )),
        "{messages:#?}"
    );
    // An import of the entry stylesheet is a cycle too.
    let c = Some("styles/c.css");
    assert!(
        messages.contains(&(
            c,
            "`styles/main.css` imports itself: styles/main.css → styles/c.css → styles/main.css"
        )),
        "{messages:#?}"
    );
    assert!(style.unreached.is_empty());
}

#[tokio::test]
async fn no_entry_stylesheet() {
    let project = project(&[("styles/brand.css", "mark { fill: teal; }\n")])
        .await
        .unwrap();
    let style = project.load_stylesheet().await.unwrap();
    assert!(style.sheet.is_none());
    assert!(style.diagnostics.is_empty());
    assert_eq!(style.unreached, ["styles/brand.css"]);
}

#[tokio::test]
async fn missing_entry_stylesheet() {
    // An entry stylesheet that the manifest names is an error of the manifest at its value
    // when the project lacks it.
    let manifest =
        "[project]\nname = \"sales\"\n[style]\nroot = \"css\"\nstylesheet = \"typo.css\"\n";
    let project = project(&[
        ("avenger.toml", manifest),
        ("css/main.css", "mark { fill: teal; }\n"),
    ])
    .await
    .unwrap();
    let error = project.load_stylesheet().await.unwrap_err();
    let ProjectError::Manifest(error) = &error else {
        panic!("{error}");
    };
    assert_eq!(&manifest[error.range.clone().unwrap()], "\"typo.css\"");
    assert_eq!(
        error.to_string(),
        "avenger.toml:5: the project has no entry stylesheet 'css/typo.css'"
    );
}

#[tokio::test]
async fn the_entry_stylesheet_is_under_the_styles_root() {
    // The manifest names the entry stylesheet from the styles root, and an import inside a
    // stylesheet is relative to the file that holds it.
    let manifest = "[project]\nname = \"sales\"\n[style]\nroot = \"theme\"\n";
    let project = project(&[
        ("avenger.toml", manifest),
        ("theme/main.css", "@import 'parts/brand.css';\n"),
        ("theme/parts/brand.css", "@import '../../shared.css';\n"),
        ("shared.css", "mark { fill: teal; }\n"),
        ("styles/main.css", "mark { fill: red; }\n"),
    ])
    .await
    .unwrap();
    let style = project.load_stylesheet().await.unwrap();
    assert!(style.diagnostics.is_empty(), "{:?}", style.diagnostics);
    let sheet = style.sheet.unwrap();
    assert_eq!(sheet.imports()[0].imports()[0].stylesheet().rules.len(), 1);
    // The file at the default path is no entry stylesheet under another root.
    assert_eq!(style.unreached, ["styles/main.css"]);

    // A manifest that writes the root alone names no entry stylesheet, so a project without
    // the default name under the root has no stylesheet of its own.
    let project = self::project(&[
        ("avenger.toml", manifest),
        ("styles/main.css", "mark { fill: red; }\n"),
    ])
    .await
    .unwrap();
    let style = project.load_stylesheet().await.unwrap();
    assert!(style.sheet.is_none());
    assert_eq!(style.unreached, ["styles/main.css"]);

    // The root of the project as the styles root.
    let manifest = "[project]\nname = \"sales\"\n[style]\nroot = \".\"\nstylesheet = \"app.css\"\n";
    let project = self::project(&[
        ("avenger.toml", manifest),
        ("app.css", "mark { fill: teal; }\n"),
    ])
    .await
    .unwrap();
    let style = project.load_stylesheet().await.unwrap();
    assert_eq!(style.sheet.unwrap().stylesheet().rules.len(), 1);
}

// A project inside a project.

/// The files of a project that holds two projects of their own below its root, each a path and
/// its text.
const NESTED: &[(&str, &str)] = &[
    ("avenger.toml", MANIFEST),
    ("data/sources.av.sql", ""),
    ("charts/revenue.av.sql", ""),
    ("modules/stats.av.sql", ""),
    ("styles/main.css", ""),
    ("copy/avenger.toml", MANIFEST),
    ("copy/data/sources.av.sql", ""),
    ("copy/charts/revenue.av.sql", ""),
    ("copy/modules/geo.av.sql", ""),
    ("copy/styles/main.css", ""),
    ("copy/notes.txt", ""),
    ("modules/vendor/avenger.toml", MANIFEST),
    ("modules/vendor/modules/geo.av.sql", ""),
    ("modules/vendor/shapes.av.sql", ""),
];

/// Checks the files of the outer project of [`NESTED`]: its own, and none of the projects
/// below its root.
fn outer_files(project: &ProjectFiles) {
    assert_eq!(
        project.files(),
        [
            "avenger.toml",
            "charts/revenue.av.sql",
            "data/sources.av.sql",
            "modules/stats.av.sql",
            "styles/main.css",
        ]
    );
    assert!(project.skipped().is_empty(), "{:?}", project.skipped());

    assert_eq!(
        project.chart_scripts(),
        ["charts/revenue.av.sql", "data/sources.av.sql"]
    );
    // A module of an inner project, also one under the outer modules root, is no module of
    // the outer project.
    assert_eq!(
        project.modules(),
        [ModuleFile {
            path: "modules/stats.av.sql".into(),
            names: strings(&["stats"]),
        }]
    );
    assert!(project.module(&strings(&["vendor", "shapes"])).is_none());
    assert!(project.module(&strings(&["geo"])).is_none());
    assert_eq!(project.stylesheets(), ["styles/main.css"]);
}

#[tokio::test]
async fn a_project_inside_a_project_keeps_its_files() {
    let outer = project(NESTED).await.unwrap();
    outer_files(&outer);
    assert!(outer
        .source()
        .list("copy/charts")
        .await
        .unwrap()
        .paths
        .is_empty());
    // The inner project, opened at its own root, has its files.
    let inner: Vec<(&str, &str)> = (NESTED.iter())
        .filter_map(|(path, text)| Some((path.strip_prefix("copy/")?, *text)))
        .collect();
    let inner = project(&inner).await.unwrap();
    assert_eq!(inner.modules()[0].path, "modules/geo.av.sql");
    assert_eq!(inner.files().len(), 6);
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn a_project_inside_a_project_on_disk_keeps_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sales");
    for (path, text) in NESTED {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    outer_files(&ProjectFiles::find(&root).await.unwrap());
    // The nearest manifest above a file is the root of its project.
    let inner = ProjectFiles::find(root.join("copy/charts/revenue.av.sql"))
        .await
        .unwrap();
    assert_eq!(inner.modules()[0].path, "modules/geo.av.sql");
    assert_eq!(
        inner.chart_scripts(),
        ["charts/revenue.av.sql", "data/sources.av.sql"]
    );
    let vendor = ProjectFiles::find(root.join("modules/vendor"))
        .await
        .unwrap();
    assert_eq!(vendor.modules()[0].path, "modules/geo.av.sql");
}

// A project on disk.

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sales");
    let files = [
        ("avenger.toml", MANIFEST),
        ("data/sources.av.sql", ""),
        (
            "data/sales.csv",
            "region,revenue\neast,10\nwest,20\nnorth,5\n",
        ),
        ("charts/regions/by-month.av.sql", "FROM sales"),
        ("styles/main.css", "@import 'brand.css';\n"),
        ("styles/brand.css", "mark { fill: teal; }\n"),
        (".git/HEAD", "ref: refs/heads/main\n"),
        (".git/objects/style.css", ""),
        ("charts/.hidden.av.sql", ""),
        (".DS_Store", ""),
    ];
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    // The root of a nested file, and of the root itself.
    let canonical = std::fs::canonicalize(&root).unwrap();
    let nested = root.join("charts/regions/by-month.av.sql");
    assert_eq!(
        avenger_sql_project::find_root(&nested),
        Some(canonical.clone())
    );
    assert_eq!(
        avenger_sql_project::find_root(&root),
        Some(canonical.clone())
    );
    assert_eq!(avenger_sql_project::find_root(dir.path()), None);
    assert!(matches!(
        ProjectFiles::find(dir.path()).await,
        Err(ProjectError::NotInProject(_))
    ));
    // The root of a path that does not exist yet is that of its nearest directory that does.
    assert_eq!(
        avenger_sql_project::find_root(&root.join("charts/new/chart.av.sql")),
        Some(canonical.clone())
    );
    assert_eq!(
        avenger_sql_project::find_root(&dir.path().join("elsewhere/a.av.sql")),
        None
    );
    // A file is not the directory of a source.
    assert!(matches!(
        FileSource::directory(&nested),
        Err(SourceError::Base(_))
    ));

    let project = ProjectFiles::find(root.join("charts/regions"))
        .await
        .unwrap();
    let source = project.source();
    assert_eq!(
        source.base().to_file_path().unwrap(),
        canonical,
        "{}",
        source.base()
    );
    assert!(source.base().as_str().ends_with('/'));

    assert_eq!(
        project.chart_scripts(),
        ["charts/regions/by-month.av.sql", "data/sources.av.sql"]
    );
    // Hidden files and directories are not listed.
    assert_eq!(
        project.files(),
        [
            "avenger.toml",
            "charts/regions/by-month.av.sql",
            "data/sales.csv",
            "data/sources.av.sql",
            "styles/brand.css",
            "styles/main.css",
        ]
    );
    assert_eq!(
        source
            .read_text("charts/regions/by-month.av.sql")
            .await
            .unwrap(),
        "FROM sales"
    );
}

#[tokio::test]
async fn a_path_from_the_data_root_reads_its_file() {
    async fn read(project: &ProjectFiles, path: &str) -> Result<String, String> {
        let bytes = project.read_data(path).await;
        bytes
            .map(|bytes| String::from_utf8(bytes.to_vec()).unwrap())
            .map_err(|error| error.to_string())
    }
    let embedded = project(&[("data/logos/a.png", "a"), ("shared/b.png", "b")])
        .await
        .unwrap();
    assert_eq!(read(&embedded, "logos/a.png").await.unwrap(), "a");
    // A path that leaves the data root reads a file of the store.
    assert_eq!(read(&embedded, "../shared/b.png").await.unwrap(), "b");
    assert_eq!(
        read(&embedded, "logos/none.png").await.unwrap_err(),
        "no file 'data/logos/none.png' in the project"
    );
    let above = read(&embedded, "../../b.png").await.unwrap_err();
    assert!(
        above.contains("goes above the root of the store"),
        "{above}"
    );
    for url in ["https://example.org/a.png", "s3://bucket/a.png"] {
        assert_eq!(
            read(&embedded, url).await.unwrap_err(),
            format!("'{url}' is a URL, where the path of a file from the data root is due")
        );
    }

    // A project on disk reads a file of its machine above its root, and at an absolute path.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sales");
    for (path, text) in [
        ("sales/avenger.toml", MANIFEST),
        ("sales/data/a.png", "a"),
        ("outside.png", "o"),
        ("sales/data/logo #100%.png", "escaped"),
    ] {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let disk = ProjectFiles::find(&root).await.unwrap();
    assert_eq!(read(&disk, "a.png").await.unwrap(), "a");
    assert_eq!(read(&disk, "../../outside.png").await.unwrap(), "o");
    let outside = std::fs::canonicalize(dir.path()).unwrap();
    let absolute = outside.join("outside.png");
    assert_eq!(read(&disk, absolute.to_str().unwrap()).await.unwrap(), "o");
    let file = url::Url::from_file_path(&absolute).unwrap();
    assert_eq!(read(&disk, file.as_str()).await.unwrap(), "o");
    let name = "logo #100%.png";
    let escaped = url::Url::from_file_path(root.join("data").join(name)).unwrap();
    assert_eq!(read(&disk, name).await.unwrap(), "escaped");
    assert_eq!(read(&disk, escaped.as_str()).await.unwrap(), "escaped");
    let none = outside.join("none.png");
    assert_eq!(
        read(&disk, "../../none.png").await.unwrap_err(),
        format!("no file '{}'", none.display())
    );
    // A project of embedded files holds no file of the machine.
    let elsewhere = read(&embedded, absolute.to_str().unwrap()).await;
    let elsewhere = elsewhere.unwrap_err();
    assert_eq!(read(&embedded, file.as_str()).await.unwrap_err(), elsewhere);
    assert!(
        elsewhere.ends_with("is not in the store of the project's files"),
        "{elsewhere}"
    );
}

/// A project on disk at `root` with the files `files`, each a path relative to the root and its
/// text, and the manifest `MANIFEST`.
#[cfg(unix)]
fn write_project(root: &std::path::Path, files: &[(&str, &str)]) {
    for (path, text) in [("avenger.toml", MANIFEST)].iter().chain(files) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn skipped_directories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sales");
    write_project(
        &root,
        &[
            ("charts/a.av.sql", "FROM sales"),
            ("notes/readme.txt", ""),
            ("data/sources.av.sql", ""),
        ],
    );
    // A name that the store's paths can't hold, as macOS's `Icon\r`, fails the listing of its
    // directory.
    std::fs::write(root.join("notes/Icon\r"), "").unwrap();
    let project = ProjectFiles::find(&root).await.unwrap();
    // The project opens without the files of the directories that don't list.
    assert_eq!(
        project.chart_scripts(),
        ["charts/a.av.sql", "data/sources.av.sql"]
    );

    let skipped: Vec<&str> = (project.skipped().iter())
        .map(|skipped| skipped.path.as_str())
        .collect();
    assert_eq!(skipped, ["notes"]);
    assert!(!(project.files().iter()).any(|path| path.starts_with("notes/")));
    let notes = project.skipped().last().unwrap();
    assert!(notes.error.contains("Icon"), "{}", notes.error);
    assert!(
        notes.to_string().starts_with("cannot list 'notes': "),
        "{notes}"
    );
    // A failure to list the listed directory itself is the error.
    assert!(matches!(
        project.source().list("notes").await,
        Err(SourceError::Store(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn links_to_directories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sales");
    write_project(
        &root,
        &[
            ("charts/a.av.sql", "FROM sales"),
            ("shared/b.av.sql", "FROM sales"),
        ],
    );
    std::fs::create_dir_all(dir.path().join("outside")).unwrap();
    std::fs::write(dir.path().join("outside/c.av.sql"), "FROM sales").unwrap();
    // A link to a directory above it, a link to a directory that the listing reads at another
    // path, and a link to a directory outside the project.
    std::os::unix::fs::symlink("..", root.join("charts/up")).unwrap();
    std::os::unix::fs::symlink("../shared", root.join("charts/shared")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside"), root.join("charts/outside")).unwrap();
    let project = ProjectFiles::find(&root).await.unwrap();
    // The listing reads each directory once, and follows the link out of the project.
    let skipped: Vec<(&str, &str)> = (project.skipped().iter())
        .map(|skipped| (skipped.path.as_str(), skipped.error.as_str()))
        .collect();
    let error = "links to a folder that the listing already reads";
    assert_eq!(skipped, [("charts/shared", error), ("charts/up", error)]);
    assert_eq!(
        project.files(),
        [
            "avenger.toml",
            "charts/a.av.sql",
            "charts/outside/c.av.sql",
            "shared/b.av.sql",
        ]
    );
    assert_eq!(
        project.chart_scripts(),
        [
            "charts/a.av.sql",
            "charts/outside/c.av.sql",
            "shared/b.av.sql"
        ]
    );
    // An embedded source has no links.
    let source = source(&[("charts/a.av.sql", "")]).await;
    assert!(source.list("").await.unwrap().skipped.is_empty());
}

#[tokio::test]
async fn script_imports_keep_their_positions_and_isolate_documents() {
    let files = project(&[
        ("avenger.toml", ""),
        ("styles/main.css", "mark { fill: teal; }"),
        ("styles/extra.css", "@import 'sub/color.css';"),
        ("styles/sub/color.css", "mark { fill: blue; }"),
        ("styles/other.css", "mark { fill: green; }"),
        ("styles/cycle.css", "@import 'cycle.css';"),
        ("outside.css", ""),
    ])
    .await
    .unwrap();
    let imported=files.load_script_styles("FROM one_row; IMPORT STYLESHEET 'extra.css'; IMPORT STYLESHEET 'std:reset.css'; IMPORT STYLESHEET 'extra.css'").await.unwrap();
    assert_eq!(imported.sheet.unwrap().imports().len(), 4);
    let (_, css) = imported.script_entry.unwrap();
    assert!(css.starts_with("@import \"styles/main.css\";"));
    assert_eq!(css.matches("extra.css").count(), 2);
    assert!(imported.unreached.contains(&"styles/other.css".to_string()));
    assert!(!imported
        .unreached
        .contains(&"styles/sub/color.css".to_string()));
    for name in [
        "missing.css",
        "cycle.css",
        "../outside.css",
        "std:missing.css",
    ] {
        assert!(
            files
                .load_script_styles(&format!("IMPORT STYLESHEET '{name}'"))
                .await
                .is_err(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn style_imports_resolve_relative_to_the_root_across_documents() {
    let files = project(&[
        ("avenger.toml", ""),
        ("styles/main.css", ""),
        ("styles/shared.css", ""),
        ("styles/print.css", "@import 'shared.css';"),
        ("styles/report.css", ""),
        ("styles/spare.css", ""),
        ("a.av.sql", "IMPORT STYLESHEET 'print.css'; FROM one_row"),
        (
            "report.av.qmd",
            "```{avenger-sql}\nIMPORT STYLESHEET 'report.css';\nFROM one_row\n```\n",
        ),
    ])
    .await
    .unwrap();
    let analysis = avenger_sql_project::Analysis::new(&files).await.unwrap();
    let project = analysis.project();
    assert_eq!(project.diagnostics("a.av.sql"), []);
    let link = project.definition("a.av.sql", 24u32.into()).unwrap();
    assert_eq!(link.path, "styles/print.css");
    assert_eq!(
        files.unreached_stylesheets(&analysis).await.unwrap(),
        ["styles/spare.css"]
    );
    let one = files
        .load_script_styles(project.document("a.av.sql").unwrap().text())
        .await
        .unwrap();
    assert!(one.unreached.contains(&"styles/report.css".into()));
}

#[tokio::test]
async fn module_and_component_stylesheets_cascade_and_track_reachability() {
    use avenger_style::{chart_cascade, Element, HostInputs, Property, StyleTree};
    let files = project(&[
        ("avenger.toml", ""),
        (
            "modules/team/ui.av.sql",
            "MODULE team.ui OPTIONS (stylesheet = './common.css');
             CREATE PUBLIC COMPONENT badge(label STRING NOT AGGREGATE)
             OPTIONS (stylesheet = './badge.css')
             BEGIN
               FROM one_row |> SELECT layout(text_box(label, syntax => 'plain')) AS chart;
             END;",
        ),
        (
            "modules/team/common.css",
            ":root { --badge-bg: #112233; --badge-fg: #eeeeee; }
             layout { background: var(--badge-bg); color: var(--badge-fg); }",
        ),
        ("modules/team/badge.css", "text-box { color: #aabbcc; }"),
        ("modules/team/unused.css", "layout { background: red; }"),
        ("styles/main.css", ":root { --badge-bg: #00aa00; }"),
        ("charts/local.css", "text-box { color: #123456; }"),
        (
            "charts/a.av.sql",
            "IMPORT MODULE team.ui;
             IMPORT STYLESHEET './local.css';
             FROM one_row |> SELECT ui.badge('hi') AS chart",
        ),
    ])
    .await
    .unwrap();
    let analysis = avenger_sql_project::Analysis::new(&files).await.unwrap();
    assert_eq!(analysis.project().diagnostics("charts/a.av.sql"), []);
    assert_eq!(analysis.project().diagnostics("modules/team/ui.av.sql"), []);
    let unreached = files.unreached_stylesheets(&analysis).await.unwrap();
    assert!(
        unreached.contains(&"modules/team/unused.css".to_string()),
        "{unreached:?}"
    );
    assert!(
        !unreached.contains(&"modules/team/common.css".to_string()),
        "{unreached:?}"
    );
    assert!(
        !unreached.contains(&"modules/team/badge.css".to_string()),
        "{unreached:?}"
    );
    assert!(
        !unreached.contains(&"charts/local.css".to_string()),
        "{unreached:?}"
    );

    let checked = files
        .load_document_styles("charts/a.av.sql", &analysis)
        .await
        .unwrap();
    assert!(
        checked.import_errors.is_empty(),
        "{:?}",
        checked.import_errors
    );
    let stylesheet = checked.for_render().unwrap();
    assert_eq!(stylesheet.component_sheets.len(), 2);

    let cascade = chart_cascade(
        "#ffffff",
        false,
        stylesheet.components(),
        stylesheet.sheet.iter(),
    );
    let mut tree = StyleTree::new(Element::Chart);
    let comp = tree.add(tree.root(), Element::Component);
    tree.set_attribute(comp, "module", "team.ui");
    tree.set_attribute(comp, "type", "badge");
    let layout = tree.add(comp, Element::Layout);
    let text = tree.add(layout, Element::TextBox);
    let computed = cascade.compute(&tree, &HostInputs::default());
    // User :root token overrides module :root token; script-relative author CSS overrides component CSS.
    assert_eq!(
        computed[layout].color(Property::Background),
        Some([0.0, 0xaa as f32 / 255.0, 0.0, 1.0])
    );
    assert_eq!(
        computed[text].color(Property::Color),
        Some([
            0x12 as f32 / 255.0,
            0x34 as f32 / 255.0,
            0x56 as f32 / 255.0,
            1.0
        ])
    );
}
