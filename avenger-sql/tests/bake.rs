//! avenger-sql's plans where they run baked: a chart's plan travels through
//! avenger-chart-datafusion's codec with avenger-sql's host, and plans and runs in the session of
//! baked plans as it does in the session that planned it.

mod pass;

use std::sync::Arc;

use avenger_chart::Chart;
use avenger_chart_datafusion::codec::{Hosts, PlanCodec};
use avenger_datafusion_shared::SharedNode;
use avenger_selection::{Clause, Condition, SelectionState};
use avenger_sql::{
    analysis::{selection_placeholder, Overrides},
    bake::{bake_plan, baked_session},
};
use datafusion::{
    arrow::{
        array::{AsArray, StringArray},
        util::pretty::pretty_format_batches,
    },
    catalog::TableProvider,
    common::tree_node::TreeNodeRecursion,
    dataframe::DataFrame,
    datasource::source_as_provider,
    logical_expr::LogicalPlan,
};

/// The tables that `plan` scans, once each.
fn tables(plan: &LogicalPlan) -> Vec<Arc<dyn TableProvider>> {
    let mut tables: Vec<Arc<dyn TableProvider>> = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            let table = source_as_provider(&scan.source)?;
            if !tables.iter().any(|known| Arc::ptr_eq(known, &table)) {
                tables.push(table);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .unwrap();
    tables
}

/// The number of the shared nodes of `plan`.
fn shared_nodes(plan: &LogicalPlan) -> usize {
    let mut count = 0;
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::Extension(extension) = node {
            count += usize::from(extension.node.as_any().is::<SharedNode>());
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .unwrap();
    count
}

/// The rows of the table of the chart that `frame` builds, sorted.
async fn bars(frame: DataFrame) -> Vec<String> {
    let batches = frame.collect().await.unwrap();
    let column = batches[0].column(batches[0].num_columns() - 1);
    let chart = Chart::from_bytes(column.as_binary_view().value(0).to_vec()).unwrap();
    let text = pretty_format_batches(chart.tables()).unwrap().to_string();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    lines.sort();
    lines
}

/// A baked session merges the branches of a `UNION ALL` without tasks, so a plan with one runs
/// where there is no Tokio runtime, as in a page.
#[test]
fn a_union_under_an_aggregate_runs_in_a_baked_session_without_a_runtime() {
    use datafusion::{
        arrow::array::{Int64Array, RecordBatch},
        functions_aggregate::expr_fn::sum,
        prelude::{col, lit},
    };

    let rows = futures::executor::block_on(async {
        let session = baked_session().unwrap();
        let column = Arc::new(Int64Array::from(vec![1, 2, 3])) as _;
        let rows = RecordBatch::try_from_iter([("n", column)]).unwrap();
        let rows = session.read_batch(rows).unwrap();
        let more = (rows
            .clone()
            .select(vec![(col("n") + lit(10i64)).alias("n")]))
        .unwrap();
        let both = rows.union(more).unwrap();
        let total = both.aggregate(vec![], vec![sum(col("n"))]).unwrap();
        total.collect().await.unwrap()
    });
    let total = rows[0].column(0).as_any().downcast_ref::<Int64Array>();
    assert_eq!(total.unwrap().values(), &[42]);
}

/// A chart whose layers share an input travels with its shared nodes and its brush, and builds
/// the bars of the session that planned it, for an empty brush and for a brush of one species.
#[tokio::test]
async fn a_chart_with_a_shared_input_runs_in_a_baked_session() {
    let text = "DECLARE brush SELECTION;
FROM penguins |> WHERE brush |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g), color => species) AS chart";
    let session = pass::session();
    let analysis = pass::analysis(text);
    let mut query = (analysis
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await)
        .unwrap();
    assert!(
        shared_nodes(&query.plan) > 1,
        "{}",
        query.plan.display_indent()
    );

    let sent = bake_plan(query.plan.clone(), &Default::default(), &session.state()).unwrap();
    let tables = tables(&sent);
    let hosts = Hosts::of(session.state().config());
    let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let hosts = Hosts::of(runner.state().config());
    let decoded = PlanCodec::new(hosts, tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    assert_eq!(shared_nodes(&decoded), shared_nodes(&query.plan));
    assert_eq!(decoded, sent);

    let adelie = Arc::new(StringArray::from(vec!["Adelie"]));
    let one = Clause::new("bars").condition(Condition::values("species", None, adelie));
    let brushed = SelectionState::new(avenger_selection::Resolution::Global, vec![one]);
    let placeholder = selection_placeholder("brush");
    for state in [SelectionState::default(), brushed] {
        *query.selections.get_mut("brush").unwrap() = state.clone();
        let expected = bars(query.dataframe(&session).await.unwrap()).await;
        let bound = avenger_selection_datafusion::bind_selections(
            decoded.clone(),
            &[(placeholder.as_str(), &state)],
        )
        .unwrap();
        let ran = bars(DataFrame::new(runner.state(), bound)).await;
        assert_eq!(ran, expected);
    }
}

/// The rows of the tables of `chart`, sorted.
fn rows(chart: &Chart) -> Vec<String> {
    let text = pretty_format_batches(chart.tables()).unwrap().to_string();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    lines.sort();
    lines
}

/// The chart of the one row of `frame`.
async fn chart(frame: DataFrame) -> Chart {
    let batches = frame.collect().await.unwrap();
    let column = batches[0].column(batches[0].num_columns() - 1);
    Chart::from_bytes(column.as_binary_view().value(0).to_vec()).unwrap()
}

/// The calls of a mark and of a widget that hold the placeholder of a variable stay the
/// declarations of their functions in a plan that bakes: the title of the mark and the first
/// value of the widget's variable read the variable, so the session that runs the plan binds the
/// calls once a run binds the variable. The plan travels with its declarations and the
/// constructor of an option, and builds the chart of the session that planned it for each value
/// of the variable. A variable that the plan holds as a constant binds its
/// calls when the plan bakes.
#[tokio::test]
async fn the_calls_that_read_a_variable_travel_as_their_declarations() {
    use avenger_sql::{
        analysis::variable_placeholder,
        bake::{variable_placeholders, Bound},
    };
    use datafusion::common::{ParamValues, ScalarValue};
    use std::collections::HashMap;
    let text = "DECLARE bins INT64 DEFAULT 10;
DECLARE label STRING DEFAULT 'Masses';
DECLARE search STRING DEFAULT 'Adelie';
IMPORT MODULE avenger.controls.text_input;
FROM penguins |> AGGREGATE hconcat(
  text_input(&search, placeholder => label),
  mark_bar(x => bin(body_mass_g, maxbins => bins), y => COUNT(*), title => title(label, font_size => bins),
    coord => cartesian(inset_x => bins), min_width => 60, preferred_width => 100 + bins),
) AS chart";
    let session = pass::session();
    let analysis = pass::analysis(text);
    assert!(analysis.diagnostics.is_empty(), "{:?}", pass::errors(text));
    let query = (analysis
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await)
        .unwrap();
    let ids: Vec<&str> = query.variables.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, ["$__var_bins", "$__var_label", "$__var_search"]);
    assert_eq!(variable_placeholder("bins"), "__var_bins");

    // The label is a constant of the plan, and `bins` and `search` are variables of its runs.
    let variables = HashMap::from([
        (
            "$__var_bins".to_string(),
            Bound::Placeholder(variable_placeholder("bins")),
        ),
        (
            "$__var_label".to_string(),
            Bound::Value(ScalarValue::from("Masses")),
        ),
        (
            "$__var_search".to_string(),
            Bound::Placeholder(variable_placeholder("search")),
        ),
    ]);
    let sent = bake_plan(query.plan.clone(), &variables, &session.state()).unwrap();
    let mut read: Vec<String> = variable_placeholders(&sent).into_iter().collect();
    read.sort();
    assert_eq!(read, ["__var_bins", "__var_search"]);
    // The aggregate of the bound mark call, which takes only the columns of its call.
    let bound = ["aggr=[[mark_bar(body_mass_g, COUNT(*)) AS "];
    let display = sent.display_indent().to_string();
    assert!(display.contains("$text_input(named_struct("), "{display}");
    assert!(
        bound.iter().all(|call| !display.contains(call)),
        "{display}"
    );

    let tables = tables(&sent);
    let hosts = Hosts::of(session.state().config());
    let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let hosts = Hosts::of(runner.state().config());
    let decoded = PlanCodec::new(hosts, tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();

    for (bins, search) in [(10_i64, "Adelie"), (25, "Gentoo")] {
        let overrides = Overrides::from([
            ("bins".to_string(), ScalarValue::from(bins)),
            ("search".to_string(), ScalarValue::from(search)),
        ]);
        let expected = (analysis
            .planned_query(&Default::default(), &session, &overrides)
            .await)
            .unwrap();
        let expected = chart(expected.dataframe(&session).await.unwrap()).await;
        let params = ParamValues::from(vec![
            ("__var_bins", ScalarValue::from(bins)),
            ("__var_search", ScalarValue::from(search)),
        ]);
        let bound = decoded.clone().with_param_values(params).unwrap();
        let ran = chart(DataFrame::new(runner.state(), bound)).await;
        // The session of baked plans has one partition, so its rows can have another order.
        assert_eq!(rows(&ran), rows(&expected), "bins {bins}");
        // The chart declares the variable with the value of the run, and its title reads it.
        assert_eq!(ran.variables()[0].name, "search");
        assert_eq!(
            format!("{:?}", ran.variables()),
            format!("{:?}", expected.variables())
        );
        assert_eq!(
            format!("{:?}", ran.values()),
            format!("{:?}", expected.values())
        );
        let root = format!("{:?}", ran.root());
        assert_eq!(root, format!("{:?}", expected.root()));
        assert!(root.contains("title"), "{root}");
    }

    // With every variable a constant, the plan holds the aggregates of its calls.
    let constants: HashMap<String, Bound> = (query.variables.iter())
        .map(|variable| (variable.id.clone(), Bound::Value(variable.value.clone())))
        .collect();
    let baked = bake_plan(query.plan.clone(), &constants, &session.state()).unwrap();
    assert!(variable_placeholders(&baked).is_empty());
    let display = baked.display_indent().to_string();
    assert!(bound.iter().all(|call| display.contains(call)), "{display}");
}

#[test]
fn the_session_pushes_filters_with_the_guard_of_extension_nodes() {
    // A predicate that names no column stays above a shared input or a recursion, whose result
    // it would change. Registering again keeps one rule.
    let ctx = baked_session().unwrap();
    avenger_sql::register(&ctx).unwrap();
    let state = ctx.state();
    let names: Vec<&str> = state.optimizers().iter().map(|rule| rule.name()).collect();
    assert!(!names.contains(&"push_down_filter"), "{names:?}");
    let guards = names
        .iter()
        .filter(|name| **name == "guarded_push_down_filter");
    assert_eq!(guards.count(), 1, "{names:?}");
}

/// A plan with `GROUP ROWS` travels with its node, the scans of its leaves, and the expressions of
/// its keys, and gives in a baked session, without a Tokio runtime, the rows of the session that
/// planned it.
#[tokio::test]
async fn a_plan_with_group_rows_runs_in_a_baked_session() {
    let text = "FROM sales |> AGGREGATE COUNT(*) AS n, \
        (FROM GROUP ROWS |> WHERE m > 2 |> AGGREGATE STRING_AGG(isl, ',' ORDER BY isl)) AS big, \
        EXISTS(FROM GROUP ROWS AS g |> WHERE g.isl = 'x') AS has_x, \
        ARRAY(FROM GROUP ROWS AS g |> SELECT sales.sp || g.isl AS name |> ORDER BY name) AS names \
        GROUP BY sp, LOWER(sp) AS l";
    let session = pass::session();
    let analysis = pass::analysis(text);
    assert!(analysis.diagnostics.is_empty(), "{:?}", pass::errors(text));
    let query = (analysis
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await)
        .unwrap();
    let sorted = |batches: &[datafusion::arrow::array::RecordBatch]| {
        let text = pretty_format_batches(batches).unwrap().to_string();
        let mut lines: Vec<String> = text.lines().map(String::from).collect();
        lines.sort();
        lines
    };
    let expected = sorted(
        &query
            .dataframe(&session)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap(),
    );

    let sent = bake_plan(query.plan.clone(), &Default::default(), &session.state()).unwrap();
    let tables = tables(&sent);
    let hosts = Hosts::of(session.state().config());
    let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let hosts = Hosts::of(runner.state().config());
    let decoded = PlanCodec::new(hosts, tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    assert_eq!(decoded, sent);
    // A page runs the plan without a Tokio runtime, so the run starts no task.
    let ran = std::thread::spawn(move || {
        futures::executor::block_on(DataFrame::new(runner.state(), decoded).collect())
    })
    .join()
    .unwrap()
    .unwrap();
    assert_eq!(sorted(&ran), expected);
    assert!(
        expected.iter().any(|line| line.contains("[Ax, Ay]")),
        "{expected:#?}"
    );
}

/// The chart of a subquery in a composition and a mark that reads no column travel with a
/// baked plan, and build the chart of the session that planned it.
#[tokio::test]
async fn a_chart_of_a_subquery_and_a_mark_of_constants_run_in_a_baked_session() {
    let text = "FROM one_row |> SELECT layer(\
        (FROM sales |> AGGREGATE mark_symbol(x => m, y => m)), \
        (FROM sales |> AGGREGATE mark_rule(y => value(0.5)))) AS chart";
    let session = pass::session();
    let analysis = pass::analysis(text);
    assert!(analysis.diagnostics.is_empty(), "{:?}", pass::errors(text));
    let query = (analysis
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await)
        .unwrap();
    let expected = chart(query.dataframe(&session).await.unwrap()).await;
    let sent = bake_plan(query.plan.clone(), &Default::default(), &session.state()).unwrap();
    let tables = tables(&sent);
    let hosts = Hosts::of(session.state().config());
    let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let hosts = Hosts::of(runner.state().config());
    let decoded = PlanCodec::new(hosts, tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    let ran = chart(DataFrame::new(runner.state(), decoded)).await;
    assert_eq!(ran, expected);
    let sizes: Vec<(usize, usize)> = (ran.tables().iter())
        .map(|table| (table.num_columns(), table.num_rows()))
        .collect();
    assert_eq!(sizes, [(1, 4), (0, 4)]);
}

/// The views of two instances of a component travel with a baked plan, and their marks keep
/// the identities that the instances qualify.
#[tokio::test]
async fn the_views_of_the_instances_of_a_component_run_in_a_baked_session() {
    // A view of constants, and a view over the rows of the call.
    let constant = "CREATE COMPONENT badge(label STRING NOT AGGREGATE) BEGIN \
        FROM one_row |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => label, id => 'text') AS chart; \
        END;\n\
        FROM one_row |> SELECT vconcat(badge('a', id => 'one', classes => ['First', 'chip']), badge('b', id => 'two')) AS chart";
    let rows = "CREATE COMPONENT badge(v FLOAT64, label STRING NOT AGGREGATE) BEGIN \
        FROM GROUP ROWS |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => FORMAT('%s %d', label, COUNT(v)), id => 'text') AS chart; \
        END;\n\
        FROM penguins |> AGGREGATE vconcat(badge(body_mass_g, 'a', id => 'one', classes => ['First', 'chip']), badge(flipper_length_mm, 'b', id => 'two')) AS chart";
    for text in [constant, rows] {
        let session = pass::session();
        let analysis = pass::analysis(text);
        assert!(analysis.diagnostics.is_empty(), "{:?}", pass::errors(text));
        let query = (analysis
            .planned_query(&Default::default(), &session, &Overrides::new())
            .await)
            .unwrap();
        let expected = chart(query.dataframe(&session).await.unwrap()).await;
        let sent = bake_plan(query.plan.clone(), &Default::default(), &session.state()).unwrap();
        let tables = tables(&sent);
        let hosts = Hosts::of(session.state().config());
        let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
        let runner = baked_session().unwrap();
        let hosts = Hosts::of(runner.state().config());
        let decoded = PlanCodec::new(hosts, tables)
            .decode(&bytes, &runner.task_ctx())
            .unwrap();
        let ran = chart(DataFrame::new(runner.state(), decoded)).await;
        assert_eq!(ran, expected, "{text}");
        let resolved = ran.resolve();
        let ids: Vec<String> = (resolved.tree.layers.iter())
            .map(|layer| layer.identity.name())
            .collect();
        assert_eq!(ids, ["one.text", "two.text"], "{text}");
        let first = &resolved.tree.plots[0].components[0];
        assert_eq!(first.type_name, "badge");
        assert_eq!(first.classes, ["First", "chip"]);
        assert!(resolved.tree.plots[1].components[0].classes.is_empty());
    }
}

#[tokio::test]
async fn the_check_of_a_parameters_values_travels_with_a_baked_plan() {
    use avenger_sql::{
        analysis::variable_placeholder,
        bake::{variable_placeholders, Bound},
    };
    use datafusion::common::{ParamValues, ScalarValue};
    use std::collections::HashMap;
    // The variable is a one-value argument of the window function and of the table function,
    // which their results check when the plan runs.
    let text = "DECLARE k INT64 DEFAULT 1;
CREATE FUNCTION lagged(v INT64, k INT64 NOT AGGREGATE OPTIONS (values = [1, 2])) OVER w AS (LAG(v, k) OVER w);
CREATE TABLE FUNCTION upto(n INT64 OPTIONS (values = [1, 2])) AS (FROM UNNEST([1, 2, 3]) AS x |> WHERE x <= n);
FROM upto(k) |> SELECT x, lagged(x, k) OVER (ORDER BY x) AS y";
    let session = pass::session();
    let analysis = pass::analysis(text);
    assert!(analysis.diagnostics.is_empty(), "{:?}", pass::errors(text));
    let query = (analysis
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await)
        .unwrap();
    let variables = HashMap::from([(
        "$__var_k".to_string(),
        Bound::Placeholder(variable_placeholder("k")),
    )]);
    let sent = bake_plan(query.plan.clone(), &variables, &session.state()).unwrap();
    let read: Vec<String> = variable_placeholders(&sent).into_iter().collect();
    assert_eq!(read, ["__var_k"]);
    let tables = tables(&sent);
    let hosts = Hosts::of(session.state().config());
    let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let hosts = Hosts::of(runner.state().config());
    let decoded = PlanCodec::new(hosts, tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    let run = |k: i64| {
        let params = ParamValues::from(vec![("__var_k", ScalarValue::from(k))]);
        let bound = decoded.clone().with_param_values(params).unwrap();
        DataFrame::new(runner.state(), bound).collect()
    };
    let batches = run(1).await.unwrap();
    let table = pretty_format_batches(&batches).unwrap().to_string();
    assert!(table.contains("| 1 |   |"), "{table}");
    let batches = run(2).await.unwrap();
    let rows: usize = batches.iter().map(|batch| batch.num_rows()).sum();
    assert_eq!(rows, 2);
    let error = run(3).await.unwrap_err().to_string();
    assert!(error.contains("`n` takes one of 1, 2"), "{error}");
}

#[tokio::test]
async fn replacing_two_fields_evaluates_a_volatile_input_once() {
    use datafusion::{common::tree_node::TreeNode, logical_expr::Expr};
    let text = "FROM t |> SELECT REPLACE_FIELDS(
        STRUCT(GENERATE_UUID() AS id, x AS a, x AS b), x + 1 AS a, x + 2 AS b) AS updated";
    let session = pass::session();
    let query = pass::analysis(text)
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await
        .unwrap();
    let sent = bake_plan(query.plan, &Default::default(), &session.state()).unwrap();
    let mut calls = 0;
    sent.apply_with_subqueries(|node| {
        for expr in node.expressions() {
            expr.apply(|e| {
                if matches!(e, Expr::ScalarFunction(call) if call.name() == "uuid") {
                    calls += 1;
                }
                Ok(TreeNodeRecursion::Continue)
            })?;
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .unwrap();
    assert_eq!(calls, 1, "{sent:?}");
}

async fn baked_rows(text: &str) -> Vec<datafusion::arrow::record_batch::RecordBatch> {
    baked_with_options(text, Default::default()).await
}

async fn baked_with_options(
    text: &str,
    options: avenger_sql::analysis::Options,
) -> Vec<datafusion::arrow::record_batch::RecordBatch> {
    let session = pass::session();
    let syntax = avenger_sql_syntax::parse(text);
    let analysis = avenger_sql::analysis::analyze(
        &syntax.syntax(),
        &pass::catalog(),
        &avenger_sql::library::Library::new(),
        &options,
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let query = analysis
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await
        .unwrap();
    let constants = query
        .variables
        .into_iter()
        .map(|v| (v.id, avenger_sql::bake::Bound::Value(v.value)))
        .collect();
    let sent = bake_plan(query.plan, &constants, &session.state()).unwrap();
    let sources = tables(&sent);
    let codec = PlanCodec::new(Hosts::of(session.state().config()), sources.clone());
    let bytes = codec.encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let decoded = PlanCodec::new(Hosts::of(runner.state().config()), sources)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    DataFrame::new(runner.state(), decoded)
        .collect()
        .await
        .unwrap()
}

#[tokio::test]
async fn baked_recursive_distinct_keeps_the_original_calendar_interval() {
    let batches = baked_rows(
        "FROM UNNEST([INTERVAL 1 MONTH]) AS d |> SELECT d
         |> RECURSIVE UNION DISTINCT (|> SELECT INTERVAL 1 MONTH AS d)
         |> SELECT CAST(DATE '2024-02-01' + d AS DATE) = DATE '2024-03-01' AS first_month",
    )
    .await;
    let values: Vec<_> = batches
        .iter()
        .flat_map(|b| b.column(0).as_boolean().iter())
        .collect();
    assert_eq!(values, [Some(true)]);
}

#[tokio::test]
async fn baked_projected_membership_preserves_nulls() {
    let text = "FROM UNNEST([1, 2, 3]) AS x |> ORDER BY x
        |> SELECT STRUCT(x AS a) NOT IN (
            FROM UNNEST([1, NULL]) AS k |> SELECT STRUCT(k AS b)
        ) AS missed,
        x IN (FROM u |> WHERE x=2 |> SELECT x) AS hit";
    let batches = baked_rows(text).await;
    for (column, expected) in [
        (0, [Some(false), None, None]),
        (1, [Some(false), Some(true), Some(false)]),
    ] {
        let actual: Vec<_> = batches
            .iter()
            .flat_map(|b| b.column(column).as_boolean().iter())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn baked_membership_and_struct_equality_keep_sql_results() {
    let text = "FROM UNNEST([1, 2]) AS x |> ORDER BY x
        |> SELECT x NOT IN UNNEST([1, NULL]) AS excluded,
            STRUCT(1 AS a, 2 AS b) = STRUCT(x AS b, 2 AS a) AS same,
            WITH(a AS x + 1, b AS a + 1, a + b = 5) AS local_value,
            INTERVAL 1 YEAR = INTERVAL 12 MONTH AS same_duration,
            CAST(CAST(x AS FLOAT64) AS NUMERIC) = NUMERIC '1' AS cast_value,
            MIN(IF(x=1, INTERVAL 720 HOUR, INTERVAL 31 DAY)) OVER () = INTERVAL 30 DAY AS elapsed,
            WITH(a AS x+1, (FROM UNNEST([1]) AS j |> SELECT a+j=3)) AS captured,
            ARRAY_LENGTH(ARRAY_AGG(DISTINCT IF(x=1, INTERVAL 720 HOUR, INTERVAL 30 DAY)) OVER ())=1 AS dedup,
            SAFE_CAST(1e40 * x AS NUMERIC) IS NULL AS safe_conversion";
    let batches = baked_rows(text).await;
    let values: Vec<_> = batches
        .iter()
        .flat_map(|b| b.column(0).as_boolean().iter())
        .collect();
    assert_eq!(values, [Some(false), None]);
    let same: Vec<_> = batches
        .iter()
        .flat_map(|b| b.column(1).as_boolean().iter())
        .collect();
    assert_eq!(same, [Some(true), Some(false)]);
    for (column, expected) in [
        (2, [true, false]),
        (3, [true, true]),
        (4, [true, false]),
        (5, [true, true]),
        (6, [true, false]),
        (7, [true, true]),
        (8, [true, true]),
    ] {
        let actual: Vec<_> = batches
            .iter()
            .flat_map(|b| b.column(column).as_boolean().iter())
            .collect();
        assert_eq!(actual, expected.map(Some));
    }
}

#[tokio::test]
async fn optimization_keeps_each_volatile_operand_once() {
    use datafusion::{common::tree_node::TreeNode, logical_expr::Expr};
    let session = pass::session();
    let intervals = [
        "CASE v WHEN INTERVAL 1 DAY THEN 1 WHEN INTERVAL 2 DAY THEN 2 ELSE 0 END",
        "v BETWEEN INTERVAL 0 DAY AND INTERVAL 1 DAY",
        "NULLIF(v, INTERVAL 1 DAY)",
        "MIN(v) OVER ()",
        "ARRAY_LAST([v])",
        "ARRAY_FIND([v],INTERVAL 1 DAY)",
        "ARRAY_MAX([v,INTERVAL 1 DAY])",
        "RANGE_BUCKET(v,[INTERVAL 1 DAY])",
        "RANGE_BUCKET(INTERVAL 1 DAY,[v])",
        "WITH(x AS v, x = INTERVAL 1 DAY OR x = INTERVAL 2 DAY)",
    ]
    .map(|expr| {
        let source = expr.replace('v', "(INTERVAL CAST(RAND()*3 AS INT64) DAY)");
        (format!("SELECT {source}"), 1)
    });
    let aggregates = [
        ("AGGREGATE MIN_BY(n,RAND() WHERE RAND()<1)".to_string(), 2),
        ("AGGREGATE ANY_VALUE(n HAVING MAX RAND())".to_string(), 1),
        (
            "AGGREGATE MIN_BY(n,RAND()) + MIN_BY(n,RAND())".to_string(),
            2,
        ),
    ];
    for (op, expected) in intervals.into_iter().chain(aggregates) {
        let text = format!("FROM UNNEST([1,2]) AS n |> {op} AS value");
        let query = pass::analysis(&text)
            .planned_query(&Default::default(), &session, &Overrides::new())
            .await
            .unwrap();
        let plan = session.state().optimize(&query.plan).unwrap();
        let mut calls = 0;
        plan.apply_with_subqueries(|node| {
            for expr in node.expressions() {
                expr.apply(|e| {
                    if matches!(e, Expr::ScalarFunction(call) if call.name() == "random") {
                        calls += 1;
                    }
                    Ok(TreeNodeRecursion::Continue)
                })?;
            }
            Ok(TreeNodeRecursion::Continue)
        })
        .unwrap();
        assert_eq!(calls, expected, "{text}: {plan:?}");
    }
}

#[tokio::test]
async fn baked_arrays_keep_offsets_values_and_safe_errors() {
    let batches = baked_rows(
        "FROM UNNEST([1,2]) AS x
         |> EXTEND [x,x+1,x] AS a
         |> SELECT ARRAY_FIRST(ARRAY_LAST_N(a,2))=x+1 AS head,
            ARRAY_LAST(ARRAY_FIRST_N(a,2))=x+1 AS tail,
            ARRAY_LENGTH(ARRAY_SLICE(a,1,-1))=2 AS size,
            ARRAY_MIN(ARRAY_REMOVE_FIRST_N(a,1))=x AS lo,
            ARRAY_MAX(ARRAY_REMOVE_LAST_N(a,1))=x+1 AS hi,
            ARRAY_FIND(a,x)=x AS found, ARRAY_OFFSET(a,x,'LAST')=2 AS pos,
            ARRAY_SUM(ARRAY_FIND_ALL(a,x))=2*x AS total,
            ARRAY_AVG(ARRAY_OFFSETS(a,x))=1 AS mean,
            ARRAY_INCLUDES(a,x) AND ARRAY_INCLUDES_ANY(a,[1,2]) AND ARRAY_INCLUDES_ALL(a,[x,x+1]) AS hits,
            SAFE.ARRAY_FIRST(SAFE.ARRAY_FIRST_N(a,x-2)) IS NULL AS safe_head",
    ).await;
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
    for b in batches {
        for c in b.columns() {
            assert!(c.as_boolean().iter().all(|v| v == Some(true)), "{c:?}");
        }
    }
}

#[tokio::test]
async fn baked_buckets_validate_each_list() {
    let batches = baked_rows(
        "FROM UNNEST([1,2,3]) AS x |> ORDER BY x
        |> SELECT RANGE_BUCKET(x,[1,2,2]) AS fixed,
        SAFE.RANGE_BUCKET(x,IF(x=2,[2,1],[1,x])) AS varying",
    )
    .await;
    let values: Vec<_> = batches
        .iter()
        .flat_map(|b| {
            (0..b.num_rows()).map(move |i| {
                (
                    pass::values::literal(b.column(0), i),
                    pass::values::literal(b.column(1), i),
                )
            })
        })
        .collect();
    assert_eq!(
        values,
        [
            ("1".into(), "2".into()),
            ("3".into(), "NULL".into()),
            ("3".into(), "2".into())
        ]
    );
}

#[tokio::test]
async fn by_keeps_the_payload_and_eligibility_in_a_baked_plan() {
    let batches = baked_rows(
        "FROM UNNEST([STRUCT(1 AS seq,'a' AS k),STRUCT(2,'b')]) AS cmd
    |> AGGREGATE MIN_BY(cmd,seq WHERE seq>1) AS tap, MAX_BY(k,INTERVAL seq DAY) AS latest,
        MIN_BY(seq,RAND()) AS sampled, MAX_BY(seq,CAST('NaN' AS FLOAT64)) AS missing
    |> SELECT tap.k='b' AND latest='b' AND sampled IN (1,2) AND missing IS NULL AS correct",
    )
    .await;
    assert_eq!(
        batches[0].column(0).as_boolean().iter().collect::<Vec<_>>(),
        [Some(true)]
    );
}

#[tokio::test]
async fn baked_array_lambdas_capture_the_current_row() {
    let sql="FROM UNNEST([0,2,3]) AS threshold
        |> EXTEND [STRUCT('a' AS k,1 AS seq),STRUCT('b',3)] AS commands,
            [STRUCT(1 AS x),STRUCT(2 AS x)] AS players
        |> SELECT
           ARRAY_ZIP([threshold] AS a,[1] AS b)[OFFSET(0)].a=threshold AS alias_a,
           ARRAY_ZIP([threshold] AS b,[1] AS a)[OFFSET(0)].a=1 AS alias_b,
           ARRAY_ZIP(players,commands,transformation=>(p,c)->p.x+c.seq+threshold)[OFFSET(0)]=2+threshold AS zipped,
           (SAFE.ARRAY_ZIP([1],[2],(x,y)->IF(threshold=y,ERROR('bad'),x)) IS NULL)=(threshold=2) AS isolated_zip,
           ARRAY_LENGTH(ARRAY_DISTINCT([threshold,threshold,NULL]))=2 AND ARRAY_IS_DISTINCT([threshold,NULL]) AS unique_items,
           ARRAY_INCLUDES(commands,c -> c.seq>threshold)=(threshold<3) AS present,
           ARRAY_FIND(commands,c -> c.seq>threshold).k IS NOT DISTINCT FROM SAFE.ARRAY_FIRST(ARRAY_FILTER(commands,c -> c.seq>threshold)).k AS found,
           SAFE.ARRAY_FIND([NULL,threshold], x->TRUE) IS NULL AS matched_null,
           ARRAY_OFFSET(commands,c->c.seq>threshold,'LAST') IS NOT DISTINCT FROM IF(threshold<3,1,NULL) AS last_pos,
           SAFE.ARRAY_OFFSET(commands,c->ERROR('skip'),NULL) IS NULL AS skipped,
           ARRAY_LENGTH(ARRAY_OFFSETS(commands,c->c.seq>threshold)) = ARRAY_LENGTH(ARRAY_FIND_ALL(commands,c->c.seq>threshold)) AS positions,
           (SAFE.ARRAY_OFFSETS([1,2],x->IF(x=threshold,ERROR('bad'),TRUE)) IS NULL)=(threshold=2) AS isolated,
           COALESCE(SAFE.ARRAY_FIRST(ARRAY_FILTER(commands,c -> c.seq>threshold)).k,'-')=CASE threshold WHEN 0 THEN 'a' WHEN 2 THEN 'b' ELSE '-' END AS oldest,
           ARRAY_TRANSFORM(players,(p,i)->IF(i=1, REPLACE_FIELDS(p,p.x+threshold AS x),p))[OFFSET(1)].x=2+threshold AS updated,
           ARRAY_INCLUDES([0,2,3,4], x -> IF(x>threshold,ERROR('late'), x=threshold)) AS before_error,
           SAFE.ARRAY_INCLUDES([threshold,4], x -> IF(x<4,TRUE,ERROR('late'))) AS early,
           (SAFE.ARRAY_TRANSFORM([threshold], x->DATE(2020,2,x)) IS NULL) = (threshold=0) AS invalid_day,
           ARRAY_LENGTH(SAFE.ARRAY_FILTER([threshold,2], (x,i) -> i=0))=1 AS kept,
           SAFE.ARRAY_TRANSFORM([threshold],x->IF(x=2,CAST('bad' AS INT64),x))[SAFE_OFFSET(0)] IS NOT DISTINCT FROM NULLIF(threshold,2) AS guarded,
           WITH(a AS threshold, ARRAY_INCLUDES([a],x->ARRAY_INCLUDES([x], y->y=a))) AS nested";
    for batches in [pass::run(sql).await.unwrap(), baked_rows(sql).await] {
        assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 3);
        for batch in batches {
            for c in batch.columns() {
                assert!(c.as_boolean().iter().all(|x| x == Some(true)), "{batch:?}");
            }
        }
    }
}

#[tokio::test]
async fn array_lambdas_require_the_sql_registry() {
    use datafusion::prelude::SessionContext;
    let ctx = pass::session();
    avenger_sql::register(&ctx).unwrap();
    for (expr, name) in [
        ("ARRAY_TRANSFORM([x],v->v+1)", "$array_transform"),
        ("ARRAY_REDUCE([x],(s,v)->v)", "$array_reduce"),
        ("(x).APPLY(v -> v + 1)", "$apply"),
        ("SAFE.APPLY(x,v -> DIV(1,v))", "$safe_apply"),
    ] {
        let q = pass::analysis(&format!("FROM t |> SELECT {expr} AS mapped"))
            .planned_query(&Default::default(), &ctx, &Overrides::new())
            .await
            .unwrap();
        let sent = bake_plan(q.plan, &Default::default(), &ctx.state()).unwrap();
        let codec = PlanCodec::new(Hosts::of(ctx.state().config()), tables(&sent));
        let bytes = codec.encode(&sent).unwrap();
        let bare = SessionContext::new();
        let error = codec.decode(&bytes, &bare.task_ctx()).unwrap_err();
        assert!(error.to_string().contains(name), "{error}");
        let sql = baked_session().unwrap();
        avenger_sql::register(&sql).unwrap();
        codec.decode(&bytes, &sql.task_ctx()).unwrap();
    }
}

#[tokio::test]
async fn bound_lambda_arrays_and_casts_survive_simplification() {
    let batches = baked_rows(
        "DECLARE players ARRAY<STRUCT<score INT64>> DEFAULT [STRUCT(1 AS score)];
         DECLARE fail BOOL DEFAULT TRUE;
         FROM UNNEST([1]) AS n |> SELECT
            ARRAY_TRANSFORM(players,p -> p.score+n)=[2] AS captured,
            SAFE.ARRAY_TRANSFORM(players,p -> CAST(IF(fail,'bad',CAST(p.score AS STRING)) AS INT64)) IS NULL AS caught,
            ARRAY_LENGTH(ARRAY_TRANSFORM(ARRAY<INT64>[],x -> CAST(IF(fail,'bad',CAST(x AS STRING)) AS INT64)))=0 AS skipped",
    ).await;
    assert_eq!(batches.len(), 1);
    for c in batches[0].columns() {
        assert_eq!(c.as_boolean().iter().collect::<Vec<_>>(), [Some(true)]);
    }
}

#[tokio::test]
async fn concat_discards_children_hidden_by_null_lists_before_casting() {
    let sql = "FROM UNNEST([
        STRUCT(1 AS k, CAST(NULL AS ARRAY<STRING>) AS xs, ['bad'] AS ys),
        (2, ['3'], ['4'])
    ]) AS r |> ORDER BY k
    |> SELECT CAST(ARRAY_CONCAT(xs,ys) AS ARRAY<INT64>) AS v";
    for batches in [pass::run(sql).await.unwrap(), baked_rows(sql).await] {
        let rows: Vec<_> = batches
            .iter()
            .flat_map(|batch| {
                (0..batch.num_rows()).map(move |i| pass::values::literal(batch.column(0), i))
            })
            .collect();
        assert_eq!(rows, ["NULL", "[3, 4]"]);
    }
}

#[tokio::test]
async fn concat_checks_every_array_in_each_row() {
    let sql = "FROM arrays |> ORDER BY k |> SELECT
        ARRAY_CONCAT([0],xs,[k]) AS a, xs || [k] AS b,
        ARRAY_CONCAT(xs,IF(k=2,NULL,[k])) AS c";
    for batches in [pass::run(sql).await.unwrap(), baked_rows(sql).await] {
        let rows: Vec<_> = batches
            .iter()
            .flat_map(|batch| {
                (0..batch.num_rows())
                    .map(move |i| [0, 1, 2].map(|j| pass::values::literal(batch.column(j), i)))
            })
            .collect();
        assert_eq!(
            rows,
            [
                ["[0, 1, 2, 1]", "[1, 2, 1]", "[1, 2, 1]"],
                ["[0, 2]", "[2]", "NULL"],
                ["NULL", "NULL", "NULL"],
            ]
        );
    }
}

#[tokio::test]
async fn lambda_parameters_follow_the_final_projection_inputs() {
    for (sql, expected) in [
        (
            "FROM UNNEST([STRUCT([1,2] AS xs)]) AS r
         |> CROSS JOIN UNNEST([0,1]) AS u
         |> SELECT ARRAY_TRANSFORM(COALESCE(CAST(xs AS ARRAY<INT64>), []), x -> x+1) AS v",
            "[2, 3]",
        ),
        (
            "FROM UNNEST([STRUCT(5 AS k,[1,2] AS xs)]) AS r
         |> CROSS JOIN UNNEST([0,1]) AS u
         |> SELECT ARRAY_TRANSFORM(COALESCE(CAST(xs AS ARRAY<INT64>), []), (x,i) ->
              ARRAY_SUM(ARRAY_TRANSFORM([3,4], (y,j) -> k+x+y+i+j))) AS v",
            "[20, 24]",
        ),
        (
            "FROM UNNEST([STRUCT(5 AS k,[1,2] AS xs),(5,[1,2])]) AS r
         |> EXTEND ARRAY_TRANSFORM(xs, x -> x+k) AS ys
         |> SELECT ARRAY_TRANSFORM([10,20], z -> ARRAY_SUM(ys)+z+k) AS v",
            "[28, 38]",
        ),
    ] {
        for batches in [pass::run(sql).await.unwrap(), baked_rows(sql).await] {
            let rows: Vec<_> = batches
                .iter()
                .flat_map(|batch| {
                    (0..batch.num_rows()).map(move |i| pass::values::literal(batch.column(0), i))
                })
                .collect();
            assert_eq!(rows, [expected, expected], "{sql}");
        }
    }
}

#[tokio::test]
async fn concatenated_groups_and_frames_survive_baking() {
    let sql = "FROM UNNEST([0,1,2,3,4]) AS i
 |> EXTEND CASE i
        WHEN 0 THEN CAST(NULL AS ARRAY<INT64>)
        WHEN 1 THEN []
        WHEN 4 THEN [2,NULL]
        ELSE [i,NULL]
    END AS a
 |> EXTEND ARRAY_CONCAT_AGG(a) OVER (ORDER BY i ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS joined,
 ARRAY_LENGTH(ARRAY_CONCAT_AGG(DISTINCT a) OVER ()) AS count_items,
 ARRAY_CONCAT_AGG(a WHERE i>=2) OVER (PARTITION BY MOD(i,2) ORDER BY i) AS part,
 ARRAY_CONCAT_AGG(a) OVER (ORDER BY i ROWS BETWEEN 2 PRECEDING AND 1 PRECEDING) AS prev
 |> ORDER BY i |> SELECT joined,count_items,part,prev";
    for batches in [pass::run(sql).await.unwrap(), baked_rows(sql).await] {
        let column = |index| {
            batches
                .iter()
                .flat_map(|batch| {
                    (0..batch.num_rows())
                        .map(move |i| pass::values::literal(batch.column(index), i))
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            column(0),
            [
                "NULL",
                "[]",
                "[2, NULL]",
                "[2, NULL, 3, NULL]",
                "[3, NULL, 2, NULL]"
            ]
        );
        assert_eq!(column(1), ["4"; 5]);
        assert_eq!(
            column(2),
            [
                "NULL",
                "NULL",
                "[2, NULL]",
                "[3, NULL]",
                "[2, NULL, 2, NULL]"
            ]
        );
        assert_eq!(
            column(3),
            ["NULL", "NULL", "[]", "[2, NULL]", "[2, NULL, 3, NULL]"]
        );
    }
    let grouped = "FROM UNNEST([0,1,2,3]) AS i
        |> AGGREGATE ARRAY_CONCAT_AGG([i] ORDER BY [i] LIMIT 1) AS a,
                     ARRAY_CONCAT_AGG([i] ORDER BY [i] LIMIT 2) AS b
           GROUP BY MOD(i,2) AS g
        |> ORDER BY g |> SELECT a,b";
    for batches in [pass::run(grouped).await.unwrap(), baked_rows(grouped).await] {
        let rows = batches
            .iter()
            .flat_map(|b| {
                (0..b.num_rows()).map(|i| {
                    (
                        pass::values::literal(b.column(0), i),
                        pass::values::literal(b.column(1), i),
                    )
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            vec![
                ("[0]".to_string(), "[0, 2]".to_string()),
                ("[1]".to_string(), "[1, 3]".to_string())
            ]
        );
    }
}

#[tokio::test]
async fn bound_concat_limits_are_checked_after_binding() {
    use datafusion::common::{ParamValues, ScalarValue};
    let sql = "FROM UNNEST([1,2]) AS i
        |> AGGREGATE SAFE.ARRAY_CONCAT_AGG([i,i] ORDER BY i LIMIT @n) AS v";
    let session = pass::session();
    let q = pass::analysis(sql)
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await
        .unwrap();
    let run = |n: Option<i64>| {
        let params = ParamValues::from(vec![("n", ScalarValue::Int64(n))]);
        let plan = q.plan.clone().with_param_values(params).unwrap();
        DataFrame::new(session.state(), plan).collect()
    };
    for n in [None, Some(-1)] {
        let error = run(n).await.unwrap_err().to_string();
        assert!(error.contains("LIMIT"), "{error}");
    }
    for (n, expected) in [(0, "NULL"), (1, "[1, 1]"), (2, "[1, 1, 2, 2]")] {
        let result = run(Some(n)).await.unwrap();
        assert_eq!(pass::values::literal(result[0].column(0), 0), expected);
    }
}

#[tokio::test]
async fn concatenating_zipped_rows_preserves_duplicate_fields_by_position() {
    for clause in [
        "AGGREGATE ARRAY_CONCAT_AGG(z)",
        "SELECT ARRAY_CONCAT_AGG(z) OVER ()",
    ] {
        let sql = format!(
            "FROM UNNEST([1]) AS n
             |> EXTEND ARRAY_ZIP(['a'] AS x, [n] AS x) AS z
             |> {clause} AS pairs"
        );
        for rows in [pass::run(&sql).await.unwrap(), baked_rows(&sql).await] {
            let list = rows[0].column(0).as_list::<i32>();
            let pair = list.values().as_struct();
            assert_eq!(pair.column_names(), ["x", "x"]);
            assert_eq!(pass::values::literal(pair.column(0), 0), "'a'");
            assert_eq!(pass::values::literal(pair.column(1), 0), "1");
        }
    }
}

#[tokio::test]
async fn reduction_shapes_round_trip_with_separate_captures() {
    let mut checks = vec![];
    for prefix in ["", "SAFE."] {
        for (seed, start) in [("", 1), ("x,", 0)] {
            for (args, offset) in [("s,v", ""), ("s,v,i", "+i")] {
                for (finish, extra) in [("", ""), (",s->s+y", "+y")] {
                    let expected = if start == 1 { "1+2*x" } else { "4*x" };
                    let index = if offset.is_empty() { "" } else { "+1" };
                    checks.push(format!("{prefix}ARRAY_REDUCE([1,2],{seed}({args})->s+v*x{offset}{finish})={expected}{index}{extra} AS v{}",checks.len()));
                }
            }
        }
    }
    let sql = format!(
        "FROM UNNEST([1,2,3]) AS x |> EXTEND x*3 AS y |> SELECT {}",
        checks.join(", ")
    );
    let batches = baked_rows(&sql).await;
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 3);
    for b in batches {
        for col in b.columns() {
            assert!(col.as_boolean().iter().all(|v| v == Some(true)), "{b:?}");
        }
    }
}

#[tokio::test]
async fn reduction_state_survives_binding_and_simplification() {
    let sql = "DECLARE start_value INT64 DEFAULT 2;
        DECLARE events DEFAULT [1,NULL,2];
        FROM UNNEST([1,2]) AS n |> SELECT
        (events).ARRAY_FILTER(x->x IS NOT NULL).ARRAY_SUM()=3 AS chained,
        ARRAY_REDUCE(events,start_value,(s,v,i)->s+v*n+i,s->[s,n],ignore_nulls=>TRUE)=[4+3*n,n] AS mapped,
        ARRAY_REDUCE(events,STRUCT(n AS x),(s,v)->REPLACE_FIELDS(s,v+n AS x),s->s.x)=2+n AS updated,
        ARRAY_REDUCE(ARRAY<INT64>[],n,(s,x)->ARRAY_REDUCE([x],CAST('bad' AS INT64),(a,y)->a+y))=n AS skipped,
        SAFE.ARRAY_REDUCE([n],9223372036854775807,(s,v)->s+v) IS NULL AS caught,
        SAFE.ARRAY_REDUCE([n],-9223372036854775808,(s,v)->s-v) IS NULL AS underflow,
        SAFE.ARRAY_REDUCE([n],9223372036854775807,(s,v)->s*(v+1)) IS NULL AS overflow,
        ARRAY_REDUCE(ARRAY<INT64>[],(s,x)->s+x,s->CAST('bad' AS INT64)+n) IS NULL AS no_finish";
    for b in baked_rows(sql).await {
        for col in b.columns() {
            assert!(col.as_boolean().iter().all(|v| v == Some(true)), "{b:?}");
        }
    }
}

#[tokio::test]
async fn apply_keeps_captures_and_isolates_errors_in_a_baked_session() {
    let sql = "DECLARE k INT64 DEFAULT 3;
        FROM UNNEST([0,1,2]) AS n |> SELECT
        (n).APPLY(x->[x,k]).ARRAY_SUM()=n+k AS captured,
        (n).(SAFE.APPLY)(x->DIV(10,x)) IS NOT DISTINCT FROM SAFE.DIV(10,n) AS isolated,
        APPLY(k,x->(n).APPLY(y->x+y))=n+k AS nested";
    for batch in baked_rows(sql).await {
        for col in batch.columns() {
            assert!(
                col.as_boolean().iter().all(|v| v == Some(true)),
                "{batch:?}"
            );
        }
    }
}

#[tokio::test]
async fn temporal_generators_keep_dynamic_steps() {
    let sql = "FROM UNNEST([1,2]) AS n |> SELECT
        ARRAY_LENGTH(GENERATE_DATE_ARRAY('2024-01-01','2024-03-01', INTERVAL n MONTH))=4-n AS months,
        ARRAY_LENGTH(GENERATE_TIMESTAMP_ARRAY(TIMESTAMP_MICROS(0), TIMESTAMP_MICROS(4), INTERVAL (n+1) MICROSECOND))=4-n AS instants,
        (SAFE.GENERATE_DATE_ARRAY('2024-01-01','2024-01-01',INTERVAL (n-1) DAY) IS NULL)=(n=1) AS skipped";
    for batch in baked_rows(sql).await {
        for col in batch.columns() {
            assert!(
                col.as_boolean().iter().all(|v| v == Some(true)),
                "{batch:?}"
            );
        }
    }
}

#[tokio::test]
async fn buckets_bake_the_session_origin() {
    let sql = "FROM UNNEST([1,2]) AS n
 |> EXTEND TIMESTAMP_MICROS(n) AS t, INTERVAL n DAY AS days
 |> SELECT TIMESTAMP_BUCKET(t, INTERVAL 1 DAY)=TIMESTAMP '1969-12-31 08:00:00+00' AS local,
           DATE_BUCKET(t, INTERVAL 1 DAY)=TIMESTAMP_BUCKET(t, INTERVAL 1 DAY, TIMESTAMP '1950-01-01 08:00:00+00') AS overloaded,
           TIMESTAMP_BUCKET(t,days+INTERVAL 1 HOUR)=TIMESTAMP_BUCKET(t,INTERVAL (24*n+1) HOUR) AS fixed,
           DATE_BUCKET(DATE '2024-03-12',INTERVAL 1 MONTH+days-INTERVAL (24*n) HOUR)=DATE '2024-03-01' AS calendar,
           DATE_BUCKET(DATE '2024-03-12',INTERVAL 0 MONTH+days+INTERVAL 1 DAY-INTERVAL 24 HOUR)=DATE_BUCKET(DATE '2024-03-12',days) AS net,
           (SAFE.DATE_BUCKET(DATE '2024-03-01',INTERVAL (n-1) DAY) IS NULL)=(n=1) AS isolated";
    let options = avenger_sql::analysis::Options {
        time_zone: "America/Los_Angeles".into(),
        ..Default::default()
    };
    for b in baked_with_options(sql, options).await {
        for col in b.columns() {
            assert!(col.as_boolean().iter().all(|v| v == Some(true)), "{b:?}");
        }
    }
}

#[tokio::test]
async fn array_sort_captured_keys_and_failures() {
    let sql = "FROM UNNEST([1,2]) AS n |> SELECT
        ARRAY_SORT([2,1] AS e ORDER BY ABS(e-n),e DESC NULLS FIRST)[OFFSET(0)]=n AS picked,
        ARRAY_SORT([n,3],'DESC')[OFFSET(0)]=3 AS biggest,
        (SAFE.ARRAY_SORT([n] AS x ORDER BY CAST(IF(x=2,'bad','1') AS INT64)) IS NULL)=(n=2) AS isolated";
    for batch in baked_rows(sql).await {
        for col in batch.columns() {
            assert!(
                col.as_boolean().iter().all(|v| v == Some(true)),
                "{batch:?}"
            );
        }
    }
}

/// Send a plan with one changeable variable to a fresh session.
async fn baked_variable(text: &str) -> (datafusion::prelude::SessionContext, LogicalPlan) {
    use avenger_sql::{analysis::variable_placeholder, bake::Bound};
    let session = pass::session();
    let analysis = pass::analysis(text);
    assert!(analysis.diagnostics.is_empty(), "{:?}", pass::errors(text));
    let query = analysis
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await
        .unwrap();
    let variables = [(
        "$__var_k".to_string(),
        Bound::Placeholder(variable_placeholder("k")),
    )]
    .into_iter()
    .collect();
    let sent = bake_plan(query.plan, &variables, &session.state()).unwrap();
    let tables = tables(&sent);
    let bytes = PlanCodec::new(Hosts::of(session.state().config()), tables.clone())
        .encode(&sent)
        .unwrap();
    let runner = baked_session().unwrap();
    let decoded = PlanCodec::new(Hosts::of(runner.state().config()), tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    (runner, decoded)
}

/// A run may supply a mark's row filter, but must still configure the
/// template and order. Guarded, fallible filters wait for their guard.
#[tokio::test]
async fn only_simple_mark_filters_can_bind_before_the_variable() {
    use avenger_chart_datafusion::functions::MarkInstance;
    use datafusion::{
        arrow::datatypes::Int64Type,
        common::{tree_node::TreeNode, ParamValues, ScalarValue},
        logical_expr::Expr,
    };

    fn assert_bound(plan: &LogicalPlan, binds: bool) {
        let mut marks = Vec::new();
        plan.apply_with_subqueries(|node| {
            node.apply_expressions(|expr| {
                expr.apply(|expr| {
                    if let Expr::AggregateFunction(call) = expr {
                        if call.func.name() == "mark_symbol" {
                            marks.push(call.func.inner().is::<MarkInstance>());
                        }
                    }
                    Ok(TreeNodeRecursion::Continue)
                })
            })
        })
        .unwrap();
        assert_eq!(marks, [binds], "{}", plan.display_indent());
    }

    // The analyzer inserts casts for these two column/variable pairs.
    for (sql, value) in [
        (
            "DECLARE k FLOAT64 DEFAULT 1.5;
          FROM UNNEST([1, 2]) AS i |> AGGREGATE mark_symbol(x => i WHERE i <= k) AS chart",
            ScalarValue::from(1.5),
        ),
        (
            "DECLARE k STRING DEFAULT 'Adelie';
          FROM penguins |> AGGREGATE mark_symbol(x => species WHERE species = k) AS chart",
            ScalarValue::Utf8View(Some("Adelie".into())),
        ),
    ] {
        let (runner, plan) = baked_variable(sql).await;
        assert_bound(&plan, true);
        for (key, empty) in [
            (ScalarValue::try_from(&value.data_type()).unwrap(), true),
            (value, false),
        ] {
            let params = ParamValues::from(vec![("__var_k", key)]);
            let bound = plan.clone().with_param_values(params).unwrap();
            let rendered = chart(DataFrame::new(runner.state(), bound)).await;
            assert_eq!(rendered.tables()[0].num_rows() == 0, empty, "{sql}");
        }
    }

    // Expected x values for k = 0, 1 and 2. None denotes a cast error.
    let one = Some(&[0_i64][..]);
    let asc = Some(&[0_i64, 1][..]);
    let desc = Some(&[1_i64, 0][..]);
    for (tail, binds, expected) in [
        (
            "WHERE i <= k AND k IS NOT NULL ORDER BY i DESC",
            true,
            [one, desc, desc],
        ),
        (
            "WHERE i IS DISTINCT FROM k ORDER BY i",
            true,
            [Some(&[1][..]), one, asc],
        ),
        (
            ", fill => IF(k > 1, 'red', 'blue') WHERE i <= k ORDER BY i",
            false,
            [one, asc, asc],
        ),
        (
            "WHERE i <= k ORDER BY IF(k > 1, i, -i)",
            false,
            [one, desc, asc],
        ),
        (
            "WHERE k > 0 AND CAST(s AS INT64) > 0",
            false,
            [Some(&[][..]), None, None],
        ),
    ] {
        let sql = format!(
            "DECLARE k INT64 DEFAULT 0;
            FROM UNNEST(['1', 'bad']) AS s WITH OFFSET AS i
            |> AGGREGATE mark_symbol(x => i, y => i {tail}) AS chart"
        );
        let (runner, plan) = baked_variable(&sql).await;
        assert_bound(&plan, binds);
        for (k, want) in (0_i64..).zip(expected) {
            let params = ParamValues::from(vec![("__var_k", ScalarValue::from(k))]);
            let bound = plan.clone().with_param_values(params).unwrap();
            let frame = DataFrame::new(runner.state(), bound);
            let Some(ids) = want else {
                let err = frame.collect().await.unwrap_err().to_string();
                assert!(err.contains("bad"), "{err}");
                continue;
            };
            let rendered = chart(frame).await;
            let xs = rendered.tables()[0].column(0).as_primitive::<Int64Type>();
            assert_eq!(xs.values().as_ref(), ids, "{tail} at {k}");
        }
    }
}

/// Canvas channels, `value(...)` direct channels, and row-dependent channel expressions bind to
/// `MarkInstance` before runtime variable values are known; plan-time config (`datum(...)`,
/// channel options, properties, mark options) and bare cartesian styled channels still defer.
#[tokio::test]
async fn eligible_mark_channels_bind_before_the_variable() {
    use avenger_chart_datafusion::functions::MarkInstance;
    use datafusion::{
        arrow::datatypes::Float64Type,
        common::{tree_node::TreeNode, ParamValues, ScalarValue},
        logical_expr::Expr,
    };

    fn assert_mark_bound(plan: &LogicalPlan, name: &str, binds: bool) {
        let mut marks = Vec::new();
        plan.apply_with_subqueries(|node| {
            node.apply_expressions(|expr| {
                expr.apply(|expr| {
                    if let Expr::AggregateFunction(call) = expr {
                        if call.func.name() == name {
                            marks.push(call.func.inner().is::<MarkInstance>());
                        }
                    }
                    Ok(TreeNodeRecursion::Continue)
                })
            })
        })
        .unwrap();
        assert_eq!(marks, [binds], "{}", plan.display_indent());
    }

    // 1. Canvas mark with runtime variable in `x`, `fill => value(...)`, and `stroke => value(...)`.
    let canvas_sql = "DECLARE k FLOAT64 DEFAULT 10.0;
        FROM UNNEST([1]) AS i
        |> AGGREGATE mark_canvas_rect(
            x => 20.0 + k,
            y => 0.0,
            width => 50.0,
            height => 30.0,
            fill => value(IF(k > 15.0, '#ff0000', '#00ff00')),
            stroke => value(IF(k > 15.0, '#ffffff', '#000000')),
            corner_radius => 4.0,
            coord => canvas(view_box => [200.0, 100.0])
        ) AS chart";
    let (runner, plan) = baked_variable(canvas_sql).await;
    assert_mark_bound(&plan, "mark_canvas_rect", true);
    for (k, want_x) in [(10.0_f64, 30.0_f64), (25.0_f64, 45.0_f64)] {
        let params = ParamValues::from(vec![("__var_k", ScalarValue::from(k))]);
        let bound = plan.clone().with_param_values(params).unwrap();
        let rendered = chart(DataFrame::new(runner.state(), bound)).await;
        let xs = rendered.tables()[0].column(0).as_primitive::<Float64Type>();
        assert_eq!(xs.values().as_ref(), &[want_x]);
    }

    // 2. Cartesian mark with row-dependent variable expression (`i + k`) and `fill => value(...)`.
    let row_expr_sql = "DECLARE k FLOAT64 DEFAULT 1.0;
        FROM UNNEST([1.0, 2.0]) AS i
        |> AGGREGATE mark_symbol(
            x => i + k,
            y => i,
            fill => value(IF(k > 1.5, '#ff0000', '#0000ff'))
        ) AS chart";
    let (runner, plan) = baked_variable(row_expr_sql).await;
    assert_mark_bound(&plan, "mark_symbol", true);
    for (k, want_xs) in [(1.0_f64, [2.0_f64, 3.0]), (5.0_f64, [6.0_f64, 7.0])] {
        let params = ParamValues::from(vec![("__var_k", ScalarValue::from(k))]);
        let bound = plan.clone().with_param_values(params).unwrap();
        let rendered = chart(DataFrame::new(runner.state(), bound)).await;
        let xs = rendered.tables()[0].column(0).as_primitive::<Float64Type>();
        assert_eq!(xs.values().as_ref(), &want_xs);
    }

    // 3. Plan-time config with variables MUST still defer.
    for (name, sql) in [
        (
            "mark_symbol",
            "DECLARE k FLOAT64 DEFAULT 1.0;
             FROM UNNEST([1.0, 2.0]) AS i
             |> AGGREGATE mark_symbol(x => datum(k), y => i) AS chart",
        ),
        (
            "mark_symbol",
            "DECLARE k STRING DEFAULT 'X';
             FROM UNNEST([1.0, 2.0]) AS i
             |> AGGREGATE mark_symbol(x => x(i, title => k), y => i) AS chart",
        ),
        (
            "mark_canvas_rect",
            "DECLARE k FLOAT64 DEFAULT 4.0;
             FROM UNNEST([1]) AS i
             |> AGGREGATE mark_canvas_rect(
                 x => 0.0, y => 0.0, width => 10.0, height => 10.0,
                 corner_radius => k,
                 coord => canvas(view_box => [100.0, 100.0])
             ) AS chart",
        ),
        (
            "mark_symbol",
            "DECLARE k STRING DEFAULT 'red';
             FROM UNNEST([1.0, 2.0]) AS i
             |> AGGREGATE mark_symbol(x => i, y => i, fill => k) AS chart",
        ),
        (
            "mark_canvas_rect",
            "DECLARE k FLOAT64 DEFAULT 1.0;
             FROM UNNEST([1]) AS i
             |> AGGREGATE mark_canvas_rect(
                 x => 0.0, y => 0.0, width => 10.0, height => 10.0,
                 stroke => IF(k > 0.0, '#38bdf8', '#334155'),
                 coord => canvas(view_box => [100.0, 100.0])
             ) AS chart",
        ),
    ] {
        let (_runner, plan) = baked_variable(sql).await;
        assert_mark_bound(&plan, name, false);
    }
}

#[tokio::test]
async fn statistics_rebind_the_position() {
    use datafusion::common::{ParamValues, ScalarValue};
    let (runner,plan)=baked_variable("DECLARE k INT64 DEFAULT 1; FROM UNNEST([1,2,3]) AS x |> EXTEND SAFE.NTH_VALUE(x,k) OVER (ORDER BY x) AS v, CORR(x,x) OVER () AS r, COVAR_SAMP(x,x) OVER () AS c |> WHERE x=3 |> SELECT v,r,c").await;
    for (n, want) in [
        (Some(2), Some("2")),
        (Some(0), None),
        (None, None),
        (Some(4294967297), Some("NULL")),
        (Some(i64::MAX), Some("NULL")),
        (Some(1), Some("1")),
    ] {
        let p = plan
            .clone()
            .with_param_values(ParamValues::from(vec![("__var_k", ScalarValue::Int64(n))]))
            .unwrap();
        let result = DataFrame::new(runner.state(), p).collect().await;
        if let Some(want) = want {
            let b = &result.unwrap()[0];
            assert_eq!(pass::values::literal(b.column(0), 0), want);
            for i in [1, 2] {
                assert!(
                    (b.column(i)
                        .as_primitive::<datafusion::arrow::datatypes::Float64Type>()
                        .value(0)
                        - 1.)
                        .abs()
                        < 1e-12
                )
            }
        } else {
            assert!(result.unwrap_err().to_string().contains("NTH_VALUE"))
        }
    }
}

#[tokio::test]
async fn baked_safe_arithmetic_and_cube_roots() {
    let sql = "FROM UNNEST([1,2]) AS n |> SELECT
      IS_INF(IEEE_DIVIDE(n,n-1))=(n=1) AS singular,
      (SAFE_ADD(9223372036854775806,n) IS NULL)=(n=2) AS overflow,
      SAFE_NEGATE(n)=-n AS neg,
      SAFE_SUBTRACT(n,n)=0 AS zero,
      CBRT(SAFE_MULTIPLY(NUMERIC '1',n*n*n))=n AS root";
    let rows = baked_rows(sql).await;
    for b in rows {
        for col in b.columns() {
            assert!(col.as_boolean().iter().all(|v| v == Some(true)), "{b:?}");
        }
    }
}

#[tokio::test]
async fn baked_masks_validate_the_mode_at_each_execution() {
    use datafusion::common::{ParamValues, ScalarValue};
    for filter in ["", " |> WHERE FALSE"] {
        let (runner,plan)=baked_variable(&format!("DECLARE k STRING DEFAULT 'STRICT'; FROM UNNEST([b'a',b'ab',b'a']) AS b{filter} |> AGGREGATE SAFE.BIT_XOR(DISTINCT b,mode=>k) AS x, BIT_OR(BIT_COUNT(b)) AS o")).await;
        for (mode, want) in [
            (Some("STRICT"), Some("NULL")),
            (Some("bad"), None),
            (None, Some("NULL")),
            (Some("PAD"), Some(r"b'\x00b'")),
        ] {
            let p = plan
                .clone()
                .with_param_values(ParamValues::from(vec![(
                    "__var_k",
                    ScalarValue::Utf8(mode.map(String::from)),
                )]))
                .unwrap();
            let result = DataFrame::new(runner.state(), p).collect().await;
            if let Some(want) = want {
                let rows = result.unwrap();
                assert_eq!(
                    pass::values::literal(rows[0].column(0), 0),
                    if filter.is_empty() { want } else { "NULL" }
                );
            } else {
                assert!(result.unwrap_err().to_string().contains("mode"));
            }
        }
    }
}

#[tokio::test]
async fn the_aggregates_of_geometries_run_in_a_baked_session() {
    let batches = baked_rows(
        "FROM UNNEST([3, 1, 2]) AS i
         |> EXTEND ST_Point(i, i) AS p
         |> EXTEND ST_AsText(ST_Extent(p) OVER (ORDER BY i ROWS BETWEEN 1 PRECEDING AND CURRENT ROW))
              AS box
         |> AGGREGATE ST_AsText(ST_MakeLine_Agg(p ORDER BY i)) AS line,
            ST_AsText(ST_Collect_Agg(p ORDER BY i DESC)) AS parts,
            CAST(ST_Area(ST_Union_Agg(ST_Buffer(p, 1, 'endcap=square'))) AS STRING) AS area,
            STRING_AGG(box, ' ' ORDER BY i) AS boxes",
    )
    .await;
    let row: Vec<_> = (batches[0].columns().iter())
        .map(|c| pass::values::literal(c, 0).to_string())
        .collect();
    assert_eq!(
        row,
        [
            "'LINESTRING(1 1,2 2,3 3)'",
            "'MULTIPOINT((3 3),(2 2),(1 1))'",
            "'10'",
            "'POINT(1 1) POLYGON((1 1,1 2,2 2,2 1,1 1)) POLYGON((2 2,2 3,3 3,3 2,2 2))'",
        ]
    );
}

#[tokio::test]
async fn the_geometry_functions_run_in_a_baked_session() {
    let batches = baked_rows(
        "FROM UNNEST([1.0]) AS d
         |> EXTEND ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))') AS a,
            ST_Translate(ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))'), d + 1, d + 1) AS b
         |> SELECT ST_AsText(ST_Intersection(a, b)) AS shared,
            ST_AsText(ST_Centroid(ST_Intersection(a, b))) AS contact,
            ST_AsText(ST_GeomFromWKB(ST_AsBinary(ST_MakeLine(ST_Point(d, 0), ST_Point(0, d))))) AS line,
            ST_AsText(ST_Scale(ST_Rotate(ST_Point(d, 0), 0), 2, 2)) AS moved,
            CAST(ST_X(ST_Centroid(a)) + ST_Y(ST_Centroid(a)) + ST_Area(b) AS STRING) AS numbers,
            CAST(ST_Intersects(a, b) AND ST_DWithin(a, ST_Point(5, 5), d + 1) AS STRING) AS tests,
            ST_AsText(ST_GeometryN(ST_Intersection(ST_Boundary(a), ST_Boundary(b)), 2)) AS crossing,
            ST_AsText(ST_PointN(ST_ExteriorRing(a), -2)) AS corner,
            CAST(ST_NPoints(a) + ST_NumGeometries(ST_Intersection(ST_Boundary(a), ST_Boundary(b)))
              AS STRING) AS counts,
            ST_AsText(ST_Envelope(ST_Segmentize(ST_SnapToGrid(ST_Affine(a, d, 0, 0, d, 0.2, 0.2), 1), 2)))
              AS box,
            ST_AsText(ST_Collect(ST_StartPoint(a), ST_GeomFromText('POINT(1 2)'))) AS collected,
            ST_AsText(ST_GeomFromWKB(ST_AsBinary(ST_MakePolygon(ST_AddPoint(
              ST_GeomFromText('LINESTRING(0 0,1 0,1 1)'), ST_MakePoint(0, 0)))))) AS made,
            CONCAT(ST_GeometryType(a), CAST(ST_Dimension(a) + ST_NRings(a) AS STRING),
              CAST(ST_IsClosed(a) AND NOT ST_IsEmpty(a) AS STRING),
              CAST(ST_Perimeter(a) + ST_XMax(a) + ST_Angle(ST_Point(0, d), ST_Point(0, 0), ST_Point(0, d))
                AS STRING)) AS read,
            CONCAT(ST_Relate(a, b), CAST(ST_Relate(a, b, 'T*T***T**') AND ST_Overlaps(a, b)
                AND ST_IsValid(a) AND ST_IsSimple(ST_Boundary(a)) AS STRING),
              CAST(ROUND(ST_Distance(a, ST_Point(0, d))
                + ST_LineLocatePoint(ST_ExteriorRing(a), ST_PointOnSurface(a))
                + ST_Area(ST_Difference(ST_Buffer(ST_Union(a, b), d, 'join=mitre'), a)), 3)
                AS STRING),
              ST_AsText(ST_Simplify(ST_ConvexHull(ST_SymDifference(a, b)), d)))
              AS related,
            CONCAT(ST_AsText(ST_ShortestLine(a, ST_Point(6, d))),
              ST_AsText(ST_ClosestPoint(a, ST_Project(ST_Point(d, 5), 2, 0))),
              CAST(ARRAY_LENGTH(ST_Dump(ST_Split(a, ST_MakeLine(ST_Point(d, -1), ST_Point(d, 5)))))
                AS STRING)) AS cut,
            CONCAT(ST_AsText(ST_LineSubstring(ST_GeomFromText('LINESTRING(0 0,4 0,4 4)'), 0.25, 0.75)),
              ST_AsText(ST_LineInterpolatePoints(ST_GeomFromText('LINESTRING(0 0,4 0)'), 0.5)),
              ST_AsText(ST_LineMerge(ST_GeomFromText('MULTILINESTRING((1 0,2 0),(0 0,1 0))'))),
              CAST(ROUND(ST_Area(ST_UnaryUnion(ST_Collect(a, b))), 3) AS STRING)) AS lines",
    )
    .await;
    let row: Vec<_> = batches[0]
        .columns()
        .iter()
        .map(|c| pass::values::literal(c, 0))
        .collect();
    assert_eq!(
        row.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
        [
            "'POLYGON((2 4,4 4,4 2,2 2,2 4))'",
            "'POINT(3 3)'",
            "'LINESTRING(1 0,0 1)'",
            "'POINT(2 0)'",
            "'20'",
            "'true'",
            "'POINT(4 2)'",
            "'POINT(0 4)'",
            "'7'",
            "'POLYGON((0 0,0 4,4 4,4 0,0 0))'",
            "'MULTIPOINT((0 0),(1 2))'",
            "'POLYGON((0 0,1 0,1 1,0 0))'",
            "'ST_Polygon3true20'",
            "'212101212true40.125POLYGON((4 0,6 2,6 6,2 6,0 4,0 0,4 0))'",
            "'LINESTRING(4 1,6 1)POINT(1 4)2'",
            "'LINESTRING(2 0,4 0,4 2)MULTIPOINT((2 0),(4 0))LINESTRING(0 0,1 0,2 0)28'",
        ]
    );
    // The geometry of a part of a geometry stays a geometry in the rows of the parts.
    let batches = baked_rows(
        "FROM UNNEST([ST_GeomFromText('MULTIPOINT((1 2),(3 4))')]) AS g
         |> CROSS JOIN UNNEST(ST_Dump(g)) AS part
         |> SELECT CONCAT(CAST(part.path[OFFSET(0)] AS STRING), ST_AsText(part.geom)) AS point
         |> ORDER BY point",
    )
    .await;
    let points: Vec<String> = (batches.iter())
        .flat_map(|batch| {
            (0..batch.num_rows()).map(|row| pass::values::literal(batch.column(0), row))
        })
        .collect();
    assert_eq!(points, ["'1POINT(1 2)'", "'2POINT(3 4)'"]);
}
