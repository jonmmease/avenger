#![cfg(not(target_arch = "wasm32"))]
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use avenger_wasm::Policy;
use datafusion::prelude::{SessionConfig, SessionContext};
use std::sync::Arc;

fn policy() -> Policy {
    Policy(Arc::new(avenger_wasmtime::Runtime::new().unwrap()))
}
async fn project(wasm: bool, js: bool) -> LoadedProject {
    let mut config = SessionConfig::new();
    if wasm {
        config.set_extension(Arc::new(policy()));
    }
    if js {
        config.set_extension(Arc::new(avenger_js_quickjs::policy()));
    }
    let files=FileSource::embedded("test",[
        ("avenger.toml",Vec::new()),
        ("modules/demo.av.sql",b"MODULE demo; CREATE PUBLIC FUNCTION sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'square.wasm';".to_vec()),
        ("square.wasm",include_bytes!("../../avenger-guest/fixtures/square/square.wasm").to_vec()),
        ("squares.wasm",include_bytes!("../../avenger-guest/fixtures/squares/squares.wasm").to_vec()),
        ("partition.wasm",include_bytes!("../../avenger-guest/fixtures/partition/partition.wasm").to_vec()),
    ]).await.unwrap();
    LoadedProject::load(
        ProjectFiles::open(files).await.unwrap(),
        SessionContext::new_with_config(config),
    )
    .await
    .unwrap()
}

const SCALAR: &str =
    "CREATE FUNCTION sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'square.wasm';";
#[tokio::test]
async fn grants_are_independent() {
    let sql="IMPORT MODULE demo; CREATE FUNCTION inc(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x+1'; FROM UNNEST([2.0]) AS x |> SELECT inc(demo.sq(x)) AS y";
    for (wasm, js) in [(false, false), (true, false), (false, true), (true, true)] {
        let p = project(wasm, js).await;
        let q = p.run_chart("grants", sql).await.unwrap();
        let rows = q.collect().await;
        if wasm && js {
            use arrow::{array::AsArray, datatypes::Float64Type};
            assert_eq!(
                rows.unwrap()[0]
                    .column(0)
                    .as_primitive::<Float64Type>()
                    .value(0),
                5.
            );
        } else {
            assert!(rows.is_err());
        }
    }
}
#[tokio::test]
async fn analyze_and_execute() {
    let p = project(true, false).await;
    let sql=format!("{SCALAR}
    CREATE AGGREGATE FUNCTION sum_sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'squares.wasm';
    CREATE FUNCTION totals(a ARRAY<FLOAT64>, k INT64 NOT AGGREGATE) OVER w RETURNS STRUCT<x FLOAT64, y FLOAT64> LANGUAGE wasm AS FILE 'partition.wasm';
    FROM UNNEST([1.0,2.0]) AS x
    |> EXTEND totals([sq(x)],2) OVER (ORDER BY x) AS t
    |> AGGREGATE sum_sq(t.y) AS result");
    let rows = p
        .run_chart("all", &sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    use arrow::{array::AsArray, datatypes::Float64Type};
    assert_eq!(
        rows[0].column(0).as_primitive::<Float64Type>().value(0),
        200.
    );
    for bad in [
        SCALAR.replace("square.wasm", "../square.wasm"),
        SCALAR.replace("square.wasm", "missing.wasm"),
        SCALAR.replace("RETURNS FLOAT64", "RETURNS INT64"),
        SCALAR.replace("FILE ", ""),
        SCALAR.replace("square.wasm", "squares.wasm"),
    ] {
        let sql = format!("{bad} SELECT sq(2.0) AS x");
        assert!(p.run_chart("bad", &sql).await.is_err(), "{sql}");
    }
}
