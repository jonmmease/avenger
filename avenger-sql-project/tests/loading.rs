//! Project modules in embedded and directory sources.
use avenger_chart::{charts_from_arrow, Decode};
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use datafusion::{arrow::util::pretty::pretty_format_batches, prelude::SessionContext};
use std::path::{Path, PathBuf};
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

/// `text` without the white space at the start of its lines, as a table of rows prints.
fn table(text: &str) -> String {
    (text.trim().lines())
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn chart_scripts_run_against_the_tables_of_modules() {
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
async fn embedded_modules_give_the_same_rows_and_keep_names_private() {
    let p = embedded(&[]).await;
    assert_eq!(
        chart_tables(&p, &chart(ORIGINS)).await,
        chart_tables(&directory().await, &chart(ORIGINS)).await
    );
    for text in [
        "FROM heavy_by_origin",
        "FROM summaries.heavy_by_origin",
        "IMPORT MODULE summaries; FROM summaries.heavy",
        "IMPORT MODULE summaries.*; FROM heavy",
    ] {
        assert!(p.run_chart("test", text).await.is_err(), "{text}");
    }
}

#[tokio::test]
async fn the_host_keeps_its_table_without_exporting_it() {
    let mut p = directory().await;
    let ctx = p.session();
    let df = ctx.sql("select 1 as id").await.unwrap();
    ctx.register_table("host_only", df.into_view()).unwrap();
    assert!(p.run_chart("test", "FROM host_only").await.is_err());
    p.reload_all().await.unwrap();
    assert!(p.session().table_exist("host_only").unwrap());
    assert!(p.run_chart("test", "FROM host_only").await.is_err());
}

#[tokio::test]
async fn replacement_removal_and_repair_reach_importers() {
    let mut p = embedded(&[]).await;
    let path = "modules/summaries.av.sql";
    let before = chart_tables(&p, &chart(ORIGINS)).await;
    let original = chart(path);
    p.reload(path, original.replace("3000", "4500"))
        .await
        .unwrap();
    assert_ne!(before, chart_tables(&p, &chart(ORIGINS)).await);
    for bad in [
        "MODULE summaries;",
        "MODULE summaries; CREATE PUBLIC VIEW heavy_by_origin AS FROM heavy_by_origin;",
        "MODULE summaries; CREATE PUBLIC VIEW heavy_by_origin AS FROM missing;",
    ] {
        p.reload(path, bad.into()).await.unwrap();
        assert!(p
            .run_chart("charts/run.av.sql", &chart(ORIGINS))
            .await
            .is_err());
    }
    p.reload(path, original).await.unwrap();
    assert_eq!(before, chart_tables(&p, &chart(ORIGINS)).await);
}

#[tokio::test]
async fn a_missing_source_can_appear_and_a_glob_can_grow() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (path,text) in [("avenger.toml",""),("modules/measure.av.sql","MODULE measure;CREATE PRIVATE EXTERNAL TABLE raw OPTIONS(format='CSV',uris=['parts/*.csv']); CREATE PUBLIC TABLE held AS FROM raw;")]{
    let path=root.join(path);std::fs::create_dir_all(path.parent().unwrap()).unwrap();std::fs::write(path,text).unwrap();
 }
    let mut p = load(FileSource::directory(root).unwrap()).await;
    let text = "IMPORT MODULE measure; FROM measure.held";
    assert!(p.run_chart("x", text).await.is_err());
    std::fs::create_dir_all(root.join("data/parts")).unwrap();
    for i in 1..=2 {
        let file = format!("data/parts/{i}.csv");
        std::fs::write(root.join(&file), format!("n\n{i}\n")).unwrap();
        assert_eq!(p.scripts_reading(&file).modules, ["modules/measure.av.sql"]);
        p.reload_files(&[&file]).await;
        let result = p
            .run_chart("x", text)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(result.iter().map(|b| b.num_rows()).sum::<usize>(), i);
    }
}

#[test]
fn a_loaded_project_moves_between_threads() {
    fn send_and_sync<T: Send + Sync>() {}
    send_and_sync::<LoadedProject>();
}

/// A project in memory with the table `orders` of a module whose `ALTER TABLE` is
/// `alter`.
async fn orders(alter: &str) -> LoadedProject {
    let files = [
        (
            "avenger.toml",
            "[project]\nname = \"orders\"\nformat = 1\n".to_string(),
        ),
        (
            "data/orders.csv",
            "region,amount\neast,1\nwest,2\n".to_string(),
        ),
        ("modules/shop.av.sql", orders_script(alter)),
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
    format!(
        "MODULE shop; CREATE PUBLIC EXTERNAL TABLE orders OPTIONS (format = 'CSV', uris = ['orders.csv']);\n{alter};\n"
    )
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
async fn a_chart_takes_the_options_of_the_columns_of_modules() {
    let alter = "ALTER TABLE orders ALTER COLUMN amount SET OPTIONS (title = 'Amount (USD)', scale = 'log')";
    let mut project = orders(alter).await;
    let text = "IMPORT MODULE shop.*; FROM orders |> AGGREGATE mark_bar(x => region, y => AVG(amount)) AS chart";
    let chart = chart_debug(&project, text).await;
    assert!(chart.contains("Average of Amount (USD)"), "{chart}");
    assert!(chart.contains("Log"), "{chart}");
    // A reload that changes only an option reaches the chart.
    let alter = "ALTER TABLE orders ALTER COLUMN amount SET OPTIONS (title = 'Total')";
    (project
        .reload("modules/shop.av.sql", orders_script(alter))
        .await)
        .unwrap();
    let chart = chart_debug(&project, text).await;
    assert!(chart.contains("Average of Total"), "{chart}");
    assert!(!chart.contains("Log"), "{chart}");
}
