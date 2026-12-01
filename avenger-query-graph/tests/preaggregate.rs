//! A run with a focus pre-aggregates, keeps its rollups under the keys of the aggregates that
//! they replace, and returns the rows of the direct plans.

mod common;

use std::sync::Arc;

use avenger_query_graph::{Inputs, QueryGraph, SourceOptions};
use avenger_scales::scales::linear::LinearScale;
use avenger_selection::{PixelGrid, SelectionState};
use avenger_selection_datafusion::preaggregate::{Focus, FocusDimension};
use common::{context, gridded, inputs, outcomes, plan, rows, state, store, uncut};
use datafusion::{logical_expr::LogicalPlan, prelude::SessionContext, scalar::ScalarValue};

/// The grid of a delay histogram 240 pixels wide over -20 to 100 minutes, in cells of `cell`
/// pixels.
fn grid(cell: f64) -> PixelGrid {
    PixelGrid::new(LinearScale::configured((-20.0, 100.0), (0.0, 240.0)), cell).unwrap()
}

fn focus(cell: f64) -> Focus {
    Focus {
        parameter: "$brush".into(),
        owner: "delay".into(),
        dimensions: vec![FocusDimension {
            column: "delay".into(),
            grid: Some(grid(cell)),
        }],
    }
}

/// The brush's box over the pixels `low` to `high`, with the cells of the grid of `cell` pixels.
fn brushed(low: f64, high: f64, cell: f64) -> SelectionState {
    state(vec![("delay", gridded("delay", &grid(cell), low, high))])
}

fn gesture(year: i64, brush: SelectionState, focus: Option<Focus>) -> Inputs {
    Inputs {
        focus,
        ..inputs(&[("year", ScalarValue::from(year))], &[("brush", brush)])
    }
}

/// A graph of `sqls` over materialized flights.
async fn graph(ctx: &SessionContext, sqls: &[&str]) -> (QueryGraph, Vec<LogicalPlan>) {
    let store = store();
    store.set_source_options(
        "flights",
        SourceOptions {
            materialize: true,
            ttl: None,
        },
    );
    let mut plans = Vec::new();
    for sql in sqls {
        plans.push(plan(ctx, sql).await);
    }
    (store.compile(&ctx.state(), plans.clone()).unwrap(), plans)
}

/// Run `graph` and check each plan's rows against the plan run uncut, without the focus.
async fn run(
    ctx: &SessionContext,
    graph: &QueryGraph,
    plans: &[LogicalPlan],
    inputs: &Inputs,
) -> Vec<&'static str> {
    let run = graph.run(inputs).await.unwrap();
    for (batches, plan) in run.batches.iter().zip(plans) {
        assert_eq!(rows(batches), uncut(ctx, plan, inputs).await);
    }
    outcomes(&run)
}

const EXAMPLE: &str = "SELECT carrier, count(*) AS n, round(avg(distance), 6) AS mean \
                       FROM flights WHERE year = $year AND selected($brush) GROUP BY carrier";

#[tokio::test]
async fn the_example_gestures_rerun_only_the_rollup() {
    let ctx = context();
    let (graph, plans) = graph(&ctx, &[EXAMPLE]).await;
    let focused = Some(focus(4.0));
    let empty = SelectionState::default;
    // The direct plan has the scan, the year filter, and the brush filter with the aggregate.
    assert_eq!(graph.nodes(None).unwrap().len(), 3);
    // The variant has the scan, the year filter, the cells, and the rollup.
    let variant = graph.nodes(focused.as_ref()).unwrap();
    assert_eq!(variant.len(), 4);
    assert_eq!(variant[3].replaces().len(), 1);

    let opens = run(&ctx, &graph, &plans, &gesture(2023, empty(), None)).await;
    assert_eq!(opens, ["computed", "computed", "computed"]);
    // The pointer enters: the rollup hits under the direct key, and the cells compute, which
    // widens the nodes below them by `delay`.
    let enters = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, empty(), focused.clone()),
    )
    .await;
    assert_eq!(enters, ["widened", "widened", "computed", "hit"]);
    let moves = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brushed(40.0, 120.0, 4.0), focused.clone()),
    )
    .await;
    assert_eq!(moves, ["not read", "not read", "hit", "computed"]);
    let again = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brushed(60.0, 180.0, 4.0), focused.clone()),
    )
    .await;
    assert_eq!(again, ["not read", "not read", "hit", "computed"]);
    let slides = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2024, brushed(60.0, 180.0, 4.0), focused),
    )
    .await;
    assert_eq!(slides, ["hit", "computed", "computed", "computed"]);
    // The pointer leaves: the direct plan's top node hits the rollup's result.
    let leaves = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2024, brushed(60.0, 180.0, 4.0), None),
    )
    .await;
    assert_eq!(leaves, ["not read", "not read", "hit"]);
}

#[tokio::test]
async fn a_brush_of_another_grid_runs_the_direct_plan() {
    let ctx = context();
    let (graph, plans) = graph(&ctx, &[EXAMPLE]).await;
    let resized = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brushed(40.0, 120.0, 8.0), Some(focus(4.0))),
    )
    .await;
    assert_eq!(resized.len(), 3);
}

#[tokio::test]
async fn operators_above_a_rollup_keep_the_direct_keys() {
    let ctx = context();
    let ordered = "SELECT carrier, n FROM (SELECT carrier, count(*) AS n FROM flights \
                   WHERE year = $year AND selected($brush) GROUP BY carrier) \
                   ORDER BY n DESC, carrier LIMIT 3";
    let plots = "SELECT 'carriers' AS plot, carrier AS key, count(*) AS n FROM flights \
                 WHERE year = $year AND selected($brush) GROUP BY carrier \
                 UNION ALL \
                 SELECT 'distances', CAST(floor(distance / 500) AS VARCHAR), count(*) FROM flights \
                 WHERE year = $year AND selected($brush) GROUP BY floor(distance / 500)";
    let (graph, plans) = graph(&ctx, &[ordered, plots]).await;
    let variant = graph.nodes(Some(&focus(4.0))).unwrap();
    let union = (variant.iter()).find(|node| node.top_of() == [1]).unwrap();
    assert_eq!(union.replaces().len(), 2);
    let brush = || brushed(40.0, 120.0, 4.0);
    run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brush(), Some(focus(4.0))),
    )
    .await;
    let direct = graph.nodes(None).unwrap();
    let leaves = run(&ctx, &graph, &plans, &gesture(2023, brush(), None)).await;
    for (node, outcome) in direct.iter().zip(&leaves) {
        if !node.top_of().is_empty() {
            assert_eq!(*outcome, "hit");
        }
    }
}

#[tokio::test]
async fn a_changed_focus_reuses_the_results_above_the_aggregate() {
    let ctx = context();
    let (graph, plans) = graph(&ctx, &[EXAMPLE]).await;
    let brush = || brushed(40.0, 120.0, 4.0);
    run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brush(), Some(focus(4.0))),
    )
    .await;
    // A focus of another grid does not serve the brush, so the run falls back to the direct
    // plan, whose top node hits the result that the first focus's rollup computed.
    let changed = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brush(), Some(focus(2.0))),
    )
    .await;
    assert_eq!(changed, ["not read", "not read", "hit"]);
}

#[tokio::test]
async fn the_graph_keeps_the_variants_of_its_four_latest_foci() {
    let ctx = context();
    let (graph, _) = graph(&ctx, &[EXAMPLE]).await;
    let cells = [1.0, 2.0, 3.0, 4.0, 5.0];
    let first = graph.nodes(Some(&focus(cells[0]))).unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &graph.nodes(Some(&focus(cells[0]))).unwrap()
    ));
    let mut latest = first.clone();
    for cell in &cells[1..] {
        latest = graph.nodes(Some(&focus(*cell))).unwrap();
    }
    assert!(Arc::ptr_eq(
        &latest,
        &graph.nodes(Some(&focus(5.0))).unwrap()
    ));
    assert!(!Arc::ptr_eq(
        &first,
        &graph.nodes(Some(&focus(cells[0]))).unwrap()
    ));
}

#[tokio::test]
async fn the_cells_below_a_hit_compute_with_every_column_of_their_rollup() {
    let ctx = context();
    // The rollup is in its own node below a top node that reads `$min`.
    let sql = "SELECT * FROM (SELECT carrier, count(*) AS n, round(avg(distance), 6) AS mean \
               FROM flights WHERE year = $year AND selected($brush) GROUP BY carrier) \
               WHERE n > $min";
    let (graph, plans) = graph(&ctx, &[sql]).await;
    let at = |brush: SelectionState, focus: Option<Focus>| Inputs {
        focus,
        ..inputs(
            &[
                ("year", ScalarValue::from(2023i64)),
                ("min", ScalarValue::from(0i64)),
            ],
            &[("brush", brush)],
        )
    };
    run(&ctx, &graph, &plans, &at(SelectionState::default(), None)).await;
    let enters = run(
        &ctx,
        &graph,
        &plans,
        &at(SelectionState::default(), Some(focus(4.0))),
    )
    .await;
    assert_eq!(enters.last(), Some(&"hit"));
    assert!(
        enters.contains(&"computed"),
        "the cells compute: {enters:?}"
    );
    // The first move reads the cells that the hover computed, with every column.
    let moves = run(
        &ctx,
        &graph,
        &plans,
        &at(brushed(40.0, 120.0, 4.0), Some(focus(4.0))),
    )
    .await;
    assert_eq!(
        moves,
        ["not read", "not read", "hit", "computed", "computed"]
    );
}

/// A session and two plans that count the rows of `t` where the brush selects them, each over
/// its own provider of `t`: one of one row and one of two.
async fn two_providers() -> (SessionContext, LogicalPlan, LogicalPlan) {
    let mut ctx = SessionContext::new();
    avenger_selection_datafusion::register(&mut ctx).unwrap();
    let table = |values: Vec<i64>| {
        datafusion::arrow::array::RecordBatch::try_from_iter(vec![(
            "delay",
            Arc::new(datafusion::arrow::array::Int64Array::from(values)) as _,
        )])
        .unwrap()
    };
    let sql = "SELECT count(*) AS n FROM t WHERE selected($brush)";
    ctx.register_batch("t", table(vec![1])).unwrap();
    let first = plan(&ctx, sql).await;
    ctx.deregister_table("t").unwrap();
    ctx.register_batch("t", table(vec![1, 2])).unwrap();
    let second = plan(&ctx, sql).await;
    (ctx, first, second)
}

/// An empty brush, with the focus of a set of `delay` values when `focused`.
fn hover(focused: bool) -> Inputs {
    let keys = Focus {
        parameter: "$brush".into(),
        owner: "delay".into(),
        dimensions: vec![FocusDimension {
            column: "delay".into(),
            grid: None,
        }],
    };
    Inputs {
        focus: focused.then_some(keys),
        ..inputs(&[], &[("brush", SelectionState::default())])
    }
}

#[tokio::test]
async fn a_focus_keeps_plans_over_different_providers_of_one_name_apart() {
    let (ctx, first, second) = two_providers().await;
    let graph = store().compile(&ctx.state(), vec![first, second]).unwrap();
    let run = graph.run(&hover(true)).await.unwrap();
    assert_eq!(rows(&run.batches[0]), ["1"]);
    assert_eq!(rows(&run.batches[1]), ["2"]);
}

#[tokio::test]
async fn a_focus_keeps_providers_apart_inside_one_plan() {
    let (ctx, first, second) = two_providers().await;
    let union = datafusion::logical_expr::LogicalPlanBuilder::from(first)
        .union(second)
        .unwrap()
        .build()
        .unwrap();
    let graph = store().compile(&ctx.state(), vec![union]).unwrap();
    for focused in [false, true] {
        let run = graph.run(&hover(focused)).await.unwrap();
        assert_eq!(rows(&run.batches[0]), ["1", "2"]);
    }
}

#[tokio::test]
async fn a_focus_warms_the_cells_of_each_provider_below_its_cached_rollup() {
    let (ctx, first, second) = two_providers().await;
    let graph = store().compile(&ctx.state(), vec![first, second]).unwrap();
    graph.run(&hover(false)).await.unwrap();
    let run = graph.run(&hover(true)).await.unwrap();
    let rollups: Vec<_> = (run.nodes.iter())
        .filter(|node| !node.replaces().is_empty())
        .collect();
    assert_eq!(rollups.len(), 2);
    for rollup in rollups {
        for input in rollup.inputs() {
            assert!(
                matches!(
                    run.outcomes[*input],
                    avenger_query_graph::Outcome::Computed { .. }
                ),
                "{:?}",
                outcomes(&run)
            );
        }
    }
}

// ---------------------------------------------------------------------------------------
// The plans of avenger-sql's marks, as a chart graph holds them
// ---------------------------------------------------------------------------------------

mod marks {
    use std::{collections::BTreeMap, sync::Arc};

    use avenger_query_graph::{
        chart_graph::{ChartGraph, ChartSelection},
        Inputs, QueryGraph, ResultStore, SourceOptions, StoreConfig,
    };
    use avenger_selection::{Clause, Resolution, SelectionState};
    use avenger_selection_datafusion::preaggregate::Focus;
    use avenger_sql::{
        analysis::{analyze, selection_placeholder, Options, Overrides, PlannedQuery},
        catalog::MemoryCatalog,
        library::Library,
    };
    use datafusion::{datasource::MemTable, prelude::SessionContext};

    use super::common::{flights, gridded, outcomes, rows, store};
    use super::{focus, grid};

    /// A session of avenger-sql with the flights, and the catalog of its tables.
    fn session() -> (SessionContext, MemoryCatalog) {
        let ctx = SessionContext::new();
        avenger_sql::register(&ctx).unwrap();
        let flights = flights();
        let table = Arc::new(MemTable::try_new(flights.schema(), vec![vec![flights]]).unwrap());
        ctx.register_table("flights", table.clone()).unwrap();
        (ctx, MemoryCatalog::new().with_table(&["flights"], table))
    }

    /// The chart graph of the last query of `text`, a script that declares the selection `brush`,
    /// on `store`, with the planned query.
    async fn chart_graph(store: &ResultStore, text: &str) -> (ChartGraph, PlannedQuery) {
        let (ctx, catalog) = session();
        let parse = avenger_sql_syntax::parse(text);
        assert!(parse.ok(), "{text}: {:?}", parse.diagnostics());
        let analysis = analyze(
            &parse.syntax(),
            &catalog,
            &Library::new(),
            &Options::default(),
        );
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let query = analysis
            .planned_query(&Default::default(), &ctx, &Overrides::new())
            .await
            .unwrap();
        let selections = vec![ChartSelection {
            name: "brush".into(),
            placeholder: selection_placeholder("brush"),
            resolution: Resolution::Intersect,
            fields: None,
        }];
        let graph = ChartGraph::new(
            store,
            &ctx.state(),
            vec![query.plan.clone()],
            query.params.clone(),
            selections,
        )
        .unwrap();
        (graph, query)
    }

    /// The focus of the brush of the delays, in cells of one pixel, on the selection `brush` of a
    /// script.
    fn brush() -> Focus {
        Focus {
            parameter: format!("${}", selection_placeholder("brush")),
            ..focus(1.0)
        }
    }

    /// The inputs of a run of `query` with the box of the brush over the pixels `ends`, or
    /// without a clause, and with `focus`.
    fn gesture(query: &PlannedQuery, ends: Option<(f64, f64)>, focus: Option<Focus>) -> Inputs {
        let clauses = (ends.into_iter())
            .map(|(low, high)| {
                Clause::new("delay").condition(gridded("delay", &grid(1.0), low, high))
            })
            .collect();
        let state = SelectionState::new(Resolution::Intersect, clauses);
        Inputs {
            params: query.params.clone(),
            selections: BTreeMap::from([(selection_placeholder("brush"), state)]),
            focus,
        }
    }

    /// The outcome of each node of a run of `graph` and the rows of each plan.
    async fn run(graph: &QueryGraph, inputs: &Inputs) -> (Vec<&'static str>, Vec<Vec<String>>) {
        let run = graph.run(inputs).await.unwrap();
        let rows = run.batches.iter().map(|batches| rows(batches)).collect();
        (outcomes(&run), rows)
    }

    const HISTOGRAM: &str = "DECLARE brush SELECTION;
FROM flights
|> WHERE brush
|> EXTEND bin(distance, maxbins => 20) OVER () AS bin
|> AGGREGATE COUNT(*) AS n, SUM(air_time) AS air GROUP BY bin";

    const BARS: &str = "DECLARE brush SELECTION;
FROM flights
|> WHERE brush
|> AGGREGATE mark_bar(x => bin(distance, maxbins => 20), y => COUNT(*)) AS chart";

    /// A store that keeps the scan of the flights as a node.
    fn materialized() -> ResultStore {
        let store = store();
        store.set_source_options(
            "flights",
            SourceOptions {
                materialize: true,
                ttl: None,
            },
        );
        store
    }

    #[tokio::test]
    async fn a_move_of_the_brush_reads_the_kept_cells_of_a_histogram() {
        let (chart_graph, query) = chart_graph(&materialized(), HISTOGRAM).await;
        let graph = chart_graph.graph().unwrap();
        let focused = Some(brush());
        let (_, opens) = run(graph, &gesture(&query, None, None)).await;
        // The pointer rests: the cells compute, with the extent of the bins in their subquery,
        // and the rollup hits under the key of the aggregate that it replaces.
        let (enters, entered) = run(graph, &gesture(&query, None, focused.clone())).await;
        assert_eq!(enters, ["widened", "computed", "hit"]);
        assert_eq!(entered, opens);
        // The brush moves: the run reads the kept cells and computes the rollup alone.
        for ends in [(40.0, 120.0), (41.0, 121.0), (0.0, 240.0)] {
            let (moves, moved) = run(graph, &gesture(&query, Some(ends), focused.clone())).await;
            assert_eq!(moves, ["not read", "hit", "computed"]);
            // The rows are those of the direct plan, on a store of its own.
            let (direct_graph, _) = chart_graph_of(HISTOGRAM).await;
            let direct = direct_graph.graph().unwrap();
            let (_, direct) = run(direct, &gesture(&query, Some(ends), None)).await;
            assert_eq!(moved, direct);
        }
    }

    /// The chart graph of `text` on a new store.
    async fn chart_graph_of(text: &str) -> (ChartGraph, PlannedQuery) {
        chart_graph(&materialized(), text).await
    }

    #[tokio::test]
    async fn a_move_of_the_brush_reads_the_kept_cells_of_the_aggregates_of_a_mark() {
        // A mark reads its rows through a shared node, twice: for its bars and for the count of
        // its rows. The cells of each aggregate are a node that the store keeps.
        let (chart_graph, query) = chart_graph_of(BARS).await;
        let graph = chart_graph.graph().unwrap();
        let focused = Some(brush());
        run(graph, &gesture(&query, None, None)).await;
        // The nodes are the scan, the cells of the count of the rows, the cells of the bars, and
        // the chart. The chart does not read its count of rows, so no run computes those cells.
        let (enters, _) = run(graph, &gesture(&query, None, focused.clone())).await;
        assert_eq!(enters, ["widened", "not read", "computed", "hit"]);
        for ends in [(40.0, 120.0), (60.0, 180.0)] {
            let (moves, _) = run(graph, &gesture(&query, Some(ends), focused.clone())).await;
            assert_eq!(moves, ["not read", "not read", "hit", "computed"]);
        }
    }

    #[tokio::test]
    async fn a_store_that_keeps_no_cells_computes_them_at_each_move() {
        // No result fits the store, so no run keeps the cells.
        let store = ResultStore::new(StoreConfig {
            budget: 64 << 20,
            max_result: 1,
        });
        let (chart_graph, query) = chart_graph(&store, HISTOGRAM).await;
        let graph = chart_graph.graph().unwrap();
        let focused = Some(brush());
        for ends in [(40.0, 120.0), (60.0, 180.0)] {
            let (moves, moved) = run(graph, &gesture(&query, Some(ends), focused.clone())).await;
            assert_eq!(moves, ["uncached", "uncached"]);
            let (_, direct) = run(graph, &gesture(&query, Some(ends), None)).await;
            assert_eq!(moved, direct);
        }
    }
}
