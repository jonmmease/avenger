//! Loading the fixture project `tests/projects/vega` into a session, over its directory and
//! over embedded copies of its files: the order of its data scripts and the tables that they
//! register, its chart scripts, the failures and the cycles of data scripts, reloads, and the
//! scripts that read a file that changed.

use std::path::{Path, PathBuf};

use std::sync::Arc;

use avenger_chart::{charts_from_arrow, Decode};
use avenger_sql::project::GraphError;
use avenger_sql_project::{
    Change, ChartError, FileSource, LoadedProject, ProjectFiles, ScriptStatus, TableChange,
};
use avenger_sql_syntax::TextRange;
use datafusion::{
    arrow::{
        array::{ArrayRef, Int64Array, RecordBatch},
        util::pretty::pretty_format_batches,
    },
    prelude::SessionContext,
};

const VEGA: &str = "data/vega_datasets.av.sql";
const REGIONS: &str = "data/regions.av.sql";
const SUMMARIES: &str = "data/summaries.av.sql";
const ORIGINS: &str = "charts/origins.av.sql";
const WARM_DAYS: &str = "charts/weather/warm-days.av.sql";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/projects/vega")
}

/// The files of the fixture, each a path relative to its root and its text.
fn fixture_files() -> Vec<(String, String)> {
    fn walk(root: &Path, directory: &Path, files: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
                let text = std::fs::read_to_string(&path).unwrap();
                files.push((relative.replace('\\', "/"), text));
            }
        }
    }
    let mut files = Vec::new();
    walk(&fixture(), &fixture(), &mut files);
    files.sort();
    files
}

/// The fixture loaded from its directory.
async fn directory() -> LoadedProject {
    let source = FileSource::directory(fixture()).unwrap();
    load(source).await
}

/// The fixture loaded from embedded copies of its files, with the text of each path of
/// `changes` in place of the fixture's, or without the file for `None`.
async fn embedded(changes: &[(&str, Option<&str>)]) -> LoadedProject {
    let mut files = fixture_files();
    for (path, text) in changes {
        files.retain(|(file, _)| file != path);
        if let Some(text) = text {
            files.push((path.to_string(), text.to_string()));
        }
    }
    load(FileSource::embedded("vega", files).await.unwrap()).await
}

async fn load(source: FileSource) -> LoadedProject {
    let files = ProjectFiles::open(source).await.unwrap();
    LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap()
}

/// The paths of the scripts of `project` in the order of the load, with their statuses.
fn statuses(project: &LoadedProject) -> Vec<(String, &'static str)> {
    (project.scripts())
        .map(|script| {
            let status = match &script.status {
                ScriptStatus::Loaded(_) => "loaded",
                ScriptStatus::Failed => "failed",
                ScriptStatus::NotLoaded { .. } => "not loaded",
                ScriptStatus::Blocked => "blocked",
            };
            (script.path.clone(), status)
        })
        .collect()
}

/// The paths of the tables, views, and schemas that the script at `path` registered.
fn registered(project: &LoadedProject, path: &str) -> Vec<String> {
    let script = project.script(path).unwrap().loaded().unwrap();
    (script.registered.iter())
        .map(|registered| {
            script.analysis.definitions[registered.definition]
                .names
                .join(".")
        })
        .collect()
}

/// The messages of the diagnostics of the script at `path`, each with the text of its range.
fn diagnostics(project: &LoadedProject, path: &str) -> Vec<(String, String)> {
    let text = project.text(path).unwrap();
    (project.script(path).unwrap().diagnostics.iter())
        .map(|diagnostic| {
            assert_eq!(diagnostic.path, path);
            (at(text, diagnostic.range), diagnostic.message.clone())
        })
        .collect()
}

fn at(text: &str, range: TextRange) -> String {
    text[range].to_string()
}

/// The text of the chart script at `path` of the fixture.
fn chart(path: &str) -> String {
    std::fs::read_to_string(fixture().join(path)).unwrap()
}

/// The tables of the chart of the chart script `text`, as rows in the order of their text.
async fn chart_tables(project: &LoadedProject, text: &str) -> String {
    let frame = project.run_chart("charts/run.av.sql", text).await.unwrap();
    let batches = frame.collect().await.unwrap();
    let mut tables = Vec::new();
    for batch in batches {
        let column = batch.column_by_name("chart").expect("a chart column");
        for chart in charts_from_arrow(column, Decode::Auto).unwrap() {
            let chart = chart.unwrap();
            let text = pretty_format_batches(chart.tables()).unwrap().to_string();
            // The rows of a chart's table are in no order.
            let mut lines: Vec<&str> = text.lines().collect();
            let end = lines.len().saturating_sub(1);
            lines[3.min(end)..end].sort();
            tables.push(lines.join("\n"));
        }
    }
    assert_eq!(tables.len(), 1, "one chart");
    tables.remove(0)
}

/// The rows of the query `query` in the session of `project`.
async fn rows(project: &LoadedProject, query: &str) -> String {
    let frame = avenger_sql::sql(project.session(), query).await.unwrap();
    let batches = frame.collect().await.unwrap();
    pretty_format_batches(&batches).unwrap().to_string()
}

/// `text` without the white space at the start of its lines, as a table of rows prints.
fn table(text: &str) -> String {
    (text.trim().lines())
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
}

fn change(names: &str, change: Change) -> TableChange {
    TableChange {
        names: names.split('.').map(str::to_string).collect(),
        change,
    }
}

#[tokio::test]
async fn data_scripts_load_in_the_order_of_their_dependencies() {
    let project = directory().await;
    assert_eq!(
        statuses(&project),
        [(VEGA, "loaded"), (REGIONS, "loaded"), (SUMMARIES, "loaded")]
            .map(|(path, status)| (path.to_string(), status))
    );
    assert!(project.graph().errors().is_empty());
    assert_eq!(
        registered(&project, VEGA),
        [
            "vega_datasets",
            "vega_datasets.cars",
            "vega_datasets.seattle_weather"
        ]
    );
    // A table in the schema of another script, which it reads no table of.
    assert_eq!(registered(&project, REGIONS), ["vega_datasets.regions"]);
    // The TEMP step registers nothing.
    assert_eq!(
        registered(&project, SUMMARIES),
        ["heavy_by_origin", "wet_days"]
    );
    assert!(project
        .session()
        .table_exist("heavy")
        .is_ok_and(|exists| !exists));
    assert_eq!(
        rows(&project, "FROM heavy_by_origin |> ORDER BY Origin").await,
        table(
            "+--------+------+
             | Origin | cars |
             +--------+------+
             | Europe | 11   |
             | USA    | 163  |
             +--------+------+"
        )
    );
    assert_eq!(
        rows(&project, "FROM wet_days |> AGGREGATE COUNT(*) AS days").await,
        table(
            "+------+
             | days |
             +------+
             | 623  |
             +------+"
        )
    );
}

#[tokio::test]
async fn chart_scripts_run_against_the_tables_of_the_data_scripts() {
    let project = directory().await;
    assert_eq!(project.files().chart_scripts(), [ORIGINS, WARM_DAYS]);
    assert_eq!(
        chart_tables(&project, &chart(ORIGINS)).await,
        table(
            "+----------+------+
             | region   | cars |
             +----------+------+
             | Americas | 163  |
             | Europe   | 11   |
             +----------+------+"
        )
    );
    // The chart imports the project's module `weather`.
    let warm = chart_tables(&project, &chart(WARM_DAYS)).await;
    assert_eq!(warm.lines().count(), 4 + 1170, "{warm}");
    // And it lifts with the module.
    let lifted = project.lift(WARM_DAYS, &chart(WARM_DAYS)).await.unwrap();
    assert!(
        lifted.text.contains("weather.warm(temp_max)"),
        "{}",
        lifted.text
    );
}

#[tokio::test]
async fn an_embedded_project_loads_as_its_directory_does() {
    let (on_disk, in_memory) = (directory().await, embedded(&[]).await);
    assert_eq!(statuses(&on_disk), statuses(&in_memory));
    assert!(in_memory
        .files()
        .source()
        .base()
        .as_str()
        .starts_with("memory://vega/"));
    for path in [ORIGINS, WARM_DAYS] {
        assert_eq!(
            chart_tables(&on_disk, &chart(path)).await,
            chart_tables(&in_memory, &chart(path)).await
        );
    }
}

#[tokio::test]
async fn a_failed_data_script_names_itself_downstream_and_in_charts() {
    let vega = std::fs::read_to_string(fixture().join(VEGA))
        .unwrap()
        .replace("seattle-weather.csv", "seattle-weather-2013.csv");
    let project = embedded(&[(VEGA, Some(&vega))]).await;
    assert_eq!(
        statuses(&project),
        [
            (VEGA, "failed"),
            (REGIONS, "not loaded"),
            (SUMMARIES, "not loaded")
        ]
        .map(|(path, status)| (path.to_string(), status))
    );
    let errors = diagnostics(&project, VEGA);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(
        errors[0].0,
        "['data/files/vega_datasets/seattle-weather-2013.csv']"
    );
    assert!(
        errors[0].1.contains("seattle-weather-2013.csv"),
        "{}",
        errors[0].1
    );
    // The failed script registers nothing, not even the tables before its error.
    assert!(project.session().table_exist("vega_datasets.cars").is_err());

    // A script that reads a table of the failed script has an error at its read.
    assert_eq!(
        diagnostics(&project, SUMMARIES),
        [(
            "vega_datasets.cars".to_string(),
            "Table vega_datasets.cars is defined by the data script data/vega_datasets.av.sql, which failed to load".to_string()
        )]
    );
    assert_eq!(
        diagnostics(&project, REGIONS),
        [(
            "vega_datasets".to_string(),
            "Schema vega_datasets is created by the data script data/vega_datasets.av.sql, which failed to load".to_string()
        )]
    );
    let ScriptStatus::NotLoaded { dependencies } = &project.script(SUMMARIES).unwrap().status
    else {
        panic!("summaries is not loaded");
    };
    assert_eq!(dependencies, &[VEGA]);

    // A chart that reads a table of a script that did not load names the script.
    let Err(ChartError::Unloaded { reads, .. }) =
        project.run_chart(WARM_DAYS, &chart(WARM_DAYS)).await
    else {
        panic!("the chart reads a table that did not load");
    };
    let text = chart(WARM_DAYS);
    let found: Vec<(String, &str, &str)> = (reads.iter())
        .map(|read| {
            (
                at(&text, read.range),
                read.script.as_str(),
                read.message.as_str(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [(
            "vega_datasets.seattle_weather".to_string(),
            VEGA,
            "Table vega_datasets.seattle_weather is defined by the data script data/vega_datasets.av.sql, which failed to load"
        )]
    );
    let error = project
        .run_chart(ORIGINS, &chart(ORIGINS))
        .await
        .unwrap_err();
    // The errors of the reads, and then the error of the run.
    let message = error.to_string();
    assert!(
        message.starts_with(
            "Table heavy_by_origin is defined by the data script data/summaries.av.sql, which did not load, since data/vega_datasets.av.sql failed to load\n\
             Table vega_datasets.regions is defined by the data script data/regions.av.sql, which did not load, since data/vega_datasets.av.sql failed to load\n"
        ),
        "{message}"
    );
}

#[tokio::test]
async fn the_file_tables_of_the_scripts_are_those_of_their_last_loads() {
    // The table of each set of files that a script read, by its URIs, and whether it read.
    let tables = |project: &LoadedProject| -> Vec<(Vec<String>, bool)> {
        (project.file_tables().into_iter())
            .map(|(files, table)| (files.uris, table.is_ok()))
            .collect()
    };
    let uris = |uri: &str| vec![uri.to_string()];
    let project = directory().await;
    assert_eq!(
        tables(&project),
        [
            (uris("data/files/vega_datasets/cars.json"), true),
            (uris("data/files/vega_datasets/seattle-weather.csv"), true),
            (uris("data/files/regions.csv"), true),
        ]
    );

    // A failed script keeps the error of the files that it can't read, and a script that did
    // not run read none.
    let vega = std::fs::read_to_string(fixture().join(VEGA))
        .unwrap()
        .replace("seattle-weather.csv", "seattle-weather-2013.csv");
    let project = embedded(&[(VEGA, Some(&vega))]).await;
    assert_eq!(
        tables(&project),
        [
            (uris("data/files/vega_datasets/cars.json"), true),
            (
                uris("data/files/vega_datasets/seattle-weather-2013.csv"),
                false
            ),
        ]
    );
}

#[tokio::test]
async fn a_chart_that_fails_for_another_reason_has_the_error_of_its_run() {
    let project = directory().await;
    let run = project.run_chart("charts/run.av.sql", "FROM no_such_table");
    let error = run.await.unwrap_err();
    assert!(matches!(error, ChartError::Run(_)), "{error}");
}

#[tokio::test]
async fn an_unloaded_read_keeps_the_other_errors_of_the_chart() {
    let vega = std::fs::read_to_string(fixture().join(VEGA))
        .unwrap()
        .replace("seattle-weather.csv", "seattle-weather-2013.csv");
    let project = embedded(&[(VEGA, Some(&vega))]).await;
    // The error of the read, of a table of one name in the default schema, and then the run's,
    // with the error of the module that the query names.
    let text = "IMPORT MODULE no_such_module;\n\
                FROM public.heavy_by_origin |> EXTEND no_such_module.f(1) AS v";
    let Err(error @ ChartError::Unloaded { .. }) = project.run_chart(ORIGINS, text).await else {
        panic!("the chart reads a table that did not load");
    };
    let message = error.to_string();
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(
        lines[0],
        "Table public.heavy_by_origin is defined by the data script data/summaries.av.sql, which did not load, since data/vega_datasets.av.sql failed to load"
    );
    assert!(
        lines[1..]
            .iter()
            .any(|line| line.contains("no_such_module")),
        "{message}"
    );
    assert!(!message.contains("External error"), "{message}");
    let ChartError::Unloaded { reads, .. } = error else {
        unreachable!("an unloaded read")
    };
    assert_eq!(at(text, reads[0].range), "public.heavy_by_origin");

    // A name of a pipe `WITH` reads its query after the `WITH`, and not the table.
    let text = "FROM heavy_by_origin
|> WITH heavy_by_origin AS (FROM heavy_by_origin)
|> JOIN heavy_by_origin USING (Origin)";
    let Err(ChartError::Unloaded { reads, .. }) = project.run_chart(ORIGINS, text).await else {
        panic!("the chart reads a table that did not load");
    };
    let starts: Vec<usize> = (reads.iter())
        .map(|read| usize::from(read.range.start()))
        .collect();
    let names: Vec<usize> = (text.match_indices("heavy_by_origin").map(|(at, _)| at)).collect();
    assert_eq!(starts, [names[0], names[2]]);
    let text = "FROM no_such_table
|> WITH heavy_by_origin AS (FROM no_such_table)
|> JOIN heavy_by_origin USING (Origin)";
    let error = project.run_chart(ORIGINS, text).await.unwrap_err();
    assert!(matches!(error, ChartError::Run(_)), "{error}");
}

#[tokio::test]
async fn data_scripts_in_a_cycle_are_blocked() {
    let first = "CREATE TABLE first AS (FROM second);";
    let second = "CREATE TABLE second AS (FROM first);";
    let third = "CREATE VIEW third AS (FROM second);";
    // A reader that comes before the cycle by path, and loads before it.
    let reader = "CREATE VIEW reader AS (FROM first);";
    let project = embedded(&[
        ("data/cycle/first.av.sql", Some(first)),
        ("data/cycle/second.av.sql", Some(second)),
        ("data/cycle/third.av.sql", Some(third)),
        ("data/a_reader.av.sql", Some(reader)),
    ])
    .await;
    let blocked: Vec<_> = (statuses(&project).into_iter())
        .filter(|(_, status)| *status == "blocked")
        .collect();
    assert_eq!(
        blocked,
        [
            "data/a_reader.av.sql",
            "data/cycle/first.av.sql",
            "data/cycle/second.av.sql",
            "data/cycle/third.av.sql"
        ]
        .map(|path| (path.to_string(), "blocked"))
    );
    // The scripts that the cycle does not reach load.
    assert!(project.script(SUMMARIES).unwrap().loaded().is_some());
    assert_eq!(project.graph().errors().len(), 1);
    let cycle = project.graph().errors()[0].message();
    assert_eq!(
        diagnostics(&project, "data/cycle/first.av.sql"),
        [("second".to_string(), cycle.clone())]
    );
    assert_eq!(
        diagnostics(&project, "data/cycle/second.av.sql"),
        [("first".to_string(), cycle)]
    );
    assert_eq!(
        diagnostics(&project, "data/cycle/third.av.sql"),
        [(
            "second".to_string(),
            "Table second is defined by the data script data/cycle/second.av.sql, which can't run, since it is in a cycle of data scripts that read each other's tables, or reads one".to_string()
        )]
    );
    assert_eq!(
        diagnostics(&project, "data/a_reader.av.sql"),
        [(
            "first".to_string(),
            "Table first is defined by the data script data/cycle/first.av.sql, which can't run, since it is in a cycle of data scripts that read each other's tables, or reads one".to_string()
        )]
    );
}

#[tokio::test]
async fn a_lowering_error_is_at_its_statement() {
    let load = "LOAD DATA OVERWRITE codes (Origin INT64, region STRING)\n\
                FROM FILES (format = 'CSV', uris = ['data/files/regions.csv'], skip_leading_rows = 1);";
    let reader = "CREATE VIEW code_view AS (FROM codes);";
    let project = embedded(&[
        ("data/codes.av.sql", Some(load)),
        ("data/code_view.av.sql", Some(reader)),
    ])
    .await;
    assert!(matches!(
        project.script("data/codes.av.sql").unwrap().status,
        ScriptStatus::Failed
    ));
    let errors = diagnostics(&project, "data/codes.av.sql");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, load.trim_end_matches(';'));
    assert!(
        errors[0].1.contains("'USA' as type 'Int64'"),
        "{}",
        errors[0].1
    );
    assert!(project
        .session()
        .table_exist("codes")
        .is_ok_and(|exists| !exists));
    assert!(matches!(
        project.script("data/code_view.av.sql").unwrap().status,
        ScriptStatus::NotLoaded { .. }
    ));
}

#[tokio::test]
async fn a_name_that_two_data_scripts_define_loads_neither() {
    let other = "CREATE VIEW heavy_by_origin AS (FROM vega_datasets.regions);";
    let project = embedded(&[("data/other.av.sql", Some(other))]).await;
    assert_eq!(project.graph().errors().len(), 1);
    let message = project.graph().errors()[0].message();
    for path in ["data/other.av.sql", SUMMARIES] {
        assert!(matches!(
            project.script(path).unwrap().status,
            ScriptStatus::Failed
        ));
        assert_eq!(
            diagnostics(&project, path),
            [("heavy_by_origin".to_string(), message.clone())]
        );
    }
    assert!(project
        .session()
        .table_exist("heavy_by_origin")
        .is_ok_and(|exists| !exists));
}

#[tokio::test]
async fn a_blocked_script_with_a_duplicate_name_says_why_it_is_blocked() {
    let first = "CREATE TABLE first AS (FROM second);";
    let second = "CREATE TABLE second AS (FROM first);";
    let reader = "CREATE VIEW heavy_by_origin AS (FROM first);";
    let project = embedded(&[
        ("data/cycle/first.av.sql", Some(first)),
        ("data/cycle/second.av.sql", Some(second)),
        ("data/a_reader.av.sql", Some(reader)),
    ])
    .await;
    assert!(matches!(
        project.script("data/a_reader.av.sql").unwrap().status,
        ScriptStatus::Blocked
    ));
    let duplicate = (project.graph().errors().iter())
        .find(|error| matches!(error, GraphError::Duplicate { .. }))
        .unwrap()
        .message();
    // The error of the name that another script defines, and the error at the read of the cycle.
    assert_eq!(
        diagnostics(&project, "data/a_reader.av.sql"),
        [
            ("heavy_by_origin".to_string(), duplicate),
            (
                "first".to_string(),
                "Table first is defined by the data script data/cycle/first.av.sql, which can't run, since it is in a cycle of data scripts that read each other's tables, or reads one".to_string()
            )
        ]
    );
}

#[tokio::test]
async fn a_table_of_the_host_that_a_script_replaces_stays_through_reloads() {
    const SHADOW: &str = "data/shadow.av.sql";
    let shadow = "CREATE VIEW Host AS (FROM host |> WHERE n > 1);";
    let mut files = fixture_files();
    files.push((SHADOW.to_string(), shadow.to_string()));
    let source = FileSource::embedded("vega", files).await.unwrap();
    let ctx = SessionContext::new();
    let n: ArrayRef = Arc::new(Int64Array::from(vec![1, 2, 3]));
    ctx.register_batch("host", RecordBatch::try_from_iter([("n", n)]).unwrap())
        .unwrap();
    let files = ProjectFiles::open(source).await.unwrap();
    let mut project = LoadedProject::load(files, ctx).await.unwrap();
    let count = |query: &str| format!("{query} |> AGGREGATE COUNT(*) AS n");
    let two = table("+---+\n| n |\n+---+\n| 2 |\n+---+");
    let three = table("+---+\n| n |\n+---+\n| 3 |\n+---+");
    // The script's view replaces the host's table, and reads it.
    assert!(project.script(SHADOW).unwrap().loaded().is_some());
    assert_eq!(rows(&project, &count("FROM host")).await, two);

    // A reload of the same text reads the host's table again.
    let changes = project.reload(SHADOW, shadow.to_string()).await.unwrap();
    assert_eq!(changes, [change("Host", Change::Replaced)]);
    assert!(project.script(SHADOW).unwrap().loaded().is_some());
    assert_eq!(rows(&project, &count("FROM host")).await, two);

    // A script that no longer defines the name gives the host's table back.
    let renamed = "CREATE VIEW renamed AS (FROM host |> WHERE n > 1);";
    project.reload(SHADOW, renamed.to_string()).await.unwrap();
    assert!(project.script(SHADOW).unwrap().loaded().is_some());
    assert_eq!(rows(&project, &count("FROM host")).await, three);
    assert_eq!(rows(&project, &count("FROM renamed")).await, two);

    // So does a reload of the whole project, whose script defines the name again.
    project.reload_all().await.unwrap();
    assert!(project.script(SHADOW).unwrap().loaded().is_some());
    assert_eq!(rows(&project, &count("FROM host")).await, two);
}

#[tokio::test]
async fn a_reload_of_a_module_reloads_the_scripts_that_import_it() {
    const WARM: &str = "data/warm.av.sql";
    const WEATHER: &str = "modules/weather.av.sqlm";
    let warm = "IMPORT MODULE weather;
CREATE VIEW warm_days AS (FROM vega_datasets.seattle_weather |> WHERE weather.warm(temp_max));";
    let mut project = embedded(&[(WARM, Some(warm))]).await;
    assert!(project.script(WARM).unwrap().loaded().is_some());
    let count = "FROM warm_days |> AGGREGATE COUNT(*) AS n";
    let before = rows(&project, count).await;
    // A module in which no day is warm reloads the script that imports it, and no other.
    let module = "MODULE weather;\nCREATE PUBLIC FUNCTION warm(t FLOAT64) AS (t >= 100);";
    let changes = project.reload(WEATHER, module.to_string()).await.unwrap();
    assert_eq!(changes, [change("warm_days", Change::Replaced)]);
    let after = rows(&project, count).await;
    assert_ne!(after, before);
    assert_eq!(after, table("+---+\n| n |\n+---+\n| 0 |\n+---+"));
    // A chart runs with the module as the reload left it.
    let chart = "IMPORT MODULE weather;
FROM vega_datasets.seattle_weather |> WHERE weather.warm(temp_max) |> AGGREGATE COUNT(*) AS n";
    let frame = project.run_chart(WARM_DAYS, chart).await.unwrap();
    let batches = frame.collect().await.unwrap();
    assert_eq!(pretty_format_batches(&batches).unwrap().to_string(), after);
    // A path that is neither a data script nor a module of the project reloads nothing.
    let error = project.reload("modules/none.av.sqlm", String::new()).await;
    assert!(error.is_err());
}

#[tokio::test]
async fn a_reload_changes_a_table_and_the_charts_that_read_it() {
    let mut project = embedded(&[]).await;
    let summaries = project
        .text(SUMMARIES)
        .unwrap()
        .replace("Weight_in_lbs > 3000", "Weight_in_lbs > 2000");
    let changes = project.reload(SUMMARIES, summaries).await.unwrap();
    assert_eq!(
        changes,
        [
            change("heavy_by_origin", Change::Replaced),
            change("wet_days", Change::Replaced)
        ]
    );
    assert_eq!(
        chart_tables(&project, &chart(ORIGINS)).await,
        table(
            "+----------+------+
             | region   | cars |
             +----------+------+
             | Americas | 250  |
             | Asia     | 56   |
             | Europe   | 55   |
             +----------+------+"
        )
    );

    // A reload of a script reloads the scripts downstream of it.
    let vega = project.text(VEGA).unwrap().to_string();
    let changes = project.reload(VEGA, vega).await.unwrap();
    assert_eq!(
        changes,
        [
            change("heavy_by_origin", Change::Replaced),
            change("vega_datasets.cars", Change::Replaced),
            change("vega_datasets.regions", Change::Replaced),
            change("vega_datasets.seattle_weather", Change::Replaced),
            change("wet_days", Change::Replaced),
        ]
    );
    assert_eq!(
        chart_tables(&project, &chart(ORIGINS))
            .await
            .lines()
            .count(),
        7
    );
}

#[tokio::test]
async fn a_reload_removes_the_tables_that_a_script_no_longer_defines() {
    let mut project = embedded(&[]).await;
    let text = project.text(SUMMARIES).unwrap();
    let summaries = text[..text.find("CREATE VIEW").unwrap()].to_string()
        + "CREATE VIEW dry_days AS (FROM vega_datasets.seattle_weather |> WHERE precipitation = 0);";
    let changes = project.reload(SUMMARIES, summaries).await.unwrap();
    assert_eq!(
        changes,
        [
            change("dry_days", Change::Registered),
            change("heavy_by_origin", Change::Replaced),
            change("wet_days", Change::Removed),
        ]
    );
    assert!(project
        .session()
        .table_exist("wet_days")
        .is_ok_and(|exists| !exists));
    assert_eq!(
        rows(&project, "FROM dry_days |> AGGREGATE COUNT(*) AS days").await,
        table(
            "+------+
             | days |
             +------+
             | 838  |
             +------+"
        )
    );

    // A schema that a script no longer creates leaves the session, with its tables and the
    // scripts that read it.
    let changes = project
        .reload(VEGA, "LOAD DATA OVERWRITE unrelated FROM FILES (format = 'CSV', uris = ['data/files/regions.csv']);".into())
        .await
        .unwrap();
    assert_eq!(
        changes,
        [
            change("dry_days", Change::Removed),
            change("heavy_by_origin", Change::Removed),
            change("unrelated", Change::Registered),
            change("vega_datasets.cars", Change::Removed),
            change("vega_datasets.regions", Change::Removed),
            change("vega_datasets.seattle_weather", Change::Removed),
        ]
    );
    let catalog = project.session().catalog("datafusion").unwrap();
    assert!(!catalog
        .schema_names()
        .contains(&"vega_datasets".to_string()));
    assert!(matches!(
        project.script(REGIONS).unwrap().status,
        ScriptStatus::Failed
    ));
    let error = project.reload("data/missing.av.sql", String::new()).await;
    assert!(error.is_err());
}

#[tokio::test]
async fn a_project_on_disk_reloads_a_script_and_the_whole_project() {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in fixture_files() {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut project = load(FileSource::directory(root.path()).unwrap()).await;

    // A data file changes on disk, and the data script that reads it loads again.
    let regions = root.path().join("data/files/regions.csv");
    std::fs::write(
        &regions,
        "Origin,region\nUSA,North America\nEurope,Europe\n",
    )
    .unwrap();
    let text = std::fs::read_to_string(root.path().join(REGIONS)).unwrap();
    let changes = project.reload(REGIONS, text).await.unwrap();
    assert_eq!(changes, [change("vega_datasets.regions", Change::Replaced)]);
    assert!(chart_tables(&project, &chart(ORIGINS))
        .await
        .contains("North America"));

    // A new data script, which the whole project's reload finds.
    let extra = root.path().join("data/extra.av.sql");
    std::fs::write(&extra, "CREATE VIEW extra AS (FROM vega_datasets.regions);").unwrap();
    let changes = project.reload_all().await.unwrap();
    assert!(
        changes.contains(&change("extra", Change::Registered)),
        "{changes:?}"
    );
    assert!(
        changes.contains(&change("wet_days", Change::Replaced)),
        "{changes:?}"
    );
    assert!(project
        .script("data/extra.av.sql")
        .unwrap()
        .loaded()
        .is_some());
    assert_eq!(project.session().catalog_names().len(), 1);
}

/// A data script that reads the CSV files of a pattern and of a directory.
const PARTS: &str = "data/parts.av.sql";
const PARTS_TEXT: &str = "CREATE EXTERNAL TABLE parts
OPTIONS (format = 'CSV', uris = ['data/files/parts/*.csv']);

CREATE EXTERNAL TABLE folder
OPTIONS (format = 'CSV', uris = ['data/files/folder/']);
";

#[tokio::test]
async fn a_file_maps_to_the_data_scripts_whose_uris_read_it() {
    let part = "Origin,count\nUSA,1\n";
    let project = embedded(&[
        (PARTS, Some(PARTS_TEXT)),
        ("data/files/parts/a.csv", Some(part)),
        ("data/files/folder/a.csv", Some(part)),
    ])
    .await;
    let reading = |path: &str| project.scripts_reading(path).data_scripts;

    // A URI of one file.
    assert_eq!(reading("data/files/regions.csv"), [REGIONS]);
    assert_eq!(reading("data/files/vega_datasets/cars.json"), [VEGA]);
    // A file of a pattern or of a directory, which no load listed, and a file that a pattern
    // or a directory does not hold: another name, another extension, or a subdirectory.
    assert_eq!(reading("data/files/parts/b.csv"), [PARTS]);
    assert_eq!(reading("data/files/folder/b.csv"), [PARTS]);
    assert!(reading("data/files/parts/b.json").is_empty());
    assert!(reading("data/files/folder/b.txt").is_empty());
    assert!(reading("data/files/parts/old/b.csv").is_empty());
    // A name with `=`, and a subdirectory that looks like a partition of a Hive layout, which a
    // table without partition columns does not read.
    assert_eq!(reading("data/files/parts/ratio=1.csv"), [PARTS]);
    assert_eq!(reading("data/files/folder/ratio=1.csv"), [PARTS]);
    assert!(reading("data/files/parts/year=2025/b.csv").is_empty());
    assert!(reading("data/files/folder/year=2025/b.csv").is_empty());
    assert!(reading("data/files/vega_datasets/other.csv").is_empty());
    // A directory that holds a file, a directory, or a pattern of a URI, which a move or a
    // removal changes as a whole, and a subdirectory of a directory that no URI reads.
    assert_eq!(reading("data/files/folder"), [PARTS]);
    assert_eq!(reading("data/files/parts"), [PARTS]);
    assert_eq!(reading("data/files/vega_datasets"), [VEGA]);
    assert!(reading("data/files/folder/old").is_empty());
    assert!(reading("charts").is_empty());
    // A script, the manifest, and a path that is not relative to the root.
    assert!(reading(REGIONS).is_empty());
    assert!(reading("avenger.toml").is_empty());
    assert!(reading("../regions.csv").is_empty());
}

#[tokio::test]
async fn a_project_on_disk_reloads_the_scripts_that_read_changed_files() {
    let root = tempfile::tempdir().unwrap();
    let mut files = fixture_files();
    files.push((PARTS.to_string(), PARTS_TEXT.to_string()));
    files.push((
        "data/files/folder/a.csv".to_string(),
        "Origin,count\nUSA,1\n".to_string(),
    ));
    for (path, text) in files {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut project = load(FileSource::directory(root.path()).unwrap()).await;
    // No file matches the pattern, so the script fails, and it reads the files of the pattern.
    assert!(project.script(PARTS).unwrap().loaded().is_none());
    assert_eq!(
        project
            .scripts_reading("data/files/parts/a.csv")
            .data_scripts,
        [PARTS]
    );

    // A new file of the pattern loads the script.
    let part = root.path().join("data/files/parts/a.csv");
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "Origin,count\nUSA,2\n").unwrap();
    let changes = project
        .reload_files(&["data/files/parts/a.csv"])
        .await
        .tables;
    assert_eq!(
        changes,
        [
            change("folder", Change::Registered),
            change("parts", Change::Registered)
        ]
    );
    assert_eq!(
        rows(&project, "FROM parts |> SELECT count").await,
        table(
            "+-------+
             | count |
             +-------+
             | 2     |
             +-------+"
        )
    );

    // Changes of the files of two scripts reload each once, and a file that no script reads
    // reloads none.
    std::fs::write(
        root.path().join("data/files/regions.csv"),
        "Origin,region\nUSA,North America\n",
    )
    .unwrap();
    let changes = project
        .reload_files(&[
            "data/files/regions.csv",
            "data/files/parts/a.csv",
            "data/files/notes.txt",
        ])
        .await
        .tables;
    assert_eq!(
        changes,
        [
            change("folder", Change::Replaced),
            change("parts", Change::Replaced),
            change("vega_datasets.regions", Change::Replaced),
        ]
    );
    let reload = project.reload_files(&["data/files/notes.txt"]).await;
    assert_eq!(reload, Default::default());

    // A removed file fails the script again, which removes its tables.
    std::fs::remove_file(&part).unwrap();
    let changes = project
        .reload_files(&["data/files/parts/a.csv"])
        .await
        .tables;
    assert_eq!(
        changes,
        [
            change("folder", Change::Removed),
            change("parts", Change::Removed)
        ]
    );
}

#[tokio::test]
async fn a_removed_partition_reloads_the_script_of_its_hive_layout() {
    const HIVE: &str = "data/hive.av.sql";
    let root = tempfile::tempdir().unwrap();
    let mut files = fixture_files();
    files.push((
        HIVE.to_string(),
        "CREATE EXTERNAL TABLE sales WITH PARTITION COLUMNS
OPTIONS (format = 'CSV', uris = ['data/files/sales/'], hive_partition_uri_prefix = 'data/files/sales/');"
            .to_string(),
    ));
    for year in ["2025", "2026"] {
        let path = format!("data/files/sales/year={year}/a.csv");
        files.push((path, "amount\n1\n".to_string()));
    }
    for (path, text) in files {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut project = load(FileSource::directory(root.path()).unwrap()).await;
    let count = "FROM sales |> AGGREGATE COUNT(*) AS n";
    assert_eq!(
        rows(&project, count).await,
        table("+---+\n| n |\n+---+\n| 2 |\n+---+")
    );
    // A file of a partition, a partition, and the prefix of the layout.
    for path in [
        "data/files/sales/year=2027/a.csv",
        "data/files/sales/year=2026",
        "data/files/sales",
    ] {
        assert_eq!(project.scripts_reading(path).data_scripts, [HIVE], "{path}");
    }

    // A watcher reports a moved or removed directory as one change of the directory.
    std::fs::remove_dir_all(root.path().join("data/files/sales/year=2026")).unwrap();
    let changes = project
        .reload_files(&["data/files/sales/year=2026"])
        .await
        .tables;
    assert_eq!(changes, [change("sales", Change::Replaced)]);
    assert_eq!(
        rows(&project, count).await,
        table("+---+\n| n |\n+---+\n| 1 |\n+---+")
    );
}

#[test]
fn a_loaded_project_moves_between_threads() {
    fn send_and_sync<T: Send + Sync>() {}
    send_and_sync::<LoadedProject>();
}

/// A project in memory with the table `orders` of a data script whose `ALTER TABLE` is
/// `alter`.
async fn orders(alter: &str) -> LoadedProject {
    let files = [
        (
            "avenger.toml",
            "[project]\nname = \"orders\"\nformat = 1\n".to_string(),
        ),
        (
            "data/files/orders.csv",
            "region,amount\neast,1\nwest,2\n".to_string(),
        ),
        ("data/orders.av.sql", orders_script(alter)),
    ];
    let files = files.map(|(path, text)| (path.to_string(), text));
    load(
        FileSource::embedded("orders", files.to_vec())
            .await
            .unwrap(),
    )
    .await
}

fn orders_script(alter: &str) -> String {
    format!("CREATE EXTERNAL TABLE orders OPTIONS (format = 'CSV', uris = ['data/files/orders.csv']);\n{alter};\n")
}

/// The chart of the chart script `text` of `project`, as its debug text.
async fn chart_debug(project: &LoadedProject, text: &str) -> String {
    let frame = project
        .run_chart("charts/orders.av.sql", text)
        .await
        .unwrap();
    let batches = frame.collect().await.unwrap();
    let column = batches[0].column_by_name("chart").expect("a chart column");
    let charts = charts_from_arrow(column, Decode::Auto).unwrap();
    format!("{:?}", charts[0].as_ref().unwrap())
}

#[tokio::test]
async fn a_chart_takes_the_options_of_the_columns_of_the_data_scripts() {
    let alter = "ALTER TABLE orders ALTER COLUMN amount SET OPTIONS (title = 'Amount (USD)', scale = 'log')";
    let mut project = orders(alter).await;
    let text = "FROM orders |> AGGREGATE mark_bar(x => region, y => AVG(amount)) AS chart";
    let chart = chart_debug(&project, text).await;
    assert!(chart.contains("Average of Amount (USD)"), "{chart}");
    assert!(chart.contains("Log"), "{chart}");
    // A reload that changes only an option reaches the chart.
    let alter = "ALTER TABLE orders ALTER COLUMN amount SET OPTIONS (title = 'Total')";
    (project
        .reload("data/orders.av.sql", orders_script(alter))
        .await)
        .unwrap();
    let chart = chart_debug(&project, text).await;
    assert!(chart.contains("Average of Total"), "{chart}");
    assert!(!chart.contains("Log"), "{chart}");
}
