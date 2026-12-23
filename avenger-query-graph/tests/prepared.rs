//! A node prepares its plan: the analyzer and the optimizer run once for the values that a run
//! binds after them, and the rows are those of the plan run uncut for each value.

mod common;

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use avenger_query_graph::{
    chart_graph::{ChartGraph, ChartValue},
    Inputs, QueryGraph, ResultStore, Run,
};
use common::{
    context, exact, flights, input_batch, input_values, inputs, outcomes, plan, rows, state, store,
    uncut,
};
use datafusion::{
    arrow::{
        array::AsArray,
        datatypes::{DataType, Field, FieldRef, SchemaRef, TimestampNanosecondType},
    },
    catalog::{Session, TableProvider},
    common::{plan_err, tree_node::Transformed, ParamValues, Result},
    datasource::MemTable,
    execution::session_state::SessionStateBuilder,
    functions_aggregate::expr_fn::sum,
    logical_expr::{
        function::{AccumulatorArgs, AggregateFunctionSimplification},
        Accumulator, AggregateUDF, AggregateUDFImpl, ColumnarValue, Expr, LogicalPlan,
        ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
        TableProviderFilterPushDown, TableType, Volatility,
    },
    optimizer::{OptimizerConfig, OptimizerRule},
    physical_plan::ExecutionPlan,
    prelude::SessionContext,
    scalar::ScalarValue,
};

/// A rule of the optimizer that counts its passes over a plan and changes nothing.
#[derive(Debug, Default)]
struct Counted(AtomicUsize);

impl OptimizerRule for Counted {
    fn name(&self) -> &str {
        "counted"
    }

    fn supports_rewrite(&self) -> bool {
        true
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        _config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Transformed::no(plan))
    }
}

/// The session `ctx` with a rule that counts the passes of its optimizer.
fn counting(ctx: SessionContext) -> (SessionContext, Arc<Counted>) {
    let counted = Arc::new(Counted::default());
    let state = SessionStateBuilder::new_from_existing(ctx.state())
        .with_optimizer_rule(counted.clone())
        .build();
    (SessionContext::new_with_state(state), counted)
}

/// A graph of `sql` in a session that counts the passes of its optimizer.
struct Counting {
    ctx: SessionContext,
    counted: Arc<Counted>,
    store: ResultStore,
    plan: LogicalPlan,
    graph: QueryGraph,
}

impl Counting {
    async fn new(sql: &str) -> Self {
        Self::of(context(), sql).await
    }

    async fn of(ctx: SessionContext, sql: &str) -> Self {
        let (ctx, counted) = counting(ctx);
        let store = store();
        let plan = plan(&ctx, sql).await;
        let graph = store.compile(&ctx.state(), vec![plan.clone()]).unwrap();
        Self {
            ctx,
            counted,
            store,
            plan,
            graph,
        }
    }

    /// Runs the graph, and checks its rows against the plan run uncut, and that each node
    /// prepares its plan. The run, and the passes of the optimizer in it.
    async fn run(&self, values: &Inputs) -> (Run, usize) {
        let before = self.counted.0.load(Ordering::SeqCst);
        let run = self.graph.run(values).await.unwrap();
        let passes = self.counted.0.load(Ordering::SeqCst) - before;
        assert_eq!(
            rows(&run.batches[0]),
            uncut(&self.ctx, &self.plan, values).await
        );
        let fallbacks = self.graph.fallbacks();
        assert!(fallbacks.is_empty(), "{fallbacks:?}");
        (run, passes)
    }

    /// The passes of the optimizer in a run with the parameters `params`.
    async fn passes(&self, params: &[(&str, ScalarValue)]) -> usize {
        self.run(&inputs(params, &[])).await.1
    }
}

fn year(year: i64) -> (&'static str, ScalarValue) {
    ("year", ScalarValue::from(year))
}

#[tokio::test]
async fn the_optimizer_runs_once_for_the_values_of_a_filter() {
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE year = $year AND carrier <> $skip GROUP BY carrier";
    let graph = Counting::new(sql).await;
    let skip = |carrier: &str| ("skip", ScalarValue::from(carrier));
    assert!(graph.passes(&[year(2022), skip("AA")]).await > 0);
    assert_eq!(graph.passes(&[year(2023), skip("DL")]).await, 0);
    assert_eq!(graph.passes(&[year(2024), skip("AA")]).await, 0);
}

#[tokio::test]
async fn the_optimizer_runs_once_for_the_values_of_a_limit() {
    let sql = "SELECT carrier, delay FROM flights ORDER BY delay, carrier LIMIT $most";
    let graph = Counting::new(sql).await;
    let most = |rows: i64| ("most", ScalarValue::from(rows));
    assert!(graph.passes(&[most(3)]).await > 0);
    assert_eq!(graph.passes(&[most(7)]).await, 0);
}

fn weight(weight: f64) -> (&'static str, ScalarValue) {
    ("weight", ScalarValue::from(weight))
}

/// The values of an argument of an aggregate function share a plan, as the other values do.
#[tokio::test]
async fn the_optimizer_runs_once_for_the_values_of_an_argument_of_an_aggregate() {
    let sql = "SELECT carrier, sum(delay * $weight) AS total FROM flights \
               WHERE year = $year GROUP BY carrier";
    let graph = Counting::new(sql).await;
    assert!(graph.passes(&[year(2022), weight(1.0)]).await > 0);
    assert_eq!(graph.passes(&[year(2023), weight(2.0)]).await, 0);
}

/// An aggregate that rewrites its call in the optimizer, to the sum of its first argument times
/// its second, where the second is a literal. A call that it leaves as it is fails when it
/// runs.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Weighted(Signature);

impl AggregateUDFImpl for Weighted {
    fn name(&self) -> &str {
        "weighted"
    }

    fn signature(&self) -> &Signature {
        &self.0
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Float64)
    }

    fn accumulator(&self, _: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        plan_err!("weighted runs only after the optimizer rewrites its call")
    }

    fn simplify(&self) -> Option<AggregateFunctionSimplification> {
        Some(Box::new(|call, _| match call.params.args.as_slice() {
            [value, weight @ Expr::Literal(..)] => Ok(sum(value.clone() * weight.clone())),
            _ => Ok(Expr::AggregateFunction(call)),
        }))
    }
}

/// A value in a call of an aggregate function that rewrites its call in the optimizer is a
/// literal for the optimizer, so each value prepares a plan. The other values of the node share
/// the plan of that value.
#[tokio::test]
async fn a_value_in_a_call_that_the_optimizer_rewrites_prepares_a_plan_for_each_value() {
    let ctx = context();
    let signature = Signature::any(2, Volatility::Immutable);
    ctx.register_udaf(AggregateUDF::new_from_impl(Weighted(signature)));
    let sql = "SELECT carrier, weighted(delay, $weight) AS total FROM flights \
               WHERE year = $year GROUP BY carrier";
    let graph = Counting::of(ctx, sql).await;
    assert!(graph.passes(&[year(2022), weight(1.0)]).await > 0);
    assert_eq!(graph.passes(&[year(2023), weight(1.0)]).await, 0);
    assert!(graph.passes(&[year(2023), weight(2.0)]).await > 0);
    assert_eq!(graph.passes(&[year(2022), weight(2.0)]).await, 0);
}

/// A limit and an offset of a value under a cast, as the analyzer writes them for a value that
/// is not an `Int64`: a run evaluates them after it binds the value, since the physical planner
/// takes only a literal.
#[tokio::test]
async fn a_run_evaluates_a_limit_and_an_offset_of_a_value_under_a_cast() {
    let sql = "SELECT carrier, delay FROM flights ORDER BY delay, carrier \
               LIMIT $most OFFSET CAST($first AS BIGINT)";
    let graph = Counting::new(sql).await;
    let page = |most: i32, first: i64| {
        [
            ("most", ScalarValue::from(most)),
            ("first", ScalarValue::from(first)),
        ]
    };
    assert!(graph.passes(&page(3, 0)).await > 0);
    assert_eq!(graph.passes(&page(4, 2)).await, 0);
}

/// The time of `now()` is the start of each run, and not the time at which the node prepared
/// its plan.
#[tokio::test]
async fn the_time_of_now_is_the_start_of_each_run() {
    let ctx = context();
    let (ctx, counted) = counting(ctx);
    let plan = plan(&ctx, "SELECT now() AS at, count(*) AS n FROM flights").await;
    let graph = store().compile(&ctx.state(), vec![plan]).unwrap();
    let mut times = Vec::new();
    let mut passes = Vec::new();
    for _ in 0..3 {
        let before = counted.0.load(Ordering::SeqCst);
        let run = graph.run(&Inputs::default()).await.unwrap();
        passes.push(counted.0.load(Ordering::SeqCst) - before);
        let at = run.batches[0][0].column(0);
        times.push(at.as_primitive::<TimestampNanosecondType>().value(0));
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert!(times[0] < times[1] && times[1] < times[2], "{times:?}");
    assert!(passes[0] > 0);
    assert_eq!(passes[1..], [0, 0]);
    assert!(graph.fallbacks().is_empty());
}

/// A table that records the filters of its scans, and whose rows a test replaces.
#[derive(Debug)]
struct Recorded {
    rows: Mutex<Arc<MemTable>>,
    filters: Mutex<Vec<Vec<Expr>>>,
}

#[async_trait::async_trait]
impl TableProvider for Recorded {
    fn schema(&self) -> SchemaRef {
        self.rows.lock().unwrap().schema()
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> Result<Vec<TableProviderFilterPushDown>> {
        Ok(vec![TableProviderFilterPushDown::Inexact; filters.len()])
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.filters.lock().unwrap().push(filters.to_vec());
        let rows = self.rows.lock().unwrap().clone();
        rows.scan(state, projection, filters, limit).await
    }
}

/// A node that scans a table prepares its plan too: the physical plan of each run scans the
/// rows of the run, and the scan gets the filter by a value as a literal.
#[tokio::test]
async fn a_scan_reads_the_rows_of_its_run_and_gets_a_value_as_a_literal() {
    let table = |copies: usize| {
        let batch = flights();
        Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch; copies]]).unwrap())
    };
    let trips = Arc::new(Recorded {
        rows: Mutex::new(table(1)),
        filters: Mutex::new(Vec::new()),
    });
    let ctx = context();
    ctx.register_table("trips", trips.clone()).unwrap();
    let sql = "SELECT carrier, count(*) AS n FROM trips WHERE year = $year GROUP BY carrier";
    let graph = Counting::of(ctx, sql).await;
    // The filters of the graph's scan of a run, and not those of the plan run uncut after it.
    let (table_of, graph_of) = (&trips, &graph);
    let scanned = |values: Inputs| async move {
        let (trips, graph) = (table_of, graph_of);
        let seen = trips.filters.lock().unwrap().len();
        let (_, passes) = graph.run(&values).await;
        let filters = trips.filters.lock().unwrap()[seen].clone();
        let text: Vec<String> = filters.iter().map(Expr::to_string).collect();
        (passes, text.join(" AND "))
    };
    let (passes, filters) = scanned(inputs(&[year(2022)], &[])).await;
    assert!(passes > 0);
    assert_eq!(filters, "year = Int64(2022)");
    let (passes, filters) = scanned(inputs(&[year(2023)], &[])).await;
    assert_eq!(passes, 0);
    assert_eq!(filters, "year = Int64(2023)");

    *trips.rows.lock().unwrap() = table(2);
    graph.store.table_changed("trips");
    let (run, passes) = graph.run(&inputs(&[year(2023)], &[])).await;
    assert_eq!(outcomes(&run), ["computed"]);
    assert_eq!(passes, 0);
}

/// A value that a document computes from a variable is a graph of its own, which lives as long
/// as the document's graph: the plan of the value and the plan of the chart that reads it are
/// prepared once, for each value of the variable.
#[tokio::test]
async fn a_value_of_a_document_prepares_its_plan() {
    let (ctx, counted) = counting(context());
    let sql = "SELECT carrier, count(*) AS n FROM flights WHERE distance >= $far \
               GROUP BY carrier ORDER BY carrier";
    let chart = plan(&ctx, sql).await;
    let (log, mut values) = input_values(&ctx, &[("least", ScalarValue::from(0.0_f64))]).await;
    values.push(ChartValue {
        name: "far".to_string(),
        placeholder: "far".to_string(),
        plan: plan(&ctx, "SELECT CAST($least AS DOUBLE) * 20.0 + 500.0 AS far").await,
        schedule: None,
    });
    let none = ParamValues::List(Vec::new());
    let graph = ChartGraph::new(
        &store(),
        &ctx.state(),
        vec![chart.clone()],
        none,
        Vec::new(),
        Some(&log),
    )
    .unwrap()
    .with_values(values)
    .unwrap();
    let mut passes = Vec::new();
    for least in [10.0, 40.0, 70.0] {
        let batch = input_batch(&[("least", ScalarValue::from(least))]);
        let before = counted.0.load(Ordering::SeqCst);
        graph
            .update(vec![batch], None, true, &BTreeMap::new())
            .await
            .unwrap();
        let ran = graph.run(&BTreeMap::new(), None).await.unwrap();
        passes.push(counted.0.load(Ordering::SeqCst) - before);
        let far = ("far", ScalarValue::from(least * 20.0 + 500.0));
        let expected = uncut(&ctx, &chart, &inputs(&[far], &[])).await;
        assert_eq!(rows(&ran[0]), expected);
    }
    assert!(passes[0] > 0);
    assert_eq!(passes[1..], [0, 0]);
    assert!(graph.fallbacks().is_empty());
}

/// A value on a schedule that reads its own value, as a counter does, prepares its plan once:
/// the start of the graph, which runs a statement with `immediate`, plans it and the chart that
/// reads it, and each tick binds the value that the graph holds. A run between two ticks computes nothing of the value.
#[tokio::test]
async fn the_ticks_of_a_counter_prepare_its_plan_once() {
    use avenger_query_graph::chart_graph::{ChartSchedule, Period};
    let (ctx, counted) = counting(context());
    let sql = "SELECT carrier, count(*) AS n FROM flights WHERE distance >= $far * 100 \
               GROUP BY carrier ORDER BY carrier";
    let chart = plan(&ctx, sql).await;
    let value = ChartValue {
        name: "far".to_string(),
        placeholder: "far".to_string(),
        plan: plan(&ctx, "SELECT $far + 1 AS far").await,
        schedule: Some(ChartSchedule {
            statement: 0,
            period: Period::Millis(1000),
            enabled: None,
            immediate: true,
            first: ScalarValue::from(0_i64),
            events: false,
            previous: None,
            new_events: None,
            skip_initial_if_empty: false,
        }),
    };
    let none = ParamValues::List(Vec::new());
    let graph = ChartGraph::new(
        &store(),
        &ctx.state(),
        vec![chart.clone()],
        none,
        Vec::new(),
        None,
    )
    .unwrap()
    .with_values(vec![value])
    .unwrap();
    let clauses = BTreeMap::new();
    let second = |seconds: i64| std::time::Duration::from_secs(seconds as u64);
    let mut passes = Vec::new();
    for far in 1..=4_i64 {
        let before = counted.0.load(Ordering::SeqCst);
        if far == 2 {
            // The period starts at the first tick, which runs nothing after the start.
            assert!(!graph.tick(second(0), &clauses).await.unwrap());
        }
        if far > 1 {
            assert!(graph.tick(second(far - 1), &clauses).await.unwrap());
        }
        let ran = graph.run(&clauses, None).await.unwrap();
        let again = graph.run(&clauses, None).await.unwrap();
        passes.push(counted.0.load(Ordering::SeqCst) - before);
        assert_eq!(graph.scheduled_values()["far"], ScalarValue::from(far));
        let far = ("far", ScalarValue::from(far));
        let expected = uncut(&ctx, &chart, &inputs(&[far], &[])).await;
        assert_eq!(rows(&ran[0]), expected);
        assert_eq!(rows(&again[0]), expected);
    }
    assert!(passes[0] > 0);
    assert_eq!(passes[1..], [0, 0, 0]);
    assert!(graph.fallbacks().is_empty());
}

/// A node of a baked graph, whose tables are in the graph, prepares its plan.
#[tokio::test]
async fn a_node_of_a_baked_graph_prepares_its_plan() {
    let ctx = context();
    let sql = "SELECT carrier, count(*) AS n FROM flights WHERE delay >= $least \
               GROUP BY carrier ORDER BY carrier";
    let plan = plan(&ctx, sql).await;
    let (log, values) = input_values(&ctx, &[("least", ScalarValue::from(0.0_f64))]).await;
    let none = ParamValues::List(Vec::new());
    let live = ChartGraph::new(
        &store(),
        &ctx.state(),
        vec![plan.clone()],
        none,
        Vec::new(),
        Some(&log),
    )
    .unwrap()
    .with_values(values)
    .unwrap();
    let config = datafusion::prelude::SessionConfig::new().with_target_partitions(1);
    let (baked_ctx, counted) = counting(SessionContext::new_with_config(config));
    let baked = live.bake(&baked_ctx.state()).await.unwrap();
    let mut passes = Vec::new();
    for least in [40.0, 80.0, 100.0] {
        let value = ScalarValue::from(least);
        let batch = input_batch(&[("least", value.clone())]);
        let before = counted.0.load(Ordering::SeqCst);
        baked
            .update(vec![batch], None, true, &BTreeMap::new())
            .await
            .unwrap();
        let ran = baked.run(&BTreeMap::new(), None).await.unwrap();
        passes.push(counted.0.load(Ordering::SeqCst) - before);
        let expected = uncut(&ctx, &plan, &inputs(&[("least", value)], &[])).await;
        assert_eq!(rows(&ran[0]), expected);
    }
    assert!(passes[0] > 0);
    assert_eq!(passes[1..], [0, 0]);
    assert!(baked.fallbacks().is_empty());
}

/// A value of another type prepares another plan, and the values of one type share a plan.
#[tokio::test]
async fn a_plan_is_of_the_types_of_its_values() {
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE delay > $least OR $least IS NULL GROUP BY carrier";
    let graph = Counting::new(sql).await;
    let least = |value: ScalarValue| [("least", value)];
    assert!(graph.passes(&least(ScalarValue::from(50.0_f64))).await > 0);
    assert_eq!(graph.passes(&least(ScalarValue::from(70.0_f64))).await, 0);
    assert!(graph.passes(&least(ScalarValue::from(50_i64))).await > 0);
    assert_eq!(graph.passes(&least(ScalarValue::from(70_i64))).await, 0);
    assert_eq!(graph.passes(&least(ScalarValue::from(90.0_f64))).await, 0);
}

/// A Boolean value and a NULL value bind after the optimizer, as the other values do: a NULL of
/// the type of a plan shares that plan, and a NULL without a type prepares its own.
#[tokio::test]
async fn a_boolean_value_and_a_null_value_bind_as_the_other_values_do() {
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE (delay > $least OR $least IS NULL) AND $shown GROUP BY carrier";
    let graph = Counting::new(sql).await;
    let values =
        |least: ScalarValue, shown: bool| [("least", least), ("shown", ScalarValue::from(shown))];
    assert!(
        graph
            .passes(&values(ScalarValue::from(50.0_f64), true))
            .await
            > 0
    );
    assert_eq!(
        graph
            .passes(&values(ScalarValue::from(70.0_f64), false))
            .await,
        0
    );
    assert_eq!(
        graph
            .passes(&values(ScalarValue::Float64(None), true))
            .await,
        0
    );
    assert!(graph.passes(&values(ScalarValue::Null, true)).await > 0);
    assert_eq!(graph.passes(&values(ScalarValue::Null, false)).await, 0);
}

/// A state of a selection prepares a plan, and a node keeps the plans of its eight latest
/// states.
#[tokio::test]
async fn a_state_of_a_selection_prepares_a_plan() {
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE year = $year AND selected($brush) GROUP BY carrier";
    let graph = Counting::new(sql).await;
    let brushed = |year: i64, high: usize| {
        let brush = state(vec![("delay", exact("delay", -30.0, 10.0 * high as f64))]);
        inputs(&[self::year(year)], &[("brush", brush)])
    };
    for high in 1..=9 {
        assert!(graph.run(&brushed(2022, high)).await.1 > 0);
    }
    // The node above the filter of the year keeps the plan of the latest state, and the filter
    // keeps its plan for each year.
    assert_eq!(graph.run(&brushed(2023, 9)).await.1, 0);
    assert_eq!(graph.run(&brushed(2024, 2)).await.1, 0);
    // The plan of the first state left for the ninth.
    assert!(graph.run(&brushed(2023, 1)).await.1 > 0);
}

/// A function that plans only where its argument is a literal, or has no type yet.
#[derive(Debug, PartialEq, Eq, Hash)]
struct LiteralOnly(Signature);

impl ScalarUDFImpl for LiteralOnly {
    fn name(&self) -> &str {
        "literal_only"
    }

    fn signature(&self) -> &Signature {
        &self.0
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        plan_err!("literal_only takes the type of its argument's field")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let kind = args.arg_fields[0].data_type();
        if *kind != DataType::Null && args.scalar_arguments[0].is_none() {
            return plan_err!("literal_only takes a literal");
        }
        Ok(Arc::new(Field::new(self.name(), kind.clone(), true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        Ok(args.args[0].clone())
    }
}

/// A node whose plan fails to prepare with a value as a placeholder computes from the plan that
/// the run binds before the optimizer, from then on, and the graph reports the error.
#[tokio::test]
async fn a_node_that_cannot_prepare_its_plan_runs_without_one() {
    let ctx = context();
    let signature = Signature::any(1, Volatility::Immutable);
    ctx.register_udf(ScalarUDF::new_from_impl(LiteralOnly(signature)));
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE carrier <> literal_only($skip) GROUP BY carrier";
    let (ctx, counted) = counting(ctx);
    let plan = plan(&ctx, sql).await;
    let graph = store().compile(&ctx.state(), vec![plan.clone()]).unwrap();
    for skip in ["AA", "DL"] {
        let values = inputs(&[("skip", ScalarValue::from(skip))], &[]);
        let before = counted.0.load(Ordering::SeqCst);
        let run = graph.run(&values).await.unwrap();
        assert!(counted.0.load(Ordering::SeqCst) > before);
        assert_eq!(rows(&run.batches[0]), uncut(&ctx, &plan, &values).await);
    }
    let fallbacks = graph.fallbacks();
    assert_eq!(fallbacks.len(), 1, "{fallbacks:?}");
    assert!(
        fallbacks[0].contains("literal_only takes a literal"),
        "{fallbacks:?}"
    );
}

/// A non-simple filter guarded by `get_field($tick, 'now') IS NOT NULL` early-folds only the
/// nullness of `tick.now`, so changing `tick.now` across non-null values prepares once and never
/// replans.
#[tokio::test]
async fn struct_field_nullness_guard_does_not_replan() {
    use datafusion::arrow::datatypes::{DataType, Field};
    use datafusion::common::scalar::ScalarStructBuilder;
    let baseline = context();
    let (ctx, counted) = counting(context());
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE get_field($tick, 'now') IS NOT NULL AND 100 / (delay + 1000) >= get_field($tick, 'dt') \
               GROUP BY carrier";
    let plan = plan(&ctx, sql).await;
    let graph = store().compile(&ctx.state(), vec![plan.clone()]).unwrap();
    let make_tick = |now: Option<i64>, dt: i64| {
        ScalarStructBuilder::new()
            .with_scalar(
                Field::new("now", DataType::Int64, true),
                ScalarValue::Int64(now),
            )
            .with_scalar(
                Field::new("dt", DataType::Int64, false),
                ScalarValue::Int64(Some(dt)),
            )
            .build()
            .unwrap()
    };
    let v1 = inputs(&[("tick", make_tick(Some(1), 0))], &[]);
    let run1 = graph.run(&v1).await.unwrap();
    assert_eq!(rows(&run1.batches[0]), uncut(&baseline, &plan, &v1).await);
    let after_first = counted.0.load(Ordering::SeqCst);

    for (now, dt) in [(Some(2), 1), (Some(3), 2), (Some(4), 0)] {
        let vals = inputs(&[("tick", make_tick(now, dt))], &[]);
        let run = graph.run(&vals).await.unwrap();
        assert_eq!(rows(&run.batches[0]), uncut(&baseline, &plan, &vals).await);
    }
    assert_eq!(
        counted.0.load(Ordering::SeqCst),
        after_first,
        "changing tick.now across non-null values should not trigger re-optimization"
    );
    let v_null = inputs(&[("tick", make_tick(None, 0))], &[]);
    let run_null = graph.run(&v_null).await.unwrap();
    assert!(rows(&run_null.batches[0]).is_empty());
    assert!(graph.fallbacks().is_empty());
}
