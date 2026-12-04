//! The node of avenger-datafusion-if, over plans built by hand, in a session with avenger-sql's
//! query planner, which chooses its branch before DataFusion plans the query. Each check compares
//! the rows of an `IF` with the rows of the query that its selected branch is.

mod common;

use std::sync::Arc;

use avenger_chart_datafusion::codec::{Hosts, PlanCodec};
use avenger_datafusion_if::{if_node, leaf_provider};
use common::{context, plan, rows};
use datafusion::{
    arrow::{
        array::RecordBatch,
        datatypes::{DataType, Field, Schema, SchemaRef},
        util::display::array_value_to_string,
    },
    common::ParamValues,
    error::Result,
    logical_expr::{col, lit, Expr, LogicalPlan, LogicalPlanBuilder, Subquery},
    prelude::SessionContext,
    scalar::ScalarValue,
};

/// The session of the tests, with avenger-sql's query planner, rules, and codec.
fn session() -> SessionContext {
    let ctx = context();
    avenger_sql::register(&ctx).unwrap();
    ctx
}

/// The rows of `batches` as text, in their order.
fn ordered(batches: &[RecordBatch]) -> Vec<String> {
    let mut rows = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let cells: Vec<String> = (batch.columns().iter())
                .map(|column| array_value_to_string(column, row).unwrap())
                .collect();
            rows.push(cells.join("|"));
        }
    }
    rows
}

/// The plans of `branches` with `data`, the rows of the leaf of `name`, as the table `name`.
async fn branch_plans(
    ctx: &SessionContext,
    name: &str,
    data: SchemaRef,
    branches: &[&str],
) -> Vec<LogicalPlan> {
    ctx.register_table(name, leaf_provider(name, data)).unwrap();
    let mut plans = Vec::new();
    for branch in branches {
        plans.push(plan(ctx, branch).await);
    }
    ctx.deregister_table(name).unwrap();
    plans
}

/// The `IF` named `name` of `input`, the selector `selector`, and the branches `branches`, which
/// read the input as the table `name`, with the names of the input's columns.
async fn if_plan(
    ctx: &SessionContext,
    name: &str,
    input: LogicalPlan,
    selector: &str,
    branches: &[&str],
) -> LogicalPlan {
    let data = Arc::new(input.schema().as_arrow().clone());
    let branches = branch_plans(ctx, name, data, branches).await;
    let selector = plan(ctx, selector).await;
    if_node(name, input, selector, branches).unwrap()
}

/// The result of `plan` with the values `params`.
async fn result(
    ctx: &SessionContext,
    plan: &LogicalPlan,
    params: &[(&str, ScalarValue)],
) -> Result<Vec<RecordBatch>> {
    let bound = plan
        .clone()
        .with_param_values(ParamValues::from(params.to_vec()))?;
    ctx.execute_logical_plan(bound).await?.collect().await
}

/// The rows of `plan` with the values `params`, in their order.
async fn run(
    ctx: &SessionContext,
    plan: &LogicalPlan,
    params: &[(&str, ScalarValue)],
) -> Vec<String> {
    ordered(&result(ctx, plan, params).await.unwrap())
}

/// The rows of the query `sql` with the values `params`, in their order.
async fn query(ctx: &SessionContext, sql: &str, params: &[(&str, ScalarValue)]) -> Vec<String> {
    run(ctx, &plan(ctx, sql).await, params).await
}

/// The selector of the first branch when `$show` is `TRUE`, and of the second otherwise.
const SHOW: &str = "SELECT CASE WHEN $show THEN 1 ELSE 2 END";

const INPUT: &str = "SELECT carrier, delay, distance FROM flights WHERE year = 2023";
const BRANCHES: [&str; 2] = [
    "SELECT carrier, avg(delay) AS v FROM if_1 GROUP BY carrier ORDER BY v DESC",
    "SELECT carrier, max(distance) AS v FROM if_1 GROUP BY carrier ORDER BY carrier",
];
/// Each branch of `BRANCHES`, written over the input.
const EXPECTED: [&str; 2] = [
    "SELECT carrier, avg(delay) AS v FROM (SELECT carrier, delay, distance FROM flights WHERE year = 2023) GROUP BY carrier ORDER BY v DESC",
    "SELECT carrier, max(distance) AS v FROM (SELECT carrier, delay, distance FROM flights WHERE year = 2023) GROUP BY carrier ORDER BY carrier",
];

/// The values of the placeholders of a run.
type Params = Vec<(&'static str, ScalarValue)>;

fn show(value: bool) -> [(&'static str, ScalarValue); 1] {
    [("show", ScalarValue::from(value))]
}

#[tokio::test]
async fn each_form_of_a_selector_chooses_its_branch_whose_order_stays() {
    let ctx = session();
    let least = |value: f64| vec![("least", ScalarValue::from(value))];
    let count = "(SELECT count(*) FROM flights WHERE delay > $least) > 100";
    let exists = "EXISTS (SELECT 1 FROM flights WHERE delay > $least)";
    let within = "'AA' IN (SELECT carrier FROM flights WHERE delay > $least)";
    let filters = |condition: &str| {
        format!("SELECT min(k) FROM (SELECT 1 AS k WHERE {condition} UNION ALL SELECT 2 AS k)")
    };
    let selectors: Vec<(String, Params, usize)> = vec![
        (SHOW.to_string(), vec![("show", true.into())], 0),
        (SHOW.to_string(), vec![("show", false.into())], 1),
        (
            filters("$show"),
            vec![("show", ScalarValue::Boolean(None))],
            1,
        ),
        (filters(count), least(0.0), 0),
        (filters(count), least(1000.0), 1),
        (filters(exists), least(0.0), 0),
        (filters(exists), least(1000.0), 1),
        (filters(within), least(0.0), 0),
        (filters(within), least(1000.0), 1),
        (
            format!(
                "WITH s AS (SELECT count(*) AS n FROM flights WHERE delay > $least) {}",
                filters("(SELECT n FROM s) > 100")
            ),
            least(0.0),
            0,
        ),
        (
            "SELECT CASE WHEN $n > 10 THEN 1 ELSE 2 END".to_string(),
            vec![("n", ScalarValue::from(3_i64))],
            1,
        ),
    ];
    for (selector, params, branch) in selectors {
        let input = plan(&ctx, INPUT).await;
        let plan = if_plan(&ctx, "if_1", input, &selector, &BRANCHES).await;
        let ran = run(&ctx, &plan, &params).await;
        assert_eq!(
            ran,
            query(&ctx, EXPECTED[branch], &params).await,
            "{selector}"
        );
    }
}

#[tokio::test]
async fn a_variable_chooses_again_each_time_the_plan_runs() {
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let plan = if_plan(&ctx, "if_1", input, SHOW, &BRANCHES).await;
    for value in [true, false, true] {
        let branch = if value { 0 } else { 1 };
        let expected = query(&ctx, EXPECTED[branch], &[]).await;
        assert_eq!(run(&ctx, &plan, &show(value)).await, expected, "{value}");
    }
}

#[tokio::test]
async fn a_branch_without_an_order_gives_its_rows_over_partitions() {
    let ctx = session();
    let input = plan(&ctx, "SELECT carrier, delay FROM flights").await;
    let branches = [
        "SELECT carrier, delay FROM if_1 WHERE delay > 50",
        "SELECT carrier, delay FROM if_1 WHERE delay < 0",
    ];
    let plan = if_plan(&ctx, "if_1", input, SHOW, &branches).await;
    let ran = result(&ctx, &plan, &show(true)).await.unwrap();
    let expected = "SELECT carrier, delay FROM flights WHERE delay > 50";
    let expected = result(&ctx, &common::plan(&ctx, expected).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
}

#[tokio::test]
async fn a_branch_of_the_leaf_alone_gives_the_input() {
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let branches = [
        "SELECT carrier, delay, distance FROM if_1 WHERE delay > 100",
        "SELECT * FROM if_1",
    ];
    let plan = if_plan(&ctx, "if_1", input, SHOW, &branches).await;
    let ran = result(&ctx, &plan, &show(false)).await.unwrap();
    let expected = result(&ctx, &common::plan(&ctx, INPUT).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
}

#[tokio::test]
async fn a_leaf_names_the_columns_of_the_input_by_their_places() {
    // The input has two columns `code`, of two range variables, and the leaf names them `$i1` and
    // `$i2`.
    let ctx = session();
    let input = plan(
        &ctx,
        "SELECT a.code, b.code FROM carriers AS a JOIN carriers AS b ON a.code < b.code",
    )
    .await;
    let data = Arc::new(Schema::new(vec![
        Field::new("$i1", DataType::Utf8, false),
        Field::new("$i2", DataType::Utf8, false),
    ]));
    let branches = branch_plans(
        &ctx,
        "if_1",
        data,
        &[
            r#"SELECT "$i1" AS low, "$i2" AS high FROM if_1 WHERE "$i1" = 'AA'"#,
            r#"SELECT "$i2" AS low, "$i1" AS high FROM if_1"#,
        ],
    )
    .await;
    let plan = if_node("if_1", input, plan(&ctx, SHOW).await, branches).unwrap();
    let expected = "SELECT a.code AS low, b.code AS high FROM carriers AS a JOIN carriers AS b \
                    ON a.code < b.code WHERE a.code = 'AA'";
    let ran = result(&ctx, &plan, &show(true)).await.unwrap();
    let expected = result(&ctx, &common::plan(&ctx, expected).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
    let ran = result(&ctx, &plan, &show(false)).await.unwrap();
    let expected = "SELECT b.code AS low, a.code AS high FROM carriers AS a JOIN carriers AS b \
                    ON a.code < b.code";
    let expected = result(&ctx, &common::plan(&ctx, expected).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
}

#[tokio::test]
async fn a_shared_input_over_the_leaf_in_a_branch() {
    // An `AGGREGATE` with branches reads its input twice through a shared input.
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let data = Arc::new(input.schema().as_arrow().clone());
    let [late, all] = <[LogicalPlan; 2]>::try_from(
        branch_plans(
            &ctx,
            "if_1",
            data,
            &[
                "SELECT carrier, delay FROM if_1 WHERE delay > 100",
                "SELECT carrier, delay FROM if_1",
            ],
        )
        .await,
    )
    .unwrap();
    let shared = avenger_datafusion_shared::shared(late);
    let twice = LogicalPlanBuilder::from(shared.clone())
        .union(shared)
        .unwrap()
        .build()
        .unwrap();
    let plan = if_node("if_1", input, plan(&ctx, SHOW).await, vec![twice, all]).unwrap();
    let ran = result(&ctx, &plan, &show(true)).await.unwrap();
    let expected = "SELECT carrier, delay FROM (SELECT carrier, delay, distance FROM flights \
                    WHERE year = 2023) WHERE delay > 100";
    let once = rows(
        &result(&ctx, &common::plan(&ctx, expected).await, &[])
            .await
            .unwrap(),
    );
    let mut expected: Vec<String> = once.iter().chain(&once).cloned().collect();
    expected.sort();
    assert_eq!(rows(&ran), expected);
}

#[tokio::test]
async fn a_subquery_of_a_branch_that_is_not_selected_does_not_run() {
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let branches = [
        "SELECT carrier, delay AS v FROM if_1 WHERE delay > 100",
        "SELECT carrier, (SELECT delay FROM flights) AS v FROM if_1",
    ];
    let plan = if_plan(&ctx, "if_1", input, SHOW, &branches).await;
    let expected = "SELECT carrier, delay AS v FROM (SELECT carrier, delay, distance FROM flights \
                    WHERE year = 2023) WHERE delay > 100";
    let ran = result(&ctx, &plan, &show(true)).await.unwrap();
    let expected = result(&ctx, &common::plan(&ctx, expected).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
    let error = result(&ctx, &plan, &show(false)).await.unwrap_err();
    assert!(error.to_string().contains("more than one row"), "{error}");
}

#[tokio::test]
async fn a_nested_selector_runs_only_when_its_branch_is_selected() {
    let ctx = session();
    let data = Arc::new(plan(&ctx, INPUT).await.schema().as_arrow().clone());
    // The inner `IF` reads the leaf of the outer one, and its selector fails.
    ctx.register_table("if_1", leaf_provider("if_1", Arc::clone(&data)))
        .unwrap();
    let inner_input = plan(&ctx, "SELECT * FROM if_1").await;
    let first = plan(
        &ctx,
        "SELECT carrier, delay AS v FROM if_1 WHERE delay > 100",
    )
    .await;
    ctx.deregister_table("if_1").unwrap();
    let inner = if_plan(
        &ctx,
        "if_2",
        inner_input,
        "SELECT CASE WHEN (SELECT carrier FROM flights) = 'AA' THEN 1 ELSE 2 END",
        &[
            "SELECT carrier, delay AS v FROM if_2",
            "SELECT carrier, distance AS v FROM if_2",
        ],
    )
    .await;
    let outer = if_node(
        "if_1",
        plan(&ctx, INPUT).await,
        plan(&ctx, SHOW).await,
        vec![first, inner],
    )
    .unwrap();
    let ran = result(&ctx, &outer, &show(true)).await.unwrap();
    let expected = "SELECT carrier, delay AS v FROM (SELECT carrier, delay, distance FROM flights \
                    WHERE year = 2023) WHERE delay > 100";
    let expected = result(&ctx, &common::plan(&ctx, expected).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
    let error = result(&ctx, &outer, &show(false)).await.unwrap_err();
    assert!(error.to_string().contains("more than one row"), "{error}");
}

#[tokio::test]
async fn a_nested_if_chooses_after_the_if_around_it() {
    let ctx = session();
    let data = Arc::new(plan(&ctx, INPUT).await.schema().as_arrow().clone());
    ctx.register_table("if_1", leaf_provider("if_1", Arc::clone(&data)))
        .unwrap();
    let inner_input = plan(&ctx, "SELECT * FROM if_1 WHERE delay > 0").await;
    let first = plan(&ctx, "SELECT carrier, delay AS v FROM if_1").await;
    ctx.deregister_table("if_1").unwrap();
    let inner = if_plan(
        &ctx,
        "if_2",
        inner_input,
        "SELECT CASE WHEN $inner THEN 1 ELSE 2 END",
        &[
            "SELECT carrier, delay AS v FROM if_2",
            "SELECT carrier, distance AS v FROM if_2",
        ],
    )
    .await;
    let outer = if_node(
        "if_1",
        plan(&ctx, INPUT).await,
        plan(&ctx, SHOW).await,
        vec![first, inner],
    )
    .unwrap();
    let params = [
        ("show", ScalarValue::from(false)),
        ("inner", ScalarValue::from(false)),
    ];
    let ran = result(&ctx, &outer, &params).await.unwrap();
    let expected = "SELECT carrier, distance AS v FROM (SELECT carrier, delay, distance FROM \
                    flights WHERE year = 2023) WHERE delay > 0";
    let expected = result(&ctx, &common::plan(&ctx, expected).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
}

#[tokio::test]
async fn an_if_inside_a_scalar_subquery_chooses_its_branch() {
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let branches = [
        "SELECT count(*) AS v FROM if_1",
        "SELECT CAST(max(delay) AS BIGINT) AS v FROM if_1",
    ];
    let inner = if_plan(&ctx, "if_1", input, SHOW, &branches).await;
    let subquery = Expr::ScalarSubquery(Subquery {
        subquery: Arc::new(inner),
        outer_ref_columns: vec![],
        spans: Default::default(),
    });
    let outer = LogicalPlanBuilder::empty(true)
        .project(vec![subquery.alias("v")])
        .unwrap()
        .build()
        .unwrap();
    for (value, expected) in [
        (true, "SELECT count(*) AS v FROM flights WHERE year = 2023"),
        (
            false,
            "SELECT CAST(max(delay) AS BIGINT) AS v FROM flights WHERE year = 2023",
        ),
    ] {
        let ran = run(&ctx, &outer, &show(value)).await;
        assert_eq!(ran, query(&ctx, expected, &[]).await, "{value}");
    }
}

#[tokio::test]
async fn an_if_inside_a_recursive_term_follows_its_variable() {
    let ctx = session();
    let base = plan(&ctx, "SELECT CAST(0 AS BIGINT) AS n").await;
    let data = avenger_datafusion_recursive::data_schema(&base);
    let work = avenger_datafusion_recursive::work_table_provider("w", data);
    ctx.register_table("w", work).unwrap();
    let input = plan(&ctx, "SELECT n FROM w WHERE n < 3").await;
    let term = if_plan(
        &ctx,
        "if_r",
        input,
        SHOW,
        &["SELECT n + 1 AS n FROM if_r", "SELECT n + 2 AS n FROM if_r"],
    )
    .await;
    ctx.deregister_table("w").unwrap();
    let recursion = avenger_datafusion_recursive::recursive("w", base, term, false, None).unwrap();
    for (value, expected) in [
        (true, vec!["0", "1", "2", "3"]),
        (false, vec!["0", "2", "4"]),
    ] {
        let ran = result(&ctx, &recursion, &show(value)).await.unwrap();
        assert_eq!(rows(&ran), expected, "{value}");
    }
}

#[tokio::test]
async fn operators_above_an_if_read_either_branch() {
    use datafusion::functions_aggregate::expr_fn::sum;
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    // `count(*)` is not nullable, and `max` is.
    let branches = [
        "SELECT carrier, CAST(count(*) AS DOUBLE) AS v FROM if_1 GROUP BY carrier",
        "SELECT carrier, max(delay) AS v FROM if_1 GROUP BY carrier",
    ];
    let inner = if_plan(&ctx, "if_1", input, SHOW, &branches).await;
    // A projection, an aggregate, and a sort keep the schemas of the node, which is nullable where
    // either branch is.
    let above = LogicalPlanBuilder::from(inner)
        .filter(col("v").is_not_null().and(col("v").gt(lit(0))))
        .unwrap()
        .project(vec![col("carrier"), col("v")])
        .unwrap()
        .aggregate(vec![col("carrier")], vec![sum(col("v")).alias("total")])
        .unwrap()
        .sort(vec![col("carrier").sort(true, false)])
        .unwrap()
        .build()
        .unwrap();
    for (value, branch) in [(true, "CAST(count(*) AS DOUBLE)"), (false, "max(delay)")] {
        let expected = format!(
            "SELECT carrier, sum(v) AS total FROM (SELECT carrier, {branch} AS v FROM flights \
             WHERE year = 2023 GROUP BY carrier) WHERE v IS NOT NULL AND v > 0 GROUP BY carrier \
             ORDER BY carrier"
        );
        let ran = run(&ctx, &above, &show(value)).await;
        assert_eq!(ran, query(&ctx, &expected, &[]).await, "{value}");
    }
}

#[tokio::test]
async fn the_plan_above_reads_the_qualifiers_of_the_if() {
    // The first branch keeps the qualifier `if_1` of the leaf, and the second has none.
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let branches = [
        "SELECT * FROM if_1",
        "SELECT carrier, delay + 0 AS delay, distance * 2 AS distance FROM if_1",
    ];
    let inner = if_plan(&ctx, "if_1", input, SHOW, &branches).await;
    let above = LogicalPlanBuilder::from(inner)
        .filter(col("if_1.delay").gt(lit(50)))
        .unwrap()
        .build()
        .unwrap();
    let expected = "SELECT carrier, delay + 0 AS delay, distance * 2 AS distance FROM flights \
                    WHERE year = 2023 AND delay > 50";
    let ran = result(&ctx, &above, &show(false)).await.unwrap();
    let expected = result(&ctx, &common::plan(&ctx, expected).await, &[]).await;
    assert_eq!(rows(&ran), rows(&expected.unwrap()));
}

#[tokio::test]
async fn a_column_of_the_if_is_nullable_when_that_of_any_branch_is() {
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let branches = [
        "SELECT carrier, CAST(count(*) AS DOUBLE) AS v FROM if_1 GROUP BY carrier",
        "SELECT carrier, CAST(NULL AS DOUBLE) AS v FROM if_1 GROUP BY carrier",
    ];
    let inner = if_plan(&ctx, "if_1", input, SHOW, &branches).await;
    let nullable: Vec<bool> = (inner.schema().fields().iter())
        .map(|field| field.is_nullable())
        .collect();
    assert_eq!(nullable, [false, true]);
    let above = LogicalPlanBuilder::from(inner)
        .filter(col("v").is_null())
        .unwrap()
        .build()
        .unwrap();
    let ran = result(&ctx, &above, &show(false)).await.unwrap();
    assert_eq!(rows(&ran).len(), 5);
}

#[tokio::test]
async fn branches_of_other_columns_and_a_selector_of_another_type_are_errors() {
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let data = Arc::new(input.schema().as_arrow().clone());
    let branches = branch_plans(
        &ctx,
        "if_1",
        data,
        &["SELECT carrier FROM if_1", "SELECT delay FROM if_1"],
    )
    .await;
    let error = if_node("if_1", input.clone(), plan(&ctx, SHOW).await, branches)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("the branch 2 of the IF if_1 has the column delay Float64"),
        "{error}"
    );
    let data = Arc::new(input.schema().as_arrow().clone());
    let branches = branch_plans(&ctx, "if_1", data, &["SELECT carrier FROM if_1"]).await;
    let selector = plan(&ctx, "SELECT 'one'").await;
    let error = if_node("if_1", input, selector, branches)
        .unwrap_err()
        .to_string();
    assert!(error.contains("gives one INT64 column"), "{error}");
}

#[tokio::test]
async fn an_if_and_its_leaf_travel_through_the_codec() {
    let ctx = session();
    let input = plan(&ctx, INPUT).await;
    let plan = if_plan(&ctx, "if_1", input, SHOW, &BRANCHES).await;
    // A recursion beside it, whose work table travels with its own kind.
    let base = common::plan(&ctx, "SELECT CAST(0 AS BIGINT) AS n").await;
    let data = avenger_datafusion_recursive::data_schema(&base);
    let work = avenger_datafusion_recursive::work_table_provider("w", data);
    ctx.register_table("w", work).unwrap();
    let term = common::plan(&ctx, "SELECT n + 1 AS n FROM w WHERE n < 3").await;
    ctx.deregister_table("w").unwrap();
    let recursion = avenger_datafusion_recursive::recursive("w", base, term, false, None).unwrap();
    let flights = ctx.table_provider("flights").await.unwrap();
    let codec = PlanCodec::new(Hosts::of(ctx.state().config()), vec![flights]);
    for (plan, params) in [(plan, show(false).to_vec()), (recursion, Vec::new())] {
        let bytes = codec.encode(&plan).unwrap();
        let decoded = codec.decode(&bytes, &ctx.task_ctx()).unwrap();
        assert_eq!(
            run(&ctx, &decoded, &params).await,
            run(&ctx, &plan, &params).await
        );
    }
}
