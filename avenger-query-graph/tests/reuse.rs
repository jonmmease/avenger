//! A node that computes in the session of small plans reuses its physical plan: the physical
//! planner runs once for the values of its runs, the results of its cuts, and the rows of the
//! tables in memory that it scans, and the rows are those of the plan run uncut each time.

mod common;

use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    time::Duration,
};

use avenger_datafusion_if::{if_node, leaf_provider};
use avenger_datafusion_transforms::impute::{self, ImputeCall, Named};
use avenger_query_graph::{Inputs, QueryGraph, ResultStore, Run, SourceOptions};
use common::{context, inputs, plan, rows, store, uncut};
use datafusion::{
    arrow::{
        array::{AsArray, Int64Array, RecordBatch},
        datatypes::{DataType, Field, Schema, SchemaRef, TimestampNanosecondType},
    },
    catalog::{Session, TableProvider},
    common::{config::ConfigOptions, Column, Result, ScalarValue},
    datasource::MemTable,
    execution::session_state::SessionStateBuilder,
    logical_expr::{
        lit, ColumnarValue, Expr, LogicalPlan, LogicalPlanBuilder, ScalarFunctionArgs, ScalarUDF,
        ScalarUDFImpl, Signature, TableType, Volatility,
    },
    physical_optimizer::PhysicalOptimizerRule,
    physical_plan::ExecutionPlan,
    prelude::SessionContext,
};

/// A rule of the physical optimizer that counts the plans that it gets and changes nothing.
#[derive(Debug, Default)]
struct Counted(AtomicUsize);

impl PhysicalOptimizerRule for Counted {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        _config: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(plan)
    }

    fn name(&self) -> &str {
        "counted"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

/// A graph of `sql` in a session that counts its physical plans.
struct Reusing {
    ctx: SessionContext,
    counted: Arc<Counted>,
    store: ResultStore,
    plan: LogicalPlan,
    graph: QueryGraph,
}

impl Reusing {
    async fn new(sql: &str) -> Self {
        Self::of(context(), store(), sql).await
    }

    async fn of(ctx: SessionContext, store: ResultStore, sql: &str) -> Self {
        let counted = Arc::new(Counted::default());
        let state = SessionStateBuilder::new_from_existing(ctx.state())
            .with_physical_optimizer_rule(counted.clone())
            .build();
        let ctx = SessionContext::new_with_state(state);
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

    /// Runs the graph, and checks its rows against the plan run uncut, and that no node fell
    /// back. The run, and the physical plans that it planned.
    async fn run(&self, values: &Inputs) -> (Run, usize) {
        let before = self.counted.0.load(Ordering::SeqCst);
        let run = self.graph.run(values).await.unwrap();
        let planned = self.counted.0.load(Ordering::SeqCst) - before;
        assert_eq!(
            rows(&run.batches[0]),
            uncut(&self.ctx, &self.plan, values).await
        );
        let fallbacks = self.graph.fallbacks();
        assert!(fallbacks.is_empty(), "{fallbacks:?}");
        (run, planned)
    }

    /// The physical plans of a run with the parameters `params`.
    async fn planned(&self, params: &[(&str, ScalarValue)]) -> usize {
        self.run(&inputs(params, &[])).await.1
    }
}

fn year(year: i64) -> (&'static str, ScalarValue) {
    ("year", ScalarValue::from(year))
}

#[tokio::test]
async fn a_small_node_plans_its_physical_plan_once() {
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE year = $year AND carrier <> $skip GROUP BY carrier ORDER BY carrier";
    let graph = Reusing::new(sql).await;
    let skip = |carrier: &str| ("skip", ScalarValue::from(carrier));
    assert!(graph.planned(&[year(2022), skip("AA")]).await > 0);
    assert_eq!(graph.planned(&[year(2023), skip("DL")]).await, 0);
    assert_eq!(graph.planned(&[year(2024), skip("AA")]).await, 0);
}

/// The node above a materialized scan reads the scan's kept result through its cut, and the
/// node computes for each new value with its plan.
#[tokio::test]
async fn a_node_over_a_cut_plans_its_physical_plan_once() {
    let store = store();
    let options = SourceOptions {
        materialize: true,
        ttl: None,
    };
    store.set_source_options("flights", options);
    let sql = "SELECT carrier, sum(delay) AS late FROM flights \
               WHERE distance >= $far GROUP BY carrier ORDER BY carrier";
    let graph = Reusing::of(context(), store, sql).await;
    let far = |far: i64| ("far", ScalarValue::from(far));
    assert!(graph.planned(&[far(500)]).await > 0);
    assert_eq!(graph.planned(&[far(1000)]).await, 0);
    assert_eq!(graph.planned(&[far(1500)]).await, 0);
}

/// A node reads the rows of a table in memory when it runs, so it reads the rows that replace
/// those of its first run, as a front writes the rows of each frame into its table.
#[tokio::test]
async fn a_node_reads_the_new_rows_of_a_table_in_memory() {
    let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
    let batch = |values: Vec<i64>| {
        RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(values))]).unwrap()
    };
    let table =
        Arc::new(MemTable::try_new(schema.clone(), vec![vec![batch(vec![1, 2, 3])]]).unwrap());
    let ctx = context();
    ctx.register_table("numbers", table.clone()).unwrap();
    let sql = "SELECT sum(n) AS total, count(*) AS rows FROM numbers WHERE n >= $low";
    let graph = Reusing::of(ctx, store(), sql).await;
    let low = |low: i64| ("low", ScalarValue::from(low));
    assert!(graph.planned(&[low(2)]).await > 0);
    *table.batches[0].write().await = vec![batch(vec![10, 20]), batch(vec![30])];
    graph.store.table_changed("numbers");
    assert_eq!(graph.planned(&[low(2)]).await, 0);
    assert_eq!(graph.planned(&[low(15)]).await, 0);
}

/// A call of `now()` reads the start of each run from its cell.
#[tokio::test]
async fn the_time_of_now_is_the_start_of_each_run() {
    let graph = Reusing::new("SELECT now() AS at, count(*) AS n FROM flights").await;
    let mut times = Vec::new();
    let mut planned = Vec::new();
    for _ in 0..3 {
        let before = graph.counted.0.load(Ordering::SeqCst);
        let run = graph.graph.run(&Inputs::default()).await.unwrap();
        planned.push(graph.counted.0.load(Ordering::SeqCst) - before);
        let at = run.batches[0][0].column(0);
        times.push(at.as_primitive::<TimestampNanosecondType>().value(0));
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert!(times[0] < times[1] && times[1] < times[2], "{times:?}");
    assert!(planned[0] > 0);
    assert_eq!(planned[1..], [0, 0]);
    assert!(graph.graph.fallbacks().is_empty());
}

/// A run whose execution fails with the plan that it binds too fails, and the node's plan is
/// free for the next run, which gives its rows without planning.
#[tokio::test]
async fn a_failed_run_leaves_its_plan_to_the_next_run() {
    let sql = "SELECT carrier, sum(year / $d) AS part FROM flights GROUP BY carrier";
    let graph = Reusing::new(sql).await;
    let d = |d: i64| ("d", ScalarValue::from(d));
    assert!(graph.planned(&[d(2)]).await > 0);
    let error = graph.graph.run(&inputs(&[d(0)], &[])).await.unwrap_err();
    assert!(error.to_string().contains("Divide by zero"), "{error}");
    assert_eq!(graph.planned(&[d(5)]).await, 0);
}

/// The session of the tests of avenger's own nodes, with avenger-sql's query planner, rules, and
/// codec.
fn session() -> SessionContext {
    let ctx = context();
    avenger_sql::register(&ctx).unwrap();
    ctx
}

/// The physical plans of the runs of `graph` with each of `params`, in order.
async fn each(graph: &Reusing, params: &[&[(&str, ScalarValue)]]) -> Vec<usize> {
    let mut planned = Vec::new();
    for params in params {
        planned.push(graph.planned(params).await);
    }
    planned
}

/// A table whose rows are not in memory, as far as its type tells: the rows of `flights`.
#[derive(Debug)]
struct Stored(Arc<dyn TableProvider>);

#[async_trait::async_trait]
impl TableProvider for Stored {
    fn schema(&self) -> SchemaRef {
        self.0.schema()
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.0.scan(state, projection, filters, limit).await
    }
}

/// A node that scans a table that is not in memory computes in the session of the graph, and
/// plans at each run.
#[tokio::test]
async fn a_node_over_another_table_plans_at_each_run() {
    let ctx = context();
    let flights = ctx.table_provider("flights").await.unwrap();
    ctx.register_table("stored", Arc::new(Stored(flights)))
        .unwrap();
    let sql = "SELECT carrier, count(*) AS n FROM stored WHERE year = $year GROUP BY carrier";
    let graph = Reusing::of(ctx, store(), sql).await;
    let planned = each(&graph, &[&[year(2022)], &[year(2023)], &[year(2024)]]).await;
    assert!(planned.iter().all(|planned| *planned > 0), "{planned:?}");
}

/// A node over in-memory tables that reads more rows than a batch holds computes with the
/// partitions of the session and still reuses its physical plan across runs.
#[tokio::test]
async fn a_node_over_more_than_a_batch_reuses_its_physical_plan() {
    let ctx = context();
    let mut state = ctx.state();
    (state.config_mut().options_mut())
        .set("datafusion.execution.batch_size", "100")
        .unwrap();
    let ctx = SessionContext::new_with_state(state);
    let sql = "SELECT carrier, count(*) AS n FROM flights WHERE year = $year GROUP BY carrier";
    let graph = Reusing::of(ctx, store(), sql).await;
    let planned = each(&graph, &[&[year(2022)], &[year(2023)], &[year(2024)]]).await;
    assert!(planned[0] > 0, "{planned:?}");
    assert_eq!(&planned[1..], &[0, 0], "{planned:?}");
}

/// Large (> 8,192 rows) in-memory tables reuse physical plans across parameter changes for joins,
/// aggregates, sorts, and window functions while keeping multi-partition execution.
#[tokio::test]
async fn large_memory_tables_reuse_joins_aggregates_sorts_and_windows() {
    use datafusion::arrow::array::Float64Array;

    let n = 10_000usize;
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("grp", DataType::Int64, false),
        Field::new("val", DataType::Float64, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from_iter_values(0..n as i64)),
            Arc::new(Int64Array::from_iter_values((0..n as i64).map(|i| i % 8))),
            Arc::new(Float64Array::from_iter_values(
                (0..n).map(|i| (i % 100) as f64),
            )),
        ],
    )
    .unwrap();
    let dim_schema = Arc::new(Schema::new(vec![
        Field::new("grp", DataType::Int64, false),
        Field::new("weight", DataType::Float64, false),
    ]));
    let dim_batch = RecordBatch::try_new(
        dim_schema.clone(),
        vec![
            Arc::new(Int64Array::from_iter_values(0..8)),
            Arc::new(Float64Array::from_iter_values(
                (0..8).map(|i| (i + 1) as f64),
            )),
        ],
    )
    .unwrap();

    for sql in [
        // HashJoin + Aggregate + Sort over > 8,192 rows
        "SELECT f.grp, sum(f.val * d.weight) AS total \
         FROM big f JOIN dim d ON f.grp = d.grp \
         WHERE f.val >= $min_val \
         GROUP BY f.grp ORDER BY f.grp",
        // Window + Sort over > 8,192 rows
        "SELECT grp, max(rn) AS top_rn FROM ( \
             SELECT grp, row_number() OVER (PARTITION BY grp ORDER BY val DESC, id ASC) AS rn \
             FROM big WHERE val >= $min_val \
         ) GROUP BY grp ORDER BY grp",
    ] {
        let ctx = SessionContext::new();
        let mut state = ctx.state();
        state.config_mut().options_mut().execution.target_partitions = 4;
        let ctx = SessionContext::new_with_state(state);
        ctx.register_table(
            "big",
            Arc::new(MemTable::try_new(schema.clone(), vec![vec![batch.clone()]]).unwrap()),
        )
        .unwrap();
        ctx.register_table(
            "dim",
            Arc::new(MemTable::try_new(dim_schema.clone(), vec![vec![dim_batch.clone()]]).unwrap()),
        )
        .unwrap();
        let graph = Reusing::of(ctx, store(), sql).await;
        let planned = each(
            &graph,
            &[
                &[("min_val", ScalarValue::from(10.0))],
                &[("min_val", ScalarValue::from(50.0))],
                &[("min_val", ScalarValue::from(80.0))],
            ],
        )
        .await;
        assert!(planned[0] > 0, "{sql}: {planned:?}");
        assert_eq!(&planned[1..], &[0, 0], "{sql}: {planned:?}");
    }
}

/// A node whose in-memory table crosses `batch_size` caches and reuses both its small (1-partition)
/// and large (multi-partition) physical plans independently.
#[tokio::test]
async fn a_node_crossing_the_small_threshold_reuses_both_tiers() {
    let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
    let make_batch = |n: usize| {
        RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(Int64Array::from_iter_values(0..n as i64))],
        )
        .unwrap()
    };
    let table = Arc::new(MemTable::try_new(schema.clone(), vec![vec![make_batch(10)]]).unwrap());
    let ctx = SessionContext::new();
    let mut state = ctx.state();
    state.config_mut().options_mut().execution.target_partitions = 4;
    (state.config_mut().options_mut())
        .set("datafusion.execution.batch_size", "50")
        .unwrap();
    let ctx = SessionContext::new_with_state(state);
    ctx.register_table("t", table.clone()).unwrap();
    let graph = Reusing::of(ctx, store(), "SELECT count(*) AS n FROM t WHERE x >= $min").await;

    // 1. Small tier builds once, then reuses.
    assert!(graph.planned(&[("min", ScalarValue::from(2_i64))]).await > 0);
    assert_eq!(graph.planned(&[("min", ScalarValue::from(5_i64))]).await, 0);

    // 2. Grow table above batch_size: large tier builds once, then reuses.
    *table.batches[0].write().await = vec![make_batch(100)];
    graph.store.table_changed("t");
    assert!(graph.planned(&[("min", ScalarValue::from(10_i64))]).await > 0);
    assert_eq!(
        graph.planned(&[("min", ScalarValue::from(20_i64))]).await,
        0
    );

    // 3. Shrink back below batch_size: hits cached small tier with 0 re-plans!
    *table.batches[0].write().await = vec![make_batch(15)];
    graph.store.table_changed("t");
    assert_eq!(graph.planned(&[("min", ScalarValue::from(3_i64))]).await, 0);

    // 4. Grow again: hits cached large tier with 0 re-plans!
    *table.batches[0].write().await = vec![make_batch(120)];
    graph.store.table_changed("t");
    assert_eq!(
        graph.planned(&[("min", ScalarValue::from(30_i64))]).await,
        0
    );
}

/// A shared input reuses its physical plan across runs: `reset_shared_states` clears the shared
/// buffer at each top-level run so the shared input re-executes with the new parameter value.
#[tokio::test]
async fn a_node_with_a_shared_input_reuses_its_physical_plan() {
    let counted = Arc::new(Counted::default());
    let state = SessionStateBuilder::new_from_existing(session().state())
        .with_physical_optimizer_rule(counted.clone())
        .build();
    let ctx = SessionContext::new_with_state(state);
    // An aggregate inside the shared input ensures `InlineShared` keeps the `Shared` node.
    let late = plan(
        &ctx,
        "SELECT carrier, count(*) AS n FROM flights WHERE delay > $late GROUP BY carrier",
    )
    .await;
    let shared = avenger_datafusion_shared::shared(late);
    let twice = LogicalPlanBuilder::from(shared.clone())
        .union(shared)
        .unwrap()
        .build()
        .unwrap();
    let store = store();
    let graph = store.compile(&ctx.state(), vec![twice.clone()]).unwrap();
    let reusing = Reusing {
        ctx,
        counted,
        store,
        plan: twice,
        graph,
    };
    let mut planned = Vec::new();
    for late in [100, 50, 25] {
        let p = reusing
            .planned(&[("late", ScalarValue::from(late as f64))])
            .await;
        planned.push(p);
    }
    assert!(planned[0] > 0, "{planned:?}");
    assert_eq!(&planned[1..], &[0, 0], "{planned:?}");
    assert_eq!(reusing.graph.fallbacks(), Vec::<String>::new());
}

/// A shared input read inside a recursive query replays its cached rows across iterations within
/// one run, and refreshes its rows on the next top-level run when its parameters change.
#[tokio::test]
async fn a_shared_input_inside_a_recursion_reuses_its_physical_plan() {
    use avenger_datafusion_recursive::{data_schema, recursive, work_table_provider, Depth};

    let counted = Arc::new(Counted::default());
    let state = SessionStateBuilder::new_from_existing(session().state())
        .with_physical_optimizer_rule(counted.clone())
        .build();
    let ctx = SessionContext::new_with_state(state);

    // Non-trivial shared aggregate so `InlineShared` keeps `SharedExec`.
    let shared_src = avenger_datafusion_shared::shared(
        plan(
            &ctx,
            "SELECT carrier, count(*) AS n FROM flights WHERE delay > $late GROUP BY carrier",
        )
        .await,
    );
    ctx.register_table(
        "shared_counts",
        ctx.execute_logical_plan(shared_src.clone())
            .await
            .unwrap()
            .into_view(),
    )
    .unwrap();
    // Base reads the shared input once; term reads both the previous iteration and the shared
    // input (forcing intra-run replay via `SharedExec::reset_state`), capped at depth <= 2.
    let base = plan(&ctx, "SELECT carrier, n FROM shared_counts").await;
    ctx.register_table("prev", work_table_provider("prev", data_schema(&base)))
        .unwrap();
    let term = plan(
        &ctx,
        "SELECT p.carrier, p.n + s.n AS n \
         FROM prev p JOIN shared_counts s ON p.carrier = s.carrier",
    )
    .await;
    ctx.deregister_table("prev").unwrap();
    ctx.deregister_table("shared_counts").unwrap();
    let depth = Depth {
        column: "depth".into(),
        lower: lit(0i64),
        upper: Some(lit(2i64)),
    };
    let rec = recursive("prev", base, term, false, Some(depth)).unwrap();

    let store = store();
    let graph = store.compile(&ctx.state(), vec![rec.clone()]).unwrap();
    let reusing = Reusing {
        ctx,
        counted,
        store,
        plan: rec,
        graph,
    };
    let mut planned = Vec::new();
    for late in [100.0, 50.0, 10.0] {
        let p = reusing.planned(&[("late", ScalarValue::from(late))]).await;
        planned.push(p);
    }
    assert!(planned[0] > 0, "{planned:?}");
    assert_eq!(&planned[1..], &[0, 0], "{planned:?}");
    assert_eq!(reusing.graph.fallbacks(), Vec::<String>::new());
}

/// A pipe `IF`, whose branch the query planner chooses for the values of a run, makes its node
/// plan at each run, so the branch follows its variable.
#[tokio::test]
async fn a_node_with_a_pipe_if_plans_at_each_run() {
    let ctx = session();
    let input = plan(&ctx, "SELECT carrier, delay, distance FROM flights").await;
    let data = Arc::new(input.schema().as_arrow().clone());
    ctx.register_table("if_1", leaf_provider("if_1", data))
        .unwrap();
    let branches = vec![
        plan(
            &ctx,
            "SELECT carrier, avg(delay) AS v FROM if_1 GROUP BY carrier",
        )
        .await,
        plan(
            &ctx,
            "SELECT carrier, max(distance) AS v FROM if_1 GROUP BY carrier",
        )
        .await,
    ];
    ctx.deregister_table("if_1").unwrap();
    let selector = plan(&ctx, "SELECT CASE WHEN $show THEN 1 ELSE 2 END").await;
    let chosen = if_node("if_1", input, selector, branches).unwrap();
    let store = store();
    let graph = store.compile(&ctx.state(), vec![chosen.clone()]).unwrap();
    let graph = Reusing {
        ctx: ctx.clone(),
        counted: Arc::new(Counted::default()),
        store,
        plan: chosen,
        graph,
    };
    for show in [true, false, true] {
        graph
            .run(&inputs(&[("show", ScalarValue::from(show))], &[]))
            .await;
    }
}

/// A recursive query of DataFusion computes in the session of the graph, since its work table
/// is not a table in memory, and plans at each run.
#[tokio::test]
async fn a_recursive_query_of_datafusion_plans_at_each_run() {
    let sql = "WITH RECURSIVE t(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM t WHERE n < $top) \
               SELECT count(*) AS c, max(n) AS m FROM t";
    let graph = Reusing::new(sql).await;
    let top = |top: i64| ("top", ScalarValue::from(top));
    let planned = each(&graph, &[&[top(3)], &[top(5)], &[top(7)]]).await;
    assert!(planned.iter().all(|planned| *planned > 0), "{planned:?}");
}

/// avenger's recursion binds its work table to new rows at each execution, so its node plans
/// its physical plan once, and each run gives its rows.
#[tokio::test]
async fn a_recursion_of_avenger_plans_its_physical_plan_once() {
    let graph = Reusing::of(session(), store(), "SELECT 1").await;
    let base = plan(&graph.ctx, "SELECT CAST(0 AS BIGINT) AS n").await;
    let data = avenger_datafusion_recursive::data_schema(&base);
    let work = avenger_datafusion_recursive::work_table_provider("w", data);
    graph.ctx.register_table("w", work).unwrap();
    let term = plan(&graph.ctx, "SELECT n + 1 AS n FROM w WHERE n < $top").await;
    graph.ctx.deregister_table("w").unwrap();
    let recursion = avenger_datafusion_recursive::recursive("w", base, term, false, None).unwrap();
    let counted = LogicalPlanBuilder::from(recursion)
        .aggregate(
            Vec::<Expr>::new(),
            vec![datafusion::functions_aggregate::expr_fn::count(lit(1)).alias("c")],
        )
        .unwrap()
        .build()
        .unwrap();
    let graph = Reusing {
        graph: graph
            .store
            .compile(&graph.ctx.state(), vec![counted.clone()])
            .unwrap(),
        plan: counted,
        ..graph
    };
    let top = |top: i64| ("top", ScalarValue::from(top));
    let planned = each(&graph, &[&[top(3)], &[top(5)], &[top(7)]]).await;
    assert!(planned[0] > 0, "{planned:?}");
    assert_eq!(planned[1..], [0, 0]);
    assert!(graph.graph.fallbacks().is_empty());
}

/// A `DISTINCT` recursion, a recursion with parameterized `WITH DEPTH` bounds, and a recursion
/// whose base reads a materialized cut all reuse their physical plans without falling back.
#[tokio::test]
async fn a_distinct_or_bounded_or_cut_recursion_reuses_its_physical_plan() {
    // 1. DISTINCT recursion with work table
    let graph = Reusing::of(session(), store(), "SELECT 1").await;
    let base = plan(&graph.ctx, "SELECT CAST(0 AS BIGINT) AS n").await;
    let data = avenger_datafusion_recursive::data_schema(&base);
    let work = avenger_datafusion_recursive::work_table_provider("w", data);
    graph.ctx.register_table("w", work).unwrap();
    let term = plan(
        &graph.ctx,
        "SELECT CASE WHEN n < $top THEN n + 1 ELSE 0 END AS n FROM w",
    )
    .await;
    graph.ctx.deregister_table("w").unwrap();
    let recursion = avenger_datafusion_recursive::recursive("w", base, term, true, None).unwrap();
    let counted = LogicalPlanBuilder::from(recursion)
        .aggregate(
            Vec::<Expr>::new(),
            vec![datafusion::functions_aggregate::expr_fn::count(lit(1)).alias("c")],
        )
        .unwrap()
        .build()
        .unwrap();
    let graph = Reusing {
        graph: graph
            .store
            .compile(&graph.ctx.state(), vec![counted.clone()])
            .unwrap(),
        plan: counted,
        ..graph
    };
    let top = |top: i64| ("top", ScalarValue::from(top));
    let planned = each(&graph, &[&[top(2)], &[top(4)], &[top(1)]]).await;
    assert!(planned[0] > 0, "{planned:?}");
    assert_eq!(planned[1..], [0, 0]);
    assert!(graph.graph.fallbacks().is_empty());

    // 2. Parameterized WITH DEPTH bounds keyed by ReuseKey::limits (zero fallbacks)
    let graph = Reusing::of(session(), store(), "SELECT 1").await;
    let base = plan(&graph.ctx, "SELECT CAST(0 AS BIGINT) AS n").await;
    let data = avenger_datafusion_recursive::data_schema(&base);
    let work = avenger_datafusion_recursive::work_table_provider("w", data);
    graph.ctx.register_table("w", work).unwrap();
    let term = plan(&graph.ctx, "SELECT n + 1 AS n FROM w WHERE n < 10").await;
    graph.ctx.deregister_table("w").unwrap();
    let depth = avenger_datafusion_recursive::Depth {
        column: "d".into(),
        lower: Expr::Placeholder(datafusion::logical_expr::expr::Placeholder::new_with_field(
            "$lo".into(),
            Some(Arc::new(Field::new("$lo", DataType::Int64, true))),
        )),
        upper: Some(Expr::Placeholder(
            datafusion::logical_expr::expr::Placeholder::new_with_field(
                "$hi".into(),
                Some(Arc::new(Field::new("$hi", DataType::Int64, true))),
            ),
        )),
    };
    let recursion =
        avenger_datafusion_recursive::recursive("w", base, term, false, Some(depth)).unwrap();
    let counted = LogicalPlanBuilder::from(recursion)
        .aggregate(
            Vec::<Expr>::new(),
            vec![datafusion::functions_aggregate::expr_fn::count(lit(1)).alias("c")],
        )
        .unwrap()
        .build()
        .unwrap();
    let graph = Reusing {
        graph: graph
            .store
            .compile(&graph.ctx.state(), vec![counted.clone()])
            .unwrap(),
        plan: counted,
        ..graph
    };
    let lo = |v: i64| ("lo", ScalarValue::from(v));
    let hi = |v: i64| ("hi", ScalarValue::from(v));
    let planned = each(&graph, &[&[lo(1), hi(3)], &[lo(2), hi(5)], &[lo(1), hi(3)]]).await;
    assert!(planned[0] > 0 && planned[1] > 0, "{planned:?}");
    assert_eq!(planned[2], 0, "{planned:?}");
    assert!(graph.graph.fallbacks().is_empty());

    // 3. Recursion reading a materialized cut input
    let store = store();
    let ctx = session();
    let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
    let batch =
        RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![0i64]))]).unwrap();
    let table: Arc<dyn TableProvider> =
        Arc::new(MemTable::try_new(schema, vec![vec![batch]]).unwrap());
    ctx.register_table("seeds", table).unwrap();
    store.set_source_options(
        "seeds",
        SourceOptions {
            materialize: true,
            ttl: None,
        },
    );
    let graph = Reusing::of(ctx, store, "SELECT 1").await;
    let base = plan(&graph.ctx, "SELECT n FROM seeds").await;
    let data = avenger_datafusion_recursive::data_schema(&base);
    let work = avenger_datafusion_recursive::work_table_provider("w", data);
    graph.ctx.register_table("w", work).unwrap();
    let term = plan(&graph.ctx, "SELECT n + 1 AS n FROM w WHERE n < $top").await;
    graph.ctx.deregister_table("w").unwrap();
    let recursion = avenger_datafusion_recursive::recursive("w", base, term, false, None).unwrap();
    let counted = LogicalPlanBuilder::from(recursion)
        .aggregate(
            Vec::<Expr>::new(),
            vec![datafusion::functions_aggregate::expr_fn::count(lit(1)).alias("c")],
        )
        .unwrap()
        .build()
        .unwrap();
    let graph = Reusing {
        graph: graph
            .store
            .compile(&graph.ctx.state(), vec![counted.clone()])
            .unwrap(),
        plan: counted,
        ..graph
    };
    let planned = each(&graph, &[&[top(2)], &[top(4)], &[top(6)]]).await;
    assert!(planned[0] > 0, "{planned:?}");
    assert_eq!(planned[1..], [0, 0]);
    assert!(graph.graph.fallbacks().is_empty());
}

/// A function that returns its argument after the calls of two executions meet, while it is on,
/// so two runs of one node execute at the same time.
#[derive(Debug)]
struct Meet {
    on: AtomicBool,
    arrived: Mutex<usize>,
    met: Condvar,
    signature: Signature,
}

impl PartialEq for Meet {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Meet {}

impl std::hash::Hash for Meet {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "meet".hash(state);
    }
}

impl ScalarUDFImpl for Meet {
    fn name(&self) -> &str {
        "meet"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(types[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if self.on.load(Ordering::SeqCst) {
            let mut arrived = self.arrived.lock().unwrap();
            *arrived += 1;
            self.met.notify_all();
            let (arrived, waited) = (self.met)
                .wait_timeout_while(arrived, Duration::from_secs(5), |arrived| *arrived < 2)
                .unwrap();
            assert!(
                !waited.timed_out(),
                "the other execution never came: {arrived}"
            );
        }
        Ok(args.args[0].clone())
    }
}

/// Two runs of one node that execute at the same time each give their own rows: one executes the
/// node's plan, and the other plans its own, since a plan writes the values of one run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_runs_of_a_node_give_their_own_rows() {
    let meet = Arc::new(Meet {
        on: AtomicBool::new(false),
        arrived: Mutex::new(0),
        met: Condvar::new(),
        signature: Signature::any(1, Volatility::Immutable),
    });
    let ctx = context();
    ctx.register_udf(ScalarUDF::new_from_shared_impl(meet.clone()));
    let sql = "SELECT carrier, count(*) AS n, sum(meet(delay)) AS late FROM flights \
               WHERE year = $year GROUP BY carrier ORDER BY carrier";
    let graph = Reusing::of(ctx, store(), sql).await;
    assert!(graph.planned(&[year(2022)]).await > 0);
    meet.on.store(true, Ordering::SeqCst);
    let before = graph.counted.0.load(Ordering::SeqCst);
    let (first, second) = (inputs(&[year(2023)], &[]), inputs(&[year(2024)], &[]));
    let (first_run, second_run) = tokio::join!(graph.graph.run(&first), graph.graph.run(&second));
    meet.on.store(false, Ordering::SeqCst);
    assert_eq!(graph.counted.0.load(Ordering::SeqCst) - before, 1);
    for (run, values) in [(first_run, first), (second_run, second)] {
        assert_eq!(
            rows(&run.unwrap().batches[0]),
            uncut(&graph.ctx, &graph.plan, &values).await
        );
    }
    assert!(graph.graph.fallbacks().is_empty());
}

/// avenger's `GROUP ROWS` fills the leaves of its subqueries at each execution, so its node
/// reuses its plan.
#[tokio::test]
async fn a_node_with_group_rows_plans_its_physical_plan_once() {
    use avenger_datafusion_group_rows::{group_rows, leaf_schema, GroupSubquery, SubqueryKind};
    let ctx = session();
    let input = plan(
        &ctx,
        "SELECT carrier, delay FROM flights WHERE year = $year",
    )
    .await;
    let keys = vec![datafusion::logical_expr::col("carrier")];
    let columns: Vec<Expr> = vec![datafusion::logical_expr::col("delay").alias("d")];
    let data = leaf_schema(input.schema(), &columns).unwrap();
    let leaf = avenger_datafusion_group_rows::leaf_provider("rows_1", data);
    ctx.register_table("rows_1", leaf).unwrap();
    let late = plan(&ctx, "SELECT count(*) AS n FROM rows_1 WHERE d >= $least").await;
    ctx.deregister_table("rows_1").unwrap();
    let subqueries = vec![GroupSubquery {
        name: "late".to_string(),
        kind: SubqueryKind::Scalar,
        leaf: "rows_1".to_string(),
        columns,
        plan: late,
    }];
    let grouped = group_rows(input, keys, "keys_1", subqueries).unwrap();
    let graph = Reusing::of(ctx, store(), "SELECT 1").await;
    let graph = Reusing {
        graph: graph
            .store
            .compile(&graph.ctx.state(), vec![grouped.clone()])
            .unwrap(),
        plan: grouped,
        ..graph
    };
    let least = |least: f64| ("least", ScalarValue::from(least));
    let planned = each(
        &graph,
        &[
            &[year(2022), least(30.0)],
            &[year(2023), least(60.0)],
            &[year(2024), least(0.0)],
        ],
    )
    .await;
    assert!(planned[0] > 0);
    assert_eq!(planned[1..], [0, 0]);
}

/// avenger's table functions read the input of each execution, so a node with `impute` reuses
/// its plan.
#[tokio::test]
async fn a_node_with_a_table_function_plans_its_physical_plan_once() {
    let graph = Reusing::of(session(), store(), "SELECT 1").await;
    let input = plan(
        &graph.ctx,
        "SELECT carrier, year, count(*) AS n FROM flights WHERE delay > $late \
         GROUP BY carrier, year",
    )
    .await;
    let column = |name: &str| {
        Column::from(
            input
                .schema()
                .qualified_field_with_unqualified_name(name)
                .unwrap(),
        )
    };
    let call = ImputeCall {
        key: column("year"),
        groups: vec![column("carrier")],
        value: column("n"),
        named: vec![("value".to_string(), Named::Value(lit(0_i64)))],
    };
    let imputed = impute::plan(input, call).unwrap();
    let graph = Reusing {
        graph: graph
            .store
            .compile(&graph.ctx.state(), vec![imputed.clone()])
            .unwrap(),
        plan: imputed,
        ..graph
    };
    let late = |late: f64| ("late", ScalarValue::from(late));
    let planned = each(&graph, &[&[late(100.0)], &[late(105.0)], &[late(50.0)]]).await;
    assert!(planned[0] > 0);
    assert_eq!(planned[1..], [0, 0]);
}

/// A reused plan takes the values of its limits as literals, so a new value builds a plan for
/// it, and a value seen before reuses its plan. A node keeps the plans of eight values. Each run
/// follows a change of the table, so that no run reads the kept result of a run before.
#[tokio::test]
async fn a_new_value_of_a_limit_builds_a_plan_for_it() {
    let sql = "SELECT carrier, delay FROM flights ORDER BY delay, carrier LIMIT $most";
    let graph = &Reusing::new(sql).await;
    let planned = |most: i64| {
        graph.store.table_changed("flights");
        async move { graph.planned(&[("most", ScalarValue::from(most))]).await }
    };
    assert!(planned(3).await > 0);
    assert!(planned(5).await > 0);
    assert_eq!(planned(3).await, 0);
    for most in 10..20 {
        assert!(planned(most).await > 0);
    }
    assert_eq!(planned(19).await, 0);
    // The plan of the first value left the node for the newer ones.
    assert!(planned(3).await > 0);
}

/// The type of a value is part of the key of a prepared plan, so a value of a new type builds a
/// plan for it.
#[tokio::test]
async fn a_value_of_a_new_type_builds_a_plan_for_it() {
    let sql = "SELECT carrier, count(*) AS n FROM flights WHERE delay > $late GROUP BY carrier";
    let graph = Reusing::new(sql).await;
    assert!(graph.planned(&[("late", ScalarValue::from(50_i64))]).await > 0);
    assert_eq!(
        graph.planned(&[("late", ScalarValue::from(60_i64))]).await,
        0
    );
    assert!(graph.planned(&[("late", ScalarValue::from(50.5))]).await > 0);
    assert_eq!(graph.planned(&[("late", ScalarValue::from(60.5))]).await, 0);
}

/// `lag` takes its offset only as a literal, so its plan fails to build with a cell: the node
/// falls back once, gives its rows at each run, and plans at each run from then on.
#[tokio::test]
async fn a_plan_that_fails_to_build_with_cells_falls_back() {
    let sql = "SELECT carrier, delay, lag(delay, $back) OVER (ORDER BY delay, carrier) AS before \
               FROM flights WHERE year = 2023";
    let graph = Reusing::new(sql).await;
    let back = |back: i64| inputs(&[("back", ScalarValue::from(back))], &[]);
    for back in [back(1), back(2), back(1)] {
        let run = graph.graph.run(&back).await.unwrap();
        assert_eq!(
            rows(&run.batches[0]),
            uncut(&graph.ctx, &graph.plan, &back).await
        );
    }
    let fallbacks = graph.graph.fallbacks();
    assert_eq!(fallbacks.len(), 1, "{fallbacks:?}");
}

/// A reuse fallback on one prepared entry does not poison reuse for another entry key on the
/// same node.
#[tokio::test]
async fn a_reuse_fallback_is_scoped_to_its_prepared_entry() {
    use datafusion::common::DataFusionError;

    // Fails physical planning ONLY when the reusable plan holds a `Float64` cell (leaving both
    // the fallback literal-bound plan for `Float64` and the reusable plan for `Int64` intact).
    #[derive(Debug)]
    struct FailOnFloatCell;

    impl PhysicalOptimizerRule for FailOnFloatCell {
        fn optimize(
            &self,
            plan: Arc<dyn ExecutionPlan>,
            _config: &ConfigOptions,
        ) -> Result<Arc<dyn ExecutionPlan>> {
            use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
            use datafusion::physical_expr::{PhysicalExpr, ScalarFunctionExpr};
            let mut found = false;
            let _ = TreeNode::apply(&plan, |node| {
                let schema = node.schema();
                let _ = node.apply_expressions(&mut |expr| {
                    let _ = TreeNode::apply(expr, |e| {
                        if let Some(f) =
                            (e.as_ref() as &dyn std::any::Any).downcast_ref::<ScalarFunctionExpr>()
                        {
                            if f.name().ends_with("late")
                                && f.return_field(&schema)
                                    .is_ok_and(|fld| fld.data_type() == &DataType::Float64)
                            {
                                found = true;
                            }
                        }
                        Ok(TreeNodeRecursion::Continue)
                    });
                    Ok(TreeNodeRecursion::Continue)
                });
                Ok(TreeNodeRecursion::Continue)
            });
            if found {
                return Err(DataFusionError::Plan(
                    "injected Float64 cell failure".into(),
                ));
            }
            Ok(plan)
        }
        fn name(&self) -> &str {
            "fail_on_float_cell"
        }
        fn schema_check(&self) -> bool {
            false
        }
    }

    let base_ctx = context();
    let state = SessionStateBuilder::new_from_existing(base_ctx.state())
        .with_physical_optimizer_rule(Arc::new(FailOnFloatCell))
        .build();
    let ctx = SessionContext::new_with_state(state);
    let sql = "SELECT carrier, count(*) AS n FROM flights WHERE delay > $late GROUP BY carrier";
    let graph = Reusing::of(ctx, store(), sql).await;

    // Float64 entry fails to build with cells and falls back once.
    let f1_inputs = inputs(&[("late", ScalarValue::from(50.5))], &[]);
    let run = graph.graph.run(&f1_inputs).await.unwrap();
    assert_eq!(
        rows(&run.batches[0]),
        uncut(&graph.ctx, &graph.plan, &f1_inputs).await
    );
    assert_eq!(graph.graph.fallbacks().len(), 1);

    // Int64 entry has a different Entry key and still builds and reuses its physical plan!
    let run_int = |v: i64| {
        let graph = &graph;
        async move {
            graph.counted.0.store(0, Ordering::SeqCst);
            let params = inputs(&[("late", ScalarValue::from(v))], &[]);
            let run = graph.graph.run(&params).await.unwrap();
            let planned = graph.counted.0.load(Ordering::SeqCst);
            assert_eq!(
                rows(&run.batches[0]),
                uncut(&graph.ctx, &graph.plan, &params).await
            );
            planned
        }
    };
    assert!(run_int(50).await > 0);
    assert_eq!(
        run_int(60).await,
        0,
        "Int64 entry should reuse despite Float64 fallback"
    );
    assert_eq!(run_int(70).await, 0, "Int64 entry should keep reusing");
    assert_eq!(graph.graph.fallbacks().len(), 1);
}

/// All session-clock functions (`now`, `current_timestamp`, `current_date`, `today`,
/// `current_time`) lower to clock cells so their plans prepare once, reuse their physical plans,
/// and return the session's clock at each run without falling back.
#[tokio::test]
async fn session_clock_functions_prepare_and_reuse_their_physical_plan() {
    let sql = "SELECT carrier, count(*) AS n, \
                      now() AS ts_now, \
                      current_timestamp() AS ts_cur, \
                      current_date() AS d_cur, \
                      today() AS d_today, \
                      current_time() AS t_cur \
               FROM flights WHERE delay > $late GROUP BY carrier";
    let graph = Reusing::new(sql).await;
    let first_params = inputs(&[("late", ScalarValue::from(50_i64))], &[]);
    let second_params = inputs(&[("late", ScalarValue::from(60_i64))], &[]);
    let third_params = inputs(&[("late", ScalarValue::from(70_i64))], &[]);

    graph.counted.0.store(0, Ordering::SeqCst);
    let run1 = graph.graph.run(&first_params).await.unwrap();
    let p1 = graph.counted.0.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(2)).await;
    graph.counted.0.store(0, Ordering::SeqCst);
    let run2 = graph.graph.run(&second_params).await.unwrap();
    let p2 = graph.counted.0.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(2)).await;
    graph.counted.0.store(0, Ordering::SeqCst);
    let run3 = graph.graph.run(&third_params).await.unwrap();
    let p3 = graph.counted.0.load(Ordering::SeqCst);

    assert!(p1 > 0, "first run should plan");
    assert_eq!((p2, p3), (0, 0), "subsequent runs should reuse");
    assert_eq!(graph.graph.fallbacks(), Vec::<String>::new());

    // `now()` and `current_timestamp()` match within each run, and advance across runs.
    let ts_col = |run: &Run, col: usize| {
        run.batches[0][0]
            .column(col)
            .as_primitive::<TimestampNanosecondType>()
            .value(0)
    };
    let ts1 = ts_col(&run1, 2);
    let ts2 = ts_col(&run2, 2);
    let ts3 = ts_col(&run3, 2);
    assert_eq!(ts1, ts_col(&run1, 3));
    assert_eq!(ts2, ts_col(&run2, 3));
    assert!(ts2 > ts1, "{ts1} -> {ts2}");
    assert!(ts3 > ts2, "{ts2} -> {ts3}");
    // `current_date()` and `today()` agree.
    assert_eq!(run1.batches[0][0].column(4), run1.batches[0][0].column(5));
}

#[tokio::test]
async fn switching_private_rows_and_scalars_matches_independent_execution() {
    let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
    let table = Arc::new(MemTable::try_new(schema.clone(), vec![vec![]]).unwrap());
    let ctx = context();
    ctx.register_table("private_input", table.clone()).unwrap();
    let graph = Reusing::of(
        ctx,
        store(),
        "SELECT count(*) AS total, sum(adjusted) AS s FROM (
        SELECT n + $offset AS adjusted, row_number() OVER (ORDER BY n) AS pos
        FROM private_input ORDER BY n LIMIT 2
    ) AS first_two WHERE pos <= 2",
    )
    .await;
    for (i, (values, offset)) in [
        (vec![2, 4], 10i64),
        (vec![3, 5], 20),
        (vec![2, 4], 10),
        (vec![], 20),
        (vec![7, 9], 20),
    ]
    .into_iter()
    .enumerate()
    {
        *table.batches[0].write().await =
            vec![
                RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(values))])
                    .unwrap(),
            ];
        graph.store.table_changed("private_input");
        let plans = graph
            .planned(&[("offset", ScalarValue::from(offset))])
            .await;
        if i > 0 {
            assert_eq!(plans, 0, "change {i}");
        }
    }
}

/// A module-style `Materialized` table provider caches its rows in an immutable `MemTable`, so
/// queries scanning it reuse their physical plan after the first run.
#[tokio::test]
async fn materialized_table_reuses_its_physical_plan() {
    let ctx = context();
    let inner = plan(&ctx, "SELECT carrier, delay FROM flights").await;
    let mat = Arc::new(avenger_datafusion_shared::materialized::Materialized::new(
        inner,
    ));
    ctx.register_table("mat_flights", mat).unwrap();
    let graph = Reusing::of(
        ctx,
        store(),
        "SELECT carrier, count(*) AS n FROM mat_flights WHERE delay > $late GROUP BY carrier",
    )
    .await;
    let p1 = graph.planned(&[("late", ScalarValue::from(10_i64))]).await;
    let p2 = graph.planned(&[("late", ScalarValue::from(30_i64))]).await;
    let p3 = graph.planned(&[("late", ScalarValue::from(50_i64))]).await;
    assert!(p1 > 0, "first run should build physical plan");
    assert_eq!((p2, p3), (0, 0), "subsequent runs should reuse");
    assert!(graph.graph.fallbacks().is_empty());
}
