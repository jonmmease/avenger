//! SQL declarations, native source checking and execution policy.
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use datafusion::prelude::SessionContext;

async fn project(ctx: SessionContext) -> LoadedProject {
    let files=FileSource::embedded("test",[
        ("avenger.toml","[project]\nname = 'test'\nformat = 1"),
        ("modules/demo.av.sql","MODULE demo; CREATE PUBLIC FUNCTION from_file(x INT64) RETURNS INT64 LANGUAGE js AS FILE 'js/demo.mjs';"),
        ("js/demo.mjs","function a(x){return x} export {a as default}"),
    ]).await.unwrap();
    LoadedProject::load(ProjectFiles::open(files).await.unwrap(), ctx)
        .await
        .unwrap()
}

#[tokio::test]
async fn javascript_is_checked_but_never_runs_during_analysis() {
    let project = project(SessionContext::new()).await;
    for (decl,query) in [
        ("CREATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE js AS FILE 'js/demo.mjs'", "SELECT f(x => x) AS y"),
        ("CREATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE JS AS r'''throw Error('never');'''","SELECT f(x) AS y"),
        ("CREATE FUNCTION f(x INT64) OVER w RETURNS INT64 LANGUAGE js AS 'return x;'","SELECT f(x) OVER (ORDER BY x) AS y"),
        ("CREATE AGGREGATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE js AS '''export function initialState(){return {}} export function update(){} export function merge(){} export function finalize(){return 1n}'''","AGGREGATE f(x) AS y"),
    ]{
        let sql=format!("{decl}; FROM UNNEST([1,2]) AS x |> {query}");
        let frame=project.run_chart("test",&sql).await.unwrap();
        assert_eq!(frame.schema().field(0).data_type(),&arrow::datatypes::DataType::Int64);
        let error=frame.collect().await.unwrap_err().to_string();
        assert!(error.contains("JavaScript execution is disabled"),"{error}");
    }
    let imported = project
        .run_chart(
            "import",
            "IMPORT MODULE demo; FROM UNNEST([1]) AS x |> SELECT demo.from_file(x) AS y",
        )
        .await
        .unwrap();
    assert!(imported
        .collect()
        .await
        .unwrap_err()
        .to_string()
        .contains("JavaScript execution is disabled"));
    for body in [
        "FILE './js/demo.mjs'",
        "'const a = async () => 1; return a()'",
        "FILE '../demo.mjs'",
        "FILE 'https://example.org/f.js'",
        "FILE 'missing.js'",
        "'return ('",
        "'return import(x)'",
        "'} function hidden(){'",
    ] {
        let sql=format!("CREATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE js AS {body}; FROM UNNEST([1]) AS x |> SELECT f(x) AS y");
        assert!(project.run_chart("test", &sql).await.is_err(), "{sql}");
    }
}
