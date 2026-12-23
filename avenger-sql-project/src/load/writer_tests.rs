//! Compare selection writers across first draw, live graphs and decoded pages.
use super::*;
use crate::FileSource;
use avenger_query_graph::chart_graph::ChartGraph;
use datafusion::common::ScalarValue;
use std::collections::BTreeMap as Map;
use std::time::Duration;

async fn round_trip(live: &ChartGraph) -> (ChartGraph, ChartGraph) {
    let state = avenger_sql::bake::baked_session().unwrap().state();
    let baked = live.bake(&state).await.unwrap();
    let file = baked.encode().await.unwrap();
    assert!(file.warnings.is_empty(), "{:?}", file.warnings);
    let decoded = ChartGraph::decode(&file.bytes, &state).unwrap();
    (baked, decoded)
}

async fn graphs(project: &LoadedProject, text: &str) -> [ChartGraph; 3] {
    let queries = outputs(project, text).await.unwrap();
    let live = ChartQuery::chart_graph_of(&queries).unwrap();
    let (baked, decoded) = round_trip(&live).await;
    [live, baked, decoded]
}

fn text_edit(id: &str, text: &str) -> avenger_chart::events::Event {
    let mark = format!("{id}.editor");
    avenger_chart::events::Event {
        ty: avenger_chart::events::types::INPUT.into(),
        mark_id: Some(mark.clone()),
        plot_marks: vec![Some(mark)],
        key_texts: vec![Some(text.into())],
        ..Default::default()
    }
}

fn result_ids(rows: &[RecordBatch]) -> Vec<i64> {
    rows.iter()
        .flat_map(|b| b.column(0).as_primitive::<Int64Type>().values().to_vec())
        .collect()
}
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
    let chart = project.analyzed_chart(PATH, text).await?;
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
        DECLARE n_init INT64 DEFAULT 1;
        DECLARE n_saved INT64 DEFAULT 7;
        DECLARE n_final INT64 DEFAULT 13;
        FROM UNNEST([6,7,8]) AS x |> WHERE picked |> SELECT x, n_init AS version;
        CREATE TABLE saved AS (FROM host |> SELECT n_saved AS was, RAND() AS sample, token);
        SET picked = IF(n_saved = 7, x >= (FROM saved |> SELECT was) AND x < 8, NULL) OPTIONS (id = 'mass');
        CREATE TABLE again AS (FROM saved);
        FROM UNNEST([6,7,8]) AS x |> WHERE picked |> SELECT x, n_final AS version;
        FROM saved;
        FROM again";
    let queries = outputs(&project, text).await.unwrap();
    assert_eq!(queries.len(), 4);
    for (q, n) in queries[..2].iter().zip([1, 13]) {
        let b = rows(q).await;
        assert_eq!(b[0].num_rows(), 1);
        assert_eq!(b[0].column(0).as_primitive::<Int64Type>().value(0), 7);
        assert_eq!(b[0].column(1).as_primitive::<Int64Type>().value(0), n);
    }
    assert_eq!(rows(&queries[2]).await, rows(&queries[3]).await);
    let live = ChartQuery::chart_graph_of(&queries).unwrap();
    let empty = Map::new();
    let run = live.run_candidate(&empty, &Map::new(), None).await.unwrap();
    assert_eq!(run.batches[2], rows(&queries[2]).await);
    assert_eq!(run.batches[2], run.batches[3]);
    assert_eq!(run.selections()["picked"][0].owner, "mass");
    assert!(live.accept(&run));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let (baked, decoded) = round_trip(&live).await;
    let first = baked.run(&empty, &Map::new(), None).await.unwrap();
    assert_eq!(first[2], first[3]);
    assert_eq!(first, decoded.run(&empty, &Map::new(), None).await.unwrap());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn clear_empty_and_bounds_match_sql() {
    let (_root, project) = project().await;
    for (predicate, want) in [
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
        let initial = ids(&project, &text).await;
        assert_eq!(initial, want, "{predicate}");
        for graph in graphs(&project, &text).await {
            let rows = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
            assert_eq!(result_ids(&rows[0]), initial, "{predicate}");
        }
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
            "DECLARE n INT64 DEFAULT 1; SET n = avenger.previous.n + 1 OPTIONS (every = {period});
            DECLARE b SELECTION; SET b = x = n; FROM UNNEST([1,2]) AS x |> WHERE b"
        );
        assert_eq!(ids(&project, &text).await, [want]);
    }
    let swap = "DECLARE a INT64 DEFAULT 1; DECLARE b INT64 DEFAULT 2; DECLARE picked SELECTION;
        SET (a,b) = (avenger.previous.b, avenger.previous.a) OPTIONS (every = 'frame');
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
async fn a_stale_sql_clause_from_a_removed_panel_cannot_become_a_native_brush() {
    let (_root, project) = project().await;
    let text = "DECLARE b SELECTION OPTIONS (resolution = 'union');
        SET b = x = 2 OPTIONS (id = 'sql');
        FROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x |> ORDER BY x";
    // A view still has the old panel after the writer lost its grouping.
    let stale = brush("sql", "x", 3).partition("island", "Dream");
    let incoming = vec![stale, brush("native", "x", 1)];
    let snapshot = Map::from([("b".to_owned(), incoming.clone())]);
    let q = outputs(&project, text).await.unwrap().pop().unwrap();
    assert_eq!(
        values(&q.with_clauses(&snapshot).await.unwrap()).await,
        [1, 2]
    );
    for graph in graphs(&project, text).await {
        let mut native = Vec::new();
        assert!(graph.gesture(1, "b", incoming.clone(), &mut native));
        assert_eq!(native.len(), 1);
        assert_eq!(native[0].owner, "native");
        let rows = graph.run(&snapshot, &Map::new(), None).await.unwrap();
        assert_eq!(result_ids(&rows[0]), [1, 2]);
    }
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

        for graph in graphs(&project, &text).await {
            for (state, expected) in [(&clear, &[2][..]), (&edits, &first), (&clear, &after)] {
                let rows = graph.run(state, &Map::new(), None).await.unwrap();
                assert_eq!(result_ids(&rows[0]), expected, "{mode}");
            }
        }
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
        DECLARE active_flag INT64 DEFAULT 100;
        DECLARE cutoff INT64 DEFAULT 0;
        FROM UNNEST([2,3,4]) AS x |> WHERE picked;
        CREATE TABLE held AS (FROM UNNEST([1,2,3]) AS v |> WHERE native);
        SET cutoff = (FROM held |> AGGREGATE MAX(v)) + offset_value;
        SET picked = IF(active_flag = 100, x = cutoff, NULL)";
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
        DECLARE least_text STRING DEFAULT '1' WITH STREAM;
        DECLARE least INT64;
        IMPORT MODULE avenger.controls.text_input;
        SET least = CAST(least_text AS INT64);
        FROM one_row |> SELECT text_input(least_text, &least_text) AS controls;
        CREATE VIEW v AS (FROM UNNEST([1,2]) AS x |> WHERE picked);
        FROM v;
        SET picked = IF(least > 0, x = 1, NULL)";
    let q = outputs(&project, text).await.unwrap();
    assert_eq!(values(&q[1]).await, [1]);
    assert!(q[1].variable_reads().contains("least"));
    assert!(q[1]
        .shared_names()
        .reads
        .contains(&crate::SharedName::Selection("picked".into())));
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
        ("weight IN UNNEST([-1, 2])", "2.0 AS weight"),
        ("weight >= 2", "NUMERIC '2' AS weight"),
        ("weight >= 1 AND WEIGHT < 3", "2 AS weight"),
        ("kind IN ('a','b','a')", "'b' AS kind"),
        ("d > DATE '2019-12-31'", "DATE '2020-01-01' AS d"),
    ] {
        let text = format!("DECLARE b SELECTION; SET b = {predicate}; FROM one_row |> SELECT 1 AS id, {field} |> WHERE b |> SELECT id");
        assert_eq!(ids(&project, &text).await, [1]);
    }
    let text = "DECLARE b SELECTION; SET b = other = 1 OPTIONS (id = 'mine');
        FROM UNNEST([7]) AS x |> WHERE selected(b, exclude => 'mine')";
    assert_eq!(ids(&project, text).await, [7]);
    assert_eq!(
        ids(
            &project,
            &text.replace("other = 1", "other >= 1 AND other <= 2.5")
        )
        .await,
        [7]
    );
    assert!(outputs(
        &project,
        &text.replace("selected(b, exclude => 'mine')", "b")
    )
    .await
    .is_err());
}

#[tokio::test]
async fn writer_graphs_keep_operands_lazy_and_merge_consecutive_contributions() {
    let (_root, p) = project().await;
    let text = "DECLARE b SELECTION;
        FROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x |> ORDER BY x;
        SET b = x IN UNNEST([1,2,2,3]) OPTIONS (id='members');
        SET b = IF(FALSE, x = CAST('bad' AS INT64),NULL);
        SET b = x > 1 AND x < 3 OPTIONS (id='span')";
    for graph in graphs(&p, text).await {
        let rows = graph
            .run_candidate(&Map::new(), &Map::new(), None)
            .await
            .unwrap();
        assert_eq!(result_ids(&rows.batches[0]), [2]);
        assert_eq!(
            rows.selections()["b"]
                .iter()
                .map(|c| c.owner.as_str())
                .collect::<Vec<_>>(),
            ["members", "span"]
        );
        assert!(graph.accept(&rows));
    }
}

#[tokio::test]
async fn stale_candidates_and_native_takeover_across_writer_graphs() {
    let (_root, p) = project().await;
    let text = "IMPORT MODULE avenger.controls.text_input;
        DECLARE b SELECTION OPTIONS (resolution='global');
        DECLARE least_text STRING DEFAULT '1' WITH STREAM;
        DECLARE least INT64;
        SET least = CAST(least_text AS INT64);
        FROM one_row |> SELECT text_input(least_text, &least_text, id => 'least') AS control;
        FROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x |> ORDER BY x;
        SET b = x >= least OPTIONS (id='cutoff')";
    let graphs = graphs(&p, text).await;
    let output = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(
        output.join("writers.graph"),
        graphs[1].encode().await.unwrap().bytes,
    )
    .unwrap();
    for graph in graphs {
        let empty = Map::new();
        let vars = Map::new();
        let set_least = |graph: &ChartGraph, n: i64| {
            let graph = graph.clone();
            async move {
                graph
                    .update(
                        vec![avenger_chart::events::frame(&[text_edit(
                            "least",
                            &n.to_string(),
                        )])],
                        None,
                        false,
                        &Map::new(),
                        &Map::new(),
                    )
                    .await
                    .unwrap();
            }
        };
        set_least(&graph, 2).await;
        let r = graph.run_candidate(&empty, &vars, None).await.unwrap();
        assert_eq!(result_ids(&r.batches[1]), [2, 3]);
        assert!(graph.accept(&r));
        let native = Map::from([("b".to_string(), vec![brush("native", "x", 1)])]);
        set_least(&graph, 3).await;
        let stale = graph.run_candidate(&native, &vars, None).await.unwrap();
        assert_eq!(result_ids(&stale.batches[1]), [3]);
        graph.invalidate();
        assert!(!graph.accept(&stale));
        set_least(&graph, 2).await;
        let current = graph.run_candidate(&native, &vars, None).await.unwrap();
        assert_eq!(result_ids(&current.batches[1]), [1]);
        assert!(graph.accept(&current));
        let clear = graph.run_candidate(&empty, &vars, None).await.unwrap();
        assert_eq!(result_ids(&clear.batches[1]), [1, 2, 3]);
        assert!(graph.accept(&clear));
        set_least(&graph, 4).await;
        assert_eq!(
            result_ids(&graph.run(&empty, &vars, None).await.unwrap()[1]),
            Vec::<i64>::new()
        );
    }
}

#[tokio::test]
async fn a_tick_can_change_only_the_clauses_of_a_constant_chart() {
    let (_root, p) = project().await;
    let text="DECLARE b SELECTION;
        DECLARE a INT64 DEFAULT 1;
        DECLARE n INT64 DEFAULT 2;
        SET (a,n) = (avenger.previous.n, avenger.previous.a + 2) OPTIONS (every='frame');
        SET b = x >= a AND x <= n OPTIONS (id='bounds');
        FROM UNNEST([1,2,3]) AS x |> AGGREGATE mark_symbol(x => x,y => x,opacity => IF(b,value(1.0),value(0.1))) AS chart";
    for graph in graphs(&p, text).await {
        let (c, v) = (Map::new(), Map::new());
        let focus = avenger_selection::Focus {
            selection: "b".into(),
            owner: "bounds".into(),
            dimensions: vec![avenger_selection::FocusDimension {
                column: "x".into(),
                grid: None,
            }],
        };
        graph.warm_focus(&focus).await.unwrap();
        let first = graph.run_candidate(&c, &v, None).await.unwrap();
        let chart = avenger_chart::charts_from_arrow(
            first.batches[0][0].column(0).as_ref(),
            avenger_chart::Decode::Auto,
        )
        .unwrap();
        let selection = &chart[0].as_ref().unwrap().selections()[0];
        assert_eq!(selection.external_owners, ["bounds"]);
        assert!(selection.initial.is_empty());
        assert!(graph.accept(&first));
        assert!(graph.tick(Duration::ZERO, &c, &v).await.unwrap());
        graph.warm_focus(&focus).await.unwrap();
        let stale = graph.run_candidate(&c, &v, None).await.unwrap();
        assert!(graph.tick(Duration::from_millis(1), &c, &v).await.unwrap());
        assert!(!graph.accept(&stale));
        let current = graph.run_candidate(&c, &v, None).await.unwrap();
        assert_eq!(first.batches, current.batches);
        let avenger_selection::Condition::Range { ends, .. } =
            &current.selections()["b"][0].conditions[0]
        else {
            panic!()
        };
        assert_eq!(ends.as_primitive::<Int64Type>().values().as_ref(), [4, 5]);
        assert!(graph.accept(&current));
        let (a, b) = tokio::join!(
            graph.tick(Duration::from_millis(2), &c, &v),
            graph.tick(Duration::from_millis(2), &c, &v),
        );
        assert!(a.unwrap() && b.unwrap());
        let next = graph.run_candidate(&c, &v, Some(&focus)).await.unwrap();
        let avenger_selection::Condition::Range { ends, .. } =
            &next.selections()["b"][0].conditions[0]
        else {
            panic!()
        };
        assert_eq!(ends.as_primitive::<Int64Type>().values().as_ref(), [6, 7]);
    }
}

#[tokio::test]
async fn an_operand_only_table_tracks_an_independent_selection() {
    let (_root, p) = project().await;
    let text = "DECLARE native SELECTION;
        DECLARE picked SELECTION;
        FROM UNNEST([1,2,3]) AS x |> WHERE picked;
        CREATE TABLE available AS (FROM UNNEST([1,2,3]) AS v |> WHERE native);
        SET picked = x = (FROM available |> AGGREGATE MAX(v))";
    for graph in graphs(&p, text).await {
        assert!(graph.reads().contains("native"));
        for v in [2, 1, 3] {
            let changes = Map::from([("native".to_owned(), vec![brush("plot", "v", v)])]);
            let result = graph.run(&changes, &Map::new(), None).await.unwrap();
            assert_eq!(result_ids(&result[0]), [v]);
        }
    }
}

#[tokio::test]
async fn a_failed_run_can_retry_after_a_tick_without_advancing_the_frame() {
    let (_root, p) = project().await;
    let text="IMPORT MODULE avenger.controls.text_input;
        DECLARE picked SELECTION;
        DECLARE n INT64 DEFAULT 0;
        DECLARE divisor STRING DEFAULT '1' WITH STREAM;
        SET n = avenger.previous.n + 1 OPTIONS (every='frame');
        SET picked = x = n;
        FROM one_row |> SELECT text_input(divisor, &divisor, id => 'div') AS widget;
        FROM UNNEST([1,2,3]) AS x |> WHERE picked |> SELECT x, CAST(IF(divisor='0','bad','1') AS INT64) AS checked";
    for graph in graphs(&p, text).await {
        let (empty, vars) = (Map::new(), Map::new());
        graph
            .update(
                vec![avenger_chart::events::frame(&[text_edit("div", "0")])],
                None,
                false,
                &empty,
                &vars,
            )
            .await
            .unwrap();
        assert!(graph.run_candidate(&empty, &vars, None).await.is_err());
        graph
            .update(
                vec![avenger_chart::events::frame(&[text_edit("div", "1")])],
                None,
                false,
                &empty,
                &vars,
            )
            .await
            .unwrap();
        let retry = graph.run_candidate(&empty, &vars, None).await.unwrap();
        assert_eq!(result_ids(&retry.batches[1]), [1]);
        assert!(graph.accept(&retry));
        assert!(graph.tick(Duration::ZERO, &empty, &vars).await.unwrap());
        assert_eq!(
            result_ids(&graph.run(&empty, &vars, None).await.unwrap()[1]),
            [2]
        );
    }
}

#[tokio::test]
async fn unchanged_ticks_retain_a_pending_clause_only_delivery() {
    let (_root, p) = project().await;
    let text="IMPORT MODULE avenger.controls.text_input;
        DECLARE b SELECTION;
        DECLARE n STRING DEFAULT '1' WITH STREAM;
        FROM one_row |> SELECT text_input(n, &n, id => 'n') AS widget;
        SET b = x = CAST(n AS INT64);
        FROM UNNEST([1,2,3]) AS x |> AGGREGATE mark_symbol(x => x,y => x,opacity => IF(b,value(1.0),value(0.1))) AS chart";
    for graph in graphs(&p, text).await {
        let native = Map::new();
        let vars = Map::new();
        let first = graph.run(&native, &vars, None).await.unwrap();
        assert!(graph
            .update(
                vec![avenger_chart::events::frame(&[text_edit("n", "2")])],
                Some(Duration::from_millis(0)),
                false,
                &native,
                &vars,
            )
            .await
            .unwrap());
        assert!(graph
            .tick(Duration::from_millis(1), &native, &vars)
            .await
            .unwrap());
        let result = graph.run_candidate(&native, &vars, None).await.unwrap();
        assert_eq!(result.batches[1], first[1]);
        assert!(graph
            .tick(Duration::from_millis(2), &native, &vars)
            .await
            .unwrap());
        assert!(graph.accept(&result));
        let unchanged = graph.run_candidate(&native, &vars, None).await.unwrap();
        assert!(!graph
            .tick(Duration::from_millis(2), &native, &vars)
            .await
            .unwrap());
        assert!(graph.accept(&unchanged));
    }
}

#[tokio::test]
async fn a_computed_sample_survives_live_handoff_and_is_shared_on_later_runs() {
    let (_root, p) = project().await;
    let text = "IMPORT MODULE avenger.controls.text_input;
        DECLARE b SELECTION;
        DECLARE delta STRING DEFAULT '1' WITH STREAM;
        DECLARE sample FLOAT64 DEFAULT 0.0;
        FROM one_row |> SELECT text_input(delta, &delta, id => 'delta') AS widget;
        SET sample = RAND() + CAST(delta AS INT64);
        SET b = x = sample;
        FROM one_row |> SELECT sample AS x |> WHERE b";
    let queries = outputs(&p, text).await.unwrap();
    let first = rows(&queries[1]).await;
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let live = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
    assert_eq!(first[0].column(0), live[1][0].column(0));
    let (baked, decoded) = round_trip(&graph).await;
    for g in [graph, baked, decoded] {
        g.update(
            vec![avenger_chart::events::frame(&[text_edit("delta", "2")])],
            None,
            false,
            &Map::new(),
            &Map::new(),
        )
        .await
        .unwrap();
        let pass = g
            .run_candidate(&Map::new(), &Map::new(), None)
            .await
            .unwrap();
        let avenger_selection::Condition::Set { values, .. } =
            &pass.selections()["b"][0].conditions[0]
        else {
            panic!()
        };
        assert_eq!(pass.batches[1][0].column(0), &values[0]);
    }
}

#[tokio::test]
async fn a_volatile_operand_runs_again_on_identical_inputs() {
    let (_root, p) = project().await;
    let text = "DECLARE b SELECTION;
        SET b = x > RAND();
        FROM one_row |> SELECT 1.0 AS x |> WHERE b";
    for graph in graphs(&p, text).await {
        let mut samples = std::collections::HashSet::new();
        for _ in 0..3 {
            let run = graph
                .run_candidate(&Map::new(), &Map::new(), None)
                .await
                .unwrap();
            samples.insert(run.selections()["b"][0].fingerprint());
            assert!(graph.accept(&run));
        }
        assert!(samples.len() > 1);
    }
}

#[tokio::test]
async fn a_widget_and_two_style_readers_need_only_a_writer_in_the_page() {
    let (_root, p) = project().await;
    let text = "IMPORT MODULE avenger.controls.text_input;
        DECLARE b SELECTION OPTIONS (resolution='union');
        DECLARE n STRING DEFAULT '1' WITH STREAM;
        FROM one_row |> SELECT text_input(n, &n, id => 'n') AS control;
        FROM UNNEST([1,2,3]) AS x |> AGGREGATE mark_symbol(x => x,y => x,opacity => IF(b,value(1.0),value(0.1))) AS chart;
        FROM UNNEST([1,2]) AS x |> AGGREGATE mark_symbol(x => x,y => x,opacity => IF(b,value(1.0),value(0.2))) AS chart;
        SET b = x = CAST(n AS INT64) OPTIONS (id='pick')";
    let queries = outputs(&p, text).await.unwrap();
    let names: Vec<_> = queries.iter().map(|q| Some(q.shared_names())).collect();
    assert_eq!(crate::connected_queries(&names, 1), [0, 1, 2]);
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    let baked = graph.bake(&session.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert_eq!(encoded.plans, 1);
    assert!(encoded.has_writers);
    let output = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("restyle.graph"), encoded.bytes).unwrap();
}

#[tokio::test]
async fn crossfilter_distinguishes_clearing_from_an_empty_range() {
    let (_root, p) = project().await;
    // A through D in row order. Inspect the input to each histogram.
    let head = "IMPORT MODULE avenger.controls.text_input;
        DECLARE picked SELECTION OPTIONS (resolution='intersect');
        DECLARE step_text STRING DEFAULT '0' WITH STREAM;
        DECLARE step_no INT64;
        DECLARE upper_mass INT64;
        DECLARE on_mass BOOL;
        DECLARE on_fin BOOL;
        SET step_no = CAST(step_text AS INT64);
        CREATE VIEW birds AS (
            FROM UNNEST([1,2,3,4]) AS i
            |> SELECT i, IF(i <= 2,4000,5000) AS grams, IF(i IN (1,3),200,215) AS mm);
        FROM one_row |> SELECT text_input(step_text, &step_text, id => 'step') AS control;
";
    let script = "
        SET picked = IF(step_no IN (0,2), grams BETWEEN 3500 AND 4500 - step_no * 600, NULL) OPTIONS (id='mass');
        SET picked = IF(step_no < 3, mm BETWEEN 190 AND 205, NULL) OPTIONS (id='fin');
";
    let nested = "
        SET upper_mass = CAST(IF(step_no = 4, 'bad', '4500') AS INT64) - step_no * 600;
        SET on_mass = step_no IN (0,2);
        SET on_fin = step_no < 3;
        CREATE COMPONENT histogram(INOUT target SELECTION, value_in INT64 COLUMN, low INT64 NOT AGGREGATE,
            high INT64 NOT AGGREGATE, active BOOL NOT AGGREGATE) BEGIN
            SET target = IF(active,value_in BETWEEN low AND high,NULL) OPTIONS (id='range');
            FROM GROUP ROWS |> AGGREGATE mark_bar(x=>value_in,y=>COUNT(*)) AS chart;
        END;
        CREATE COMPONENT panel(INOUT sel SELECTION, v INT64 COLUMN, lo INT64 NOT AGGREGATE,
            hi INT64 NOT AGGREGATE, enabled BOOL NOT AGGREGATE) BEGIN
            FROM GROUP ROWS |> AGGREGATE histogram(&sel,v,lo,hi,enabled,id=>'inner') AS chart;
        END;
        FROM birds |> AGGREGATE panel(&picked,grams,3500,upper_mass,on_mass,id=>'mass') AS chart;
        FROM birds |> AGGREGATE panel(&picked,mm,190,205,on_fin,id=>'fin') AS chart;
";
    let readers = "
        FROM birds |> WHERE selected(picked, exclude => 'mass') |> SELECT i |> ORDER BY i;
        FROM birds |> WHERE selected(picked, exclude => 'fin') |> SELECT i |> ORDER BY i;
        FROM birds |> WHERE picked |> SELECT i |> ORDER BY i";
    let all: &[i64] = &[1, 2, 3, 4];
    let generated = nested.replace(" OPTIONS (id='range')", "");
    for sql in [script, nested, generated.as_str()] {
        for graph in graphs(&p, &format!("{head}{sql}{readers}")).await {
            for (step, expected) in [
                [&[1, 3][..], &[1, 2][..], &[1][..]],
                [&[1, 3], all, &[1, 3]],
                [&[1, 3], &[], &[]],
                [all, all, all],
            ]
            .iter()
            .enumerate()
            {
                graph
                    .update(
                        vec![avenger_chart::events::frame(&[text_edit(
                            "step",
                            &step.to_string(),
                        )])],
                        None,
                        false,
                        &Map::new(),
                        &Map::new(),
                    )
                    .await
                    .unwrap();
                let rows = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
                assert_eq!(
                    rows[rows.len() - 3..]
                        .iter()
                        .map(|b| result_ids(b))
                        .collect::<Vec<_>>(),
                    expected,
                    "step {step}"
                );
            }
        }
    }
    // A failed change must leave both accepted clauses on a paged detail
    // table. The next valid change clears only the mass filter.
    let queries = outputs(&p, &format!("{head}{nested}{readers}"))
        .await
        .unwrap();
    let (graph, pages) = ChartQuery::window_graph(&queries, 3).unwrap();
    for (step, want) in [(0, &[1][..]), (4, &[1]), (1, &[1, 3])] {
        let updated = graph
            .update(
                vec![avenger_chart::events::frame(&[text_edit(
                    "step",
                    &step.to_string(),
                )])],
                None,
                false,
                &Map::new(),
                &Map::new(),
            )
            .await;
        let run = match updated {
            Ok(_) => graph.run(&Map::new(), &Map::new(), None).await,
            Err(err) => Err(err),
        };
        assert_eq!(run.is_err(), step == 4);
        let detail = pages[2]
            .frame(&graph)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(result_ids(&detail), want);
    }
}

#[tokio::test]
async fn writer_only_hosts_link_to_their_readers_in_either_order() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("avenger.toml"), "").unwrap();
    std::fs::create_dir(root.path().join("modules")).unwrap();
    std::fs::write(
        root.path().join("modules/filters.av.sql"),
        "MODULE filters;
         CREATE PUBLIC COMPONENT cutoff(INOUT sel SELECTION, v ANY TYPE COLUMN) BEGIN
           SET sel = v >= 2;
           FROM GROUP ROWS |> AGGREGATE mark_bar(x => v, y => COUNT(*)) AS chart;
         END;",
    )
    .unwrap();
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let p = LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap();
    let host = "FROM UNNEST([1,2,3]) AS x |> AGGREGATE a.cutoff(&picked,x,id=>'mass') AS chart;";
    let reader = "FROM UNNEST([1,2,3]) AS x |> WHERE picked |> ORDER BY x;";
    for (first, second, detail) in [(host, reader, 1), (reader, host, 0)] {
        let sql = format!(
            "IMPORT MODULE filters AS a; IMPORT MODULE filters AS b;
            DECLARE picked SELECTION; DECLARE other SELECTION;
            {first}{second}
            FROM UNNEST([1.0,2.0]) AS y |> AGGREGATE b.cutoff(&other,y,id=>'mass2') AS chart;"
        );
        let queries = outputs(&p, &sql).await.unwrap();
        let names: Vec<_> = queries.iter().map(|q| Some(q.shared_names())).collect();
        for at in 0..2 {
            assert_eq!(crate::connected_queries(&names, at), [0, 1], "{names:?}");
        }
        assert!(queries[1 - detail].has_selection_writers());
        assert_eq!(result_ids(&rows(&queries[detail]).await), [2, 3]);
        let live = ChartQuery::chart_graph_of(&queries[..2]).unwrap();
        let (baked, decoded) = round_trip(&live).await;
        for graph in [live, baked, decoded] {
            let outputs = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
            assert_eq!(result_ids(&outputs[detail]), [2, 3]);
        }
    }
}

async fn filters_project() -> LoadedProject {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/selection-set");
    let files = ProjectFiles::open(FileSource::directory(root).unwrap())
        .await
        .unwrap();
    LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap()
}

const RANGE_HOST: &str = "IMPORT MODULE filters.*;
    DECLARE picked SELECTION OPTIONS (resolution='intersect');
    FROM birds |> AGGREGATE mark_symbol(x=>grams,y=>bird,
        tools=>[range_brush(&picked,grams,id=>'mass')]) AS chart;";

#[tokio::test]
async fn cancelling_a_preview_restores_the_last_committed_range() {
    use avenger_chart::events::{frame, Event};
    let p = filters_project().await;
    let sql = format!(
        "{RANGE_HOST}
        FROM birds |> AGGREGATE mark_symbol(x=>mm,y=>bird,
            tools=>[range_brush(&picked,mm,id=>'fin')]) AS chart;
        FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird"
    );
    let a = p.analyzed_chart(PATH, &sql).await.unwrap();
    assert!(!a.script.analysis.event_reads.is_empty());
    let all: &[i64] = &[1, 2, 3, 4];
    for graph in graphs(&p, &sql).await {
        assert!(graph.reads_events());
        graph.run(&Map::new(), &Map::new(), None).await.unwrap();
        for (seq, (ty, owner, x, want)) in [
            ("mouse_down", "mass", 3500., all),
            ("cursor_moved", "mass", 3600., &[1][..]),
            ("mouse_cancel", "mass", 3500., all),
            ("mouse_down", "mass", 4400., all),
            ("cursor_moved", "mass", 3900., &[2]),
            ("mouse_up", "mass", 3300., &[1, 2]),
            ("mouse_down", "fin", 200., &[1, 2]),
            ("mouse_up", "fin", 205., &[1]),
            ("mouse_down", "mass", 5000., &[1]),
            ("cursor_moved", "mass", 4800., &[]),
            ("mouse_cancel", "mass", 5000., &[1]),
            ("double_click", "mass", 4000., &[1, 3]),
            ("double_click", "fin", 200., all),
        ]
        .into_iter()
        .enumerate()
        {
            let event = Event {
                ty: ty.into(),
                ts: seq as i64 * 16667,
                button: Some("left".into()),
                px: Some(if owner == "mass" { (x - 3000.) / 5. } else { x }),
                py: Some(50.),
                plot_marks: vec![Some(format!("{owner}.probe"))],
                inverted_texts: vec![Some(x.to_string()), Some("1".into())],
                ..Default::default()
            };
            graph
                .update(
                    vec![frame(&[event])],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            let rows = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
            assert_eq!(result_ids(&rows[2]), want, "{seq} {ty}");
        }
        assert!(graph.fallbacks().is_empty(), "{:?}", graph.fallbacks());
    }
}

#[tokio::test]
async fn reload_ends_a_brush_drag_and_keeps_its_visible_range() {
    use avenger_chart::events::{frame, types, Event};
    let p = filters_project().await;
    let sql = format!("{RANGE_HOST} FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird");
    let build = || async { ChartQuery::chart_graph_of(&outputs(&p, &sql).await.unwrap()).unwrap() };
    let pointer = |ty: &str, x: f64| Event {
        ty: ty.into(),
        button: Some("left".into()),
        px: Some((x - 3000.) / 5.),
        py: Some(50.),
        plot_marks: vec![Some("mass.probe".into())],
        inverted_texts: vec![Some(x.to_string()), Some("1".into())],
        ..Default::default()
    };
    let old = build().await;
    old.run(&Map::new(), &Map::new(), None).await.unwrap();
    let mut over = pointer(types::CURSOR_MOVED, 3900.);
    over.mark_id = Some("mass.edge".into());
    old.update(
        vec![frame(&[pointer(types::MOUSE_DOWN, 4400.), over])],
        None,
        false,
        &Map::new(),
        &Map::new(),
    )
    .await
    .unwrap();
    let rows = old.run(&Map::new(), &Map::new(), None).await.unwrap();
    assert_eq!(result_ids(&rows[1]), [2]);

    let check = |graph: &ChartGraph, active: bool| {
        let values = graph.scheduled_values();
        assert_eq!(values["mass.hovered"], ScalarValue::from(active));
        let ScalarValue::Struct(state) = &values["mass.brush"] else {
            panic!("missing brush")
        };
        let held = state.column_by_name("held").unwrap();
        assert_eq!(
            ScalarValue::try_from_array(held, 0).unwrap(),
            ScalarValue::from(active)
        );
    };
    check(&old, true);
    let next = build().await;
    next.set_scheduled(&old.scheduled().await).await;
    next.restore_writers(&old.writer_snapshot());
    let reload = Event {
        ty: types::RELOAD.into(),
        ..Default::default()
    };
    for event in [reload, pointer(types::MOUSE_UP, 3300.)] {
        next.update(vec![frame(&[event])], None, false, &Map::new(), &Map::new())
            .await
            .unwrap();
        let rows = next.run(&Map::new(), &Map::new(), None).await.unwrap();
        assert_eq!(result_ids(&rows[1]), [2]);
        check(&next, false);
    }
}

#[tokio::test]
#[ignore = "generate the range tool fixtures for avenger-query-graph's brush_trace"]
async fn bake_range_trace() {
    let p = filters_project().await;
    let state = avenger_sql::bake::baked_session().unwrap().state();
    let output = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    let sql = format!("{RANGE_HOST} FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird");
    let queries = outputs(&p, &sql).await.unwrap();
    let panels = outputs(&p, FACETED).await.unwrap();
    let (graph, _) = ChartQuery::window_graph(&panels[1..], 2).unwrap();
    let encoded = graph.bake(&state).await.unwrap().encode().await.unwrap();
    std::fs::write(output.join("panel-reader.graph"), encoded.bytes).unwrap();
    for (name, index, count) in [("producer", 1, 0), ("host", 0, 1), ("reader", 1, 1)] {
        let (graph, _) = ChartQuery::window_graph(&queries[index..=index], count).unwrap();
        let encoded = graph.bake(&state).await.unwrap().encode().await.unwrap();
        std::fs::write(output.join(format!("range-{name}.graph")), encoded.bytes).unwrap();
    }
}

#[tokio::test]
async fn a_computed_picker_argument_reports_the_column_error_before_planning_events() {
    let p = filters_project().await;
    let sql = "IMPORT MODULE filters.*; DECLARE picked SELECTION;
        FROM birds |> AGGREGATE category_picker(&picked, LOWER(species)) AS chart";
    let chart = p.analyzed_chart(PATH, sql).await.unwrap();
    let errors = script_errors(sql, chart.script.diagnostics())
        .unwrap_err()
        .to_string();
    assert!(errors.contains("needs a named column"), "{errors}");
    assert!(!errors.contains("Unrecognized name: keys"), "{errors}");
}

#[tokio::test]
async fn category_toggles_use_the_local_bar_key_and_keep_the_other_instance() {
    use avenger_chart::events::{frame, Event};
    let p = filters_project().await;
    let sql = format!(
        "{}; FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird",
        include_str!("../../../examples/selection-set/charts/categories.av.sql")
    );
    for graph in graphs(&p, &sql).await {
        let vars = Map::new();
        let input = Map::new();
        graph.run(&input, &vars, None).await.unwrap();
        for (i, (owner, key, want)) in [
            ("species", "Adelie", &[1, 2][..]),
            ("island", "Dream", &[2]),
            ("species", "Gentoo", &[2, 4]),
            ("species", "Adelie", &[4]),
            ("island", "Dream", &[3, 4]),
            ("species", "Gentoo", &[1, 2, 3, 4]),
        ]
        .into_iter()
        .enumerate()
        {
            let mark = format!("{owner}.bars");
            let click = Event {
                ts: i as i64 * 16667,
                ty: "click".into(),
                button: Some("left".into()),
                mark_id: Some(mark.clone()),
                instance: Some(0),
                plot_marks: vec![Some(mark)],
                key_texts: vec![Some(key.into())],
                ..Default::default()
            };
            assert!(graph
                .update(
                    vec![frame(&[click])],
                    None,
                    false,
                    &Default::default(),
                    &Default::default()
                )
                .await
                .unwrap());
            let result = graph.run(&input, &vars, None).await.unwrap();
            assert_eq!(result_ids(&result[3]), want, "{owner} {key}");
        }
    }
}

const FACETED: &str = "IMPORT MODULE filters.*;
    DECLARE picked SELECTION OPTIONS (resolution = 'intersect');
    FROM birds |> WHERE selected(picked, exclude_partition => 'mass')
    |> AGGREGATE mark_symbol(x=>x(grams, scale=>scale(domain=>[3000,5500])), y=>bird,
        tools=>[range_brush(&picked,grams,id=>'mass')]) AS chart GROUP BY island
    |> AGGREGATE facet_wrap(chart,island) AS chart;
    FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird;
    FROM birds |> WHERE selected(picked,exclude_partition=>'mass') |> SELECT bird |> ORDER BY bird";

#[tokio::test]
async fn panel_keys_are_stable_and_order_the_combined_rows_before_limit() {
    let p = filters_project().await;
    let sql = "IMPORT MODULE filters.*;
        DECLARE picked SELECTION;
        FROM birds |> SELECT bird, grams, MOD(bird, 3) AS panel
        |> AGGREGATE mark_symbol(x=>grams, y=>bird,
            tools=>[range_brush(&picked,grams,id=>'mass')]) AS chart GROUP BY panel DESC
        |> LIMIT 2 |> SELECT panel";
    assert_eq!(ids(&p, sql).await, [2, 1]);
    let volatile = sql.replace("MOD(bird, 3)", "RAND()");
    let err = outputs(&p, &volatile)
        .await
        .expect_err("volatile panel key");
    assert!(err.to_string().contains("stable relation"), "{err}");
}

#[tokio::test]
async fn grouped_range_tools_keep_their_siblings_on_live_and_decoded_graphs() {
    use avenger_chart::events::{frame, Event};
    use datafusion::arrow::array::StringViewArray;
    let p = filters_project().await;
    let nested = "IMPORT MODULE filters.*;
        DECLARE picked SELECTION OPTIONS (resolution = 'intersect');
        CREATE COMPONENT plot_range(INOUT sel SELECTION, xval FLOAT64 COLUMN)
        OPTIONS (focusable = TRUE)
        BEGIN
            FROM GROUP ROWS |> AGGREGATE mark_symbol(x=>xval,y=>xval,
                tools=>[range_brush(&sel,xval,id=>'brush')]) AS chart;
        END;
        FROM birds |> WHERE selected(picked,exclude_partition=>'mass')
        |> AGGREGATE plot_range(&picked,grams,id=>'mass') AS chart GROUP BY island
        |> AGGREGATE facet_wrap(chart,island) AS chart;
        FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird;
        FROM birds |> WHERE selected(picked,exclude_partition=>'mass.brush') |> SELECT bird |> ORDER BY bird";
    for (script, probe) in [(FACETED, "mass.probe"), (nested, "mass.brush.probe")] {
        for graph in graphs(&p, script).await {
            let first = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
            let all = &[1, 2, 3, 4][..];
            assert_eq!(result_ids(&first[1]), all);
            for (seq, (island, ty, x, detail, panels)) in [
                ("Biscoe", "mouse_down", 3300, all, all),
                ("Biscoe", "mouse_up", 4200, &[1, 2], &[1, 2, 3]),
                ("Dream", "mouse_down", 3800, &[1, 2], &[1, 2, 3]),
                ("Dream", "mouse_up", 5100, &[2], &[2, 3]),
                ("Biscoe", "double_click", 4000, &[2], &[2, 3]),
                ("Biscoe", "double_click", 4000, &[2, 3, 4], &[2, 3, 4]),
                ("Dream", "double_click", 4000, all, all),
            ]
            .into_iter()
            .enumerate()
            {
                let panel = |name: &str| {
                    avenger_chart::resolve::Identity::given(
                        "",
                        Map::from([(
                            "island".into(),
                            Arc::new(StringViewArray::from(vec![name]))
                                as datafusion::arrow::array::ArrayRef,
                        )]),
                    )
                    .panel_key()
                };
                // Only Dream receives the first double-click, over Biscoe.
                let tool_recipients = ["Biscoe", "Dream"]
                    .into_iter()
                    .filter(|name| seq != 4 || *name != "Biscoe")
                    .map(|name| {
                        avenger_chart::events::tool_key(
                            probe.strip_suffix(".probe").unwrap(),
                            Some(&panel(name)),
                        )
                    })
                    .collect();
                graph
                    .update(
                        vec![frame(&[Event {
                            ty: ty.into(),
                            ts: seq as i64 * 16667,
                            button: Some("left".into()),
                            tool_recipients: Some(tool_recipients),
                            panel: Some(panel(island)),
                            px: Some(f64::from(x - 3000) / 5.),
                            py: Some(10.),
                            plot_marks: vec![Some(probe.into())],
                            inverted_texts: vec![Some(x.to_string()), Some("1".into())],
                            ..Default::default()
                        }])],
                        None,
                        false,
                        &Default::default(),
                        &Default::default(),
                    )
                    .await
                    .unwrap();
                let rows = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
                assert_eq!(result_ids(&rows[1]), detail, "detail {seq}");
                assert_eq!(result_ids(&rows[2]), panels, "panels {seq}");
            }
        }
    }
}

/// Measure a fixed pointer trace without a renderer. The detail query has
/// no panel column, so any implicit equality filter on that column is a bug.
#[tokio::test]
#[ignore = "release measurements for grouped brushes"]
async fn grouped_range_cost() {
    use avenger_chart::events::{frame, Event};
    use datafusion::arrow::array::Int64Array;
    use std::time::Instant;
    let p = filters_project().await;
    for n in [1, 10, 100] {
        let panels = (1..=n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let sql=format!("IMPORT MODULE filters.*;
            DECLARE picked SELECTION;
            FROM UNNEST([{panels}]) AS island CROSS JOIN UNNEST([2.0,5.0,8.0]) AS grams
            |> WHERE selected(picked,exclude_partition=>'mass')
            |> AGGREGATE mark_symbol(x=>grams,y=>grams,tools=>[range_brush(&picked,grams,id=>'mass')]) AS chart GROUP BY island
            |> AGGREGATE facet_wrap(chart,island) AS chart;
            FROM UNNEST([2.0,5.0,8.0]) AS grams |> WHERE picked |> SELECT CAST(grams AS INT64) AS bird |> ORDER BY bird");
        let key = |i: i64| {
            avenger_chart::resolve::Identity::given(
                "",
                Map::from([(
                    "island".to_string(),
                    Arc::new(Int64Array::from(vec![i])) as datafusion::arrow::array::ArrayRef,
                )]),
            )
            .panel_key()
        };
        let start = Instant::now();
        let queries = outputs(&p, &sql).await.unwrap();
        let ready = start.elapsed();
        for (dense, reader) in [(false, false), (false, true), (true, true)] {
            let start = Instant::now();
            let (graph, _) = ChartQuery::window_graph(&queries[1..], usize::from(reader)).unwrap();
            graph.run(&Map::new(), &Map::new(), None).await.unwrap();
            let cold = start.elapsed();
            let mut times = Vec::new();
            for i in 0..=40 {
                let x = if i == 0 { 1. } else { 3. + (i as f64) * 0.15 };
                let events = (1..=if dense { n } else { 1 })
                    .map(|index| Event {
                        ty: if i == 0 {
                            "mouse_down"
                        } else if i == 40 {
                            "mouse_up"
                        } else {
                            "cursor_moved"
                        }
                        .into(),
                        ts: i * 16667,
                        button: Some("left".into()),
                        panel: Some(key(index)),
                        px: Some(10. * x),
                        py: Some(10.),
                        plot_marks: vec![Some("mass.probe".into())],
                        inverted_texts: vec![Some(x.to_string()), Some("1".into())],
                        ..Default::default()
                    })
                    .collect::<Vec<_>>();
                let start = Instant::now();
                graph
                    .update(
                        vec![frame(&events)],
                        None,
                        false,
                        &Default::default(),
                        &Default::default(),
                    )
                    .await
                    .unwrap();
                let rows = graph.run(&Map::new(), &Map::new(), None).await.unwrap();
                if i > 0 {
                    times.push(start.elapsed());
                }
                if reader {
                    let want = [2i64, 5, 8]
                        .into_iter()
                        .filter(|&v| i == 0 || v as f64 <= x)
                        .collect::<Vec<_>>();
                    assert_eq!(result_ids(&rows[0]), want);
                }
            }
            times.sort();
            eprintln!("panels={n} dense={dense} reader={reader} binding={ready:?} cold={cold:?} median={:?} p95={:?} fallbacks={}",times[19],times[37],graph.fallbacks().len());
        }
        let timers = outputs(&p, &counters(&panels)).await.unwrap();
        let graph = ChartQuery::chart_graph_of(&timers).unwrap();
        let mut ticks = Vec::new();
        for i in 0..=40 {
            let start = Instant::now();
            graph
                .tick(Duration::from_millis(i * 16), &Map::new(), &Map::new())
                .await
                .unwrap();
            if i > 0 {
                ticks.push(start.elapsed());
            }
        }
        ticks.sort();
        assert_eq!(graph.scheduled().await.rows.len(), n as usize);
        eprintln!(
            "panels={n} all timers due median={:?} p95={:?}",
            ticks[19], ticks[37]
        );
    }
}

#[tokio::test]
async fn grouped_interval_counters_keep_one_state_per_key() {
    let (_, p) = project().await;
    for (initial, next) in [
        (
            "INTERVAL 1 DAY, INTERVAL 2 DAY",
            "INTERVAL 2 DAY, INTERVAL 24 HOUR",
        ),
        (
            "INTERVAL 1 YEAR, INTERVAL 3 MONTH",
            "INTERVAL 3 MONTH, INTERVAL 12 MONTH",
        ),
    ] {
        let source = counters(initial);
        let reordered = counters(next);
        for graph in graphs(&p, &source).await {
            graph.run(&Map::new(), &Map::new(), None).await.unwrap();
            graph
                .tick(Duration::from_millis(1), &Map::new(), &Map::new())
                .await
                .unwrap();
            let original = graph.scheduled().await;
            assert_eq!(original.rows.len(), 2);
            let next = outputs(&p, &reordered).await.unwrap();
            let reloaded = ChartQuery::chart_graph_of(&next).unwrap();
            reloaded.set_scheduled(&original).await;
            reloaded
                .tick(Duration::from_millis(2), &Map::new(), &Map::new())
                .await
                .unwrap();
            let current = reloaded.scheduled().await;
            assert_eq!(current.rows.len(), 2);
            for (name, table) in current.rows {
                let before = original
                    .rows
                    .get(&name)
                    .expect("same duration after reload");
                assert_eq!(result_ids(&table.held), [result_ids(&before.held)[0] + 1]);
            }
        }
    }
}

#[tokio::test]
async fn grouped_counters_restore_only_surviving_panels_on_reload() {
    let (_, p) = project().await;
    let [live, _, decoded] = graphs(&p, &counters("1,2")).await;
    for g in [&live, &decoded] {
        g.run(&Map::new(), &Map::new(), None).await.unwrap();
        for i in 1..=2 {
            g.tick(Duration::from_millis(i), &Map::new(), &Map::new())
                .await
                .unwrap();
        }
        let old = g.scheduled().await;
        assert_eq!(old.rows.len(), 2);
        let next = outputs(&p, &counters("3,2")).await.unwrap();
        let reloaded = ChartQuery::chart_graph_of(&next).unwrap();
        reloaded.set_scheduled(&old).await;
        reloaded
            .tick(Duration::from_millis(3), &Map::new(), &Map::new())
            .await
            .unwrap();
        let now = reloaded.scheduled().await;
        assert_eq!(now.rows.len(), 2);
        assert_eq!(
            now.rows
                .keys()
                .filter(|name| old.rows.contains_key(*name))
                .count(),
            1
        );
        for (name, table) in now.rows {
            let prior = old
                .rows
                .get(&name)
                .map_or(0, |prev| result_ids(&prev.held)[0]);
            assert_eq!(result_ids(&table.held), [prior + 1]);
        }
    }
}

#[tokio::test]
async fn grouped_ranges_distinguish_parents_nulls_and_global_replacement() {
    use avenger_chart::events::{frame, Event};
    use datafusion::arrow::array::{ArrayRef, Int64Array};
    let p = filters_project().await;
    let source = "FROM UNNEST([3,2,1]) AS i CROSS JOIN UNNEST([2.0,5.0,8.0]) AS grams
        |> SELECT i, grams, IF(i=3,2,1) AS region, IF(i=2,CAST(NULL AS INT64),1) AS island";
    let by_partition = "selected(picked,exclude_partition=>['mass.range'])";
    for (resolution, panels, detail) in [
        ("intersect", vec![15, 18, 22, 25, 35], vec![5, 5, 5]),
        (
            "union",
            vec![15, 18, 22, 25, 32, 35, 38],
            vec![2, 2, 2, 5, 5, 5, 8, 8, 8],
        ),
        (
            "global",
            vec![15, 18, 22, 25, 28, 35, 38],
            vec![5, 5, 5, 8, 8, 8],
        ),
    ] {
        let sql=format!("IMPORT MODULE filters.*;
            DECLARE picked SELECTION OPTIONS (resolution='{resolution}');
            {source} |> WHERE {by_partition}
            |> AGGREGATE mark_symbol(x=>grams,y=>grams,tools=>[range_brush(&picked,grams,id=>'mass')]) AS chart GROUP BY region,island
            |> AGGREGATE facet_column(chart,island) AS chart GROUP BY region
            |> AGGREGATE facet_row(chart,region) AS chart;
            {source} |> WHERE {by_partition} |> SELECT 10*i + CAST(grams AS INT64) AS bird |> ORDER BY bird;
            {source} |> SELECT grams |> WHERE picked |> SELECT CAST(grams AS INT64) AS bird |> ORDER BY bird;
            {source} |> WHERE selected(picked,exclude=>'mass') |> SELECT i");
        for graph in graphs(&p, &sql).await {
            let run = || async { graph.run(&Map::new(), &Map::new(), None).await.unwrap() };
            run().await;
            for (seq, (island, ty, x)) in [
                (Some(1), "mouse_down", 0),
                (Some(1), "mouse_up", 6),
                (None, "mouse_down", 4),
                (None, "mouse_up", 10),
                (Some(1), "double_click", 4),
                (None, "double_click", 4),
            ]
            .into_iter()
            .enumerate()
            {
                let col = |v: Option<i64>| Arc::new(Int64Array::from(vec![v])) as ArrayRef;
                let key = avenger_chart::resolve::Identity::given(
                    "",
                    Map::from([
                        ("region".into(), col(Some(1))),
                        ("island".into(), col(island)),
                    ]),
                )
                .panel_key();
                graph
                    .update(
                        vec![frame(&[Event {
                            ty: ty.into(),
                            ts: seq as i64 * 16667,
                            button: Some("left".into()),
                            panel: Some(key),
                            px: Some(10. * f64::from(x)),
                            py: Some(10.),
                            plot_marks: vec![Some("mass.probe".into())],
                            inverted_texts: vec![Some(x.to_string()), Some("1".into())],
                            ..Default::default()
                        }])],
                        None,
                        false,
                        &Default::default(),
                        &Default::default(),
                    )
                    .await
                    .unwrap();
                let rows = run().await;
                assert_eq!(result_ids(&rows[3]).len(), 9);
                match seq {
                    3 => {
                        assert_eq!(result_ids(&rows[1]), panels, "{resolution}");
                        assert_eq!(result_ids(&rows[2]), detail);
                    }
                    4 => {
                        assert_eq!(result_ids(&rows[1]), [15, 18, 22, 25, 28, 35, 38]);
                        assert_eq!(result_ids(&rows[2]), [5, 5, 5, 8, 8, 8]);
                    }
                    5 => {
                        assert_eq!(result_ids(&rows[1]).len(), 9);
                        assert_eq!(result_ids(&rows[2]).len(), 9);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn counters(keys: &str) -> String {
    format!("CREATE COMPONENT counter(v INT64)
        BEGIN
          CREATE TABLE counts (n INT64) OPTIONS (every = 'frame') AS (
             FROM avenger.previous.counts |> AGGREGATE IFNULL(MAX(n),0) + 1 AS n
          );
          FROM GROUP ROWS CROSS JOIN counts |> AGGREGATE mark_text(x => v, text => CAST(n AS STRING)) AS chart;
        END;
        FROM UNNEST([{keys}]) AS island CROSS JOIN UNNEST([2,5,8]) AS x
        |> AGGREGATE counter(x,id=>'t') AS chart GROUP BY island
        |> AGGREGATE facet_wrap(chart,island) AS chart")
}

#[tokio::test]
async fn input_state_survives_a_rejected_writer_candidate() {
    let (_root, p) = project().await;
    let text="DECLARE native SELECTION;
        DECLARE b SELECTION;
        DECLARE cutoff, runs INT64 DEFAULT 0;
        SET (cutoff,runs)=((FROM UNNEST([1,2,3]) AS v |> WHERE native |> AGGREGATE MAX(v)),avenger.previous.runs+1);
        SET b = x >= cutoff OPTIONS (id='cutoff');
        FROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x |> ORDER BY x";
    for graph in graphs(&p, text).await {
        let empty = Map::new();
        let first = graph
            .run_candidate(&Map::new(), &empty, None)
            .await
            .unwrap();
        assert!(graph.accept(&first));
        assert_eq!(result_ids(&first.batches[0]), [3]);
        let inputs = Map::from([("native".to_owned(), vec![brush("plot", "v", 2)])]);
        graph.advance(None, true, &inputs, &empty).await.unwrap();
        let stale = graph.run_candidate(&inputs, &empty, None).await.unwrap();
        graph.invalidate();
        assert!(!graph.accept(&stale));
        let current = graph.run_candidate(&inputs, &empty, None).await.unwrap();
        assert!(graph.accept(&current));
        assert_eq!(result_ids(&current.batches[0]), [2, 3]);
        assert_eq!(graph.scheduled_values()["runs"], ScalarValue::from(2_i64));
    }
}

#[tokio::test]
async fn widget_filters_keep_values_and_skip_only_the_disabled_writer() {
    let (_root, p) = project().await;
    let example = include_str!("../../../examples/selection-set/reports/filters.av.qmd");
    let cells = example
        .split("```{avenger-sql}")
        .skip(1)
        .map(|s| s.split("```").next().unwrap())
        .collect::<Vec<_>>();
    let text = format!(
        "{}; {} ; FROM cars |> WHERE filters |> SELECT CAST(price AS INT64) AS id |> ORDER BY id",
        cells[0].trim().trim_end_matches(';'),
        cells[1]
    );
    for (index, graph) in graphs(&p, &text).await.into_iter().enumerate() {
        let vars = Map::new();
        use avenger_chart::events::{frame, Event};
        graph.run(&Map::new(), &vars, None).await.unwrap();
        // Price spans 10 to 100. Each PageUp advances the low end by 9.
        // Choices are ordered Europe, Japan, USA.
        for (gates, price_keys, keys, expected, owners) in [
            (
                vec!["price_gate", "origin_gate"],
                vec![],
                vec![],
                vec![10, 40, 100],
                vec![],
            ),
            (
                vec!["origin_gate"],
                vec!["PageUp"],
                vec!["ArrowLeft", "Space"],
                vec![40, 100],
                vec!["price_filter"],
            ),
            (
                vec!["origin_gate"],
                vec![],
                vec!["Space", "ArrowLeft", "Space"],
                vec![40],
                vec!["price_filter", "origin_filter"],
            ),
            (
                vec!["price_gate"],
                vec![],
                vec!["Space"],
                vec![],
                vec!["origin_filter"],
            ),
            (
                vec!["origin_gate"],
                vec!["PageUp"; 4],
                vec![],
                vec![10, 40, 100],
                vec![],
            ),
            (
                vec!["price_gate"],
                vec![],
                vec![],
                vec![100],
                vec!["price_filter"],
            ),
            (
                vec![],
                vec!["Home"],
                vec![],
                vec![10, 40, 100],
                vec!["price_filter"],
            ),
        ] {
            let mut events = gates
                .into_iter()
                .flat_map(|gate| {
                    ["mouse_down", "mouse_up", "click"].map(|ty| Event {
                        ty: ty.into(),
                        button: Some("left".into()),
                        mark_id: Some(format!("{gate}.row")),
                        ..Default::default()
                    })
                })
                .collect::<Vec<_>>();
            for (control, key) in price_keys
                .into_iter()
                .map(|key| ("range_slider_1", key))
                .chain(keys.into_iter().map(|key| ("checkboxes_1", key)))
            {
                let event = |ty: &str| Event {
                    ty: ty.into(),
                    focused: Some(control.into()),
                    key: Some(key.into()),
                    ..Default::default()
                };
                events.extend([event("key_press"), event("key_release")]);
            }
            graph
                .update(vec![frame(&events)], None, false, &Map::new(), &vars)
                .await
                .unwrap();
            let run = graph.run_candidate(&Map::new(), &vars, None).await.unwrap();
            assert_eq!(
                result_ids(&run.batches[2]),
                expected,
                "graph {index} with {vars:?} and {:?}",
                run.selections()
            );
            let mut actual = run
                .selections()
                .get("filters")
                .into_iter()
                .flatten()
                .map(|c| c.owner.as_str())
                .collect::<Vec<_>>();
            actual.sort();
            let mut owners = owners;
            owners.sort();
            assert_eq!(actual, owners);
            assert!(graph.accept(&run));
        }
    }
}

#[tokio::test]
async fn widget_filters_in_global_mode_leave_independent_controls_alone() {
    let (_root, p) = project().await;
    let text="IMPORT MODULE avenger.controls.text_input; IMPORT MODULE avenger.controls.checkbox;
    DECLARE minimum STRING DEFAULT '500' WITH STREAM;
    DECLARE enabled BOOL DEFAULT TRUE WITH STREAM;
    DECLARE unrelated STRING DEFAULT '1' WITH STREAM;
    DECLARE picked SELECTION OPTIONS (resolution = 'global');
    FROM one_row |> SELECT layout(text_input(minimum, &minimum, id => 'min'),checkbox(enabled, &enabled, id => 'en'),text_input(unrelated, &unrelated, id => 'other')) AS controls;
    SET picked = IF(enabled, x >= CAST(minimum AS INT64), NULL) OPTIONS (id = 'cutoff');
    FROM UNNEST([400,500,600]) AS x |> WHERE picked |> SELECT x,unrelated |> ORDER BY x";
    for graph in graphs(&p, text).await {
        let native = Map::from([("picked".to_string(), vec![brush("native", "x", 400)])]);
        let (empty, vars) = (Map::new(), Map::new());
        for (input, minimum, other, winner, expected) in [
            (&empty, 500, 1, "cutoff", vec![500, 600]),
            (&native, 500, 1, "native", vec![400]),
            (&native, 500, 2, "native", vec![400]),
            (&native, 600, 2, "cutoff", vec![600]),
        ] {
            graph
                .update(
                    vec![avenger_chart::events::frame(&[
                        text_edit("min", &minimum.to_string()),
                        text_edit("other", &other.to_string()),
                    ])],
                    None,
                    false,
                    input,
                    &vars,
                )
                .await
                .unwrap();
            let run = graph.run_candidate(input, &vars, None).await.unwrap();
            assert_eq!(result_ids(&run.batches[1]), expected);
            assert_eq!(run.selections()["picked"][0].owner, winner);
            assert!(graph.accept(&run));
        }
    }
}
