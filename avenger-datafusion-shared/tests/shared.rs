//! A shared input runs once for all its readers, and a cheap input is computed again in place.

use std::sync::Arc;

use avenger_datafusion_shared::{
    GuardedPushDownFilter, InlineShared, PruneShared, SharedExtensionPlanner, shared,
};
use datafusion::arrow::util::pretty::pretty_format_batches;
use datafusion::catalog::Session;
use datafusion::common::Result;
use datafusion::execution::SessionStateBuilder;
use datafusion::execution::context::QueryPlanner;
use datafusion::logical_expr::{LogicalPlan, LogicalPlanBuilder};
use datafusion::physical_plan::ExecutionPlan;
use datafusion::physical_planner::{DefaultPhysicalPlanner, PhysicalPlanner};
use datafusion::prelude::SessionContext;

#[derive(Debug)]
struct Planner;

#[async_trait::async_trait]
impl QueryPlanner for Planner {
    async fn create_physical_plan(
        &self,
        plan: &LogicalPlan,
        session: &dyn Session,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        DefaultPhysicalPlanner::with_extension_planners(vec![Arc::new(
            SharedExtensionPlanner::default(),
        )])
        .create_physical_plan(plan, session)
        .await
    }
}

async fn context() -> Result<SessionContext> {
    let state = SessionStateBuilder::new()
        .with_default_features()
        .with_query_planner(Arc::new(Planner))
        .build();
    // The guard in the place of DataFusion's pushdown of filters, as avenger-sql's sessions have it.
    let rules = (state.optimizers().iter())
        .map(|rule| match rule.name() {
            "push_down_filter" => Arc::new(GuardedPushDownFilter::default()) as _,
            _ => Arc::clone(rule),
        })
        .collect();
    let state = SessionStateBuilder::new_from_existing(state)
        .with_optimizer_rules(rules)
        .build();
    let ctx = SessionContext::new_with_state(state);
    ctx.add_optimizer_rule(Arc::new(InlineShared));
    ctx.add_optimizer_rule(Arc::new(PruneShared));
    ctx.sql("CREATE TABLE t AS VALUES (1), (2), (3)")
        .await?
        .collect()
        .await?;
    Ok(ctx)
}

/// The physical plan, and the number of rows and of distinct values of `r`, of the union of two
/// readers of the input `sql`.
async fn union_of_two_readers(ctx: &SessionContext, sql: &str) -> Result<(String, String)> {
    let input = shared(ctx.sql(sql).await?.into_unoptimized_plan());
    let plan = LogicalPlanBuilder::from(input.clone())
        .union(input)?
        .build()?;
    let df = ctx.execute_logical_plan(plan).await?;
    ctx.register_table("readers", df.into_view())?;
    let sql = "SELECT count(*) AS n, count(DISTINCT r) AS distinct FROM readers";
    let explain = ctx.sql(&format!("EXPLAIN {sql}")).await?.collect().await?;
    let rows = ctx.sql(sql).await?.collect().await?;
    ctx.deregister_table("readers")?;
    Ok((
        pretty_format_batches(&explain)?.to_string(),
        pretty_format_batches(&rows)?.to_string(),
    ))
}

#[tokio::test]
async fn the_readers_of_a_volatile_input_read_one_run() -> Result<()> {
    let ctx = context().await?;
    let (explain, rows) = union_of_two_readers(&ctx, "SELECT random() AS r FROM t").await?;
    assert!(explain.contains("SharedExec"), "{explain}");
    // Six rows of three values: each reader reads the same three random numbers.
    assert!(rows.contains("| 6 | 3        |"), "{rows}");
    Ok(())
}

#[tokio::test]
async fn a_filtered_scan_of_a_memory_table_is_computed_again() -> Result<()> {
    let ctx = context().await?;
    let sql = "SELECT column1 AS r FROM t WHERE column1 > 1";
    let (explain, rows) = union_of_two_readers(&ctx, sql).await?;
    assert!(!explain.contains("SharedExec"), "{explain}");
    assert!(rows.contains("| 4 | 2        |"), "{rows}");
    Ok(())
}

/// The id of the shared node `plan`.
fn id(plan: &LogicalPlan) -> u64 {
    let LogicalPlan::Extension(extension) = plan else {
        panic!("a shared node, not {plan}");
    };
    let node = extension.node.as_any();
    node.downcast_ref::<avenger_datafusion_shared::SharedNode>()
        .expect("a shared node")
        .id
}

#[tokio::test]
async fn equal_inputs_give_equal_ids_and_volatile_inputs_ids_of_their_own() -> Result<()> {
    let ctx = context().await?;
    let plan = |sql: &'static str| {
        let ctx = ctx.clone();
        async move {
            Ok::<_, datafusion::error::DataFusionError>(ctx.sql(sql).await?.into_unoptimized_plan())
        }
    };
    // Two plans of one query, as two analyses of one script make them, share an id.
    let sql = "SELECT column1 * 2 AS r FROM t WHERE column1 > 1";
    let (a, b) = (shared(plan(sql).await?), shared(plan(sql).await?));
    assert_eq!(id(&a), id(&b));
    assert_eq!(
        format!("{}", a.display_indent()),
        format!("{}", b.display_indent())
    );
    // Another input has another id.
    let other = shared(plan("SELECT column1 * 3 AS r FROM t").await?);
    assert_ne!(id(&a), id(&other));
    // Two copies of a volatile input never share a run.
    let sql = "SELECT random() AS r FROM t";
    let (a, b) = (shared(plan(sql).await?), shared(plan(sql).await?));
    assert_ne!(id(&a), id(&b));
    Ok(())
}

/// The names of the columns of the input of each shared node of `plan`, optimized in `ctx`, and
/// the rows of `plan`.
async fn shared_columns(
    ctx: &SessionContext,
    plan: LogicalPlan,
) -> Result<(Vec<Vec<String>>, String)> {
    use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
    let optimized = ctx.state().optimize(&plan)?;
    let mut columns = Vec::new();
    optimized.apply(|node| {
        if let LogicalPlan::Extension(extension) = node {
            let node = extension.node.as_any();
            if let Some(node) = node.downcast_ref::<avenger_datafusion_shared::SharedNode>() {
                let names = node
                    .input
                    .schema()
                    .fields()
                    .iter()
                    .map(|f| f.name().clone());
                columns.push(names.collect());
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    let rows = ctx.execute_logical_plan(plan).await?.collect().await?;
    Ok((columns, pretty_format_batches(&rows)?.to_string()))
}

/// A shared input of three columns, which an aggregate computes, so it stays shared.
async fn three_columns(ctx: &SessionContext) -> Result<LogicalPlan> {
    let sql = "SELECT column1 AS a, column1 * 2 AS b, column1 * 3 AS c FROM t GROUP BY column1";
    Ok(shared(ctx.sql(sql).await?.into_unoptimized_plan()))
}

#[tokio::test]
async fn a_shared_input_computes_the_columns_that_its_readers_read() -> Result<()> {
    use datafusion::functions_aggregate::expr_fn::sum;
    use datafusion::prelude::col;
    let ctx = context().await?;
    let input = three_columns(&ctx).await?;
    // One reader takes `a`, and the other sums `b`, so no reader reads `c`.
    let left = LogicalPlanBuilder::from(input.clone())
        .project(vec![col("a")])?
        .build()?;
    let right = LogicalPlanBuilder::from(input)
        .aggregate(
            Vec::<datafusion::logical_expr::Expr>::new(),
            vec![sum(col("b")).alias("total")],
        )?
        .build()?;
    let plan = LogicalPlanBuilder::from(left)
        .cross_join(right)?
        .sort(vec![col("a").sort(true, false)])?
        .build()?;
    let (columns, rows) = shared_columns(&ctx, plan).await?;
    assert!(!columns.is_empty());
    for names in &columns {
        assert_eq!(names, &["a", "b"]);
    }
    let expected = "\
+---+-------+
| a | total |
+---+-------+
| 1 | 12    |
| 2 | 12    |
| 3 | 12    |
+---+-------+";
    assert_eq!(rows, expected);
    Ok(())
}

#[tokio::test]
async fn a_filter_keeps_the_predicate_and_the_columns_its_parent_reads() -> Result<()> {
    use datafusion::optimizer::{OptimizerContext, OptimizerRule};
    use datafusion::prelude::{col, lit};
    let ctx = context().await?;
    let input = three_columns(&ctx).await?;
    // The projection above the filter reads a. The filter itself needs b.
    let left = LogicalPlanBuilder::from(input.clone())
        .filter(col("b").gt(lit(2)))?
        .project(vec![col("a")])?
        .build()?;
    let right = LogicalPlanBuilder::from(input)
        .project(vec![col("a").alias("other")])?
        .build()?;
    let plan = LogicalPlanBuilder::from(left).cross_join(right)?.build()?;
    let pruned = PruneShared.rewrite(plan, &OptimizerContext::new())?;
    assert!(pruned.transformed, "{}", pruned.data.display_indent());
    let (columns, _) = shared_columns(&ctx, pruned.data).await?;
    assert!(columns.iter().all(|c| c == &["a", "b"]), "{columns:?}");
    Ok(())
}

/// The analyzer coerces the results of a `CASE` of two string types to one type, which is not
/// the type that the expression had when its input became shared. The shared node tells the
/// coerced type of the column, as its input does, so the plans of its readers run.
#[tokio::test]
async fn a_shared_input_takes_the_types_that_the_analyzer_coerces() -> Result<()> {
    use datafusion::arrow::datatypes::DataType;
    use datafusion::common::ScalarValue;
    use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
    use datafusion::functions_aggregate::expr_fn::count;
    use datafusion::logical_expr::{Expr, expr::Case};
    use datafusion::prelude::{col, lit};
    let ctx = context().await?;
    let label = Expr::Case(Case::new(
        None,
        vec![(
            Box::new(col("column1").gt(lit(1_i64))),
            Box::new(lit(ScalarValue::Utf8(Some("many".into())))),
        )],
        Some(Box::new(lit(ScalarValue::Utf8View(Some("one".into()))))),
    ))
    .alias("label");
    // An aggregate computes the input, so it stays shared.
    let input = LogicalPlanBuilder::from(ctx.table("t").await?.into_unoptimized_plan())
        .project(vec![label])?
        .aggregate(vec![col("label")], vec![count(lit(1_i64)).alias("n")])?
        .build()?;
    assert_eq!(input.schema().field(0).data_type(), &DataType::Utf8);
    let input = shared(input);
    let plan = LogicalPlanBuilder::from(input.clone())
        .union(input)?
        .sort(vec![col("label").sort(true, false)])?
        .build()?;
    let mut types = Vec::new();
    ctx.state().optimize(&plan)?.apply(|node| {
        if let LogicalPlan::Extension(extension) = node {
            let input = extension.node.inputs()[0]
                .schema()
                .field(0)
                .data_type()
                .clone();
            types.push((extension.node.schema().field(0).data_type().clone(), input));
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    assert_eq!(
        types,
        vec![(DataType::Utf8View, DataType::Utf8View); 2],
        "the type of the node, and of its input"
    );
    let rows = ctx.execute_logical_plan(plan).await?.collect().await?;
    let expected = "\
+-------+---+
| label | n |
+-------+---+
| many  | 2 |
| many  | 2 |
| one   | 1 |
| one   | 1 |
+-------+---+";
    assert_eq!(pretty_format_batches(&rows)?.to_string(), expected);
    Ok(())
}

/// The number of rows, and of distinct values of `r`, of the recursive query `sql`, which reads
/// the shared volatile input `s` of the rows of `t`, with its column `x` and a random `r`.
async fn recursion_over_a_shared_input(sql: &str) -> Result<String> {
    let ctx = context().await?;
    let input = shared(
        ctx.sql("SELECT column1 AS x, random() AS r FROM t")
            .await?
            .into_unoptimized_plan(),
    );
    ctx.register_table("s", ctx.execute_logical_plan(input).await?.into_view())?;
    let explain = ctx.sql(&format!("EXPLAIN {sql}")).await?.collect().await?;
    let explain = pretty_format_batches(&explain)?.to_string();
    assert!(explain.contains("SharedExec"), "{explain}");
    let rows = ctx.sql(sql).await?.collect().await?;
    Ok(pretty_format_batches(&rows)?.to_string())
}

#[tokio::test]
async fn a_reader_inside_a_recursive_term_reads_one_run_in_each_iteration() -> Result<()> {
    // 1 + 3 + 9 + 27 rows. The base gives 0.0, and each iteration the same three random numbers.
    let sql = "WITH RECURSIVE w(n, x, r) AS (SELECT 0 AS n, 0 AS x, 0.0 AS r UNION ALL \
               SELECT w.n + 1, s.x, s.r FROM w CROSS JOIN s WHERE w.n < 3) \
               SELECT count(*) AS n, count(DISTINCT r) AS runs FROM w";
    let rows = recursion_over_a_shared_input(sql).await?;
    assert!(rows.contains("| 40 | 4    |"), "{rows}");
    Ok(())
}

#[tokio::test]
async fn a_reader_in_the_base_and_one_in_the_term_read_one_run() -> Result<()> {
    // 1 + 3 + 9 + 27 rows, whose values of `r` are the three of the one run.
    let sql = "WITH RECURSIVE w(n, x, r) AS (SELECT 0 AS n, x, r FROM s WHERE x = 1 UNION ALL \
               SELECT w.n + 1, s.x, s.r FROM w CROSS JOIN s WHERE w.n < 3) \
               SELECT count(*) AS n, count(DISTINCT r) AS runs FROM w";
    let rows = recursion_over_a_shared_input(sql).await?;
    assert!(rows.contains("| 40 | 3    |"), "{rows}");
    Ok(())
}

/// A context with the shared volatile input `s` of the rows of `t`, with its column `x` and a
/// random `r`.
async fn context_with_s() -> Result<SessionContext> {
    let ctx = context().await?;
    let input = shared(
        ctx.sql("SELECT column1 AS x, random() AS r FROM t")
            .await?
            .into_unoptimized_plan(),
    );
    ctx.register_table("s", ctx.execute_logical_plan(input).await?.into_view())?;
    Ok(ctx)
}

#[tokio::test]
async fn a_filter_that_names_no_column_stays_above_its_reader() -> Result<()> {
    let ctx = context_with_s().await?;
    // In the shared input, the filter would leave both readers without rows, or neither.
    let sql = "SELECT x, r FROM s WHERE random() < 0.0 UNION ALL SELECT x, r FROM s";
    let rows = ctx.sql(sql).await?.collect().await?;
    assert_eq!(rows.iter().map(|batch| batch.num_rows()).sum::<usize>(), 3);
    Ok(())
}

#[tokio::test]
async fn a_placeholder_over_one_reader_stays_above_it_and_the_passes_settle() -> Result<()> {
    let ctx = context_with_s().await?;
    let sql = "SELECT x, r FROM s WHERE $show = 1 UNION ALL SELECT x, r FROM s";
    let plan = ctx.sql(sql).await?.into_unoptimized_plan();
    let optimized = ctx.state().optimize(&plan)?;
    let text = format!("{}", optimized.display_indent());
    // The filtered reader comes first, so nothing after its shared node reads the placeholder.
    let (above, below) = text.split_once("Shared:").expect("a shared node");
    assert!(above.contains("$show"), "{text}");
    assert!(!below.contains("$show"), "{text}");
    let again = ctx.state().optimize(&optimized)?;
    assert_eq!(format!("{}", again.display_indent()), text);
    Ok(())
}

/// The rows of a reader with `LIMIT 1` and of a full reader of one shared input of eight batches,
/// each partition run to its end in turn, the limited one first, under a memory pool that holds
/// about two batches.
#[tokio::test]
async fn a_reader_that_stops_early_frees_the_batches_of_the_others() -> Result<()> {
    use datafusion::arrow::array::{Int64Array, RecordBatch};
    use datafusion::arrow::datatypes::{DataType, Field, Schema};
    use datafusion::datasource::{MemTable, provider_as_source};
    use datafusion::execution::runtime_env::RuntimeEnvBuilder;
    use datafusion::prelude::SessionConfig;
    use futures::TryStreamExt;

    let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
    let batches: Vec<RecordBatch> = (0..8)
        .map(|n| {
            let values: Vec<i64> = (0..8192).map(|i| n * 8192 + i).collect();
            RecordBatch::try_new(
                Arc::clone(&schema),
                vec![Arc::new(Int64Array::from(values))],
            )
        })
        .collect::<std::result::Result<_, _>>()?;
    let size = batches[0].get_array_memory_size();
    let table = MemTable::try_new(Arc::clone(&schema), vec![batches])?;
    let runtime = RuntimeEnvBuilder::new()
        .with_memory_limit(size * 5 / 2, 1.0)
        .build_arc()?;
    let state = SessionStateBuilder::new()
        .with_default_features()
        .with_config(SessionConfig::new().with_target_partitions(1))
        .with_runtime_env(runtime)
        .with_query_planner(Arc::new(Planner))
        .build();
    let ctx = SessionContext::new_with_state(state);
    let scan =
        LogicalPlanBuilder::scan("big", provider_as_source(Arc::new(table)), None)?.build()?;
    let input = shared(scan);
    let limited = LogicalPlanBuilder::from(input.clone())
        .limit(0, Some(1))?
        .build()?;
    let plan = LogicalPlanBuilder::from(limited).union(input)?.build()?;
    let physical = ctx.state().create_physical_plan(&plan).await?;
    assert_eq!(physical.properties().partitioning.partition_count(), 2);
    let mut rows = Vec::new();
    for partition in 0..2 {
        let stream = physical.execute(partition, ctx.task_ctx())?;
        let batches: Vec<RecordBatch> = stream.try_collect().await?;
        rows.push(batches.iter().map(RecordBatch::num_rows).sum::<usize>());
    }
    assert_eq!(rows, [1, 8 * 8192]);
    Ok(())
}

#[tokio::test]
async fn reset_shared_states_reruns_shared_and_diamond_nested_inputs() -> Result<()> {
    use avenger_datafusion_shared::reset_shared_states;
    use datafusion::arrow::array::{Float64Array, RecordBatch};
    use datafusion::physical_plan::{collect, execution_plan::reset_plan_states};

    let ctx = context().await?;
    // Inner shared input produces 3 random numbers; outer shared input aggregates inner;
    // top-level plan reads BOTH inner directly and outer twice (diamond + nesting).
    let inner = shared(
        ctx.sql("SELECT column1 AS x, random() AS r FROM t")
            .await?
            .into_unoptimized_plan(),
    );
    ctx.register_table(
        "inner_s",
        ctx.execute_logical_plan(inner).await?.into_view(),
    )?;
    let outer = shared(
        ctx.sql("SELECT sum(r) AS s FROM inner_s")
            .await?
            .into_unoptimized_plan(),
    );
    ctx.register_table(
        "outer_s",
        ctx.execute_logical_plan(outer).await?.into_view(),
    )?;
    let df = ctx
        .sql(
            "SELECT (SELECT sum(r) FROM inner_s) AS direct_sum, \
                    (SELECT s FROM outer_s) AS outer_a, \
                    (SELECT s FROM outer_s) AS outer_b",
        )
        .await?;
    let physical = df.create_physical_plan().await?;

    let mut run_sums = Vec::new();
    for _ in 0..3 {
        let reset = reset_plan_states(Arc::clone(&physical))?;
        reset_shared_states(&reset).await?;
        let batches: Vec<RecordBatch> = collect(reset, ctx.task_ctx()).await?;
        let direct = batches[0]
            .column(0)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .value(0);
        let a = batches[0]
            .column(1)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .value(0);
        let b = batches[0]
            .column(2)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .value(0);
        // Within one run, every reader (direct + both outer readers) sees the SAME random run.
        assert!((direct - a).abs() < 1e-12, "{direct} vs {a}");
        assert!((a - b).abs() < 1e-12, "{a} vs {b}");
        run_sums.push(direct);
    }
    // Across top-level runs, reset_shared_states re-executes inner_s and gets fresh random values.
    assert_ne!(run_sums[0], run_sums[1]);
    assert_ne!(run_sums[1], run_sums[2]);
    Ok(())
}

#[tokio::test]
async fn reset_shared_states_preserves_early_stop_and_reexecutes_cleanly() -> Result<()> {
    use avenger_datafusion_shared::reset_shared_states;
    use datafusion::arrow::array::{Float64Array, RecordBatch};
    use datafusion::physical_plan::{collect, execution_plan::reset_plan_states};

    let ctx = context_with_s().await?;
    let df = ctx
        .sql(
            "SELECT r FROM (SELECT r FROM s LIMIT 1) \
             UNION ALL \
             SELECT r FROM s",
        )
        .await?;
    let physical = df.create_physical_plan().await?;

    let mut distinct_per_run = Vec::new();
    for _ in 0..3 {
        let reset = reset_plan_states(Arc::clone(&physical))?;
        reset_shared_states(&reset).await?;
        let batches: Vec<RecordBatch> = collect(reset, ctx.task_ctx()).await?;
        let vals: Vec<f64> = batches
            .iter()
            .flat_map(|b| {
                b.column(0)
                    .as_any()
                    .downcast_ref::<Float64Array>()
                    .unwrap()
                    .values()
                    .iter()
                    .copied()
            })
            .collect();
        // 1 row from LIMIT 1 + 3 rows from full scan, and the first row equals one of the 3.
        assert_eq!(vals.len(), 4);
        assert!(vals[1..].contains(&vals[0]), "{vals:?}");
        distinct_per_run.push(vals[0]);
    }
    assert_ne!(distinct_per_run[0], distinct_per_run[1]);
    Ok(())
}

#[test]
fn a_repeated_producer_reads_its_argument_once_and_has_a_stable_id() -> Result<()> {
    use avenger_datafusion_shared::TableArguments;
    let input = LogicalPlanBuilder::empty(true).build()?;
    let mut arguments = TableArguments::default();
    let producer = shared(arguments.bind(input.clone()));
    let pair = |plan: LogicalPlan| {
        LogicalPlanBuilder::from(plan.clone())
            .cross_join(plan)?
            .build()
    };
    assert_eq!(
        arguments.finish(pair(producer)?)?,
        pair(shared(input.clone()))?
    );

    // A direct read alongside the producer is a second consumer of the argument.
    let both = |arg: LogicalPlan| {
        LogicalPlanBuilder::from(pair(shared(arg.clone()))?)
            .cross_join(arg)?
            .build()
    };
    let mut arguments = TableArguments::default();
    let plan = both(arguments.bind(input.clone()))?;
    assert_eq!(arguments.finish(plan)?, both(shared(input))?);
    Ok(())
}
