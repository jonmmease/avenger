//! Module tables share a result until the module or its source changes.
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use datafusion::{arrow::util::pretty::pretty_format_batches, prelude::SessionContext};
const SOURCE: &str = "MODULE src;
CREATE PRIVATE EXTERNAL TABLE raw OPTIONS (format='CSV',uris=['sales.csv']);
CREATE PUBLIC TABLE held AS FROM raw;";
const REPORT: &str =
    "MODULE report; IMPORT MODULE src; CREATE PUBLIC VIEW summary AS FROM src.held;";
const QUERY: &str = "IMPORT MODULE report.summary; FROM summary |> AGGREGATE SUM(amount) AS total";
async fn read(p: &LoadedProject, path: &str) -> String {
    let frame = p.run_chart(path, QUERY).await.unwrap();
    pretty_format_batches(&frame.collect().await.unwrap())
        .unwrap()
        .to_string()
}
#[tokio::test]
async fn two_readers_share_a_generation_and_reload_updates_the_chain() {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in [
        ("avenger.toml", "[project]\nname='test'\nformat=1"),
        ("modules/src.av.sql", SOURCE),
        ("modules/report.av.sql", REPORT),
        ("data/sales.csv", "amount\n17\n"),
        ("one.av.sql", QUERY),
        ("two.av.sql", QUERY),
        ("other.av.sql", "FROM one_row"),
    ] {
        let file = root.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let mut p = LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap();
    let (a, b) = tokio::join!(read(&p, "one.av.sql"), read(&p, "two.av.sql"));
    assert!(a.contains("17"), "{a}");
    assert_eq!(a, b);
    std::fs::write(root.path().join("data/sales.csv"), "amount\n29\n").unwrap();
    assert_eq!(read(&p, "two.av.sql").await, a);
    p.run_chart("other.av.sql", "FROM one_row").await.unwrap();
    let reload = p.reload_files(&["data/sales.csv"]).await;
    assert_eq!(reload.charts, ["one.av.sql", "two.av.sql"]);
    assert!(read(&p, "one.av.sql").await.contains("29"));
}

#[tokio::test]
async fn imported_functions_capture_columns_and_bind_selectors() {
    let root = tempfile::tempdir().unwrap();
    let sql = "IMPORT MODULE sample;
        FROM sample.keep((FROM UNNEST([1,3]) AS n |> SELECT 0 AS extra, n AS K), K)
        |> WHERE sample.seen(k)";
    for (path, text) in [
        ("avenger.toml", "[project]\nname='test'\nformat=1"),
        (
            "modules/sample.av.sql",
            "MODULE sample;
         CREATE PUBLIC FUNCTION seen(e INT64) AS (EXISTS(FROM UNNEST([1,2]) AS id |> WHERE id=e));
         CREATE PUBLIC TABLE FUNCTION keep(q ANY TABLE, value COLUMN<INT64> OF q) AS (FROM q |> SELECT value AS k);",
        ),
        ("one.av.sql", sql),
    ] {
        let file = root.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let project = LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap();
    let frame = project.run_chart("one.av.sql", sql).await.unwrap();
    let batches = frame.collect().await.unwrap();
    let table = pretty_format_batches(&batches).unwrap().to_string();
    assert_eq!(table, "+---+\n| k |\n+---+\n| 1 |\n+---+");
}
