//! SQL declarations, native source checking and execution policy.
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use datafusion::prelude::SessionContext;

async fn project(ctx: SessionContext) -> LoadedProject {
    let files=FileSource::embedded("test",[
        ("avenger.toml","[project]\nname = 'test'\nformat = 1"),
        ("modules/demo.av.sql","MODULE demo; CREATE PUBLIC FUNCTION from_file(x INT64) RETURNS INT64 LANGUAGE js AS FILE 'js/demo.mjs';"),
        ("js/demo.mjs", r#"
            const factors = { meters: 1n, kilometers: 1000n };
            let scale;
            function configure(unit) { scale = factors[unit]; }
            configure("meters");
            function a(x) { return x === null ? null : x * scale; }
            export { a as default };
        "#),
        ("js/reassign.mjs", "let f = x => x; export default f; f = null;"),
        ("js/redeclare.mjs", "var f = x => x; var f = 1; export default f;"),
        ("js/import.mjs", "import './demo.mjs'; export default function f(x) { return x; }"),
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
        "FILE 'js/import.mjs'",
        "FILE 'js/reassign.mjs'",
        "FILE 'js/redeclare.mjs'",
        "'return import.meta.url'",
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

fn authorized() -> SessionContext {
    let config = datafusion::prelude::SessionConfig::new().with_extension(std::sync::Arc::new(
        avenger_sql_js_functions_quickjs::policy(),
    ));
    SessionContext::new_with_config(config)
}

#[tokio::test]
async fn authorized_scalar_queries_preserve_sql_types_and_fail_atomically() {
    use arrow::datatypes::Int64Type;
    use datafusion::arrow::array::AsArray;
    let p = project(authorized()).await;
    let sql = r#"IMPORT MODULE demo;
        CREATE FUNCTION js_label(x INT64, y STRING DEFAULT '⚽') RETURNS STRING LANGUAGE js AS r"""
            if (x === null) return null;
            return y + String(x + 1n);
        """;
        FROM UNNEST([1, NULL, 9007199254740993]) AS x
        |> SELECT demo.from_file(x) AS n, js_label(x) AS label"#;
    let query = p.run_chart("test", sql).await.unwrap();
    let batches = query.collect().await.unwrap();
    assert_eq!(
        batches[0].column(0).as_primitive::<Int64Type>().value(2),
        9007199254740993
    );
    assert_eq!(
        batches[0]
            .column(1)
            .as_string_view()
            .iter()
            .collect::<Vec<_>>(),
        [Some("⚽2"), None, Some("⚽9007199254740994")]
    );
    let text = r#"CREATE FUNCTION exact_i(x INT64) RETURNS INT64 LANGUAGE js AS 'return x===0n ? 0 : String(x < 0n ? -(2n**63n) : 2n**63n-1n)';
      FROM UNNEST([-1,0,1]) AS x |> SELECT exact_i(x) AS n"#;
    let rows = p
        .run_chart("test", text)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(
        rows[0]
            .column(0)
            .as_primitive::<Int64Type>()
            .values()
            .as_ref(),
        &[i64::MIN, 0, i64::MAX]
    );
    for body in [
        "return undefined",
        "throw Error(42)",
        "return Promise.resolve(x)",
        "return 1n<<63n",
        "return 0.5",
        "return 2**53",
        "return \"9223372036854775808\"",
        "return \"12x\"",
    ] {
        let sql=format!("CREATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE js AS '{body}'; FROM UNNEST([1,2]) AS x |> SELECT f(x) AS y");
        let q = p.run_chart("test", &sql).await.unwrap();
        let error = q.collect().await.unwrap_err().to_string();
        assert!(error.contains("row 1"), "{error}");
    }
    assert!(query.collect().await.is_ok());
}

#[tokio::test]
async fn interrupts_a_loop_and_discards_the_engine() {
    let policy = avenger_sql_js_functions_quickjs::policy_with_timeout(
        std::time::Duration::from_millis(100),
    );
    let config =
        datafusion::prelude::SessionConfig::new().with_extension(std::sync::Arc::new(policy));
    let p = project(SessionContext::new_with_config(config)).await;
    for (body, ok) in [("while(true){}", false), ("return 2n", true)] {
        let sql=format!("CREATE FUNCTION f() RETURNS INT64 LANGUAGE js AS '{body}'; FROM UNNEST([1,2]) AS x |> SELECT f() AS y");
        let query = p.run_chart("test", &sql).await.unwrap();
        let result = query.collect().await;
        assert_eq!(result.is_ok(), ok, "{result:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_a_running_query_interrupts_the_guest() {
    let p = project(authorized()).await;
    let q=p.run_chart("slow","CREATE FUNCTION spin(x INT64) RETURNS INT64 LANGUAGE js AS 'while(true){}'; FROM UNNEST([1]) AS x |> SELECT spin(x) AS v").await.unwrap();
    let start = std::time::Instant::now();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), q.collect())
            .await
            .is_err()
    );
    let q=p.run_chart("fresh","CREATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE js AS 'return x'; FROM UNNEST([1]) AS x |> SELECT f(x) AS v").await.unwrap();
    q.collect().await.unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
}

#[tokio::test(flavor = "current_thread")]
async fn a_dropped_run_of_a_live_graph_leaves_its_next_run_working() {
    use std::{collections::BTreeMap, time::Duration};
    let p = project(authorized()).await;
    let sql = r#"DECLARE factor_text STRING DEFAULT '2' WITH STREAM;
        DECLARE factor INT64;
        IMPORT MODULE avenger.controls.text_input;
        SET factor = CAST(factor_text AS INT64);
        CREATE FUNCTION spin(x INT64) RETURNS INT64 LANGUAGE js AS 'while (x > 100n) {} return x';
        FROM UNNEST([1,2,3]) AS x
        |> EXTEND spin(x*factor) AS y
        |> AGGREGATE layer(mark_symbol(x=>x,y=>y),
            controls=>[text_input(factor_text, &factor_text, id => 'f')]) AS chart"#;
    let live = p
        .run_chart("live", sql)
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    let set_factor = |value: i64| {
        avenger_chart::events::frame(&[avenger_chart::events::Event {
            ty: avenger_chart::events::types::INPUT.into(),
            mark_id: Some("f.editor".into()),
            key_texts: vec![Some(value.to_string())],
            ..Default::default()
        }])
    };
    let clauses = BTreeMap::new();
    let first = live.run(&clauses, None).await.unwrap();
    let start = std::time::Instant::now();
    live.update(vec![set_factor(200)], None, true, &clauses)
        .await
        .unwrap();
    let spinning = live.run(&clauses, None);
    assert!(tokio::time::timeout(Duration::from_millis(100), spinning)
        .await
        .is_err());
    live.update(vec![set_factor(2)], None, true, &clauses)
        .await
        .unwrap();
    let again = live.run(&clauses, None).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(first, again);
    assert!(live.fallbacks().is_empty(), "{:?}", live.fallbacks());
}

#[tokio::test]
async fn ordered_windows_return_one_value_for_each_original_row() {
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION next_value(xs INT64, step INT64 NOT AGGREGATE) OVER w
        RETURNS INT64 LANGUAGE js AS r"""
          return xs.toArray().map((_, i) => i + Number(step) < xs.length ? xs.get(i + Number(step)) : null);
        """;
        FROM UNNEST([3,1,4,2,6,5]) AS x
        |> SELECT x, next_value(x,1) OVER (PARTITION BY MOD(x,2) ORDER BY x DESC) AS v
        |> ORDER BY x"#;
    let batches = p
        .run_chart("window", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    use arrow::datatypes::Int64Type;
    use datafusion::arrow::array::AsArray;
    let values = batches
        .iter()
        .flat_map(|b| b.column(1).as_primitive::<Int64Type>().iter())
        .collect::<Vec<_>>();
    assert_eq!(values, [None, None, Some(1), Some(2), Some(3), Some(4)]);
    for body in [
        "return []",
        "return Array(xs.length)",
        "return xs.toArray().map(() => 0.5)",
        "return new Float64Array(xs.length)",
    ] {
        let text=format!("CREATE FUNCTION f(xs INT64) OVER w RETURNS INT64 LANGUAGE js AS '{body}'; FROM UNNEST([1,2]) AS x |> SELECT f(x) OVER (ORDER BY x) AS y");
        let query = p.run_chart("window", &text).await.unwrap();
        assert!(query.collect().await.is_err());
    }
}
#[tokio::test]
async fn scalar_receives_only_its_row_and_preserves_a_leading_bom() {
    use datafusion::arrow::array::AsArray;
    let p = project(authorized()).await;
    let query = p
        .run_chart(
            "test",
            r#"CREATE FUNCTION echo_js(x STRING) RETURNS STRING LANGUAGE js AS r'''
        if (arguments.length !== 1 || this !== undefined || typeof x !== "string") throw Error();
        return x;
    '''; FROM UNNEST(['﻿hello', 'world']) AS x |> SELECT echo_js(x) AS y"#,
        )
        .await
        .unwrap();
    let out = query.collect().await.unwrap();
    assert_eq!(out[0].column(0).as_string_view().value(0), "\u{feff}hello");
}

#[tokio::test]
async fn window_uses_isolated_buffers_and_copies_only_the_returned_view() {
    let p = project(authorized()).await;
    let q=p.run_chart("window",r#"CREATE FUNCTION masked(xs INT64) OVER w RETURNS INT64 LANGUAGE js AS r'''
    if (xs.values.buffer.byteLength !== 24 || xs.nullCount !== 1 || xs.isValid(1) || xs.get(1) !== null) throw Error();
    return {values:new BigInt64Array([9n,1n,2n,3n,4n]).subarray(1,4),validity:new Uint8Array([253])};
 '''; FROM UNNEST([1,NULL,3]) AS x |> SELECT masked(x) OVER () AS y"#).await.unwrap();
    let rows = q.collect().await.unwrap();
    use arrow::datatypes::Int64Type;
    use datafusion::arrow::array::AsArray;
    assert_eq!(
        rows[0]
            .column(0)
            .as_primitive::<Int64Type>()
            .iter()
            .collect::<Vec<_>>(),
        [Some(1), None, Some(3)]
    );
}

const WEIGHTED: &str = r#"
CREATE AGGREGATE FUNCTION weighted(x FLOAT64,w FLOAT64)
RETURNS FLOAT64 LANGUAGE js AS r"""
export function initialState(){return {sum:0,weight:0}}
export function update(s,x,w){for(let i=0;i<x.length;i++){s.sum+=x.get(i)*w.get(i);s.weight+=w.get(i)}}
export function merge(s,t){s.sum+=t.sum;s.weight+=t.weight}
export function finalize(s){return s.weight===0?null:s.sum/s.weight}
""";"#;

#[tokio::test]
async fn aggregate_keeps_groups_with_no_valid_rows() {
    use arrow::datatypes::Float64Type;
    use datafusion::arrow::array::{Array, AsArray};
    let p = project(authorized()).await;
    let sql = format!(
        "{WEIGHTED} FROM UNNEST([2,10,NULL]) AS x
        |> EXTEND IF(x IS NULL,'B','A') AS g
        |> AGGREGATE weighted(x, IF(x=2,1,3)) AS v GROUP BY g |> ORDER BY g"
    );
    let batches = p
        .run_chart("groups", &sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let v = batches[0]
        .column_by_name("v")
        .unwrap()
        .as_primitive::<Float64Type>();
    assert_eq!(v.value(0), 8.0);
    assert!(v.is_null(1));
    let sql =
        format!("{WEIGHTED} FROM UNNEST([1,2]) AS x |> WHERE x=0 |> AGGREGATE weighted(x,1) AS v");
    let batches = p
        .run_chart("empty", &sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert!(batches[0].column(0).is_null(0));
}

#[tokio::test]
async fn aggregate_merges_partials_across_partitions() {
    use arrow::datatypes::Int64Type;
    use datafusion::arrow::array::AsArray;
    let config = datafusion::prelude::SessionConfig::new()
        .with_target_partitions(4)
        .with_batch_size(128)
        .with_extension(std::sync::Arc::new(
            avenger_sql_js_functions_quickjs::policy(),
        ));
    let p = project(SessionContext::new_with_config(config)).await;
    let sql = r#"CREATE AGGREGATE FUNCTION js_count(x INT64, opt BYTES NOT AGGREGATE) RETURNS INT64 LANGUAGE js AS r"""
        function consume(opt){if(opt[0]!==97) throw Error("shared option");opt[0]=0}
        export function initialState(opt){consume(opt);return {n:0n, merged:false}}
        export function update(s,x,opt){consume(opt);s.n+=BigInt(x.length)}
        export function merge(s,t,opt){consume(opt);s.n+=t.n;s.merged=true}
        export function finalize(s,opt){consume(opt);return s.merged?s.n:-1n}
    """;
    FROM UNNEST(GENERATE_ARRAY(1,2048)) AS x
    |> UNION ALL (FROM UNNEST(GENERATE_ARRAY(1,2048)) AS x)
    |> UNION ALL (FROM UNNEST(GENERATE_ARRAY(1,2048)) AS x)
    |> UNION ALL (FROM UNNEST(GENERATE_ARRAY(1,2048)) AS x)
    |> AGGREGATE js_count(x,b'a') AS n"#;
    let q = p.run_chart("merge", sql).await.unwrap();
    let physical = q.frame().clone().create_physical_plan().await.unwrap();
    let plan = datafusion::physical_plan::displayable(physical.as_ref())
        .indent(false)
        .to_string();
    assert!(plan.contains("Partial") && plan.contains("Final"), "{plan}");
    let batches = q.collect().await.unwrap();
    assert_eq!(
        batches[0].column(0).as_primitive::<Int64Type>().value(0),
        8192,
        "{plan}"
    );
}

#[tokio::test]
async fn aggregate_null_treatments_are_distinct_columns() {
    use arrow::datatypes::Int64Type;
    use datafusion::arrow::array::AsArray;
    let p = project(authorized()).await;
    let sql = r#"CREATE AGGREGATE FUNCTION js_rows(x INT64) RETURNS INT64 LANGUAGE js AS r"""
        export function initialState(){return {n:0n}}
        export function update(s,x){s.n+=BigInt(x.length)}
        export function merge(s,t){s.n+=t.n}
        export function finalize(s){return s.n}
    """;
    FROM UNNEST([1,NULL]) AS x
    |> AGGREGATE js_rows(x) AS a, js_rows(x RESPECT NULLS) AS b"#;
    let batches = p
        .run_chart("nulls", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    for (col, expected) in [(0, 1), (1, 2)] {
        assert_eq!(
            batches[0].column(col).as_primitive::<Int64Type>().value(0),
            expected
        );
    }
}

#[tokio::test]
async fn baked_javascript_requires_the_exact_host_approved_package() {
    use avenger_query_graph::{chart_graph::ChartGraph, javascript};
    use std::collections::BTreeMap;
    let p = project(authorized()).await;
    let sql = format!(
        r#"DECLARE factor_text STRING DEFAULT '2' WITH STREAM; DECLARE factor INT64; IMPORT MODULE avenger.controls.text_input; SET factor = CAST(factor_text AS INT64); {WEIGHTED}
      CREATE FUNCTION bump(x INT64) RETURNS INT64 LANGUAGE js AS 'return x+17n';
      CREATE FUNCTION echo_js(xs INT64) OVER w RETURNS INT64 LANGUAGE js AS 'return xs.toArray()';

      FROM UNNEST([1,2,3]) AS x
      |> EXTEND bump(x*factor) AS product
      |> EXTEND echo_js(product) OVER (ORDER BY x) AS result
      |> AGGREGATE weighted(result,1) AS y GROUP BY x
      |> AGGREGATE layer(mark_symbol(x=>x,y=>y),
            controls=>[text_input(factor_text, &factor_text, id => 'f')]) AS chart"#
    );
    let live = p
        .run_chart("publication", &sql)
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    let ctx = avenger_sql::bake::baked_session().unwrap();
    let mut baked = live.bake(&ctx.state()).await.unwrap();
    assert!(baked.encode().await.is_err());
    let modules = baked
        .authorize_export(avenger_sql_js_functions_quickjs::policy())
        .unwrap();
    assert_eq!(modules.len(), 3);
    let file = baked.encode().await.unwrap();
    assert!(!String::from_utf8_lossy(&file.bytes).contains("return x+17n"));
    assert!(ChartGraph::decode(&file.bytes, &ctx.state()).is_err());
    let mut state = ctx.state();
    javascript::install(
        &mut state,
        modules,
        Some(javascript::digest(&file.bytes)),
        avenger_sql_js_functions_quickjs::policy(),
    )
    .unwrap();
    let decoded = ChartGraph::decode(&file.bytes, &state).unwrap();
    decoded
        .update(
            vec![avenger_chart::events::frame(&[
                avenger_chart::events::Event {
                    ty: avenger_chart::events::types::INPUT.into(),
                    mark_id: Some("f.editor".into()),
                    key_texts: vec![Some("4".into())],
                    ..Default::default()
                },
            ])],
            None,
            true,
            &BTreeMap::new(),
        )
        .await
        .unwrap();
    let run = decoded.run(&BTreeMap::new(), None).await.unwrap();
    assert_eq!(run.len(), 1);
    let mut stale = file.bytes;
    stale.extend([120, 1]); // Valid unknown protobuf field, different digest.
    assert!(ChartGraph::decode(&stale, &state).is_err());
}

#[tokio::test]
async fn inline_libraries_are_checked_without_resolving_packages() {
    let project = project(SessionContext::new()).await;
    let sql = |decl: &str| {
        format!("CREATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE js {decl}; FROM UNNEST([1]) AS x |> SELECT f(x) AS y")
    };
    let option = "OPTIONS (library = ['d3-array@3', '@scope/pkg@^0.1.0'])";
    let body = r#"AS 'const { sum: total } = libraries["d3-array"]; return libraries["@scope/pkg"].default(total([x]));'"#;
    let defaults = r#"AS 'let fn; [fn = libraries["d3-array"].sum] = []; return libraries["@scope/pkg"].default(fn([x]));'"#;
    for decl in [
        format!("{body} {option}"),
        format!("{option} {body}"),
        format!("{defaults} {option}"),
    ] {
        let err = project.run_chart("test", &sql(&decl)).await.unwrap_err();
        assert!(
            err.to_string().contains("JavaScript execution is disabled"),
            "{err}"
        );
    }
    for decl in [
        format!("AS FILE 'js/demo.mjs' {option}"),
        "AS 'return x' OPTIONS(library=['a','a@1'])".into(),
        "AS 'return x' OPTIONS(library=['a@latest'])".into(),
        "AS 'return x' OPTIONS(library=[])".into(),
        "AS 'return x' OPTIONS(library=[NULL])".into(),
        format!("AS 'return libraries[x].sum([x])' {option}"),
        format!("AS 'return libraries[\"missing\"].sum([x])' {option}"),
        format!("AS 'let libraries = x; return x' {option}"),
        format!("AS 'return libraries[\"d3-array\"]' {option}"),
        format!("AS 'libraries[\"d3-array\"].sum = x' {option}"),
        format!("AS 'for (libraries[\"d3-array\"].sum of []) {{}}' {option}"),
    ] {
        assert!(
            project.run_chart("test", &sql(&decl)).await.is_err(),
            "{decl}"
        );
    }
}

#[tokio::test]
async fn library_preparation_precedes_variables_and_table_materialization() {
    use arrow::datatypes::Int64Type;
    use datafusion::arrow::array::AsArray;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let count = Arc::new(AtomicUsize::new(0));
    let next = count.clone();
    let service = avenger_sql_project::JavaScriptPreparer(Arc::new(move |root, defs| {
        assert!(root.is_none());
        assert_eq!(defs.len(), 1);
        let step = next.fetch_add(1, Ordering::Relaxed) + 1;
        Box::pin(async move {
            Ok(defs
                .into_iter()
                .map(|(id, def)| {
                    let module = avenger_sql_js_functions::Definition {
                        source: format!("export default function(x) {{return x + {step}n;}}")
                            .into(),
                        origin: avenger_sql_js_functions::Source::Bundle,
                        ..def.as_ref().clone()
                    };
                    (id, Arc::new(module))
                })
                .collect())
        })
    }));
    let config = datafusion::prelude::SessionConfig::new()
        .with_extension(Arc::new(avenger_sql_js_functions_quickjs::policy()))
        .with_extension(Arc::new(service));
    let p = project(SessionContext::new_with_config(config)).await;
    let sql = r#"DECLARE delta INT64;
      CREATE FUNCTION f(x INT64) RETURNS INT64 LANGUAGE js OPTIONS(library=['a']) AS 'return libraries["a"].inc(x)';
      CREATE TABLE totals AS FROM UNNEST([1]) AS x |> SELECT f(x) AS n;
      CREATE VIEW copy_totals AS FROM totals;
      SET delta = f(2);
      FROM copy_totals |> SELECT n + delta AS result"#;
    p.read_chart_files("test", sql).await.unwrap();
    let other = format!("{sql}; FROM UNNEST([7]) AS independent");
    p.run_chart("test", &other)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 0);
    for expected in [5, 7] {
        let batches = p
            .run_chart("test", sql)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(
            batches[0].column(0).as_primitive::<Int64Type>().value(0),
            expected
        );
    }
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn exact_integer_cells_include_window_and_aggregate_results() {
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION f(xs INT64) OVER w RETURNS INT64 LANGUAGE js AS 'return xs.toArray().map(String)';
      CREATE AGGREGATE FUNCTION total(x INT64) RETURNS INT64 LANGUAGE js AS r"""
        export function initialState(){return {n:0n}}
        export function update(s,x){for(const v of x)s.n+=v}
        export function merge(s,t){s.n+=t.n}
        export function finalize(s){return String(s.n)}
      """;
      FROM UNNEST([1,2]) AS x |> EXTEND f(x) OVER (ORDER BY x) AS n |> AGGREGATE total(n) AS v"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    use arrow::{array::AsArray, datatypes::Int64Type};
    assert_eq!(rows[0].column(0).as_primitive::<Int64Type>().value(0), 3);
}

#[tokio::test]
async fn decimal_strings_preserve_fractional_digits_and_large_integers() {
    use arrow::{
        array::AsArray,
        datatypes::{Decimal128Type, Decimal256Type},
    };
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION js_num(x NUMERIC) RETURNS DECIMAL LANGUAGE js AS r"""
        if (typeof x !== "string") throw Error();
        return x;
    """;
    CREATE FUNCTION js_big(x BIGDECIMAL) RETURNS BIGNUMERIC LANGUAGE js AS r"""
        if (typeof x !== "string") throw Error();
        return x;
    """;
    FROM UNNEST([NUMERIC '9007199254740992', NUMERIC '-9007199254740993', NUMERIC '0.5']) AS x
    |> SELECT js_num(x) AS n, js_big(BIGNUMERIC '0.00000000000000000000000000000000000001') AS b"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(
        rows[0]
            .column(0)
            .as_primitive::<Decimal128Type>()
            .values()
            .as_ref(),
        &[
            9007199254740992000000000,
            -9007199254740993000000000,
            500000000
        ]
    );
    assert_eq!(
        rows[0]
            .column(1)
            .as_primitive::<Decimal256Type>()
            .value(0)
            .to_string(),
        "1"
    );
    let bad = r#"CREATE FUNCTION bad_js(x INT64) RETURNS NUMERIC LANGUAGE js AS 'return "1e-10"';
        FROM UNNEST([1]) AS x |> SELECT bad_js(x) AS n"#;
    assert!(p
        .run_chart("test", bad)
        .await
        .unwrap()
        .collect()
        .await
        .is_err());
}

#[tokio::test]
async fn temporal_and_binary_cells_round_trip_through_state() {
    use arrow::{
        array::AsArray,
        datatypes::{Date32Type, TimestampMicrosecondType},
    };
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION bytes_js(b BYTES) RETURNS BYTES LANGUAGE js AS 'if(!(b instanceof Uint8Array)||b[0]!==97||b.buffer.byteLength!==1) throw Error(); return b';
      CREATE FUNCTION day_js(t TIMESTAMP) RETURNS DATE LANGUAGE js AS 'return Math.floor(Number(t)/86400000000)';
      CREATE AGGREGATE FUNCTION keep_js(t TIMESTAMP,b BYTES) RETURNS TIMESTAMP LANGUAGE js AS r"""
        export function initialState(){return {}}
        export function update(s,ts,bs){ const t=ts.get(0), b=bs.get(0);
          if (t!==-1n || !(b instanceof Uint8Array)) throw Error();
          s.t=t; s.b=b;
        }
        export function merge(s,o){if (o.t) Object.assign(s,o)}
        export function finalize(s){
          if (!(s.b instanceof Uint8Array) || s.b[0]!==97 || s.t!==-1n) throw Error();
          return s.t;
        }
      """;
      FROM UNNEST([TIMESTAMP '1969-12-31 23:59:59.999999+00']) AS t
      |> AGGREGATE keep_js(t,bytes_js(b'a')) AS v
      |> SELECT v,day_js(v) AS d"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(
        rows[0]
            .column(0)
            .as_primitive::<TimestampMicrosecondType>()
            .value(0),
        -1
    );
    assert_eq!(rows[0].column(1).as_primitive::<Date32Type>().value(0), -1);
    for body in ["return new Date(NaN)", "return 253402300800000000n"] {
        let sql=format!("CREATE FUNCTION bad_time(t TIMESTAMP) RETURNS TIMESTAMP LANGUAGE js AS '{body}'; FROM UNNEST([TIMESTAMP '2000-01-01 00:00:00+00']) AS t |> SELECT bad_time(t) AS v");
        assert!(p
            .run_chart("test", &sql)
            .await
            .unwrap()
            .collect()
            .await
            .is_err());
    }
}

#[tokio::test]
async fn byte_results_are_canonical_and_copy_only_the_view() {
    use arrow::array::AsArray;
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION sub_bytes(xs BYTES) OVER w RETURNS BYTES LANGUAGE js AS
      'return xs.toArray().map(x=>x.subarray(1,2))';
      FROM UNNEST([b"abc",b""]) AS b |> SELECT sub_bytes(b) OVER (ORDER BY b) AS v |> ORDER BY v"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let cells = rows
        .iter()
        .flat_map(|r| r.column(0).as_binary::<i32>().iter())
        .collect::<Vec<_>>();
    assert_eq!(cells, [Some(&b""[..]), Some(&b"b"[..])]);
    for text in ["YQ==", ""] {
        let sql = format!(
            r#"CREATE FUNCTION bad_bytes() RETURNS BYTES LANGUAGE js AS 'return "{text}"';
           FROM UNNEST([1]) AS x |> SELECT bad_bytes() AS v"#
        );
        assert!(p
            .run_chart("test", &sql)
            .await
            .unwrap()
            .collect()
            .await
            .is_err());
    }
}

#[tokio::test]
async fn nested_javascript_cells_preserve_nulls_names_and_order() {
    use arrow::{
        array::{Array, AsArray},
        datatypes::{Float64Type, Int64Type},
    };
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION movement(points STRUCT<x FLOAT64, y FLOAT64>) OVER w
       RETURNS STRUCT<dx FLOAT64, dy FLOAT64> LANGUAGE js AS r"""
         return points.toArray().map((p,i)=> i ? {dy:p.y-points.get(i-1).y,dx:p.x-points.get(i-1).x} : null);
       """;
       CREATE FUNCTION copies(x INT64) RETURNS ARRAY<STRUCT<xs ARRAY<INT64>>> LANGUAGE js AS r"""
         const item = {xs:[x,null]};
         return [item,null,{xs:[]},item];
       """;
       CREATE FUNCTION read_back(a ARRAY<STRUCT<xs ARRAY<INT64>>>) RETURNS INT64 LANGUAGE js AS r"""
         if (a[1]!==null || a[0].xs[1]!==null || a[2].xs.length || a[0]===a[3]) throw Error();
         return a[3].xs[0];
       """;
       FROM UNNEST([3,2,1,4]) AS x
       |> EXTEND movement(STRUCT(CAST(x AS FLOAT64) AS x, 0.0 AS y))
            OVER (PARTITION BY MOD(x,2) ORDER BY x) AS delta
       |> SELECT x,delta.dx AS dx,read_back(copies(x)) AS y
       |> ORDER BY x"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let mut count = 0;
    for batch in rows {
        let dx = batch.column(1).as_primitive::<Float64Type>();
        let ys = batch.column(2).as_primitive::<Int64Type>();
        for i in 0..batch.num_rows() {
            count += 1;
            assert_eq!(ys.value(i), count);
            if count <= 2 {
                assert!(dx.is_null(i));
            } else {
                assert_eq!(dx.value(i), 2.0);
            }
        }
    }
    assert_eq!(count, 4);
}

#[tokio::test]
async fn nested_options_and_grouped_results() {
    use arrow::{array::AsArray, datatypes::Int64Type};
    let p = project(authorized()).await;
    let sql = r#"CREATE AGGREGATE FUNCTION totals(x INT64, offsets ARRAY<INT64> NOT AGGREGATE)
        RETURNS STRUCT<sum_x INT64, offsets ARRAY<INT64>> LANGUAGE js AS r"""
        export function initialState(){return {n:0n}}
        export function update(s,x){for (const v of x) s.n+=v}
        export function merge(s,o){s.n+=o.n}
        export function finalize(s,offsets){return {sum_x:s.n+offsets[0],offsets}}
      """;
      FROM UNNEST([1,2,3]) AS x
      |> AGGREGATE totals(x,[10,20]) AS t GROUP BY MOD(x,2) AS k
      |> SELECT t.sum_x AS s |> ORDER BY s"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let sums = rows
        .iter()
        .flat_map(|r| {
            r.column(0)
                .as_primitive::<Int64Type>()
                .values()
                .iter()
                .copied()
        })
        .collect::<Vec<_>>();
    assert_eq!(sums, [12, 14]);
}

#[tokio::test]
async fn invalid_nested_results_report_the_field() {
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION bad(x INT64) RETURNS STRUCT<items ARRAY<INT64>> LANGUAGE js AS
      'return {items:[x,undefined]}';
      FROM UNNEST([1]) AS x |> SELECT bad(x) AS v"#;
    let err = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("result.items[1]"), "{err}");
}

#[tokio::test]
async fn window_option_preserves_negative_zero() {
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION signed(xs INT64, opt FLOAT64 NOT AGGREGATE) OVER w
        RETURNS INT64 LANGUAGE js AS 'if (!Object.is(opt, -0)) throw Error(); return xs.values;';
        FROM UNNEST([1]) AS x |> SELECT signed(x,-0.0) OVER (ORDER BY x) AS v"#;
    p.run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
}

#[tokio::test]
async fn window_constants_keep_lists_separate_from_rows() {
    use arrow::{array::AsArray, datatypes::Int64Type};
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION add_js(xs ARRAY<INT64>, offsets ARRAY<INT64> DEFAULT [2,3]
      NOT AGGREGATE) OVER w
      RETURNS ARRAY<INT64> LANGUAGE js AS r"""
        return xs.toArray().map(a => a.map((v,i)=>v+offsets[i]));
      """;
      FROM UNNEST([1,2]) AS x
      |> EXTEND add_js([x,x]) OVER (ORDER BY x) AS a
      |> SELECT a[1] AS v |> ORDER BY v"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let vs = rows
        .iter()
        .flat_map(|r| {
            r.column(0)
                .as_primitive::<Int64Type>()
                .values()
                .iter()
                .copied()
        })
        .collect::<Vec<_>>();
    assert_eq!(vs, [4, 5]);
}

#[tokio::test]
async fn js_function_accepts_string_enum_parameter() {
    use arrow::array::AsArray;
    let p = project(authorized()).await;
    let sql = r#"CREATE FUNCTION reformat(s STRING, mode 'upper' | 'lower' DEFAULT 'upper')
      RETURNS STRING LANGUAGE js AS 'return mode === "upper" ? s.toUpperCase() : s.toLowerCase();';
      FROM UNNEST(['Ab']) AS s |> SELECT reformat(s) AS a, reformat(s, 'lower') AS b"#;
    let rows = p
        .run_chart("test", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(rows[0].column(0).as_string_view().value(0), "AB");
    assert_eq!(rows[0].column(1).as_string_view().value(0), "ab");
    let invalid = sql.replace("reformat(s, 'lower')", "reformat(s, 'title')");
    assert!(p.run_chart("test", &invalid).await.is_err());

    // External JS TABLE FUNCTION accepts string-enum parameter, and NOT AGGREGATE ARRAY<enum>.
    let tbl_sql = r#"CREATE TABLE FUNCTION pick_mode(mode 'a' | 'b')
      RETURNS TABLE<out STRING> LANGUAGE js AS 'return {columns:{out:[mode]}};';
      FROM pick_mode('b')"#;
    let rows = p
        .run_chart("test", tbl_sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(rows[0].column(0).as_string_view().value(0), "b");

    let arr_sql = r#"CREATE FUNCTION join_modes(x INT64, modes ARRAY<'a' | 'b'> DEFAULT ['a'] NOT AGGREGATE)
      OVER w RETURNS STRING LANGUAGE js AS 'return x.toArray().map(() => modes.join(","));';
      FROM UNNEST([1, 2]) AS x |> SELECT join_modes(x, ['a', 'b']) OVER (ORDER BY x) AS m"#;
    let rows = p
        .run_chart("test", arr_sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(rows[0].column(0).as_string_view().value(0), "a,b");
}

#[tokio::test]
async fn table_columns_and_gathered_rows() {
    use arrow::{array::AsArray, datatypes::Int64Type};
    let sql = r#"CREATE TABLE FUNCTION gather_values(src ANY TABLE, features COLUMNS<INT64> OF src, factor INT64, total COLUMN NAME DEFAULT NULL)
        RETURNS TABLE<src.*, COLUMN(total) INT64> LANGUAGE js AS r"""
        if (!Object.isFrozen(src) || !Object.isFrozen(features)) throw Error('mutable arguments');
        const sourceRows = [src.rows - 1, 0, 0];
        return {sourceRows,columns: { total: sourceRows.map(i => features.reduce((a,c) => a + c.get(i), 0n) * factor) }};
        """;
        FROM UNNEST([1,2]) AS n |> EXTEND n+1 AS b |> ORDER BY n
        |> CALL gather_values([n,b],2,total=>score)"#;
    let p = project(authorized()).await;
    for (fields, expected) in [
        ("[n,b]", vec![10, 6, 6]),
        ("[n]", vec![4, 2, 2]),
        ("[]", vec![0, 0, 0]),
    ] {
        let result = p
            .run_chart("tables", &sql.replace("[n,b]", fields))
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(
            result[0]
                .column(2)
                .as_primitive::<Int64Type>()
                .values()
                .as_ref(),
            expected
        );
    }
    for bad in ["1.5", "-1", "src.rows", "1n"] {
        let bad_sql = sql
            .replace("src.rows - 1", bad)
            .replace("[n,b]", "[]")
            .replace(",total=>score", "");
        assert!(p
            .run_chart("tables", &bad_sql)
            .await
            .unwrap()
            .collect()
            .await
            .is_err());
    }
}

#[tokio::test]
async fn table_generator_obeys_policy_and_checks_all_return_fields() {
    let sql="CREATE TABLE FUNCTION series_js(k INT64) RETURNS TABLE<n INT64> LANGUAGE js AS 'return {columns:{n:[k,k]}}'; FROM series_js(3)";
    let p = project(authorized()).await;
    assert_eq!(
        p.run_chart("series", sql)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap()[0]
            .num_rows(),
        2
    );
    for reply in [
        "Promise.resolve(1)",
        "{columns:{n:[,k]}}",
        "{columns:{n:[k],extra:[]}}",
        "{columns:{n:[k]},sourceRows:[0]}",
    ] {
        let bad = sql.replace("{columns:{n:[k,k]}}", reply);
        assert!(p
            .run_chart("series", &bad)
            .await
            .unwrap()
            .collect()
            .await
            .is_err());
    }
    let denied = project(SessionContext::new()).await;
    // A graph already holds an execution slot. Concurrent denials must
    // complete without each graph waiting to acquire a second one.
    let a = denied.run_chart("series", sql).await.unwrap();
    let b = denied.run_chart("series2", sql).await.unwrap();
    for result in futures::future::join_all([a.collect(), b.collect()]).await {
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("JavaScript execution is disabled"));
    }
}

#[tokio::test]
async fn same_module_at_different_widths_and_types() {
    use arrow::array::AsArray;
    let p = project(authorized()).await;
    let sql = r#"CREATE TABLE FUNCTION describe_fields(src ANY TABLE, fields COLUMNS OF src, expected STRING)
        RETURNS TABLE<description STRING> LANGUAGE js AS r"""
            if (src.rows !== 2) throw Error('lost rows');
            const types = fields.map(c => typeof c.get(0)).join(',');
            if (types !== expected) throw Error('wrong reader');
            if (fields.some(c => typeof c.get(0) === 'bigint' && c.get(1) !== null))
                throw Error('lost null');
            return {columns:{description:[types]}};
        """;
        CREATE TABLE t AS (FROM UNNEST([1,NULL]) AS i |> EXTEND 'a' AS s);
        FROM describe_fields(TABLE t,[i,s],'bigint,string')
        |> UNION ALL (FROM t |> CALL describe_fields([s,i],'string,bigint'))
        |> UNION ALL (FROM t |> CALL describe_fields([],''))"#;
    let result = p
        .run_chart("mixed", sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let mut values = result
        .iter()
        .flat_map(|r| r.column(0).as_string_view().iter().flatten())
        .collect::<Vec<_>>();
    values.sort();
    assert_eq!(values, vec!["", "bigint,string", "string,bigint"]);

    // All three readers must survive publication under a single definition ID.
    use avenger_query_graph::{chart_graph::ChartGraph, javascript};
    let reactive = format!(
        "DECLARE factor_text STRING DEFAULT '1' WITH STREAM; DECLARE factor INT64; IMPORT MODULE avenger.controls.text_input; SET factor = CAST(factor_text AS INT64); {}
        |> AGGREGATE mark_symbol(x=>description,y=>factor,
             controls=>[text_input(factor_text, &factor_text, id => 'f')]) AS chart",
        sql.replace("[1,NULL]", "[factor,NULL]")
    );
    let live = p
        .run_chart("publication", &reactive)
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    let ctx = avenger_sql::bake::baked_session().unwrap();
    let mut state = ctx.state();
    let mut baked = live.bake(&state).await.unwrap();
    let policy = avenger_sql_js_functions_quickjs::policy();
    let modules = baked.authorize_export(policy.clone()).unwrap();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules.values().next().unwrap().layouts.len(), 3);
    let file = baked.encode().await.unwrap();
    javascript::install(
        &mut state,
        modules,
        Some(javascript::digest(&file.bytes)),
        policy,
    )
    .unwrap();
    let graph = ChartGraph::decode(&file.bytes, &state).unwrap();
    graph
        .update(
            vec![avenger_chart::events::frame(&[
                avenger_chart::events::Event {
                    ty: avenger_chart::events::types::INPUT.into(),
                    mark_id: Some("f.editor".into()),
                    key_texts: vec![Some("3".into())],
                    ..Default::default()
                },
            ])],
            None,
            true,
            &Default::default(),
        )
        .await
        .unwrap();
    let outputs = graph.run(&Default::default(), None).await.unwrap();
    assert_eq!(outputs.len(), 1);
}

/// A project whose session has `partitions` partitions and batches of 1,024 rows, with the
/// JavaScript deadline `timeout`.
async fn partitioned(partitions: usize, timeout: std::time::Duration) -> LoadedProject {
    let policy = avenger_sql_js_functions_quickjs::policy_with_timeout(timeout);
    let config = datafusion::prelude::SessionConfig::new()
        .with_target_partitions(partitions)
        .with_batch_size(1024)
        .with_extension(std::sync::Arc::new(policy));
    project(SessionContext::new_with_config(config)).await
}

/// A query of `y` over the values 1 to 16,000 in `v`, as one row of aggregates.
fn over_values(y: &str, aggregates: &str) -> String {
    format!(
        "CREATE FUNCTION inc(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x+1';
        CREATE FUNCTION dbl(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x*2';
        CREATE FUNCTION calls(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS
            '''const n = globalThis.n = (globalThis.n ?? 0) + 1;
             if (n === 1) {{ const t = Date.now(); while (Date.now() - t < 40) {{}} }}
             return n''';
        CREATE FUNCTION small(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS
            'if (x > 15990) throw new Error(\"too large\"); return x';
        CREATE FUNCTION spin(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'while(true){{}}';
        CREATE TABLE t AS (
            FROM UNNEST(GENERATE_ARRAY(1, 16000)) AS x |> SELECT CAST(x AS FLOAT64) AS v);
        FROM t |> SELECT {y} AS y |> AGGREGATE {aggregates}"
    )
}

/// The result of `sql` in `project`, as text, or the text of its error.
async fn text(project: &LoadedProject, sql: &str) -> Result<String, String> {
    let query = project.run_chart("q", sql).await;
    let batches = query.map_err(|e| e.to_string())?.collect().await;
    let batches = batches.map_err(|e| e.to_string())?;
    Ok(
        datafusion::arrow::util::pretty::pretty_format_batches(&batches)
            .unwrap()
            .to_string(),
    )
}

#[tokio::test]
async fn the_partitions_of_a_query_call_javascript_functions_at_once() {
    let sums = "SUM(y) AS total, COUNT(*) AS n";
    let cores = avenger_sql_js_functions::parallelism();
    // More partitions than interpreter threads make calls wait for a thread.
    for partitions in [4, cores + 2] {
        let p = partitioned(partitions, std::time::Duration::from_secs(5)).await;
        for (js, native) in [("inc(v)", "v + 1"), ("inc(v) + dbl(v)", "v + 1 + v * 2")] {
            assert_eq!(
                text(&p, &over_values(js, sums)).await.unwrap(),
                text(&p, &over_values(native, sums)).await.unwrap(),
                "{js} in {partitions} partitions"
            );
        }
    }
    if cores > 1 {
        // One interpreter counts each call once. Interpreters that run at once each count
        // from one, so some counts repeat.
        let p = partitioned(4, std::time::Duration::from_secs(5)).await;
        let counts = "COUNT(DISTINCT y) < COUNT(*) AS repeated";
        let repeated = text(&p, &over_values("calls(v)", counts)).await.unwrap();
        assert!(repeated.contains("true"), "{repeated}");
    }
}

#[tokio::test]
async fn a_failed_call_in_one_partition_leaves_the_session_working() {
    let sums = "SUM(y) AS total, COUNT(*) AS n";
    let p = partitioned(4, std::time::Duration::from_secs(5)).await;
    // Only the last rows of the table, which one partition reads, pass the limit.
    let error = text(&p, &over_values("small(v)", sums)).await.unwrap_err();
    assert!(error.contains("function threw an exception"), "{error}");
    let ok = text(&p, &over_values("inc(v)", sums)).await.unwrap();
    assert_eq!(ok, text(&p, &over_values("v + 1", sums)).await.unwrap());

    let p = partitioned(4, std::time::Duration::from_millis(100)).await;
    let error = text(&p, &over_values("spin(v)", sums)).await.unwrap_err();
    assert!(error.contains("deadline"), "{error}");
    let ok = text(&p, &over_values("inc(v)", sums)).await.unwrap();
    assert_eq!(ok, text(&p, &over_values("v + 1", sums)).await.unwrap());
}
