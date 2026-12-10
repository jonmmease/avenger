//! The node of GROUP ROWS gives one row for each group of its input, with the keys and the value
//! of each of its subqueries over the rows of the group.

use std::sync::Arc;

use avenger_datafusion_group_rows::{
    GroupRowsExtensionPlanner, GroupSubquery, LeafSubqueryJoins, MORE_THAN_ONE_ELEMENT,
    SubqueryKind, group_rows, leaf, leaf_schema,
};
use avenger_datafusion_shared::{GuardedPushDownFilter, SharedExtensionPlanner, shared};
use datafusion::arrow::util::pretty::pretty_format_batches;
use datafusion::catalog::Session;
use datafusion::common::Result;
use datafusion::common::metadata::FieldMetadata;
use datafusion::execution::SessionStateBuilder;
use datafusion::execution::context::QueryPlanner;
use datafusion::logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder, col, lit};
use datafusion::physical_plan::{ExecutionPlan, displayable};
use datafusion::physical_planner::{DefaultPhysicalPlanner, PhysicalPlanner};
use datafusion::prelude::{SessionConfig, SessionContext};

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
            Arc::new(GroupRowsExtensionPlanner),
            Arc::new(SharedExtensionPlanner::default()),
        ])
        .create_physical_plan(plan, session)
        .await
    }
}

fn context(partitions: usize) -> SessionContext {
    let config = SessionConfig::new().with_target_partitions(partitions);
    let state = SessionStateBuilder::new()
        .with_default_features()
        .with_config(config)
        .with_query_planner(Arc::new(Planner))
        .build();
    // The guard in the place of DataFusion's pushdown of filters, and LeafSubqueryJoins after
    // scalar_subquery_to_join, as avenger-sql's sessions have them.
    let mut rules: Vec<_> = (state.optimizers().iter())
        .map(|rule| match rule.name() {
            "push_down_filter" => Arc::new(GuardedPushDownFilter::default()) as _,
            _ => Arc::clone(rule),
        })
        .collect();
    if let Some(at) = rules
        .iter()
        .position(|r| r.name() == "scalar_subquery_to_join")
    {
        rules.insert(at + 1, Arc::new(LeafSubqueryJoins));
    } else {
        rules.push(Arc::new(LeafSubqueryJoins));
    }
    let state = SessionStateBuilder::new_from_existing(state)
        .with_optimizer_rules(rules)
        .build();
    SessionContext::new_with_state(state)
}

/// The rows of every test but the last: a key `k` with a `NULL` group, and a value `v`.
const ROWS: &str =
    "SELECT * FROM (VALUES ('a', 1), ('a', 2), ('b', 3), (NULL, 4), (NULL, 5)) AS t(k, v)";

/// The plan of `sql`.
async fn plan(ctx: &SessionContext, sql: &str) -> Result<LogicalPlan> {
    Ok(ctx.sql(sql).await?.into_unoptimized_plan())
}

/// The node over `input` by `keys`, whose subqueries are each a name, a kind, and a query, which
/// reads the rows of the group as the table `g`, with every column of the input, and the keys of
/// the group as the table `keys`.
async fn node(
    ctx: &SessionContext,
    input: LogicalPlan,
    keys: Vec<Expr>,
    subqueries: &[(&str, SubqueryKind, &str)],
) -> Result<LogicalPlan> {
    let columns: Vec<Expr> = (input.schema().columns().into_iter())
        .map(Expr::Column)
        .collect();
    let keys_leaf = format!("keys_{}", subqueries[0].0);
    let keys_scan = leaf(&keys_leaf, leaf_schema(input.schema(), &keys)?)?;
    ctx.register_table(
        "keys",
        ctx.execute_logical_plan(keys_scan).await?.into_view(),
    )?;
    let mut planned = Vec::new();
    for (name, kind, sql) in subqueries {
        let leaf_name = format!("rows_{name}");
        let scan = leaf(&leaf_name, leaf_schema(input.schema(), &columns)?)?;
        ctx.register_table("g", ctx.execute_logical_plan(scan).await?.into_view())?;
        let subquery = plan(ctx, sql).await;
        ctx.deregister_table("g")?;
        planned.push(GroupSubquery {
            name: name.to_string(),
            kind: *kind,
            leaf: leaf_name,
            columns: columns.clone(),
            plan: subquery?,
        });
    }
    ctx.deregister_table("keys")?;
    group_rows(input, keys, &keys_leaf, planned)
}

/// The first node of `plan` named `name`, from the top.
fn find(plan: &Arc<dyn ExecutionPlan>, name: &str) -> Option<Arc<dyn ExecutionPlan>> {
    if plan.name() == name {
        return Some(Arc::clone(plan));
    }
    plan.children()
        .into_iter()
        .find_map(|child| find(child, name))
}

/// The rows of `plan`, ordered by its first column.
async fn rows(ctx: &SessionContext, plan: LogicalPlan) -> Result<String> {
    let first = plan.schema().columns()[0].clone();
    let plan = LogicalPlanBuilder::from(plan)
        .sort(vec![Expr::Column(first).sort(true, true)])?
        .build()?;
    let batches = ctx.execute_logical_plan(plan).await?.collect().await?;
    Ok(pretty_format_batches(&batches)?.to_string())
}

/// The rows of the node over [`ROWS`] by `k`.
async fn by_k(ctx: &SessionContext, subqueries: &[(&str, SubqueryKind, &str)]) -> Result<String> {
    let input = plan(ctx, ROWS).await?;
    let plan = node(ctx, input, vec![col("k")], subqueries).await?;
    rows(ctx, plan).await
}

fn assert_rows(found: &str, expected: &[&str]) {
    let found: Vec<&str> = found.lines().collect();
    assert_eq!(found, expected, "\n{}", found.join("\n"));
}

#[tokio::test]
async fn each_group_has_the_value_of_its_rows() -> Result<()> {
    let found = by_k(
        &context(1),
        &[("total", SubqueryKind::Scalar, "SELECT SUM(v) FROM g")],
    )
    .await?;
    assert_rows(
        &found,
        &[
            "+---+-------+",
            "| k | total |",
            "+---+-------+",
            "|   | 9     |",
            "| a | 3     |",
            "| b | 3     |",
            "+---+-------+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn a_group_that_a_filter_empties_counts_zero_and_sums_null() -> Result<()> {
    let found = by_k(
        &context(1),
        &[
            (
                "n",
                SubqueryKind::Scalar,
                "SELECT COUNT(*) FROM g WHERE v > 2",
            ),
            (
                "s",
                SubqueryKind::Scalar,
                "SELECT SUM(v) FROM g WHERE v > 2",
            ),
        ],
    )
    .await?;
    assert_rows(
        &found,
        &[
            "+---+---+---+",
            "| k | n | s |",
            "+---+---+---+",
            "|   | 2 | 9 |",
            "| a | 0 |   |",
            "| b | 1 | 3 |",
            "+---+---+---+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn a_scalar_subquery_of_more_than_one_row_is_an_error() -> Result<()> {
    let error = by_k(
        &context(1),
        &[("v", SubqueryKind::Scalar, "SELECT v FROM g")],
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains(MORE_THAN_ONE_ELEMENT), "{error}");
    Ok(())
}

#[tokio::test]
async fn an_array_holds_the_rows_in_their_order_and_exists_tells_a_row() -> Result<()> {
    for partitions in [1, 4] {
        an_array_holds_the_rows_in_their_order(partitions).await?;
    }
    Ok(())
}

async fn an_array_holds_the_rows_in_their_order(partitions: usize) -> Result<()> {
    let found = by_k(
        &context(partitions),
        &[
            (
                "vs",
                SubqueryKind::Scalar,
                "SELECT array_agg(v ORDER BY v DESC) FROM g",
            ),
            ("three", SubqueryKind::Exists, "SELECT 1 FROM g WHERE v = 3"),
        ],
    )
    .await?;
    assert_rows(
        &found,
        &[
            "+---+--------+-------+",
            "| k | vs     | three |",
            "+---+--------+-------+",
            "|   | [5, 4] | false |",
            "| a | [2, 1] | false |",
            "| b | [3]    | true  |",
            "+---+--------+-------+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn a_subquery_reads_the_keys_of_its_group() -> Result<()> {
    let found = by_k(
        &context(1),
        &[(
            "label",
            SubqueryKind::Scalar,
            "SELECT concat(keys.k, '!', CAST(COUNT(*) AS VARCHAR)) FROM g, keys GROUP BY keys.k",
        )],
    )
    .await?;
    assert_rows(
        &found,
        &[
            "+---+-------+",
            "| k | label |",
            "+---+-------+",
            "|   | !2    |",
            "| a | a!2   |",
            "| b | b!1   |",
            "+---+-------+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn without_keys_the_input_is_one_group_even_without_rows() -> Result<()> {
    let ctx = context(1);
    let input = plan(&ctx, &format!("SELECT * FROM ({ROWS}) WHERE v > 10")).await?;
    let subqueries = [
        ("n", SubqueryKind::Scalar, "SELECT COUNT(*) FROM g"),
        ("vs", SubqueryKind::Scalar, "SELECT array_agg(v) FROM g"),
    ];
    let plan = node(&ctx, input, Vec::new(), &subqueries).await?;
    assert_rows(
        &rows(&ctx, plan).await?,
        &[
            "+---+----+",
            "| n | vs |",
            "+---+----+",
            "| 0 |    |",
            "+---+----+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn a_node_runs_inside_the_subquery_of_a_node() -> Result<()> {
    let ctx = context(1);
    let input = plan(&ctx, ROWS).await?;
    let columns: Vec<Expr> = (input.schema().columns().into_iter())
        .map(Expr::Column)
        .collect();
    // The inner node groups the rows of the outer group by the parity of `v`.
    let outer_scan = leaf("rows_outer", leaf_schema(input.schema(), &columns)?)?;
    ctx.register_table("g", ctx.execute_logical_plan(outer_scan).await?.into_view())?;
    let inner_input = plan(&ctx, "SELECT * FROM g").await?;
    ctx.deregister_table("g")?;
    let inner = node(
        &ctx,
        inner_input,
        vec![(col("v") % lit(2)).alias("p")],
        &[("m", SubqueryKind::Scalar, "SELECT MAX(v) FROM g")],
    )
    .await?;
    ctx.register_table(
        "inner_groups",
        ctx.execute_logical_plan(inner).await?.into_view(),
    )?;
    let outer = plan(&ctx, "SELECT COUNT(*) * 100 + SUM(m) FROM inner_groups").await?;
    ctx.deregister_table("inner_groups")?;
    let plan = group_rows(
        input,
        vec![col("k")],
        "keys_outer",
        vec![GroupSubquery {
            name: "x".to_string(),
            kind: SubqueryKind::Scalar,
            leaf: "rows_outer".to_string(),
            columns,
            plan: outer,
        }],
    )?;
    assert_rows(
        &rows(&ctx, plan).await?,
        &[
            "+---+-----+",
            "| k | x   |",
            "+---+-----+",
            "|   | 209 |",
            "| a | 203 |",
            "| b | 103 |",
            "+---+-----+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn several_partitions_give_the_groups_of_the_query_without_the_node() -> Result<()> {
    let ctx = context(4);
    let input_sql = "SELECT value % 7 AS k, value AS v FROM generate_series(1, 1000)";
    let input = plan(&ctx, input_sql).await?;
    // A grouped aggregate in the subquery, which the physical optimizer repartitions.
    let subquery = "SELECT MAX(c) FROM (SELECT v % 3 AS r, COUNT(*) AS c FROM g GROUP BY v % 3)";
    let plan = node(
        &ctx,
        input,
        vec![col("k")],
        &[("most", SubqueryKind::Scalar, subquery)],
    )
    .await?;
    let physical = ctx
        .state()
        .create_physical_plan(&ctx.state().optimize(&plan)?)
        .await?;
    let node = find(&physical, "GroupRowsExec").expect("the executor of the node");
    let subquery_plan = displayable(node.children()[1].as_ref())
        .indent(false)
        .to_string();
    assert!(subquery_plan.contains("RepartitionExec"), "{subquery_plan}");
    let found = rows(&ctx, plan).await?;
    let expected = format!(
        "SELECT k, MAX(c) AS most FROM (SELECT k, v % 3 AS r, COUNT(*) AS c FROM ({input_sql}) GROUP BY k, v % 3) GROUP BY k ORDER BY k"
    );
    let expected = ctx.sql(&expected).await?.collect().await?;
    assert_eq!(found, pretty_format_batches(&expected)?.to_string());
    Ok(())
}

#[tokio::test]
async fn an_array_agg_keeps_the_order_of_a_column_that_it_leaves_out() -> Result<()> {
    // In the group `a`, the order of `w` is neither the order of `v` nor the order of the rows.
    let input_sql = "SELECT * FROM (VALUES ('a', 1, 20), ('a', 2, 30), ('a', 6, 10), ('b', 3, 1)) AS t(k, v, w)";
    for partitions in [1, 4] {
        let ctx = context(partitions);
        let input = plan(&ctx, input_sql).await?;
        let subqueries = [(
            "vs",
            SubqueryKind::Scalar,
            "SELECT array_agg(v ORDER BY w DESC) FROM g",
        )];
        let plan = node(&ctx, input, vec![col("k")], &subqueries).await?;
        assert_rows(
            &rows(&ctx, plan).await?,
            &[
                "+---+-----------+",
                "| k | vs        |",
                "+---+-----------+",
                "| a | [2, 1, 6] |",
                "| b | [3]       |",
                "+---+-----------+",
            ],
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_shared_input_of_the_rows_runs_for_each_group() -> Result<()> {
    for partitions in [1, 4] {
        let ctx = context(partitions);
        let input = plan(&ctx, ROWS).await?;
        let columns: Vec<Expr> = (input.schema().columns().into_iter())
            .map(Expr::Column)
            .collect();
        // The subquery reads one shared input of the rows of the group twice.
        let scan = leaf("rows_pairs", leaf_schema(input.schema(), &columns)?)?;
        let rows_of_group = ctx.execute_logical_plan(shared(scan)).await?;
        ctx.register_table("g", rows_of_group.into_view())?;
        let pairs = plan(
            &ctx,
            "SELECT COUNT(*) * 100 + SUM(a.v) FROM g AS a JOIN g AS b ON a.v = b.v",
        )
        .await?;
        ctx.deregister_table("g")?;
        let plan = group_rows(
            input,
            vec![col("k")],
            "keys_pairs",
            vec![GroupSubquery {
                name: "pairs".to_string(),
                kind: SubqueryKind::Scalar,
                leaf: "rows_pairs".to_string(),
                columns,
                plan: pairs,
            }],
        )?;
        assert_rows(
            &rows(&ctx, plan).await?,
            &[
                "+---+-------+",
                "| k | pairs |",
                "+---+-------+",
                "|   | 209   |",
                "| a | 203   |",
                "| b | 103   |",
                "+---+-------+",
            ],
        );
    }
    Ok(())
}

/// The node over [`ROWS`] by `k` of one scalar subquery over `scan`, a plan over the leaf
/// `rows_one` of the columns `columns`, which `sql` reads as the table `g`.
async fn one_subquery(
    ctx: &SessionContext,
    columns: Vec<Expr>,
    scan: impl FnOnce(LogicalPlan) -> Result<LogicalPlan>,
    sql: &str,
) -> Result<LogicalPlan> {
    let input = plan(ctx, ROWS).await?;
    let leaf_scan = leaf("rows_one", leaf_schema(input.schema(), &columns)?)?;
    ctx.register_table(
        "g",
        ctx.execute_logical_plan(scan(leaf_scan)?)
            .await?
            .into_view(),
    )?;
    let subquery = plan(ctx, sql).await;
    ctx.deregister_table("g")?;
    group_rows(
        input,
        vec![col("k")],
        "keys_one",
        vec![GroupSubquery {
            name: "x".to_string(),
            kind: SubqueryKind::Scalar,
            leaf: "rows_one".to_string(),
            columns,
            plan: subquery?,
        }],
    )
}

#[tokio::test]
async fn a_shared_input_of_the_rows_is_not_volatile() -> Result<()> {
    let ctx = context(1);
    let volatile = |scan: LogicalPlan| {
        let random = datafusion::functions::math::random().call(vec![]);
        Ok(shared(
            LogicalPlanBuilder::from(scan)
                .project(vec![random.alias("r")])?
                .build()?,
        ))
    };
    let sql = "SELECT COUNT(*) FROM g AS a JOIN g AS b ON a.r = b.r";
    let error = one_subquery(&ctx, vec![col("v")], volatile, sql)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("volatile"), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_leaf_of_no_column_holds_the_rows_of_the_group() -> Result<()> {
    let ctx = context(1);
    let plan = one_subquery(&ctx, Vec::new(), Ok, "SELECT COUNT(*) FROM g").await?;
    assert_rows(
        &rows(&ctx, plan).await?,
        &[
            "+---+---+",
            "| k | x |",
            "+---+---+",
            "|   | 2 |",
            "| a | 2 |",
            "| b | 1 |",
            "+---+---+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn a_scalar_subquery_keeps_the_metadata_of_its_column() -> Result<()> {
    let ctx = context(1);
    let metadata = std::collections::BTreeMap::from([(
        "ARROW:extension:name".to_string(),
        "avenger.test".to_string(),
    )]);
    let tagged = |scan: LogicalPlan| {
        LogicalPlanBuilder::from(scan)
            .project(vec![col("v").alias_with_metadata(
                "m",
                Some(FieldMetadata::from(metadata.clone())),
            )])?
            .build()
    };
    let plan = one_subquery(&ctx, vec![col("v")], tagged, "SELECT m FROM g LIMIT 1").await?;
    let expected = Some(&"avenger.test".to_string());
    let field = plan.schema().field_with_unqualified_name("x")?;
    assert_eq!(field.metadata().get("ARROW:extension:name"), expected);
    assert!(field.is_nullable());
    let batches = ctx.execute_logical_plan(plan).await?.collect().await?;
    let schema = batches[0].schema();
    assert_eq!(
        schema
            .field_with_name("x")?
            .metadata()
            .get("ARROW:extension:name"),
        expected
    );
    Ok(())
}

#[tokio::test]
async fn leaf_reading_uncorrelated_scalar_subqueries_run_per_group() -> Result<()> {
    let ctx = context(1);
    let input = plan(&ctx, ROWS).await?;
    let g = node(
        &ctx,
        input,
        vec![col("k")],
        &[
            // Uncorrelated aggregate over the leaf runs per group (not once over an empty leaf).
            (
                "agg_subq",
                SubqueryKind::Scalar,
                "SELECT SUM(d) FROM (SELECT v - (SELECT MIN(v) FROM g) AS d FROM g)",
            ),
            // LIMIT 1 subquery over the leaf runs per group.
            (
                "limit_one",
                SubqueryKind::Scalar,
                "SELECT SUM(d) FROM (SELECT v - (SELECT v FROM g ORDER BY v DESC LIMIT 1) AS d FROM g)",
            ),
            // Filtered aggregate (HAVING) over the leaf runs per group.
            (
                "filtered_agg",
                SubqueryKind::Scalar,
                "SELECT SUM(d) FROM (SELECT v + COALESCE((SELECT MAX(v) FROM g HAVING COUNT(*) > 1), 0) AS d FROM g)",
            ),
            // Nested leaf-reading scalar subquery inside EXISTS runs per group.
            (
                "nested_exists",
                SubqueryKind::Scalar,
                "SELECT COUNT(*) FROM g WHERE EXISTS (SELECT 1 FROM g AS g2 WHERE g2.v = (SELECT MAX(v) FROM g) AND g2.v > 2)",
            ),
        ],
    )
    .await?;
    // Group NULL: v in [4, 5] -> min=4 -> (0+1)=1; max=5 -> (-1+0)=-1; count=2 -> (4+5)+(5+5)=19; max=5>2 -> exists true -> count=2
    // Group 'a':  v in [1, 2] -> min=1 -> (0+1)=1; max=2 -> (-1+0)=-1; count=2 -> (1+2)+(2+2)=7;  max=2 not >2 -> count=0
    // Group 'b':  v in [3]    -> min=3 -> 0;       max=3 -> 0;        count=1 -> 3+0=3;         max=3>2 -> exists true -> count=1
    assert_rows(
        &rows(&ctx, g).await?,
        &[
            "+---+----------+-----------+--------------+---------------+",
            "| k | agg_subq | limit_one | filtered_agg | nested_exists |",
            "+---+----------+-----------+--------------+---------------+",
            "|   | 1        | -1        | 19           | 2             |",
            "| a | 1        | -1        | 7            | 0             |",
            "| b | 0        | 0         | 3            | 1             |",
            "+---+----------+-----------+--------------+---------------+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn leaf_subquery_join_shares_alias_generator_with_correlated_subquery() -> Result<()> {
    let ctx = context(1);
    let input = plan(&ctx, ROWS).await?;
    // Combine a correlated scalar subquery (rewritten by DataFusion's ScalarSubqueryToJoin first,
    // allocating __scalar_sq_1) with an uncorrelated leaf-reading scalar subquery on the same plan
    // (rewritten by LeafSubqueryJoins, which must allocate a distinct alias).
    let g = node(
        &ctx,
        input,
        vec![col("k")],
        &[(
            "both",
            SubqueryKind::Scalar,
            "SELECT SUM(d) FROM (\
                SELECT (SELECT COUNT(*) FROM g AS inner_g WHERE inner_g.v = outer_g.v) \
                     + (SELECT MAX(v) FROM g) AS d \
                FROM g AS outer_g\
             )",
        )],
    )
    .await?;
    // Group NULL: [4,5] -> counts (1,1) + max 5 each -> (1+5)+(1+5) = 12
    // Group 'a':  [1,2] -> counts (1,1) + max 2 each -> (1+2)+(1+2) = 6
    // Group 'b':  [3]   -> count 1 + max 3 -> 4
    assert_rows(
        &rows(&ctx, g).await?,
        &[
            "+---+------+",
            "| k | both |",
            "+---+------+",
            "|   | 12   |",
            "| a | 6    |",
            "| b | 4    |",
            "+---+------+",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn leaf_subquery_join_preserves_sibling_non_leaf_scalar_subquery() -> Result<()> {
    let ctx = context(1);
    ctx.sql("CREATE TABLE multi AS SELECT * FROM (VALUES (10), (20)) AS m(w)")
        .await?
        .collect()
        .await?;
    let input = plan(&ctx, ROWS).await?;
    // A sibling non-leaf scalar subquery returning 2 rows must NOT be converted to a left join
    // (which would silently duplicate rows instead of failing) nor prevent rewriting the leaf one.
    let g = node(
        &ctx,
        input,
        vec![col("k")],
        &[(
            "bad",
            SubqueryKind::Scalar,
            "SELECT SUM(d) FROM (SELECT v + (SELECT MIN(v) FROM g) + (SELECT w FROM multi) AS d FROM g)",
        )],
    )
    .await?;
    let err = ctx
        .execute_logical_plan(g)
        .await?
        .collect()
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("more than one"),
        "expected scalar subquery cardinality error, got: {err}"
    );
    Ok(())
}
