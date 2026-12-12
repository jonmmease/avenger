//! A chart script's own tables of files in a loaded project: the tables that its runs build and
//! keep by its path, which no other script reads, and the errors of its statements of files.

use std::path::Path;

use avenger_sql_project::{ChartError, FileReaders, FileSource, LoadedProject, ProjectFiles};
use datafusion::{arrow::util::pretty::pretty_format_batches, prelude::SessionContext};

const SALES: &str = "region,amount\neast,1\nwest,2\n";

/// A project in a temporary directory, with a data script of the table `regions` and the files
/// `data/sales.csv` and `data/regions.csv`.
async fn project() -> (tempfile::TempDir, LoadedProject) {
    let root = tempfile::tempdir().unwrap();
    let files = [
        ("avenger.toml", "[project]\nname = \"charts\"\nformat = 1\n"),
        ("data/sales.csv", SALES),
        ("data/regions.csv", "region,name\neast,East\nwest,West\n"),
        (
            "data/regions.av.sql",
            "CREATE EXTERNAL TABLE regions OPTIONS (format = 'CSV', uris = ['regions.csv']);\n",
        ),
        ("charts/sales.av.sql", "FROM regions"),
    ];
    for (path, text) in files {
        write(root.path(), path, text);
    }
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let project = LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap();
    (root, project)
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The rows of the chart script `text` at `path` of `project`, as a table.
async fn rows(project: &LoadedProject, path: &str, text: &str) -> Result<String, ChartError> {
    let frame = project.run_chart(path, text).await?;
    let batches = frame.collect().await.unwrap();
    Ok(pretty_format_batches(&batches).unwrap().to_string())
}

/// The total of the amounts of the table `sales`, after the statements `statements`.
fn total(statements: &str) -> String {
    format!("{statements};\nFROM sales |> AGGREGATE SUM(amount) AS total")
}

const EXTERNAL: &str =
    "CREATE TEMP EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv'])";
const LOAD: &str =
    "LOAD DATA OVERWRITE TEMP TABLE sales FROM FILES (format = 'CSV', uris = ['sales.csv'])";

#[tokio::test]
async fn a_chart_reads_its_own_tables_and_no_other_script_does() {
    let (_root, project) = project().await;
    let text = format!(
        "{EXTERNAL};\nFROM sales JOIN regions USING (region) |> SELECT name, amount |> ORDER BY name"
    );
    let expected = "\
+------+--------+
| name | amount |
+------+--------+
| East | 1      |
| West | 2      |
+------+--------+";
    assert_eq!(
        rows(&project, "charts/sales.av.sql", &text).await.unwrap(),
        expected
    );
    // The session holds no table of the chart's, and another chart doesn't read it.
    assert!(!project.session().table_exist("sales").unwrap());
    let error = rows(&project, "charts/other.av.sql", "FROM sales")
        .await
        .unwrap_err();
    assert!(matches!(error, ChartError::Run(_)), "{error}");
}

#[tokio::test]
async fn a_chart_keeps_its_tables_until_its_statements_of_files_change() {
    let (root, project) = project().await;
    let path = "charts/sales.av.sql";
    let three = "\
+-------+
| total |
+-------+
| 3     |
+-------+";
    assert_eq!(rows(&project, path, &total(LOAD)).await.unwrap(), three);
    // The rows of the load stay in memory: a run of another query reads them, and not the file.
    write(root.path(), "data/sales.csv", "region,amount\neast,10\n");
    let query = format!("{LOAD};\nFROM sales |> AGGREGATE SUM(amount) AS total, COUNT(*) AS n");
    let kept = rows(&project, path, &query).await.unwrap();
    assert!(kept.contains("| 3     | 2 |"), "{kept}");
    // Another chart builds its own tables, from the file as it is now.
    let other = rows(&project, "charts/other.av.sql", &total(LOAD))
        .await
        .unwrap();
    assert!(other.contains("| 10    |"), "{other}");
    // A change of the statements of files builds the tables again.
    let changed = LOAD.replace(" FROM FILES", " OPTIONS (description = 'sales') FROM FILES");
    let built = rows(&project, path, &total(&changed)).await.unwrap();
    assert!(built.contains("| 10    |"), "{built}");
}

#[tokio::test]
async fn a_failing_statement_of_files_is_an_error_at_the_statement() {
    let (root, project) = project().await;
    // The files have two columns, and the column list one, so their rows fail to load.
    let text = "LOAD DATA OVERWRITE TEMP TABLE sales (region STRING)
FROM FILES (format = 'CSV', uris = ['sales.csv'], skip_leading_rows = 1);
FROM sales |> AGGREGATE COUNT(*) AS n";
    let Err(ChartError::Run(error)) = project.run_chart("charts/sales.av.sql", text).await else {
        panic!("an error of the run");
    };
    let datafusion::common::DataFusionError::External(error) = error else {
        panic!("a script error");
    };
    let error = error.downcast_ref::<avenger_sql::ScriptError>().unwrap();
    assert_eq!(error.diagnostics.len(), 1);
    assert!(text[error.diagnostics[0].range].starts_with("LOAD DATA"));
    // A URI that matches no file is an error at the URIs.
    let text =
        total("CREATE TEMP EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['none.csv'])");
    let Err(ChartError::Run(error)) = project.run_chart("charts/sales.av.sql", &text).await else {
        panic!("an error of the run");
    };
    assert!(error.to_string().contains("none.csv"), "{error}");
    // The chart keeps no failed read of its files: once the file exists, the run reads it.
    write(root.path(), "data/none.csv", SALES);
    let total = rows(&project, "charts/sales.av.sql", &text).await.unwrap();
    assert!(total.contains("| 3     |"), "{total}");
}

#[tokio::test]
async fn a_reload_of_the_project_drops_the_tables_of_every_chart() {
    let (root, mut project) = project().await;
    // A chart at a path that is not a chart script of the project, such as a file removed.
    let path = "charts/removed.av.sql";
    let three = rows(&project, path, &total(LOAD)).await.unwrap();
    assert!(three.contains("| 3     |"), "{three}");
    write(root.path(), "data/sales.csv", "region,amount\neast,10\n");
    let kept = rows(&project, path, &total(LOAD)).await.unwrap();
    assert_eq!(kept, three);
    project.reload_all().await.unwrap();
    let built = rows(&project, path, &total(LOAD)).await.unwrap();
    assert!(built.contains("| 10    |"), "{built}");
}

#[tokio::test]
async fn a_chart_lifts_with_its_statements_of_files() {
    let (_root, project) = project().await;
    let text = format!(
        "{EXTERNAL};\nFROM sales |> AGGREGATE mark_bar(x => region, y => SUM(amount)) AS chart"
    );
    let lifted = project.lift("charts/sales.av.sql", &text).await.unwrap();
    assert!(lifted.text.starts_with(EXTERNAL), "{}", lifted.text);
}

#[tokio::test]
async fn a_changed_file_drops_the_tables_of_the_charts_that_read_it() {
    let (root, mut project) = project().await;
    let path = "charts/sales.av.sql";
    rows(&project, path, &total(LOAD)).await.unwrap();
    // A pattern that matches no file yet, whose chart fails.
    let pattern = "CREATE TEMP EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['new/*.csv'])";
    assert!(rows(&project, "charts/new.av.sql", &total(pattern))
        .await
        .is_err());
    let readers = |data_scripts: &[&str], charts: &[&str]| FileReaders {
        data_scripts: data_scripts.iter().map(|path| path.to_string()).collect(),
        charts: charts.iter().map(|path| path.to_string()).collect(),
    };
    assert_eq!(
        project.scripts_reading("data/sales.csv"),
        readers(&[], &[path])
    );
    assert_eq!(
        project.scripts_reading("data/new/a.csv"),
        readers(&[], &["charts/new.av.sql"])
    );
    assert_eq!(
        project.scripts_reading("data/regions.csv"),
        readers(&["data/regions.av.sql"], &[])
    );

    // The chart's load reads the changed file at its next run, and a data script's tables stay.
    write(root.path(), "data/sales.csv", "region,amount\neast,10\n");
    let reload = project.reload_files(&["data/sales.csv"]).await;
    assert!(reload.tables.is_empty(), "{reload:?}");
    assert_eq!(reload.charts, [path]);
    // The chart dropped its tables, so it reads the file again only once it runs again.
    assert!(project.scripts_reading("data/sales.csv").is_empty());
    let rerun = rows(&project, path, &total(LOAD)).await.unwrap();
    assert!(rerun.contains("| 10    |"), "{rerun}");

    // A new file of the pattern runs the chart that failed.
    write(root.path(), "data/new/a.csv", SALES);
    let reload = project.reload_files(&["data/new/a.csv"]).await;
    assert_eq!(reload.charts, ["charts/new.av.sql"]);
    assert!(rows(&project, "charts/new.av.sql", &total(pattern))
        .await
        .is_ok());
}

#[tokio::test]
async fn the_file_tables_hold_the_files_of_the_charts_last_runs() {
    let (_root, project) = project().await;
    let uris = |project: &LoadedProject| -> Vec<Vec<String>> {
        (project.file_tables().into_iter())
            .map(|(files, _)| files.uris)
            .collect()
    };
    assert_eq!(uris(&project), [["regions.csv"]]);
    rows(&project, "charts/sales.av.sql", &total(EXTERNAL))
        .await
        .unwrap();
    assert_eq!(uris(&project), [["regions.csv"], ["sales.csv"]]);
    // A chart that no longer reads files keeps none.
    rows(&project, "charts/sales.av.sql", "FROM regions")
        .await
        .unwrap();
    assert_eq!(uris(&project), [["regions.csv"]]);
}

#[tokio::test]
async fn a_step_builds_a_table_of_its_script_apart_from_the_session() {
    let root = tempfile::tempdir().unwrap();
    let files = [
        ("avenger.toml", "[project]\nname = \"steps\"\nformat = 1\n"),
        ("data/regions.csv", "region,name\neast,East\nwest,West\n"),
        (
            "data/regions.av.sql",
            "LOAD DATA OVERWRITE regions FROM FILES (format = 'CSV', uris = ['regions.csv']);\nCREATE TEMP TABLE east AS (FROM regions |> WHERE region = 'east');\nLOAD DATA INTO regions FROM FILES (format = 'CSV', uris = ['regions.csv']);\n",
        ),
    ];
    for (path, text) in files {
        write(root.path(), path, text);
    }
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let project = LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap();
    let rows = |frame: datafusion::dataframe::DataFrame| async move {
        let batches = frame.collect().await.unwrap();
        batches.iter().map(|batch| batch.num_rows()).sum::<usize>()
    };
    let text = std::fs::read_to_string(root.path().join("data/regions.av.sql")).unwrap();
    let at = |statement: &str| text.find(statement).unwrap();
    // The first load, before the append, and the temporary table after it.
    let first = project
        .step("data/regions.av.sql", at("LOAD DATA OVERWRITE"))
        .await;
    assert_eq!(rows(first.unwrap()).await, 2);
    let east = project.step("data/regions.av.sql", at("CREATE TEMP")).await;
    assert_eq!(rows(east.unwrap()).await, 1);
    // The session keeps the script's final table, of both loads, and no temporary table.
    let session = project.session();
    assert_eq!(rows(session.table("regions").await.unwrap()).await, 4);
    assert!(session.table("east").await.is_err());
}

// The data root.

/// The project of `files` in the directory `root`, loaded.
async fn directory(root: &Path, files: &[(&str, &str)]) -> LoadedProject {
    for (path, text) in files {
        write(root, path, text);
    }
    let files = ProjectFiles::open(FileSource::directory(root).unwrap())
        .await
        .unwrap();
    (LoadedProject::load(files, SessionContext::new()).await).unwrap()
}

/// The total of the amounts of the CSV file at `uri`, as the chart script at `path` of
/// `project` reads it.
async fn total_of(project: &LoadedProject, path: &str, uri: &str) -> Result<String, ChartError> {
    let external =
        format!("CREATE TEMP EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['{uri}'])");
    rows(project, path, &total(&external)).await
}

#[tokio::test]
async fn a_uri_is_relative_to_the_data_root_wherever_its_script_is() {
    let (root, project) = project().await;
    // A file beside the chart script is not the file of its URI.
    write(
        root.path(),
        "charts/regions/east/sales.csv",
        "region,amount\neast,10\n",
    );
    let path = "charts/regions/east/sales.av.sql";
    let total = total_of(&project, path, "sales.csv").await.unwrap();
    assert!(total.contains("| 3     |"), "{total}");
    // The URL of the data root ends with `/`, under the URL of the project's root.
    let base = project.files().source().base().as_str();
    assert_eq!(project.files().data_url().as_str(), format!("{base}data/"));
    assert_eq!(
        project.files().data_paths(),
        ["regions.av.sql", "regions.csv", "sales.csv"]
    );
}

#[tokio::test]
async fn the_manifest_names_the_data_root() {
    // `.` is the project's root, so a URI is a path from it.
    let root = tempfile::tempdir().unwrap();
    let files = [
        ("avenger.toml", "[project]\nname = \"charts\"\n[data]\nroot = \".\"\n"),
        ("sales.csv", SALES),
        ("data/regions.csv", "region,name\neast,East\nwest,West\n"),
        (
            "data/regions.av.sql",
            "CREATE EXTERNAL TABLE regions OPTIONS (format = 'CSV', uris = ['data/regions.csv']);\n",
        ),
    ];
    let project = directory(root.path(), &files).await;
    assert!(project.session().table_exist("regions").unwrap());
    let total = total_of(&project, "charts/sales.av.sql", "sales.csv")
        .await
        .unwrap();
    assert!(total.contains("| 3     |"), "{total}");
    assert_eq!(project.files().data_url(), *project.files().source().base());
    assert_eq!(
        project.scripts_reading("data/regions.csv").data_scripts,
        ["data/regions.av.sql"]
    );
    // Another directory, whose name has a character that a URL encodes.
    let root = tempfile::tempdir().unwrap();
    let files = [
        (
            "avenger.toml",
            "[project]\nname = \"charts\"\n[data]\nroot = \"raw files/2025\"\n",
        ),
        ("raw files/2025/sales.csv", SALES),
        (
            "data/sales.av.sql",
            "CREATE EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);\n",
        ),
    ];
    let project = directory(root.path(), &files).await;
    assert!(project.session().table_exist("sales").unwrap());
    assert!(project
        .files()
        .data_url()
        .as_str()
        .ends_with("/raw%20files/2025/"));
    assert_eq!(
        project
            .scripts_reading("raw files/2025/sales.csv")
            .data_scripts,
        ["data/sales.av.sql"]
    );
    assert_eq!(project.files().data_paths(), ["sales.csv"]);
}

#[tokio::test]
async fn a_uri_that_leaves_the_data_root_is_the_file_source_s_to_read() {
    let manifest = ("avenger.toml", "[project]\nname = \"charts\"\n");
    let shared = ("shared/sales.csv", SALES);
    let path = "charts/sales.av.sql";
    // A project on disk reads a file of the project outside its data root, and a file outside
    // the project.
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "outside/sales.csv", "region,amount\neast,10\n");
    let project = directory(&root.path().join("project"), &[manifest, shared]).await;
    let total = total_of(&project, path, "../shared/sales.csv")
        .await
        .unwrap();
    assert!(total.contains("| 3     |"), "{total}");
    let total = (total_of(&project, path, "../../outside/sales.csv").await).unwrap();
    assert!(total.contains("| 10    |"), "{total}");
    let outside = root
        .path()
        .canonicalize()
        .unwrap()
        .join("outside/sales.csv");
    let file_url = url::Url::from_file_path(&outside).unwrap();
    let absolute = outside.to_str().unwrap().replace('\\', "/");
    for uri in [absolute.as_str(), file_url.as_str()] {
        let total = total_of(&project, path, uri).await.unwrap();
        assert!(total.contains("| 10    |"), "{total}");
    }
    // A project of embedded files reads a file of its store outside its data root, and its
    // store has no file above its root.
    let source = FileSource::embedded("charts", [manifest, shared])
        .await
        .unwrap();
    let files = ProjectFiles::open(source).await.unwrap();
    let project = (LoadedProject::load(files, SessionContext::new()).await).unwrap();
    assert_eq!(project.files().data_url().as_str(), "memory://charts/data/");
    let total = total_of(&project, path, "../shared/sales.csv")
        .await
        .unwrap();
    assert!(total.contains("| 3     |"), "{total}");
    // A native session also has a local disk store. An embedded project
    // must stay in its own store even if the host could open this CSV.
    for uri in [absolute.as_str(), file_url.as_str()] {
        let error = total_of(&project, path, uri).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("is not in the store of the project's files"),
            "{error}"
        );
    }
    let error = (total_of(&project, path, "../../outside/sales.csv").await).unwrap_err();
    assert!(
        error.to_string().contains(
            "'../../outside/sales.csv' goes above the root of the store of the project's files, from memory://charts/data/"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn the_tables_of_a_chart_s_files_read_without_a_run() {
    let (_root, project) = project().await;
    let path = "charts/sales.av.sql";
    // Each set of files, by its URIs, with the columns of its table or the error of its read.
    let tables = |project: &LoadedProject| -> Vec<String> {
        (project.file_tables().into_iter())
            .map(|(files, table)| {
                let read = match table {
                    Ok(table) => {
                        let schema = table.schema();
                        let names: Vec<&str> =
                            (schema.fields().iter().map(|f| f.name().as_str())).collect();
                        names.join(", ")
                    }
                    Err(error) => error,
                };
                format!("{}: {read}", files.uris.join(", "))
            })
            .collect()
    };
    assert_eq!(tables(&project), ["regions.csv: region, name"]);
    project
        .read_chart_files(path, &total(EXTERNAL))
        .await
        .unwrap();
    assert_eq!(
        tables(&project),
        ["regions.csv: region, name", "sales.csv: region, amount"]
    );
    // A set of files that does not read has its error, as a run of the chart finds it.
    let missing = EXTERNAL.replace("sales.csv", "missing.csv");
    project
        .read_chart_files(path, &total(&missing))
        .await
        .unwrap();
    assert_eq!(
        tables(&project),
        [
            "regions.csv: region, name",
            "missing.csv: No file matches 'missing.csv'"
        ]
    );
}
