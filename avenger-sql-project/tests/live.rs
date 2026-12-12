//! A live project: the loader and the analysis of the fixture project kept in step,
//! the loader's errors on the text that loaded, the charts that run again after a change, the
//! scripts that load again after a data file changes, and the cells of documents.

use std::path::{Path, PathBuf};

use avenger_sql_project::{
    charts_to_run, Analysis, Change, LoadState, Loader, ProjectFiles, TableChange,
};
use datafusion::prelude::SessionContext;

const VEGA: &str = "modules/vega_datasets.av.sql";

const SUMMARIES: &str = "modules/summaries.av.sql";
const ORIGINS: &str = "charts/origins.av.sql";
const WARM_DAYS: &str = "charts/weather/warm-days.av.sql";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/projects/vega")
}

/// A copy of the fixture in a temporary directory, whose files a test can change.
fn copy() -> tempfile::TempDir {
    fn walk(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            match path.is_dir() {
                true => walk(&path, &target),
                false => drop(std::fs::copy(&path, &target).unwrap()),
            }
        }
    }
    let directory = tempfile::tempdir().unwrap();
    walk(&fixture(), directory.path());
    directory
}

/// The loader and the analysis of the project at `root`, after its first load.
async fn live(root: &Path) -> (Loader, Analysis, LoadState) {
    let files = ProjectFiles::find(root).await.unwrap();
    let mut analysis = Analysis::new(&files).await.unwrap();
    let (loader, state) = Loader::load(files, SessionContext::new()).await.unwrap();
    analysis.apply(&state);
    (loader, analysis, state)
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

fn replaced(names: &str) -> TableChange {
    TableChange {
        names: names.split('.').map(str::to_string).collect(),
        change: Change::Replaced,
    }
}

#[tokio::test]
async fn a_load_gives_the_analysis_its_tables() {
    let dir = copy();
    let (loader, mut analysis, state) = live(dir.path()).await;
    assert!(state.file_tables.iter().all(|(_, t)| t.is_ok()));
    for path in [VEGA, SUMMARIES, ORIGINS, WARM_DAYS] {
        assert_eq!(analysis.project().diagnostics(path), vec![], "{path}");
    }
    let old = read(dir.path(), SUMMARIES);
    let edited = old.replace("AS cars", "AS n");
    let (changes, state) = loader.reload(SUMMARIES, edited.clone()).await.unwrap();
    assert_eq!(changes, [replaced("summaries")]);
    analysis.project_mut().set_texts([(SUMMARIES, edited)]);
    analysis.apply(&state);
    assert!(!analysis.project().diagnostics(ORIGINS).is_empty());
    let chart = read(dir.path(), ORIGINS);
    assert!(loader.run_chart(ORIGINS, &chart).await.is_err());
    let targets = charts_to_run(
        [(ORIGINS, chart.as_str()), ("other.av.sql", "SELECT 42")],
        &changes,
        &[],
        "public",
        "vega",
    );
    assert_eq!(targets, [ORIGINS]);
    loader.reload(SUMMARIES, old).await.unwrap();
    assert!(loader.run_chart(ORIGINS, &chart).await.is_ok());
}

#[tokio::test]
async fn a_file_edit_reaches_only_charts_reading_its_rows() {
    let dir = copy();
    let (loader, _, _) = live(dir.path()).await;
    for path in [ORIGINS, WARM_DAYS] {
        loader
            .run_chart(path, &read(dir.path(), path))
            .await
            .unwrap();
    }
    let (reload, _) = loader
        .reload_files(&["data/regions.csv".into()])
        .await
        .unwrap();
    assert_eq!(reload.charts, [ORIGINS]);
    assert!(loader
        .reload_files(&["data/other.csv".into()])
        .await
        .is_none());
}

#[tokio::test]
async fn the_cells_of_a_document_are_one_chart_script_of_the_project() {
    let directory = copy();
    let root = directory.path();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let text = "# Report\n\n```{avenger-sql}\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> SELECT cars\n```\n";
    std::fs::write(root.join("reports/overview.av.qmd"), text).unwrap();
    let (_, mut analysis, _) = live(root).await;
    let document = analysis.qmd("reports/overview.av.qmd").unwrap();
    assert_eq!(document.cells.len(), 1);
    let path = "reports/overview.av.qmd";
    assert_eq!(analysis.project().diagnostics(path), Vec::new());

    // An edit of a data script reaches the document whose cell reads its table.
    let summaries = read(root, SUMMARIES).replace("AS cars", "AS n");
    let reached = analysis.project_mut().set_texts([(SUMMARIES, summaries)]);
    assert!(reached.contains(path), "{reached:?}");
    let messages: Vec<String> = (analysis.project().diagnostics(path).into_iter())
        .map(|diagnostic| diagnostic.message)
        .collect();
    assert_eq!(messages, ["Unrecognized name: cars"]);

    // A new text adds a cell, which reads a temporary table of the first, and starts with a
    // `DECLARE`.
    let two = "# Report\n\n```{avenger-sql}\nIMPORT MODULE summaries.*; CREATE TABLE t AS (FROM wet_days)\n```\n\n```{avenger-sql}\nDECLARE n INT64 DEFAULT 1;\nFROM t |> LIMIT n\n```\n";
    let reached = analysis.set_document(path, Some(two.to_string()));
    let reached: Vec<&str> = reached.iter().map(String::as_str).collect();
    assert_eq!(reached, [path]);
    assert_eq!(analysis.project().diagnostics(path), Vec::new());
    // Without a text, the document goes.
    let reached = analysis.set_document(path, None);
    assert!(reached.contains(path), "{reached:?}");
    assert!(analysis.qmd(path).is_none());
    assert!(analysis.project().document(path).is_none());
}

#[tokio::test]
async fn the_analysis_finds_the_files_of_a_column_list_of_strings() {
    const EVENTS: &str = "modules/logs.av.sql";
    const CHART: &str = "charts/kinds.av.sql";
    let directory = tempfile::tempdir().unwrap();
    let files = [
        ("avenger.toml", "[project]\nname = \"events\"\nformat = 1\n"),
        ("data/events/region=east/a.csv", "kind,n\nclick,1\n"),
        (
            EVENTS,
            "MODULE logs; CREATE PUBLIC EXTERNAL TABLE events (kind STRING, n INT64) \
             WITH PARTITION COLUMNS (region STRING) \
             OPTIONS (format = 'CSV', skip_leading_rows = 1, uris = ['events/'], \
             hive_partition_uri_prefix = 'events/');\n",
        ),
        (
            CHART,
            "IMPORT MODULE logs.*; FROM events |> SELECT kind, region, n + 1 AS m\n",
        ),
    ];
    for (path, text) in files {
        let path = directory.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let (_, analysis, state) = live(directory.path()).await;
    assert!(state.file_tables[0].1.is_ok());

    // The analysis keeps the table of the files under the key of the loader's read.
    let project = analysis.project();
    let data = project.document(EVENTS).unwrap().module_analysis().unwrap();
    let events = &data.relations[0].1;
    let schema = events.schema.as_ref().expect("the schema of the files");
    let names: Vec<&str> = (schema.fields().iter())
        .map(|field| field.name().as_str())
        .collect();
    assert_eq!(names, ["kind", "n", "region"]);
    assert_eq!(project.diagnostics(EVENTS), []);
    assert_eq!(project.diagnostics(CHART), []);
}

#[tokio::test]
async fn a_project_analyzes_a_chart_with_the_tables_of_its_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::write(root.join("sales.csv"), "region,amount\neast,1\n").unwrap();
    let text = |uri: &str, column: &str| {
        format!(
            "CREATE EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['{uri}']);\n\
             FROM sales |> SELECT {column}\n"
        )
    };
    let path = "sales.av.sql";
    std::fs::write(root.join("avenger.toml"), "[data]\nroot='.'").unwrap();
    std::fs::write(root.join(path), text("sales.csv", "nope")).unwrap();
    let files = ProjectFiles::find(&root).await.unwrap();
    let mut analysis = Analysis::new(&files).await.unwrap();
    let (loader, state) = (Loader::load(files, SessionContext::new()).await).unwrap();
    analysis.apply(&state);
    let messages = |analysis: &Analysis| -> Vec<String> {
        (analysis.project().diagnostics(path).into_iter())
            .map(|diagnostic| diagnostic.message)
            .collect()
    };
    // Before the loader reads the files of the script, their table has an unknown schema.
    assert_eq!(messages(&analysis), Vec::<String>::new());
    let unknown = text("sales.csv", "nope");
    let state = loader.read_chart_files(path, &unknown).await.unwrap();
    analysis.apply(&state);
    assert_eq!(messages(&analysis), ["Unrecognized name: nope"]);
    // A URI that matches no file is an error of the analysis, as it is of a run.
    let missing = text("missing.csv", "region");
    (analysis.project_mut()).set_texts([(path, missing.clone())]);
    let state = loader.read_chart_files(path, &missing).await.unwrap();
    analysis.apply(&state);
    assert_eq!(messages(&analysis), ["No file matches 'missing.csv'"]);
}
