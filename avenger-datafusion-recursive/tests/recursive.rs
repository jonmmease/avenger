//! A recursion gives its base, then runs its term over the rows of the iteration before until an
//! iteration gives no row, with the depth of its rows, their bounds, and a limit of iterations.

use std::collections::HashMap;
use std::sync::Arc;

use avenger_datafusion_recursive::{
    Depth, ITERATION_LIMIT, RecursiveExtensionPlanner, RecursiveNode, data_schema, recursive,
    work_table,
};
use avenger_datafusion_shared::{GuardedPushDownFilter, SharedExtensionPlanner, shared};
use datafusion::arrow::util::pretty::pretty_format_batches;
use datafusion::catalog::Session;
use datafusion::common::Result;
use datafusion::common::{ParamValues, ScalarValue};
use datafusion::execution::SessionStateBuilder;
use datafusion::execution::context::QueryPlanner;
use datafusion::logical_expr::{Extension, LogicalPlan, lit, placeholder};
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
        DefaultPhysicalPlanner::with_extension_planners(vec![
            Arc::new(RecursiveExtensionPlanner),
            Arc::new(SharedExtensionPlanner::default()),
        ])
        .create_physical_plan(plan, session)
        .await
    }
}

fn context() -> SessionContext {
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
    SessionContext::new_with_state(state)
}

/// The plan of `sql`.
async fn plan(ctx: &SessionContext, sql: &str) -> Result<LogicalPlan> {
    Ok(ctx.sql(sql).await?.into_unoptimized_plan())
}

/// The recursion `name` of the base `base` and of the term `term`, two queries, where the term
/// reads the rows of the iteration before as the table `view`.
async fn recursion(
    ctx: &SessionContext,
    name: &str,
    view: &str,
    base: &str,
    term: &str,
    distinct: bool,
    depth: Option<Depth>,
) -> Result<LogicalPlan> {
    let base = plan(ctx, base).await?;
    let scan = work_table(name, data_schema(&base))?;
    ctx.register_table(view, ctx.execute_logical_plan(scan).await?.into_view())?;
    let term = plan(ctx, term).await?;
    ctx.deregister_table(view)?;
    recursive(name, base, term, distinct, depth)
}

/// The rows of `plan`, as a table.
async fn rows(ctx: &SessionContext, plan: LogicalPlan) -> Result<String> {
    let batches = ctx.execute_logical_plan(plan).await?.collect().await?;
    Ok(pretty_format_batches(&batches)?.to_string())
}

/// The rows of the query `sql` over the recursion `plan` as the table `r`.
async fn query(ctx: &SessionContext, recursion: LogicalPlan, sql: &str) -> Result<String> {
    ctx.register_table("r", ctx.execute_logical_plan(recursion).await?.into_view())?;
    let result = rows(ctx, plan(ctx, sql).await?).await;
    ctx.deregister_table("r")?;
    result
}

/// The lines of a table of rows, without its borders.
fn lines(table: &str) -> Vec<String> {
    (table.lines())
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            cells.join(" ")
        })
        .collect()
}

fn depth(lower: i64, upper: Option<i64>) -> Option<Depth> {
    Some(Depth {
        column: "depth".to_string(),
        lower: lit(lower),
        upper: upper.map(lit),
    })
}

#[tokio::test]
async fn union_all_runs_the_term_until_an_iteration_gives_no_row() -> Result<()> {
    let ctx = context();
    let base = "SELECT 1 AS n";
    let term = "SELECT n + 1 AS n FROM w WHERE n < 3";
    let plan = recursion(&ctx, "t", "w", base, term, false, None).await?;
    assert_eq!(lines(&rows(&ctx, plan).await?), ["n", "1", "2", "3"]);
    Ok(())
}

#[tokio::test]
async fn union_distinct_leaves_out_the_rows_that_the_result_holds() -> Result<()> {
    let ctx = context();
    // The cycle 0, 1, ..., 4, 0 ends at the second 0.
    let base = "SELECT 0 AS n";
    let term = "SELECT (n + 1) % 5 AS n FROM w";
    let plan = recursion(&ctx, "t", "w", base, term, true, None).await?;
    assert_eq!(
        lines(&rows(&ctx, plan).await?),
        ["n", "0", "1", "2", "3", "4"]
    );
    Ok(())
}

#[tokio::test]
async fn the_depth_is_the_number_of_the_iteration_of_each_arm() -> Result<()> {
    let ctx = context();
    // The arm `SELECT 99` reads no row of the iteration before, and has the depth of its
    // iteration.
    let base = "SELECT 1 AS n";
    let term = "SELECT n + 1 AS n FROM w WHERE n < 3 UNION ALL SELECT 99";
    let plan = recursion(&ctx, "t", "w", base, term, false, depth(0, Some(2))).await?;
    let sorted = query(&ctx, plan, "SELECT * FROM r ORDER BY depth, n").await?;
    assert_eq!(
        lines(&sorted),
        ["n depth", "1 0", "2 1", "99 1", "3 2", "99 2"]
    );
    Ok(())
}

#[tokio::test]
async fn distinct_does_not_compare_the_depth() -> Result<()> {
    let ctx = context();
    // The 0 of the third iteration is the 0 of the base at another depth, and ends the recursion.
    let base = "SELECT 0 AS n";
    let term = "SELECT (n + 1) % 3 AS n FROM w";
    let plan = recursion(&ctx, "t", "w", base, term, true, depth(0, None)).await?;
    assert_eq!(
        lines(&rows(&ctx, plan).await?),
        ["n depth", "0 0", "1 1", "2 2"]
    );
    Ok(())
}

#[tokio::test]
async fn the_bounds_of_the_depth_give_the_iterations_whose_rows_go_out() -> Result<()> {
    let ctx = context();
    let base = "SELECT 0 AS n";
    let endless = "SELECT n + 1 AS n FROM w";
    let cases = [
        (depth(0, Some(2)), vec!["n depth", "0 0", "1 1", "2 2"]),
        (depth(1, Some(3)), vec!["n depth", "1 1", "2 2", "3 3"]),
        (depth(0, Some(0)), vec!["n depth", "0 0"]),
    ];
    for (depth, expected) in cases {
        let plan = recursion(&ctx, "t", "w", base, endless, false, depth).await?;
        assert_eq!(lines(&rows(&ctx, plan).await?), expected);
    }
    // An unbounded upper bound, over a term that ends.
    let term = "SELECT n + 1 AS n FROM w WHERE n < 4";
    let plan = recursion(&ctx, "t", "w", base, term, false, depth(2, None)).await?;
    assert_eq!(
        lines(&rows(&ctx, plan).await?),
        ["n depth", "2 2", "3 3", "4 4"]
    );
    // A lower bound above the upper bound, which the planner finds.
    let plan = recursion(&ctx, "t", "w", base, term, false, depth(3, Some(2))).await?;
    let error = rows(&ctx, plan).await.unwrap_err();
    assert!(
        error.to_string().contains("no larger than upper bound"),
        "{error}"
    );
    Ok(())
}

/// A bound of a placeholder takes the value of its parameter before the node is planned.
#[tokio::test]
async fn a_bound_of_a_placeholder_takes_its_parameter() -> Result<()> {
    let ctx = context();
    let base = "SELECT 0 AS n";
    let term = "SELECT n + 1 AS n FROM w";
    let bounded = Some(Depth {
        column: "depth".to_string(),
        lower: lit(0i64),
        upper: Some(placeholder("$max")),
    });
    let plan = recursion(&ctx, "t", "w", base, term, false, bounded).await?;
    for (max, want) in [
        (1, vec!["n depth", "0 0", "1 1"]),
        (0, vec!["n depth", "0 0"]),
    ] {
        let params = ParamValues::Map(HashMap::from([(
            "max".to_string(),
            ScalarValue::Int64(Some(max)).into(),
        )]));
        let bound = plan.clone().with_param_values(params)?;
        assert_eq!(lines(&rows(&ctx, bound).await?), want);
    }
    Ok(())
}

/// The node of the bytes of a node, over its inputs, is the node, with a bound of a placeholder
/// that still takes its parameter.
#[tokio::test]
async fn the_bytes_of_a_node_give_the_node() -> Result<()> {
    let ctx = context();
    let bounded = Some(Depth {
        column: "depth".to_string(),
        lower: lit(1i64),
        upper: Some(placeholder("$max")),
    });
    let plan = recursion(
        &ctx,
        "t",
        "w",
        "SELECT 0 AS n",
        "SELECT n + 1 AS n FROM w",
        true,
        bounded,
    )
    .await?;
    let LogicalPlan::Extension(extension) = &plan else {
        panic!("a recursion: {plan}");
    };
    let node = extension
        .node
        .as_any()
        .downcast_ref::<RecursiveNode>()
        .unwrap();
    let read = RecursiveNode::from_bytes(&node.to_bytes()?, node.base.clone(), node.term.clone())?;
    assert_eq!((&read.name, read.distinct), (&node.name, node.distinct));
    let read = LogicalPlan::Extension(Extension {
        node: Arc::new(read),
    });
    let params = ParamValues::Map(HashMap::from([(
        "max".to_string(),
        ScalarValue::Int64(Some(2)).into(),
    )]));
    let bound = read.with_param_values(params)?;
    assert_eq!(lines(&rows(&ctx, bound).await?), ["n depth", "1 1", "2 2"]);
    Ok(())
}

#[tokio::test]
async fn an_upper_bound_of_zero_never_runs_the_term() -> Result<()> {
    let ctx = context();
    // The term fails at its first row.
    let base = "SELECT 1 AS n";
    let term = "SELECT CAST(CAST(n AS VARCHAR) || 'x' AS BIGINT) AS n FROM w";
    let plan = recursion(&ctx, "t", "w", base, term, false, depth(0, Some(0))).await?;
    assert_eq!(lines(&rows(&ctx, plan).await?), ["n depth", "1 0"]);
    let plan = recursion(&ctx, "t", "w", base, term, false, depth(0, Some(1))).await?;
    assert!(rows(&ctx, plan).await.is_err());
    Ok(())
}

#[tokio::test]
async fn the_rows_below_the_lower_bound_go_to_the_next_iteration_and_to_distinct() -> Result<()> {
    let ctx = context();
    // 0, 1, and 2 run, and the 0 of the third iteration ends the recursion, though only 2 goes
    // out.
    let base = "SELECT 0 AS n";
    let term = "SELECT (n + 1) % 3 AS n FROM w";
    let plan = recursion(&ctx, "t", "w", base, term, true, depth(2, None)).await?;
    assert_eq!(lines(&rows(&ctx, plan).await?), ["n depth", "2 2"]);
    Ok(())
}

#[tokio::test]
async fn a_recursion_of_the_limit_of_iterations_ends_and_one_more_fails() -> Result<()> {
    let ctx = context();
    let base = "SELECT 0 AS n";
    let term = format!("SELECT n + 1 AS n FROM w WHERE n < {ITERATION_LIMIT}");
    let plan = recursion(&ctx, "t", "w", base, &term, false, None).await?;
    let counted = query(&ctx, plan, "SELECT count(*) AS n, max(n) AS last FROM r").await?;
    assert_eq!(lines(&counted), ["n last", "501 500"]);
    // One iteration more.
    let term = format!("SELECT n + 1 AS n FROM w WHERE n < {}", ITERATION_LIMIT + 1);
    let plan = recursion(&ctx, "t", "w", base, &term, false, None).await?;
    let error = rows(&ctx, plan).await.unwrap_err().to_string();
    assert!(error.contains("needs more than 500 iterations"), "{error}");
    // An upper bound above the limit does not raise it.
    let endless = "SELECT n + 1 AS n FROM w";
    let plan = recursion(&ctx, "t", "w", base, endless, false, depth(0, Some(600))).await?;
    let error = rows(&ctx, plan).await.unwrap_err().to_string();
    assert!(error.contains("needs more than 500 iterations"), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_filter_above_the_recursion_stays_above_it() -> Result<()> {
    let ctx = context();
    let base = "SELECT 1 AS n";
    let term = "SELECT n + 1 AS n FROM w WHERE n < 3";
    let plan = recursion(&ctx, "t", "w", base, term, false, None).await?;
    // In the base, the filter would leave no row for the term.
    let filtered = query(&ctx, plan, "SELECT n FROM r WHERE n = 3").await?;
    assert_eq!(lines(&filtered), ["n", "3"]);
    Ok(())
}

#[tokio::test]
async fn a_filter_that_names_no_column_stays_above_the_recursion() -> Result<()> {
    let ctx = context();
    let base = "SELECT 1 AS n";
    let term = "SELECT n + 1 AS n FROM w WHERE n < 3";
    let plan = recursion(&ctx, "t", "w", base, term, false, None).await?;
    ctx.register_table("r", ctx.execute_logical_plan(plan).await?.into_view())?;
    // In the base and the term, a volatile filter would filter the rows of each iteration before
    // they go to the next.
    let plan = ctx
        .sql("SELECT n FROM r WHERE random() < 0.5")
        .await?
        .into_unoptimized_plan();
    let optimized = ctx.state().optimize(&plan)?;
    let text = format!("{}", optimized.display_indent());
    let (above, below) = text.split_once("Recursive:").expect("a recursion");
    assert!(above.contains("random()"), "{text}");
    assert!(!below.contains("random()"), "{text}");
    Ok(())
}

#[tokio::test]
async fn two_scans_in_one_term_read_the_same_rows() -> Result<()> {
    let ctx = context();
    let base = "SELECT 1 AS n";
    let term = "SELECT a.n + b.n AS n FROM w AS a CROSS JOIN w AS b WHERE a.n < 4";
    let plan = recursion(&ctx, "t", "w", base, term, false, None).await?;
    assert_eq!(lines(&rows(&ctx, plan).await?), ["n", "1", "2", "4"]);
    Ok(())
}

#[tokio::test]
async fn a_recursion_inside_a_term_of_the_same_name_reads_its_own_rows() -> Result<()> {
    let ctx = context();
    // The inner base reads the rows of the outer iteration, and the inner term the rows of the
    // inner iteration, though both work tables have the name `t`.
    let data = data_schema(&plan(&ctx, "SELECT 1 AS n").await?);
    for view in ["outer_w", "inner_w"] {
        let scan = work_table("t", Arc::clone(&data))?;
        ctx.register_table(view, ctx.execute_logical_plan(scan).await?.into_view())?;
    }
    let inner = recursive(
        "t",
        plan(&ctx, "SELECT n FROM outer_w WHERE n < 3").await?,
        plan(&ctx, "SELECT n + 10 AS n FROM inner_w WHERE n < 20").await?,
        false,
        None,
    )?;
    ctx.register_table("inner", ctx.execute_logical_plan(inner).await?.into_view())?;
    // The first outer iteration gives 1, 11, and 21, of which 11 and 21 are new. The second gives
    // nothing, since the inner base reads 11 and 21.
    let outer = recursive(
        "t",
        plan(&ctx, "SELECT 1 AS n").await?,
        plan(&ctx, "SELECT n FROM inner").await?,
        true,
        None,
    )?;
    assert_eq!(lines(&rows(&ctx, outer).await?), ["n", "1", "11", "21"]);
    Ok(())
}

#[tokio::test]
async fn a_shared_input_inside_a_term_runs_once_for_the_query() -> Result<()> {
    let ctx = context();
    ctx.sql("CREATE TABLE s0 AS VALUES (1), (2), (3)")
        .await?
        .collect()
        .await?;
    let input = shared(plan(&ctx, "SELECT column1 AS x, random() AS r FROM s0").await?);
    ctx.register_table("s", ctx.execute_logical_plan(input).await?.into_view())?;
    // 1 + 3 + 9 rows. The base gives 0.0, and each iteration the same three random numbers.
    let base = "SELECT 0 AS n, 0.0 AS r";
    let term = "SELECT w.n + 1 AS n, s.r FROM w CROSS JOIN s WHERE w.n < 2";
    let plan = recursion(&ctx, "t", "w", base, term, false, None).await?;
    let counted = query(
        &ctx,
        plan,
        "SELECT count(*) AS n, count(DISTINCT r) AS runs FROM r",
    )
    .await?;
    assert_eq!(lines(&counted), ["n runs", "13 4"]);
    Ok(())
}

#[tokio::test]
async fn a_shared_input_that_reads_the_work_table_fails() -> Result<()> {
    let ctx = context();
    // The shared input runs once for the query, so it cannot read the rows of each iteration.
    let base = plan(&ctx, "SELECT 1 AS n").await?;
    let scan = work_table("t", data_schema(&base))?;
    let input = shared(scan);
    ctx.register_table("w", ctx.execute_logical_plan(input).await?.into_view())?;
    let term = plan(&ctx, "SELECT n + 1 AS n FROM w WHERE n < 3").await?;
    let plan = recursive("t", base, term, false, None)?;
    let error = rows(&ctx, plan).await.unwrap_err().to_string();
    assert!(error.contains("runs outside it"), "{error}");
    Ok(())
}
