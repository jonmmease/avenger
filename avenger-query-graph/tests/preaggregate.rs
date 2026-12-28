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
    let fallbacks = graph.fallbacks();
    assert!(fallbacks.is_empty(), "{fallbacks:?}");
    outcomes(&run)
}

const EXAMPLE: &str = "SELECT carrier, count(*) AS n, round(avg(distance), 6) AS mean \
                       FROM flights WHERE year = $year AND selected($brush) GROUP BY carrier";

#[tokio::test]
async fn the_example_gestures_rerun_only_the_rollup() {
    let ctx = context();
    let (graph, plans) = graph(&ctx, &[EXAMPLE]).await;
    let focused = Some(focus(4.0));
    let empty = || state(vec![]);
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
    run(&ctx, &graph, &plans, &at(state(vec![]), None)).await;
    let enters = run(&ctx, &graph, &plans, &at(state(vec![]), Some(focus(4.0)))).await;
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
        ..inputs(&[], &[("brush", state(vec![]))])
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
        Inputs, QueryGraph, ResultStore, SourceOptions, StoreConfig,
        chart_graph::{ChartGraph, ChartSelection},
    };
    use avenger_selection::{Clause, Condition, FocusDimension, Resolution, SelectionState};
    use avenger_selection_datafusion::preaggregate::Focus;
    use avenger_sql::{
        analysis::{Options, Overrides, PlannedQuery, analyze, selection_placeholder},
        catalog::MemoryCatalog,
        library::Library,
    };
    use datafusion::arrow::array::Float64Array;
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
            fields: Some(vec!["delay".into()]),
        }];
        let graph = ChartGraph::new(
            store,
            &ctx.state(),
            vec![query.plan.clone()],
            query.params.clone(),
            selections,
            None,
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

    /// The flights that fly farther than the average of the flights that the brush selects.
    const FARTHER: &str = "DECLARE brush SELECTION;
FROM flights
|> WHERE distance > (FROM flights |> WHERE brush |> AGGREGATE AVG(distance))
|> AGGREGATE COUNT(*) AS n";

    #[tokio::test]
    async fn a_focus_whose_cells_are_no_node_runs_the_direct_plans() {
        // The average is in a subquery of a filter, so the cells of its rollup are no node of
        // the graph, and no run keeps them.
        let (chart_graph, query) = chart_graph_of(FARTHER).await;
        let graph = chart_graph.graph().unwrap();
        let direct = graph.nodes(None).unwrap();
        for _ in 0..2 {
            assert!(Arc::ptr_eq(&graph.nodes(Some(&brush())).unwrap(), &direct));
        }
        for ends in [(40.0, 120.0), (60.0, 180.0)] {
            let (_, moved) = run(graph, &gesture(&query, Some(ends), Some(brush()))).await;
            let (plain_graph, _) = chart_graph_of(FARTHER).await;
            let plain = plain_graph.graph().unwrap();
            let (_, rows) = run(plain, &gesture(&query, Some(ends), None)).await;
            assert_eq!(moved, rows);
        }
    }

    /// The focus of the brush of the delays as a host names it: by the name of its selection.
    fn named() -> avenger_selection::Focus {
        avenger_selection::Focus {
            selection: "brush".into(),
            owner: "delay".into(),
            dimensions: vec![FocusDimension {
                column: "delay".into(),
                grid: Some(grid(1.0)),
            }],
        }
    }

    /// The clauses of the brush of the delays from `low` to `high` minutes, as a change message
    /// holds them: by the name of the selection, with the ends of the box and without its cells.
    fn clauses(low: f64, high: f64) -> BTreeMap<String, Vec<Clause>> {
        let condition = Condition::Range {
            column: "delay".into(),
            channel: None,
            ends: Arc::new(Float64Array::from(vec![low, high])),
            exclude_start: false,
            exclude_end: false,
            cells: None,
        };
        BTreeMap::from([(
            "brush".to_string(),
            vec![Clause::new("delay").condition(condition)],
        )])
    }

    #[tokio::test]
    async fn exact_endpoints_reuse_the_same_summary() {
        let ctx = super::context();
        let (graph, plans) = super::graph(&ctx, &[super::EXAMPLE]).await;
        let mut focus = super::focus(1.);
        focus.dimensions[0].grid = None;
        for (low, outcome) in [(10., "computed"), (20., "hit")] {
            let state = avenger_selection::SelectionState::new(
                avenger_selection::Resolution::Intersect,
                clauses(low, 40.).remove("brush").unwrap(),
            );
            let input = super::gesture(2023, state, Some(focus.clone()));
            assert_eq!(super::run(&ctx, &graph, &plans, &input).await[2], outcome);
        }
    }

    /// The rows of the one chart of `graph` for `clauses` and `focus`.
    async fn chart_rows(
        graph: &ChartGraph,
        clauses: &BTreeMap<String, Vec<Clause>>,
        focus: Option<&avenger_selection::Focus>,
    ) -> Vec<String> {
        let ran = graph.run(clauses, focus).await.unwrap();
        rows(&ran[0])
    }

    #[tokio::test]
    async fn a_chart_graph_runs_a_focus_live_baked_and_from_its_file() {
        let (live, query) = chart_graph_of(HISTOGRAM).await;
        let session = avenger_sql::bake::baked_session().unwrap();
        let baked = live.bake(&session.state()).await.unwrap();
        let encoded = baked.encode().await.unwrap();
        assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
        let decoded = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
        let focus = named();
        // A box of the pixels 40 to 120 of the delays: from 0 to 40 minutes.
        let boxed = clauses(0.0, 40.0);
        let mut with_cells = boxed.clone();
        with_cells.insert("brush".into(), focus.with_cells(&boxed["brush"]));
        for graph in [&live, &baked, &decoded] {
            let all = chart_rows(graph, &BTreeMap::new(), Some(&focus)).await;
            assert_eq!(all, chart_rows(graph, &BTreeMap::new(), None).await);
            // The focused run gives the clause its cells, and selects the rows of a run of the
            // clause with them. A flight of 40 minutes is on the far edge of the box: the cells
            // do not hold it, and the range of the ends alone does.
            let focused = chart_rows(graph, &boxed, Some(&focus)).await;
            assert_eq!(focused, chart_rows(graph, &with_cells, None).await);
            assert_ne!(focused, chart_rows(graph, &boxed, None).await);
            assert_ne!(focused, all);
        }
        // The focused runs kept the cells: a run of another box reads them.
        let moved = gesture(&query, Some((60.0, 180.0)), Some(brush()));
        let (moves, _) = run(live.graph().unwrap(), &moved).await;
        assert_eq!(moves, ["not read", "hit", "computed"]);
    }

    #[tokio::test]
    async fn a_focus_that_does_not_fit_runs_the_plans_as_they_are() {
        let (graph, _) = chart_graph_of(HISTOGRAM).await;
        let focus = named();
        // The ends of the box are not on the edges of the cells of the focus.
        let off = clauses(0.3, 40.0);
        assert_eq!(
            chart_rows(&graph, &off, Some(&focus)).await,
            chart_rows(&graph, &off, None).await
        );
        // The document has no such selection.
        let other = avenger_selection::Focus {
            selection: "lasso".into(),
            ..focus.clone()
        };
        let boxed = clauses(0.0, 40.0);
        assert_eq!(
            chart_rows(&graph, &boxed, Some(&other)).await,
            chart_rows(&graph, &boxed, None).await
        );
        // The clause of another owner is not the clause that moves.
        let mut theirs = boxed.clone();
        theirs.get_mut("brush").unwrap()[0].owner = "distance".into();
        assert_eq!(
            chart_rows(&graph, &theirs, Some(&focus)).await,
            chart_rows(&graph, &theirs, None).await
        );
    }

    /// `rows` flights: a delay from -30 to 110 minutes, a distance, and an air time.
    fn many_flights(rows: usize) -> Vec<datafusion::arrow::array::RecordBatch> {
        use datafusion::arrow::{
            array::RecordBatch,
            datatypes::{DataType, Field, Schema},
        };
        let schema = Arc::new(Schema::new(vec![
            Field::new("delay", DataType::Float64, false),
            Field::new("distance", DataType::Float64, false),
            Field::new("air_time", DataType::Float64, false),
        ]));
        let mut numbers = super::common::Numbers(11);
        let mut batches = Vec::new();
        let mut left = rows;
        while left > 0 {
            let size = left.min(1 << 20);
            left -= size;
            let mut column = |low: f64, high: f64| {
                // Sums of uniform numbers, so the histograms have a peak.
                let values: Vec<f64> = (0..size)
                    .map(|_| (numbers.between(low, high) + numbers.between(low, high)) / 2.0)
                    .collect();
                Arc::new(Float64Array::from(values)) as datafusion::arrow::array::ArrayRef
            };
            let columns = vec![
                column(-30.0, 110.0),
                column(100.0, 2500.0),
                column(20.0, 320.0),
            ];
            batches.push(RecordBatch::try_new(schema.clone(), columns).unwrap());
        }
        batches
    }

    /// The times of a document of three histograms that filter each other, over one million and
    /// ten million flights: the first run with the focus of the brush of one histogram, a move
    /// of that brush with the focus, a move without it, which tests each row by its cell, and a
    /// move of an exact box, which tests each row by the ends of the box. Run it with
    /// `cargo test --release -p avenger-query-graph --test preaggregate -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "a measurement, which prints its times"]
    async fn measure_three_histograms_that_filter_each_other() {
        use std::time::Instant;
        for rows in [1_000_000, 10_000_000] {
            let ctx = SessionContext::new();
            avenger_sql::register(&ctx).unwrap();
            let batches = many_flights(rows);
            let table = Arc::new(MemTable::try_new(batches[0].schema(), vec![batches]).unwrap());
            ctx.register_table("flights", table.clone()).unwrap();
            let catalog = MemoryCatalog::new().with_table(&["flights"], table);
            let mut plans = Vec::new();
            let mut params = None;
            for column in ["delay", "distance", "air_time"] {
                let text = format!(
                    "DECLARE brush SELECTION;
FROM flights
|> WHERE selected(brush, exclude => '{column}')
|> AGGREGATE mark_bar(x => bin({column}, maxbins => 40), y => COUNT(*)) AS chart"
                );
                let parse = avenger_sql_syntax::parse(&text);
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
                params = Some(query.params.clone());
                plans.push(query.plan);
            }
            let selections = vec![ChartSelection {
                name: "brush".into(),
                placeholder: selection_placeholder("brush"),
                resolution: Resolution::Intersect,
                fields: Some(vec!["delay".into(), "distance".into(), "air_time".into()]),
            }];
            let store = ResultStore::new(StoreConfig {
                budget: 512 << 20,
                max_result: 64 << 20,
            });
            store.set_source_options(
                "flights",
                SourceOptions {
                    materialize: true,
                    ttl: None,
                },
            );
            let graph = ChartGraph::new(
                &store,
                &ctx.state(),
                plans,
                params.unwrap(),
                selections,
                None,
            )
            .unwrap();
            // A plot of the delays 600 pixels wide, with a box of cells of one pixel.
            let scale = avenger_scales::scales::linear::LinearScale::configured(
                (-30.0, 110.0),
                (0.0, 600.0),
            );
            let grid = avenger_selection::PixelGrid::new(scale, 1.0).unwrap();
            let focus = avenger_selection::Focus {
                selection: "brush".into(),
                owner: "delay".into(),
                dimensions: vec![FocusDimension {
                    column: "delay".into(),
                    grid: Some(grid),
                }],
            };
            // A box 150 pixels wide whose near edge is at the pixel `start`.
            let boxed = |start: f64| {
                let ends = [
                    -30.0 + start * 140.0 / 600.0,
                    -30.0 + (start + 150.0) * 140.0 / 600.0,
                ];
                focus.with_cells(&clauses(ends[0], ends[1])["brush"])
            };
            let timed = |clauses: BTreeMap<String, Vec<Clause>>, focused: bool| {
                let graph = graph.clone();
                let focus = focus.clone();
                async move {
                    let start = Instant::now();
                    let focus = focused.then_some(&focus);
                    graph.run(&clauses, focus).await.unwrap();
                    start.elapsed().as_secs_f64() * 1000.0
                }
            };
            let of = |start: f64| BTreeMap::from([("brush".to_string(), boxed(start))]);
            let opens = timed(BTreeMap::new(), false).await;
            let rests = timed(BTreeMap::new(), true).await;
            let mut focused = Vec::new();
            for step in 0..40 {
                focused.push(timed(of(100.0 + 5.0 * step as f64), true).await);
            }
            let mut direct = Vec::new();
            for step in 0..5 {
                direct.push(timed(of(101.0 + 5.0 * step as f64), false).await);
            }
            // An exact box of the same width, whose clause holds its ends and no cells, as
            // `interval(cell => 0)` writes it: each chart tests each row by the ends.
            let mut exact = Vec::new();
            for step in 0..5 {
                let start = 102.0 + 5.0 * step as f64;
                let ends = [start, start + 150.0].map(|pixel| -30.0 + pixel * 140.0 / 600.0);
                exact.push(timed(clauses(ends[0], ends[1]), false).await);
            }
            let mean = |times: &[f64]| times.iter().sum::<f64>() / times.len() as f64;
            let worst = |times: &[f64]| times.iter().copied().fold(0.0, f64::max);
            println!(
                "{rows} rows: the first run {opens:.1} ms, the first run with the focus \
                 {rests:.1} ms, a move with the focus {:.2} ms (at most {:.2} ms), a move \
                 without it {:.1} ms (at most {:.1} ms), a move of an exact box {:.1} ms (at \
                 most {:.1} ms)",
                mean(&focused),
                worst(&focused),
                mean(&direct),
                worst(&direct),
                mean(&exact),
                worst(&exact),
            );
        }
    }
}

#[tokio::test]
async fn moving_a_parent_keeps_a_later_child_filter_in_the_cells() {
    let ctx = context();
    let (graph, plans) = graph(&ctx, &[EXAMPLE]).await;
    let input = |start, child| {
        let mut filters = vec![("delay", gridded("delay", &grid(4.), start, 120.))];
        if child {
            filters.push(("delay.range", gridded("delay", &grid(4.), 156., 204.)));
        }
        gesture(2023, state(filters), Some(focus(4.)))
    };
    run(&ctx, &graph, &plans, &input(40., false)).await;
    let activated = run(&ctx, &graph, &plans, &input(40., true)).await;
    assert_eq!(activated[2], "computed");
    let moved = run(&ctx, &graph, &plans, &input(60., true)).await;
    assert_eq!(moved[2], "hit");
    run(&ctx, &graph, &plans, &input(60., false)).await;
}

#[tokio::test]
async fn aggregate_filter_cuts_cells_and_reuses_rollup_cache() {
    let ctx = context();
    let sql = "SELECT carrier, count(*) AS total, \
               count(*) FILTER (WHERE selected($brush)) AS picked, \
               round(avg(distance) FILTER (WHERE selected($brush)), 6) AS mean \
               FROM flights WHERE year = $year GROUP BY carrier";
    let (graph, plans) = graph(&ctx, &[sql]).await;
    let focused = Some(focus(4.0));
    let empty = || state(vec![]);

    // Direct plan: scan, year filter, aggregate.
    assert_eq!(graph.nodes(None).unwrap().len(), 3);
    // Variant: scan, year filter, cells, rollup (with FILTER (WHERE in_keys) on merge).
    let variant = graph.nodes(focused.as_ref()).unwrap();
    assert_eq!(variant.len(), 4);
    assert_eq!(variant[3].replaces().len(), 1);

    let opens = run(&ctx, &graph, &plans, &gesture(2023, empty(), None)).await;
    assert_eq!(opens, ["computed", "computed", "computed"]);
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
    // Narrow brush leaving empty groups preserved with 0 / NULL.
    let narrow = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brushed(200.0, 204.0, 4.0), focused.clone()),
    )
    .await;
    assert_eq!(narrow, ["not read", "not read", "hit", "computed"]);
    let leaves = run(
        &ctx,
        &graph,
        &plans,
        &gesture(2023, brushed(200.0, 204.0, 4.0), None),
    )
    .await;
    assert_eq!(leaves, ["not read", "not read", "hit"]);
}
