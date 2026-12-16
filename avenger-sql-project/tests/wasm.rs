#![cfg(not(target_arch = "wasm32"))]
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use avenger_sql_wasm_functions::Policy;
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
        ("math.mjs", br#"
            function plus(x) { return x+1; }
            const backwards = xs => xs.toArray().reverse();
            export const total = {
                initialState() { return {s:0}; },
                update(a,xs) { for (const x of xs) a.s += x; },
                merge(a,b) { a.s += b.s; },
                finalize(a) { return a.s; }
            };
            export { plus as increment, backwards };
        "#.to_vec()),
        ("modules/demo.av.sql",b"MODULE demo; CREATE PUBLIC FUNCTION sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'square.wasm';".to_vec()),
        ("square.wasm",include_bytes!("../../avenger-wasm-guest/fixtures/square/square.wasm").to_vec()),
        ("squares.wasm",include_bytes!("../../avenger-wasm-guest/fixtures/squares/squares.wasm").to_vec()),
        ("sdk.wasm",include_bytes!("../../avenger-wasm-guest/fixtures/c/sdk.wasm").to_vec()),
        ("partition.wasm",include_bytes!("../../avenger-wasm-guest/fixtures/partition/partition.wasm").to_vec()),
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
async fn named_file_entries() {
    use arrow::{array::AsArray, datatypes::Float64Type};
    let p = project(true, true).await;
    let sql = "
        CREATE FUNCTION f(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm OPTIONS(entry_point='cube') AS FILE 'squares.wasm';
        CREATE FUNCTION w(x FLOAT64) OVER win RETURNS FLOAT64 LANGUAGE wasm AS FILE 'squares.wasm' OPTIONS(entry_point='reverse');
        CREATE AGGREGATE FUNCTION a(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'squares.wasm';
        CREATE FUNCTION g(x FLOAT64) RETURNS FLOAT64 LANGUAGE js OPTIONS(entry_point='increment') AS FILE 'math.mjs';
        CREATE FUNCTION v(x FLOAT64) OVER win RETURNS FLOAT64 LANGUAGE js OPTIONS(entry_point='backwards') AS FILE 'math.mjs';
        CREATE AGGREGATE FUNCTION s(x FLOAT64) RETURNS FLOAT64 LANGUAGE js OPTIONS(entry_point='total') AS FILE 'math.mjs';
        FROM UNNEST([1.0,2.0]) AS x
        |> EXTEND w(f(x)) OVER (ORDER BY x) AS y, v(g(x)) OVER (ORDER BY x) AS z
        |> AGGREGATE a(y*x) AS r, s(z*x) AS t";
    let rows = p
        .run_chart("named", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let value = |i| rows[0].column(i).as_primitive::<Float64Type>().value(0);
    assert_eq!((value(0), value(1)), (68., 7.));
    for bad in [
        sql.replace("'cube'", "'Cube'"),
        sql.replace("'cube'", "'reverse'"),
        sql.replace("'increment'", "'missing'"),
        sql.replace("'total'", "'increment'"),
        sql.replace("AS FILE 'math.mjs'", "AS 'return x'"),
    ] {
        assert!(p.run_chart("bad", &bad).await.is_err(), "{bad}");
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
        .authorize_export(avenger_js_quickjs::policy())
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
        avenger_js_quickjs::policy(),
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
async fn c_sdk_dispatches_by_entry() {
    use arrow::{array::AsArray, datatypes::Float64Type};
    let sql = "
        CREATE FUNCTION pos(x FLOAT64) RETURNS BOOL LANGUAGE wasm
          OPTIONS(entry_point='positive') AS FILE 'sdk.wasm';
        CREATE FUNCTION zero() RETURNS FLOAT64 LANGUAGE wasm
          OPTIONS(entry_point='zeros') AS FILE 'sdk.wasm';
        CREATE FUNCTION widths(items ARRAY<STRING>, scale FLOAT64 NOT AGGREGATE) OVER w
          RETURNS STRUCT<size FLOAT64> LANGUAGE wasm OPTIONS(entry_point='lengths') AS FILE 'sdk.wasm';
        CREATE AGGREGATE FUNCTION total(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm
          OPTIONS(entry_point='total') AS FILE 'sdk.wasm';
        FROM UNNEST([1.0, -1.0, NULL, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]) AS x
        |> EXTEND widths(IF(x IS NULL, NULL, ['a', 'b']), 2.0) OVER (ORDER BY x) AS s
        |> AGGREGATE total(IF(pos(x), s.size, zero())) AS result, total(x) AS sum_x,
                     total(IF(pos(x) IS NULL AND s.size IS NULL, 1.0, 0.0)) AS missing
           GROUP BY x IS NULL AS null_group
        |> ORDER BY null_group
        |> SELECT result, sum_x, missing";
    let rows = project(true, false)
        .await
        .run_chart("sdk", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let values: Vec<_> = rows
        .iter()
        .flat_map(|batch| {
            (0..batch.num_rows())
                .map(|i| [0, 1, 2].map(|j| batch.column(j).as_primitive::<Float64Type>().value(i)))
        })
        .collect();
    assert_eq!(values, [[28., 27., 0.], [0., 0., 1.]]);
}
