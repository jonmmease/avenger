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
    project_in(SessionContext::new_with_config(config(wasm, js))).await
}

fn config(wasm: bool, js: bool) -> SessionConfig {
    let mut config = SessionConfig::new();
    if wasm {
        config.set_extension(Arc::new(policy()));
    }
    if js {
        config.set_extension(Arc::new(avenger_sql_js_functions_quickjs::policy()));
    }
    config
}

async fn project_in(ctx: SessionContext) -> LoadedProject {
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
    LoadedProject::load(ProjectFiles::open(files).await.unwrap(), ctx)
        .await
        .unwrap()
}

/// A rule of the physical optimizer that counts the plans that it gets and changes nothing.
#[derive(Debug, Default)]
struct Counted(std::sync::atomic::AtomicUsize);

impl datafusion::physical_optimizer::PhysicalOptimizerRule for Counted {
    fn optimize(
        &self,
        plan: Arc<dyn datafusion::physical_plan::ExecutionPlan>,
        _config: &datafusion::common::config::ConfigOptions,
    ) -> datafusion::common::Result<Arc<dyn datafusion::physical_plan::ExecutionPlan>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(plan)
    }

    fn name(&self) -> &str {
        "counted"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

/// A project with both grants in a session that counts its physical plans.
async fn counting() -> (LoadedProject, Arc<Counted>) {
    let counted = Arc::new(Counted::default());
    let state = datafusion::execution::session_state::SessionStateBuilder::new()
        .with_config(config(true, true))
        .with_default_features()
        .with_physical_optimizer_rule(counted.clone())
        .build();
    (
        project_in(SessionContext::new_with_state(state)).await,
        counted,
    )
}

/// A chart of `y` over a slider of `factor`, after the functions `sq` and `inc`.
fn chart_of(y: &str) -> String {
    format!(
        r#"DECLARE factor_text STRING DEFAULT '2';
    DECLARE factor INT64;
    IMPORT MODULE avenger.controls.text_input;
    SET factor = CAST(factor_text AS INT64);
    {SCALAR}
    CREATE FUNCTION inc(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x+1';
    FROM UNNEST([1,2,3]) AS x
    |> EXTEND {y} AS y
    |> AGGREGATE layer(mark_symbol(x=>x,y=>y),
        controls=>[text_input(&factor_text)]) AS chart"#
    )
}

fn factor(value: i64) -> std::collections::BTreeMap<String, datafusion::common::ScalarValue> {
    [("factor_text".to_owned(), value.to_string().into())].into()
}

#[tokio::test]
async fn a_live_graph_plans_its_guest_calls_once_for_each_value() {
    use std::{collections::BTreeMap, sync::atomic::Ordering};
    for y in [
        "sq(CAST(x*factor AS FLOAT64))",
        "inc(CAST(x*factor AS FLOAT64))",
        "inc(sq(CAST(x*factor AS FLOAT64)))",
    ] {
        let sql = chart_of(y);
        let (p, counted) = counting().await;
        let live = (p.run_chart("live", &sql).await.unwrap())
            .chart_graph()
            .unwrap();
        let two = live.run(&BTreeMap::new(), &factor(2), None).await.unwrap();
        let three = live.run(&BTreeMap::new(), &factor(3), None).await.unwrap();
        assert_ne!(two, three, "{y}");
        // Each value of the variable has its plan by now, and a later run with it plans nothing.
        let planned = counted.0.load(Ordering::SeqCst);
        assert!(planned > 0, "{y}");
        for (value, rows) in [(2, &two), (3, &three), (2, &two)] {
            let again = live.run(&BTreeMap::new(), &factor(value), None).await;
            assert_eq!(&again.unwrap(), rows, "{y}");
        }
        assert_eq!(counted.0.load(Ordering::SeqCst), planned, "{y}");
        assert!(live.fallbacks().is_empty(), "{y}: {:?}", live.fallbacks());
    }
}

#[tokio::test]
async fn a_variable_in_a_constant_argument_of_a_guest_call_has_a_plan_for_each_value() {
    use std::collections::BTreeMap;
    let sql = r#"DECLARE factor_text STRING DEFAULT '2';
    DECLARE factor INT64;
    IMPORT MODULE avenger.controls.text_input;
    SET factor = CAST(factor_text AS INT64);
    CREATE FUNCTION ahead(xs INT64, step INT64 NOT AGGREGATE) OVER w
        RETURNS INT64 LANGUAGE js AS r"""
          return xs.toArray().map((_, i) => i + Number(step) < xs.length ? xs.get(i + Number(step)) : null);
        """;
    CREATE TABLE shifted AS (
        FROM UNNEST([1,2,3,4]) AS x
        |> EXTEND COALESCE(ahead(x, factor) OVER (ORDER BY x), 0) AS y);
    FROM shifted
    |> AGGREGATE layer(mark_symbol(x=>x,y=>y),
        controls=>[text_input(&factor_text)]) AS chart"#;
    let p = project(true, true).await;
    let live = (p.run_chart("live", sql).await.unwrap())
        .chart_graph()
        .unwrap();
    let one = live.run(&BTreeMap::new(), &factor(1), None).await.unwrap();
    let two = live.run(&BTreeMap::new(), &factor(2), None).await.unwrap();
    assert_ne!(one, two);
    let again = live.run(&BTreeMap::new(), &factor(1), None).await.unwrap();
    assert_eq!(again, one);
    assert!(live.fallbacks().is_empty(), "{:?}", live.fallbacks());
}

#[tokio::test]
async fn a_guest_call_that_fails_is_not_planned_or_called_again() {
    use std::{collections::BTreeMap, sync::atomic::Ordering};
    let sql = r#"DECLARE factor_text STRING DEFAULT '2';
    DECLARE factor INT64;
    IMPORT MODULE avenger.controls.text_input;
    SET factor = CAST(factor_text AS INT64);
    CREATE FUNCTION small(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS
        'if (x > 8) throw new Error("too large"); return x';
    CREATE TABLE scaled AS (
        FROM UNNEST([1,2,3]) AS x
        |> EXTEND small(CAST(x*factor AS FLOAT64)) AS y);
    FROM scaled
    |> AGGREGATE layer(mark_symbol(x=>x,y=>y),
        controls=>[text_input(&factor_text)]) AS chart"#;
    let (p, counted) = counting().await;
    let live = (p.run_chart("live", sql).await.unwrap())
        .chart_graph()
        .unwrap();
    let two = live.run(&BTreeMap::new(), &factor(2), None).await.unwrap();
    let error = live.run(&BTreeMap::new(), &factor(3), None).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("function threw an exception"), "{error}");
    // The node of the call has its plan by now. A failure of the call is the error of its run,
    // which plans nothing to call it again, and the node goes on with its plan.
    let planned = counted.0.load(Ordering::SeqCst);
    let error = live.run(&BTreeMap::new(), &factor(3), None).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("function threw an exception"), "{error}");
    assert_eq!(counted.0.load(Ordering::SeqCst), planned);
    let again = live.run(&BTreeMap::new(), &factor(2), None).await.unwrap();
    assert_eq!(again, two);
    assert!(live.fallbacks().is_empty(), "{:?}", live.fallbacks());
}

/// A project with both grants in a session of four partitions, over a host table `host.t` of
/// one batch with the values 1 to `rows` in `v`, and the runtime of its Wasm calls.
async fn partitioned(
    rows: usize,
) -> (
    LoadedProject,
    Arc<avenger_sql_wasm_functions_wasmtime::Runtime>,
) {
    use datafusion::arrow::{
        array::{Float64Array, RecordBatch},
        datatypes::{DataType, Field, Schema},
    };
    let runtime = Arc::new(avenger_sql_wasm_functions_wasmtime::Runtime::new().unwrap());
    let mut config = SessionConfig::new().with_target_partitions(4);
    config.set_extension(Arc::new(Policy(runtime.clone())));
    config.set_extension(Arc::new(avenger_sql_js_functions_quickjs::policy()));
    let files = FileSource::embedded(
        "test",
        [
            ("avenger.toml", Vec::new()),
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
    let schema = Arc::new(Schema::new(vec![Field::new("v", DataType::Float64, false)]));
    let values = Float64Array::from_iter_values((1..=rows).map(|v| v as f64));
    let batch = RecordBatch::try_new(schema, vec![Arc::new(values)]).unwrap();
    let mount = avenger_sql::catalog::ModuleMount::from_batch("host", "t", batch).unwrap();
    let ctx = SessionContext::new_with_config(config);
    let files = ProjectFiles::open(files).await.unwrap();
    let project = LoadedProject::load_with_mounts(files, ctx, vec![mount]);
    (project.await.unwrap(), runtime)
}

/// The one row of the result of `sql` in `project`, as text.
async fn row(project: &LoadedProject, sql: &str) -> String {
    let batches = project.run_chart("q", sql).await.unwrap().collect().await;
    datafusion::arrow::util::pretty::pretty_format_batches(&batches.unwrap())
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn the_partitions_of_a_query_call_wasm_functions_at_once() {
    let (p, runtime) = partitioned(1_000_000).await;
    let query = |y: &str| {
        format!(
            "{SCALAR} IMPORT MODULE host;
            CREATE FUNCTION inc(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x+1';
            FROM host.t |> SELECT {y} AS y |> AGGREGATE SUM(y) AS total, COUNT(*) AS n"
        )
    };
    // The squares and their sum are whole numbers that a FLOAT64 holds, in any order of rows.
    assert_eq!(
        row(&p, &query("sq(v)")).await,
        row(&p, &query("v * v")).await
    );
    if avenger_sql_wasm_functions::parallelism() > 1 {
        // Each query has its own registration, so its instances are its own.
        let created = runtime.stats().created;
        assert!(created > 1, "{created}");
    }
    assert_eq!(runtime.stats().active, 0);
    let mixed = "inc(sq(v)) + CASE WHEN v > 20000 THEN 0 ELSE 0 END";
    let mixed = query(mixed).replace("FROM host.t", "FROM host.t |> WHERE v <= 40000");
    let plain = query("v * v + 1").replace("FROM host.t", "FROM host.t |> WHERE v <= 40000");
    assert_eq!(row(&p, &mixed).await, row(&p, &plain).await);
}

#[tokio::test]
async fn a_call_that_fails_in_one_partition_is_the_error_of_its_run() {
    use std::collections::BTreeMap;
    let sql = format!(
        r#"DECLARE factor_text STRING DEFAULT '2';
    DECLARE factor INT64;
    IMPORT MODULE avenger.controls.text_input;
    IMPORT MODULE host;
    SET factor = CAST(factor_text AS INT64);
    {SCALAR}
    CREATE FUNCTION small(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS
        'if (x > 25e8) throw new Error("too large"); return x';
    CREATE TABLE scaled AS (
        FROM host.t
        |> SELECT small(sq(v) * factor) AS y
        |> AGGREGATE SUM(y) AS total);
    FROM scaled
    |> AGGREGATE layer(mark_symbol(x=>total,y=>total),
        controls=>[text_input(&factor_text)]) AS chart"#
    );
    // Only the last rows of the table, which one partition reads, pass the limit at factor 3.
    let (p, runtime) = partitioned(30_000).await;
    let live = (p.run_chart("live", &sql).await.unwrap())
        .chart_graph()
        .unwrap();
    let two = live.run(&BTreeMap::new(), &factor(2), None).await.unwrap();
    for _ in 0..2 {
        let error = live.run(&BTreeMap::new(), &factor(3), None).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("function threw an exception"), "{error}");
    }
    let again = live.run(&BTreeMap::new(), &factor(2), None).await.unwrap();
    assert_eq!(again, two);
    assert!(live.fallbacks().is_empty(), "{:?}", live.fallbacks());
    assert_eq!(runtime.stats().active, 0);
}

#[tokio::test]
async fn a_session_without_the_grant_denies_a_call_that_no_row_reaches() {
    use std::collections::BTreeMap;
    let sql = chart_of("inc(CAST(x*factor AS FLOAT64))")
        .replace("|> EXTEND", "|> WHERE x > 10 * factor\n    |> EXTEND");
    let p = project(true, false).await;
    let live = (p.run_chart("live", &sql).await.unwrap()).chart_graph();
    let error = match live {
        Ok(live) => live.run(&BTreeMap::new(), &factor(2), None).await.map(drop),
        Err(error) => Err(error),
    };
    let error = error.unwrap_err().to_string();
    assert!(
        error.contains("JavaScript execution is disabled for inc"),
        "{error}"
    );
}

#[tokio::test]
async fn a_closed_registration_stops_a_planned_call() {
    use std::collections::BTreeMap;
    let p = project(true, true).await;
    let sql = chart_of("sq(CAST(x*factor AS FLOAT64))");
    let live = p
        .run_chart("live", &sql)
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    live.run(&BTreeMap::new(), &factor(2), None).await.unwrap();
    live.close_wasm();
    let error = live.run(&BTreeMap::new(), &factor(3), None).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("Wasm registration expired"), "{error}");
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
        r#"DECLARE factor_text STRING DEFAULT '2';
    DECLARE factor INT64;
    IMPORT MODULE avenger.controls.text_input;
    SET factor = CAST(factor_text AS INT64);
    {SCALAR}
    CREATE FUNCTION inc(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x+1';
    FROM UNNEST([1,2,3]) AS x
    |> EXTEND inc(sq(CAST(x*factor AS FLOAT64))) AS y
    |> AGGREGATE layer(mark_symbol(x=>x,y=>y),
        controls=>[text_input(&factor_text)]) AS chart"#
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
        "factor_text".to_owned(),
        datafusion::common::ScalarValue::from("4"),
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
