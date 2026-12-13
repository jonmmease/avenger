//! Exercise first-draw selection SET before enabling it for public callers.
use super::*;
use crate::FileSource;
use avenger_sql::analysis::StatementPlan;
use datafusion::arrow::{
    array::{AsArray, RecordBatch},
    datatypes::Int64Type,
};

const PATH: &str = "charts/linked.av.sql";

async fn project() -> (tempfile::TempDir, LoadedProject) {
    mounted(SessionContext::new()).await
}

async fn mounted(ctx: SessionContext) -> (tempfile::TempDir, LoadedProject) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("avenger.toml"), "").unwrap();
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let mount =
        avenger_sql::catalog::ModuleMount::from_schema(&ctx, vec!["fixture".into()], "public")
            .await
            .unwrap();
    (
        root,
        LoadedProject::load_with_mounts(files, ctx, vec![mount])
            .await
            .unwrap(),
    )
}

async fn outputs(project: &LoadedProject, text: &str) -> Result<Vec<ChartQuery>, DataFusionError> {
    let mut chart = project.analyzed_chart(PATH, text).await?;
    Arc::make_mut(&mut chart.script).enable_static_writers_for_test();
    script_errors(text, chart.script.diagnostics())?;
    let parts: Vec<_> = chart
        .script
        .analysis
        .statements
        .iter()
        .filter_map(|s| {
            matches!(s.plan, StatementPlan::Query(_)).then_some(Part {
                statement: Some(s.range),
                cell: None,
            })
        })
        .collect();
    project
        .plan_parts(PATH, text, &parts, &Overrides::new(), &chart)
        .await
}

async fn rows(query: &ChartQuery) -> Vec<RecordBatch> {
    let graph = query.collect().await.unwrap();
    let direct = query.frame().clone().collect().await.unwrap();
    assert_eq!(graph.len(), direct.len());
    for (a, b) in graph.iter().zip(&direct) {
        assert_eq!(a.columns(), b.columns());
    }
    graph
}

async fn ids(project: &LoadedProject, text: &str) -> Vec<i64> {
    let queries = outputs(project, text).await.unwrap();
    values(&queries[0]).await
}

#[tokio::test]
async fn two_outputs_see_one_later_writer_and_their_own_scalar_versions() {
    use datafusion::{
        arrow::datatypes::DataType,
        logical_expr::{create_udf, Volatility},
        prelude::{col, lit},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let probe = create_udf(
        "count_calls",
        vec![DataType::Int64],
        DataType::Int64,
        Volatility::Volatile,
        Arc::new(move |args| {
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(args[0].clone())
        }),
    );
    let ctx = SessionContext::new();
    let source = ctx
        .read_empty()
        .unwrap()
        .select(vec![lit(1i64).alias("i")])
        .unwrap()
        .select(vec![probe.call(vec![col("i")]).alias("token")])
        .unwrap();
    ctx.register_table("host", source.into_view()).unwrap();
    let (_root, project) = mounted(ctx).await;
    let text="IMPORT MODULE fixture.*;
        DECLARE picked SELECTION;
        DECLARE n INT64 DEFAULT 1;
        FROM UNNEST([6,7,8]) AS x |> WHERE picked |> SELECT x, n AS version;
        SET n = 7;
        CREATE TABLE saved AS (FROM host |> SELECT n AS was, RAND() AS sample, token);
        SET picked = IF(n = 7, x >= (FROM saved |> SELECT was) AND x < 8, NULL) OPTIONS (id = 'mass');
        CREATE TABLE again AS (FROM saved);
        SET n = 13;
        FROM UNNEST([6,7,8]) AS x |> WHERE picked |> SELECT x, n AS version;
        FROM saved;
        FROM again";
    assert!(project.run_chart(PATH, text).await.is_err());
    let queries = outputs(&project, text).await.unwrap();
    assert_eq!(queries.len(), 4);
    for (q, n) in queries[..2].iter().zip([1, 13]) {
        let b = rows(q).await;
        assert_eq!(b[0].num_rows(), 1);
        assert_eq!(b[0].column(0).as_primitive::<Int64Type>().value(0), 7);
        assert_eq!(b[0].column(1).as_primitive::<Int64Type>().value(0), n);
        assert!(q.chart_graph().is_err());
    }
    assert_eq!(rows(&queries[2]).await, rows(&queries[3]).await);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn clear_empty_and_bounds_match_sql() {
    let (_root, project) = project().await;
    for (predicate, want) in [
        ("NULL", vec![1, 2, 3]),
        ("IF(FALSE, x > CAST('bad' AS INT64), NULL)", vec![1, 2, 3]),
        ("IF(NULL, x = 3, NULL)", vec![1, 2, 3]),
        ("x IN (2, NULL, 1, 2) AND x > 1", vec![2]),
        ("x IN UNNEST([3,1,3]) AND x IN (2,3)", vec![3]),
        ("x >= 1 AND x >= 2 AND x > 2", vec![3]),
        ("x > 2 AND x <= 2", vec![]),
        ("x BETWEEN 3 AND 1", vec![]),
        ("x IN UNNEST(ARRAY<INT64>[])", vec![]),
        ("x = NULL", vec![]),
        ("x < NULL", vec![]),
    ] {
        let text = format!("DECLARE b SELECTION; SET b = {predicate}; FROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x |> ORDER BY x");
        assert_eq!(ids(&project, &text).await, want, "{predicate}");
    }
}

#[tokio::test]
async fn a_restyle_only_chart_column_gets_the_initial_clause() {
    let (_root, project) = project().await;
    let text = "DECLARE picked SELECTION;
        FROM UNNEST([1,2,3]) AS x
        |> AGGREGATE mark_symbol(x => x, y => x, opacity => IF(picked, value(1.0), value(0.1))) AS chart, COUNT(*) AS n;
        SET picked = x > 1 OPTIONS (id = 'mass')";
    let queries = outputs(&project, text).await.unwrap();
    let batches = rows(&queries[0]).await;
    assert!(avenger_chart::results::is_chart_field(
        batches[0].schema().field(0)
    ));
    let charts = avenger_chart::charts_from_arrow(
        batches[0].column(0).as_ref(),
        avenger_chart::Decode::Auto,
    )
    .unwrap();
    let selection = &charts[0].as_ref().unwrap().selections()[0];
    assert_eq!(selection.external_owners, ["mass"]);
    assert_eq!(selection.initial[0].owner, "mass");
    assert!(
        matches!(&selection.initial[0].conditions[0].kind,Some(avenger_chart::proto::condition::Kind::Range(r)) if r.exclude_start)
    );
}

#[tokio::test]
async fn scheduled_values_and_failed_operands_on_first_draw() {
    let (_root, project) = project().await;
    for (period, want) in [("'frame'", 2), ("1000", 1), ("1000, immediate = TRUE", 2)] {
        let text = format!(
            "DECLARE n INT64 DEFAULT 1; SET n = n + 1 OPTIONS (every = {period});
            DECLARE b SELECTION; SET b = x = n; FROM UNNEST([1,2]) AS x |> WHERE b"
        );
        assert_eq!(ids(&project, &text).await, [want]);
    }
    let swap = "DECLARE a INT64 DEFAULT 1; DECLARE b INT64 DEFAULT 2; DECLARE picked SELECTION;
        SET (a,b) = (b,a) OPTIONS (every = 'frame');
        SET picked = IF(b = avenger.previous.a, x = a, NULL);
        FROM UNNEST([1,2]) AS x |> WHERE picked";
    assert_eq!(ids(&project, swap).await, [2]);
    let text =
        "DECLARE b SELECTION; SET b = x = CAST('bad' AS INT64); FROM UNNEST([1,2]) AS x |> WHERE b";
    assert!(outputs(&project, text).await.is_err());
    assert_eq!(ids(&project, &text.replace("bad", "2")).await, [2]);
}

fn brush(owner: &str, column: &str, value: i64) -> avenger_selection::Clause {
    avenger_selection::Clause::new(owner).conditions([avenger_selection::Condition::values(
        column,
        None,
        Arc::new(datafusion::arrow::array::Int64Array::from(vec![value])),
    )])
}

async fn values(q: &ChartQuery) -> Vec<i64> {
    rows(q)
        .await
        .iter()
        .flat_map(|b| b.column(0).as_primitive::<Int64Type>().values().to_vec())
        .collect()
}

#[tokio::test]
async fn native_snapshots_preserve_changed_writers_and_global_takeover() {
    let (_root, project) = project().await;
    for (mode, first, after) in [
        ("intersect", vec![], vec![2]),
        ("union", vec![1, 2], vec![2]),
        ("global", vec![1], vec![1, 2, 3]),
    ] {
        let text = format!(
            "DECLARE b SELECTION OPTIONS (resolution = '{mode}');
            SET b = x = 2 OPTIONS (id = 'sql');
            FROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x |> ORDER BY x"
        );
        let q = outputs(&project, &text).await.unwrap().pop().unwrap();
        let edits = std::collections::BTreeMap::from([(
            "b".to_owned(),
            vec![brush("sql", "x", 3), brush("native", "x", 1)],
        )]);
        let edited = q.clone().with_clauses(&edits).await.unwrap();
        assert_eq!(values(&edited).await, first, "{mode}");
        let clear = std::collections::BTreeMap::from([("b".to_owned(), vec![])]);
        assert_eq!(
            values(&edited.with_clauses(&clear).await.unwrap()).await,
            after,
            "{mode}"
        );
        assert_eq!(values(&q).await, [2]);
    }
}

#[tokio::test]
async fn an_independent_native_input_refreshes_a_later_writer() {
    let (_root, project) = project().await;
    for (materialize, source) in [
        ("", "UNNEST([1,2,3]) AS v |> WHERE native"),
        (
            "CREATE TABLE held AS (FROM UNNEST([1,2,3]) AS v |> WHERE native);",
            "held",
        ),
    ] {
        let text = format!(
            "DECLARE native SELECTION;
            DECLARE picked SELECTION;
            FROM UNNEST([1,2,3]) AS x |> WHERE picked;
            {materialize}
            SET picked = x = (FROM {source} |> AGGREGATE MAX(v))"
        );
        let q = outputs(&project, &text).await.unwrap().pop().unwrap();
        assert_eq!(values(&q).await, [3]);
        let edits =
            std::collections::BTreeMap::from([("native".to_owned(), vec![brush("plot", "v", 2)])]);
        assert_eq!(values(&q.with_clauses(&edits).await.unwrap()).await, [2]);
    }
}

#[tokio::test]
async fn native_refresh_uses_the_values_at_each_assignment() {
    let (_root, project) = project().await;
    let text = "DECLARE native SELECTION;
        DECLARE picked SELECTION;
        DECLARE offset_value INT64 DEFAULT 1;
        DECLARE cutoff INT64 DEFAULT 0;
        FROM UNNEST([2,3,4]) AS x |> WHERE picked;
        CREATE TABLE held AS (FROM UNNEST([1,2,3]) AS v |> WHERE native);
        SET cutoff = (FROM held |> AGGREGATE MAX(v)) + offset_value;
        SET offset_value = 100;
        SET picked = IF(offset_value = 100, x = cutoff, NULL)";
    let q = outputs(&project, text).await.unwrap().pop().unwrap();
    assert_eq!(values(&q).await, [4]);
    let edits =
        std::collections::BTreeMap::from([("native".to_owned(), vec![brush("plot", "v", 2)])]);
    assert_eq!(values(&q.with_clauses(&edits).await.unwrap()).await, [3]);
}

#[tokio::test]
async fn a_widget_can_reach_an_earlier_output_only_through_a_guard() {
    let (_root, project) = project().await;
    let text = "DECLARE picked SELECTION;
        DECLARE least INT64 DEFAULT 1;
        IMPORT MODULE avenger.controls.slider;
        FROM one_row |> AGGREGATE slider(&least, domain => [0, 5]) AS controls;
        FROM UNNEST([1,2]) AS x |> WHERE picked;
        SET picked = IF(least > 0, x = 1, NULL)";
    let q = outputs(&project, text).await.unwrap();
    assert!(q[1].variable_reads().contains("least"));
    let names = q.iter().map(|q| Some(q.shared_names())).collect::<Vec<_>>();
    assert_eq!(crate::connected_queries(&names, 0), [0, 1]);
}

#[tokio::test]
async fn a_module_alias_and_local_shadow_keep_their_own_rows() {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in [
        ("avenger.toml", ""),
        (
            "modules/inputs.av.sql",
            "MODULE inputs; CREATE PUBLIC TABLE held AS FROM UNNEST([2]) AS n;",
        ),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let project = LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap();
    let text = "IMPORT MODULE inputs AS m;
        DECLARE picked SELECTION;
        FROM UNNEST([1,2,3]) AS x |> WHERE picked;
        CREATE EXTERNAL TABLE flags OPTIONS (format='CSV',uris=['guard.csv']);
        SET picked = IF((FROM flags |> SELECT active) = 1, x = (FROM m.held |> SELECT n), NULL);
        CREATE TABLE held AS (FROM UNNEST([3]) AS n);
        FROM held";
    assert!(outputs(&project, text).await.is_err());
    std::fs::create_dir_all(root.path().join("data")).unwrap();
    std::fs::write(root.path().join("data/guard.csv"), "active\n1\n").unwrap();
    let q = outputs(&project, text).await.unwrap();
    assert_eq!(values(&q[0]).await, [2]);
    assert_eq!(values(&q[1]).await, [3]);
}

#[tokio::test]
async fn reader_schemas_and_exclusions_apply_at_the_site_of_the_read() {
    let (_root, project) = project().await;
    for (predicate, field) in [
        ("weight >= 3500", "3500.0 AS weight"),
        ("kind IN ('a','b','a')", "'b' AS kind"),
        ("d > DATE '2019-12-31'", "DATE '2020-01-01' AS d"),
    ] {
        let text = format!("DECLARE b SELECTION; SET b = {predicate}; FROM one_row |> SELECT 1 AS id, {field} |> WHERE b |> SELECT id");
        assert_eq!(ids(&project, &text).await, [1]);
    }
    let text = "DECLARE b SELECTION; SET b = other = 1 OPTIONS (id = 'mine');
        FROM UNNEST([7]) AS x |> WHERE selected(b, exclude => 'mine')";
    assert_eq!(ids(&project, text).await, [7]);
    assert!(outputs(
        &project,
        &text.replace("selected(b, exclude => 'mine')", "b")
    )
    .await
    .is_err());
}
