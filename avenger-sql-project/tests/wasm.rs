#![cfg(not(target_arch = "wasm32"))]
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use avenger_sql_wasm_functions::Policy;
use datafusion::prelude::{SessionConfig, SessionContext};
use std::sync::Arc;

fn policy() -> Policy {
    Policy(Arc::new(
        avenger_sql_wasm_functions_wasmtime::Runtime::new().unwrap(),
    ))
}
async fn project(wasm: bool, js: bool) -> LoadedProject {
    let mut config = SessionConfig::new();
    if wasm {
        config.set_extension(Arc::new(policy()));
    }
    if js {
        config.set_extension(Arc::new(avenger_sql_js_functions_quickjs::policy()));
    }
    let files = FileSource::embedded(
        "test",
        [
            ("avenger.toml", Vec::new()),
            (
                "modules/demo.av.sql",
                format!(
                    "MODULE demo; CREATE PUBLIC TYPE PairOf<T> AS STRUCT<x T, y T>; CREATE PUBLIC {}",
                    SCALAR.strip_prefix("CREATE ").unwrap()
                )
                .into_bytes(),
            ),
            (
                "table.wasm",
                include_bytes!("../../examples/wasm-umap/functions/table.wasm").to_vec(),
            ),
            ("modules/square.wasm", b"wrong file".to_vec()),
            (
                "square.wasm",
                include_bytes!(
                    "../../avenger-sql-wasm-functions-interface/tests/fixtures/demo.wasm"
                )
                .to_vec(),
            ),
        ],
    )
    .await
    .unwrap();
    LoadedProject::load(
        ProjectFiles::open(files).await.unwrap(),
        SessionContext::new_with_config(config),
    )
    .await
    .unwrap()
}

const SCALAR: &str =
    "CREATE FUNCTION sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm OPTIONS (entry_point='avenger:demo/functions#square') AS FILE 'square.wasm';";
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
    let sql=format!("IMPORT MODULE demo AS d; {SCALAR}
    CREATE AGGREGATE FUNCTION sum_sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'square.wasm';
    CREATE FUNCTION totals(a ARRAY<FLOAT64>, k INT64 NOT AGGREGATE) OVER w RETURNS d.PairOf<FLOAT64> LANGUAGE wasm OPTIONS (entry_point='avenger:demo/functions#project', instance='fresh') AS FILE 'square.wasm';
    FROM UNNEST([1.0,2.0]) AS x
    |> EXTEND totals([x,sq(x)],2) OVER (ORDER BY x) AS t
    |> AGGREGATE sum_sq(t.y) AS result");
    let rows = p
        .run_chart("all", &sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    use arrow::{array::AsArray, datatypes::Float64Type};
    assert_eq!(rows[0].column(0).as_primitive::<Float64Type>().value(0), 5.);
    for bad in [
        format!(
            "IMPORT MODULE demo AS d; {}",
            SCALAR.replace("RETURNS FLOAT64", "RETURNS d.PairOf<FLOAT64>")
        ),
        SCALAR.replace("square.wasm", "../square.wasm"),
        SCALAR.replace("square.wasm", "missing.wasm"),
        SCALAR.replace("RETURNS FLOAT64", "RETURNS INT64"),
        SCALAR.replace("FILE ", ""),
        SCALAR.replace("#square", "#invalid"),
        SCALAR.replace("entry_point=", "instance='shared', entry_point="),
        SCALAR.replace("OPTIONS (entry_point='avenger:demo/functions#square') ", ""),
    ] {
        let sql = format!("{bad} SELECT sq(2.0) AS x");
        assert!(p.run_chart("bad", &sql).await.is_err(), "{sql}");
    }
}

#[tokio::test]
async fn mixed_graph_requires_two_exact_grants() {
    use avenger_query_graph::{chart_graph::ChartGraph, javascript, proto::ChartGraphFile, wasm};
    use std::collections::BTreeMap;
    let p = project(true, true).await;
    let sql = format!(
        r#"DECLARE factor INT64 DEFAULT 2;
    IMPORT MODULE avenger.controls.slider;
    {SCALAR}
    CREATE FUNCTION inc(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x+1';
    FROM UNNEST([1,2,3]) AS x
    |> EXTEND inc(sq(CAST(x*factor AS FLOAT64))) AS y
    |> AGGREGATE layer(mark_symbol(x=>x,y=>y),
        controls=>[slider(&factor, domain=>[1,5],step=>1)]) AS chart"#
    );
    let live = p
        .run_chart("mixed", &sql)
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    let ctx = avenger_sql::bake::baked_session().unwrap();
    let mut baked = live.bake(&ctx.state()).await.unwrap();
    let js = baked
        .authorize_export(avenger_sql_js_functions_quickjs::policy())
        .unwrap();
    assert_eq!(js.len(), 1);
    assert!(baked.encode().await.is_err());
    let modules = baked.authorize_wasm_export(policy()).unwrap();
    assert_eq!(modules.len(), 1);
    let file = baked.encode().await.unwrap();
    let parsed = ChartGraphFile::from_bytes(&file.bytes).unwrap();
    assert!(parsed.wasm.iter().eq(modules.keys()));
    assert!(parsed.javascript.iter().eq(js.keys()));
    assert!(!String::from_utf8_lossy(&file.bytes).contains("square.wasm"));
    let digest = javascript::digest(&file.bytes);
    let mut state = ctx.state();
    javascript::install(
        &mut state,
        js,
        Some(digest.clone()),
        avenger_sql_js_functions_quickjs::policy(),
    )
    .unwrap();
    assert!(ChartGraph::decode(&file.bytes, &state).is_err());
    wasm::install(&mut state, modules, Some(digest), policy()).unwrap();
    let decoded = ChartGraph::decode(&file.bytes, &state).unwrap();
    let params = BTreeMap::from([(
        "factor".to_owned(),
        datafusion::common::ScalarValue::from(4i64),
    )]);
    let clone = decoded.clone();
    drop(decoded);
    let run = clone.run(&BTreeMap::new(), &params, None).await.unwrap();
    assert_eq!(run.len(), 1);
    clone.close_wasm();
    let reopened = ChartGraph::decode(&file.bytes, &state).unwrap();
    reopened.run(&BTreeMap::new(), &params, None).await.unwrap();
    let mut stale = file.bytes;
    stale.extend([120, 1]);
    assert!(ChartGraph::decode(&stale, &state).is_err());
}

#[tokio::test]
async fn a_baked_result_needs_no_module() {
    let p = project(true, false).await;
    let sql=format!("{SCALAR} FROM UNNEST([1.0,2.0]) AS x |> EXTEND sq(x) AS y |> AGGREGATE mark_symbol(x=>x,y=>y) AS chart");
    let graph = p
        .run_chart("baked", &sql)
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    let ctx = avenger_sql::bake::baked_session().unwrap();
    let baked = graph.bake(&ctx.state()).await.unwrap();
    assert!(!baked.has_wasm());
    let file = baked.encode().await.unwrap();
    avenger_query_graph::chart_graph::ChartGraph::decode(&file.bytes, &ctx.state()).unwrap();
}

#[tokio::test]
async fn tables_generate_gather_and_omit_optional_fields() {
    use arrow::{array::AsArray, datatypes::Int64Type};
    let sql="CREATE TABLE FUNCTION nums(k INT64) RETURNS TABLE<n INT64> LANGUAGE wasm OPTIONS(entry_point='avenger:neighbors/operations#series') AS FILE 'table.wasm';
    CREATE TABLE FUNCTION copies(src ANY TABLE, times COLUMN<INT64> OF src, copy_number COLUMN NAME DEFAULT NULL)
    RETURNS TABLE<src.*, COLUMN(copy_number) INT64> LANGUAGE wasm OPTIONS(entry_point='avenger:neighbors/operations#expand') AS FILE 'table.wasm';
    FROM nums(3) |> ORDER BY n |> CALL copies(n, copy_number => ordinal)";
    let p = project(true, false).await;
    for (text, width) in [
        (sql.to_string(), 2),
        (sql.replace(", copy_number => ordinal", ""), 1),
    ] {
        let rows = p
            .run_chart("tables", &text)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(rows[0].num_columns(), width);
        assert_eq!(
            rows[0]
                .column(0)
                .as_primitive::<Int64Type>()
                .values()
                .as_ref(),
            &[2, 2, 1]
        );
        if width == 2 {
            assert_eq!(
                rows[0]
                    .column(1)
                    .as_primitive::<Int64Type>()
                    .values()
                    .as_ref(),
                &[1, 2, 1]
            );
        }
    }
    let disabled = project(false, false).await;
    assert!(disabled
        .run_chart("tables", sql)
        .await
        .unwrap()
        .collect()
        .await
        .is_err());
}
