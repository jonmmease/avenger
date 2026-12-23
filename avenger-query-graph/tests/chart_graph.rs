//! A chart graph: live, baked, and read from its file, it returns the rows of the plans run uncut
//! for each state of the selections and each value of the variables that widgets set. A baked
//! graph holds the tables and the columns that its plans can read, and its file falls back to a
//! chart's first rows when the chart's plan does not travel.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use avenger_query_graph::{
    chart_graph::{ChartGraph, ChartSelection, ChartValue, ChartVariable, Encoded},
    proto::{self, ChartGraphFile},
    Inputs,
};
use avenger_selection::{Clause, Resolution, SelectionState};
use common::{context, exact, inputs, outcomes, plan, rows, store, uncut};
use datafusion::{
    common::ParamValues,
    logical_expr::LogicalPlan,
    prelude::{SessionConfig, SessionContext},
    scalar::ScalarValue,
};

/// The session of a baked graph: one partition, with `selected`.
fn baked_session() -> SessionContext {
    let config = SessionConfig::new().with_target_partitions(1);
    let mut ctx = SessionContext::new_with_config(config);
    avenger_selection_datafusion::register(&mut ctx).unwrap();
    ctx
}

/// The selection `name`, whose placeholder is its name, with the columns `fields` of its tools.
fn selection(name: &str, fields: Option<&[&str]>) -> ChartSelection {
    ChartSelection {
        name: name.to_string(),
        placeholder: name.to_string(),
        resolution: Resolution::Intersect,
        fields: fields.map(|fields| fields.iter().map(|field| field.to_string()).collect()),
    }
}

fn year() -> ParamValues {
    ParamValues::from(vec![("year", ScalarValue::from(2023_i64))])
}

/// The plans of charts, their live graph, the graph baked, and the baked graph's file.
struct Graphs {
    plans: Vec<LogicalPlan>,
    live: ChartGraph,
    baked: ChartGraph,
    encoded: Encoded,
}

impl Graphs {
    /// The graph that the file gives.
    fn decoded(&self) -> ChartGraph {
        ChartGraph::decode(&self.encoded.bytes, &baked_session().state()).unwrap()
    }
}

/// The graphs of the plans of `sqls`, for the selections `selections`.
async fn graphs(sqls: &[&str], selections: &[ChartSelection]) -> Graphs {
    let ctx = context();
    let mut plans = Vec::new();
    for sql in sqls {
        plans.push(plan(&ctx, sql).await);
    }
    graphs_of(&ctx, plans, selections, Vec::new(), Vec::new()).await
}

/// The graphs of `plans`, which `ctx` planned, for the selections `selections`, the variables
/// `variables`, and the values `values` that the document computes from them.
async fn graphs_of(
    ctx: &SessionContext,
    plans: Vec<LogicalPlan>,
    selections: &[ChartSelection],
    variables: Vec<ChartVariable>,
    values: Vec<ChartValue>,
) -> Graphs {
    let selections = selections.to_vec();
    let live = ChartGraph::new(
        &store(),
        &ctx.state(),
        plans.clone(),
        year(),
        selections,
        None,
    )
    .unwrap()
    .with_variables(variables, values)
    .unwrap();
    let baked = live.bake(&baked_session().state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    Graphs {
        plans,
        live,
        baked,
        encoded,
    }
}

/// The variable `name`, whose placeholder is its name, with the first value `value`.
fn variable(name: &str, value: ScalarValue) -> ChartVariable {
    ChartVariable {
        name: name.to_string(),
        placeholder: name.to_string(),
        value,
    }
}

/// The values of variables, by their names.
fn values(values: &[(&str, ScalarValue)]) -> BTreeMap<String, ScalarValue> {
    (values.iter())
        .map(|(name, value)| (name.to_string(), value.clone()))
        .collect()
}

/// The clauses of a brush of `delay` from `low` to `high`, by the name of the selection `name`.
fn brushed(name: &str, range: Option<(f64, f64)>) -> BTreeMap<String, Vec<Clause>> {
    let clauses = (range.into_iter())
        .map(|(low, high)| Clause::new("delay").condition(exact("delay", low, high)))
        .collect();
    BTreeMap::from([(name.to_string(), clauses)])
}

/// Checks the rows of each chart of `graph` for `clauses` against its plan run uncut.
async fn check(graph: &ChartGraph, plans: &[LogicalPlan], clauses: &BTreeMap<String, Vec<Clause>>) {
    let ctx = context();
    let states: Vec<(&str, SelectionState)> = (clauses.iter())
        .map(|(name, clauses)| {
            let state = SelectionState::new(Resolution::Intersect, clauses.clone());
            (name.as_str(), state)
        })
        .collect();
    let inputs = inputs(&[("year", ScalarValue::from(2023_i64))], &states);
    let outputs = graph.run(clauses, &BTreeMap::new(), None).await.unwrap();
    for (position, plan) in plans.iter().enumerate() {
        let expected = uncut(&ctx, plan, &inputs).await;
        assert!(!expected.is_empty());
        assert_eq!(rows(&outputs[position]), expected, "chart {position}");
    }
    let fallbacks = graph.fallbacks();
    assert!(fallbacks.is_empty(), "{fallbacks:?}");
}

const CHARTS: [&str; 4] = [
    "SELECT carrier, count(*) AS n FROM flights WHERE year = $year AND selected($brush) \
     GROUP BY carrier ORDER BY carrier",
    "SELECT carrier, avg(delay) AS d FROM flights WHERE selected($brush) GROUP BY carrier \
     ORDER BY carrier",
    "SELECT year, count(*) AS n FROM flights GROUP BY year ORDER BY year",
    "SELECT carrier, count(*) AS n FROM flights WHERE selected($brush) OR distance > 2000 \
     GROUP BY carrier ORDER BY carrier",
];

/// A graph returns the rows of each plan run uncut, for an empty brush, for a brush that moves,
/// and for a brush that the reader clears: the live graph, the graph baked, and the graph that
/// the baked graph's file gives. A chart that reads no selection travels without a plan.
#[tokio::test]
async fn a_graph_returns_the_rows_of_its_plans() {
    let graphs = graphs(&CHARTS, &[selection("brush", Some(&["delay"]))]).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    assert_eq!(file.datafusion, datafusion::DATAFUSION_VERSION);
    let resolution = file.selections[0].resolution();
    assert_eq!(resolution, proto::Resolution::Intersect);
    let with_plans: Vec<bool> = (file.charts.iter().map(|chart| chart.plan.is_some())).collect();
    assert_eq!(with_plans, [true, true, false, true]);
    assert_eq!(graphs.encoded.plans, 3);

    let decoded = graphs.decoded();
    assert!(!graphs.live.is_baked());
    assert!(graphs.baked.is_baked());
    assert!(decoded.is_baked());
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        assert_eq!(graph.reads(), BTreeSet::from(["brush".to_string()]));
        for range in [None, Some((0.0, 40.0)), Some((10.0, 60.0)), None] {
            check(graph, &graphs.plans, &brushed("brush", range)).await;
        }
    }
}

/// A front end can give each scan of a document a name of its own, as avenger-sql does for the
/// queries of one script. The scans of one table under two names are one table of a baked graph,
/// with the columns that the plans of both read, and each plan returns its rows.
#[tokio::test]
async fn the_scans_of_one_table_under_two_names_bake_one_table() {
    let ctx = context();
    let provider = ctx.table_provider("flights").await.unwrap();
    ctx.register_table("flights_2", provider).unwrap();
    let sqls = [
        "SELECT carrier, count(*) AS n FROM flights WHERE selected($brush) GROUP BY carrier \
         ORDER BY carrier",
        "SELECT year, avg(distance) AS d FROM flights_2 WHERE selected($brush) GROUP BY year \
         ORDER BY year",
    ];
    let mut plans = Vec::new();
    for sql in sqls {
        plans.push(plan(&ctx, sql).await);
    }
    let selections = [selection("brush", Some(&["delay"]))];
    let graphs = graphs_of(&ctx, plans, &selections, Vec::new(), Vec::new()).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    assert_eq!(file.tables.len(), 1);
    // The table holds the carrier, the year, the delay of the brush, and the distance.
    let table = &file.tables[0];
    let held: Vec<&str> = (table.result.as_ref().unwrap().columns.iter())
        .map(|column| table.names[*column as usize].as_str())
        .collect();
    assert_eq!(held, ["carrier", "year", "delay", "distance"]);
    let decoded = graphs.decoded();
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        for range in [None, Some((0.0, 40.0)), Some((10.0, 60.0))] {
            check(graph, &graphs.plans, &brushed("brush", range)).await;
        }
    }
    // A table of the same rows under another provider is another table.
    let other = common::flights();
    let table = datafusion::datasource::MemTable::try_new(other.schema(), vec![vec![other]]);
    ctx.register_table("copy", std::sync::Arc::new(table.unwrap()))
        .unwrap();
    let mut plans = vec![plan(&ctx, sqls[0]).await];
    plans.push(plan(&ctx, &sqls[1].replace("flights_2", "copy")).await);
    let graphs = graphs_of(&ctx, plans, &selections, Vec::new(), Vec::new()).await;
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    assert_eq!(file.tables.len(), 2);
}

/// A live graph has no file, since a file holds no source, and a baked graph bakes to itself.
#[tokio::test]
async fn a_graph_encodes_after_it_bakes() {
    let graphs = graphs(&CHARTS, &[selection("brush", Some(&["delay"]))]).await;
    let error = graphs.live.encode().await.unwrap_err().to_string();
    assert!(error.contains("encodes after it bakes"), "{error}");
    let again = (graphs.baked.bake(&baked_session().state()).await).unwrap();
    assert!(again.is_baked());
    let encoded = again.encode().await.unwrap();
    assert_eq!(encoded.plans, graphs.encoded.plans);
    assert_eq!(encoded.bytes.len(), graphs.encoded.bytes.len());
}

/// The first run of a baked graph is a hit for every chart, since its charts' rows for empty
/// selections are in its store: the graph that a bake gives, and the graph that a file gives.
#[tokio::test]
async fn the_first_run_of_a_baked_graph_computes_nothing() {
    let graphs = graphs(&CHARTS, &[selection("brush", Some(&["delay"]))]).await;
    for baked in [&graphs.baked, &graphs.decoded()] {
        let graph = baked.graph().unwrap();
        let states = BTreeMap::from([("brush".to_string(), SelectionState::default())]);
        let run = (graph.run(&Inputs {
            selections: states,
            ..Inputs::default()
        }))
        .await
        .unwrap();
        let tops: BTreeSet<&str> = (run.nodes.iter().zip(outcomes(&run)))
            .filter(|(node, _)| !node.top_of().is_empty())
            .map(|(_, outcome)| outcome)
            .collect();
        assert_eq!(tops, BTreeSet::from(["hit"]));
        assert!(outcomes(&run)
            .iter()
            .all(|outcome| ["hit", "not read"].contains(outcome)));
    }
}

/// A baked graph holds one table for each node that reads no selection and that a chart's plan
/// scans: the rows of the year, and the rows of the scan, which two charts share. A table holds
/// the columns that the plans read for any state and the columns of the brush's tools, or every
/// column when the tools' columns are unknown.
#[tokio::test]
async fn a_table_holds_the_columns_that_its_plans_can_read() {
    let columns = |encoded: &Encoded| -> Vec<usize> {
        let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
        let mut columns: Vec<usize> = (file.tables.iter())
            .map(|table| table.result.as_ref().unwrap().columns.len())
            .collect();
        columns.sort();
        columns
    };
    // The year's rows: `carrier` and the brush's `delay`. The scan: those, and `distance`, which
    // the fourth chart reads beside its brush.
    let known = graphs(&CHARTS, &[selection("brush", Some(&["delay"]))]).await;
    assert_eq!(columns(&known.encoded), [2, 3]);
    let unknown = graphs(&CHARTS, &[selection("brush", None)]).await;
    assert_eq!(columns(&unknown.encoded), [5, 5]);
}

/// A state that tests a column that a baked graph's tables do not hold fails with the column's
/// name, since the graph has no source to read it from.
#[tokio::test]
async fn a_state_tests_only_the_columns_that_the_tables_hold() {
    let graphs = graphs(&CHARTS, &[selection("brush", Some(&["delay"]))]).await;
    let clause = Clause::new("air").condition(exact("air_time", 0.0, 100.0));
    let clauses = BTreeMap::from([("brush".to_string(), vec![clause])]);
    for baked in [&graphs.baked, &graphs.decoded()] {
        let error = (baked.run(&clauses, &BTreeMap::new(), None).await)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("tests the column `air_time`, which the graph's tables do not hold"),
            "{error}"
        );
    }
}

/// The predicates of the tests of subqueries, each beside a brush in the filter of a count of
/// the flights of each carrier: the forms of a subquery that DataFusion's message of a plan does
/// not hold, `IN`, `EXISTS`, and a comparison with `ANY` or `ALL`, alone and negated, under an
/// `OR`, and in a `HAVING`, and the scalar subquery, which the message holds, alone and with a
/// reference to the query outside it.
const SUBQUERIES: [&str; 11] = [
    "WHERE selected($brush) OR carrier IN (SELECT code FROM carriers WHERE name > 'D')",
    "WHERE selected($brush) AND carrier IN (SELECT code FROM carriers WHERE name > 'D')",
    "WHERE selected($brush) AND carrier NOT IN (SELECT code FROM carriers WHERE name > 'D')",
    "WHERE selected($brush) AND EXISTS \
     (SELECT 1 FROM carriers WHERE code = flights.carrier AND name > 'D')",
    "WHERE selected($brush) AND NOT EXISTS \
     (SELECT 1 FROM carriers WHERE code = flights.carrier AND name > 'D')",
    "WHERE selected($brush) AND carrier = ANY (SELECT code FROM carriers WHERE name > 'D')",
    "WHERE selected($brush) AND delay <= ALL (SELECT delay FROM flights AS f WHERE f.delay > 30)",
    "WHERE selected($brush) AND delay < (SELECT avg(delay) FROM flights)",
    "WHERE selected($brush) AND delay < \
     (SELECT avg(delay) FROM flights AS f WHERE f.carrier = flights.carrier)",
    "WHERE selected($brush) GROUP BY carrier \
     HAVING carrier IN (SELECT code FROM carriers WHERE name > 'D')",
    "WHERE selected($brush) GROUP BY carrier \
     HAVING count(*) > (SELECT count(*) / 100 FROM flights)",
];

/// The chart of a predicate of [`SUBQUERIES`].
fn counted(predicate: &str) -> String {
    let group = match predicate.contains("GROUP BY") {
        true => "",
        false => " GROUP BY carrier",
    };
    format!("SELECT carrier, count(*) AS n FROM flights {predicate}{group} ORDER BY carrier")
}

/// A chart with a subquery beside its brush follows the brush in the live graph, in the baked
/// graph, and in the graph that the baked graph's file gives: the graph holds the subquery of a
/// filter as a join, which DataFusion's message of a plan holds. So does a chart whose subquery
/// reads the brush itself.
#[tokio::test]
async fn a_chart_with_a_subquery_beside_its_brush_follows_it_from_the_file() {
    let mut sqls: Vec<String> = SUBQUERIES
        .iter()
        .map(|predicate| counted(predicate))
        .collect();
    // A term of a filter that reads no brush is of the rows that the graph bakes. Under an `OR`
    // the subquery is in the term of the brush, so its join is in the plan that travels.
    for predicate in &SUBQUERIES[1..9] {
        sqls.push(counted(
            &predicate.replace("selected($brush) AND", "selected($brush) OR"),
        ));
    }
    sqls.push(
        "SELECT code, name FROM carriers \
         WHERE code IN (SELECT carrier FROM flights WHERE selected($brush) AND delay > 100) \
         ORDER BY code"
            .to_string(),
    );
    for sql in &sqls {
        let graphs = graphs(&[sql], &[selection("brush", Some(&["delay"]))]).await;
        assert_eq!(graphs.encoded.warnings, Vec::<String>::new(), "{sql}");
        let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
        assert!(file.charts[0].plan.is_some(), "{sql}");
        let decoded = graphs.decoded();
        for graph in [&graphs.live, &graphs.baked, &decoded] {
            for range in [None, Some((0.0, 40.0)), Some((90.0, 110.0)), None] {
                let clauses = brushed("brush", range);
                let expected = expected(&graphs.plans[0], &[], &clauses).await;
                let ran = graph.run(&clauses, &BTreeMap::new(), None).await.unwrap();
                assert_eq!(rows(&ran[0]), expected, "{sql} for {range:?}");
            }
        }
    }
}

/// The rows of `plan` run uncut for `clauses` and the values `params` of its parameters.
async fn expected(
    plan: &LogicalPlan,
    params: &[(&str, ScalarValue)],
    clauses: &BTreeMap<String, Vec<Clause>>,
) -> Vec<String> {
    let states: Vec<(&str, SelectionState)> = (clauses.iter())
        .map(|(name, clauses)| {
            let state = SelectionState::new(Resolution::Intersect, clauses.clone());
            (name.as_str(), state)
        })
        .collect();
    uncut(&context(), plan, &inputs(params, &states)).await
}

/// A chart with a subquery beside a read of a variable that a widget sets follows the variable
/// from the file: beside it under an `OR`, inside the subquery, and beside a brush too.
#[tokio::test]
async fn a_chart_with_a_subquery_beside_its_variable_follows_it_from_the_file() {
    let listed = "(SELECT code FROM carriers WHERE name > 'D')";
    let sqls = [
        counted(&format!("WHERE delay >= $least OR carrier IN {listed}")),
        counted(&format!(
            "WHERE delay >= $least AND selected($brush) AND carrier NOT IN {listed}"
        )),
        "SELECT code, name FROM carriers \
         WHERE code IN (SELECT carrier FROM flights WHERE delay >= $least AND distance > 2400) \
         ORDER BY code"
            .to_string(),
    ];
    let ctx = context();
    let mut plans = Vec::new();
    for sql in &sqls {
        plans.push(plan(&ctx, sql).await);
    }
    let variables = vec![variable("least", ScalarValue::from(0.0_f64))];
    let selections = [selection("brush", Some(&["delay"]))];
    let graphs = graphs_of(&ctx, plans, &selections, variables, Vec::new()).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    assert!(file.charts.iter().all(|chart| chart.plan.is_some()));
    let decoded = graphs.decoded();
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        for (least, range) in [(0.0, None), (60.0, None), (105.0, Some((0.0, 108.0)))] {
            let params = [("least", ScalarValue::from(least))];
            let clauses = brushed("brush", range);
            let ran = graph.run(&clauses, &values(&params), None).await.unwrap();
            for (position, plan) in graphs.plans.iter().enumerate() {
                let expected = expected(plan, &params, &clauses).await;
                let label = format!("chart {position} for least {least} and {range:?}");
                assert_eq!(rows(&ran[position]), expected, "{label}");
            }
        }
    }
}

/// A variable of the session, which DataFusion's message of a plan does not hold.
#[derive(Debug)]
struct Least;

impl datafusion::variable::VarProvider for Least {
    fn get_value(&self, _names: Vec<String>) -> datafusion::common::Result<ScalarValue> {
        Ok(ScalarValue::from(20.0_f64))
    }
    fn get_type(&self, _names: &[String]) -> Option<datafusion::arrow::datatypes::DataType> {
        Some(datafusion::arrow::datatypes::DataType::Float64)
    }
}

/// A chart whose plan does not travel, here for a variable of its session in one term of a
/// filter with its brush, keeps its first rows in the graph's file for every state, with a
/// warning that names its selection and the reason. A term of the filter that reads no brush
/// is of the rows that the graph bakes, so only a term with the brush travels as a plan.
#[tokio::test]
async fn a_chart_whose_plan_does_not_travel_keeps_its_first_rows() {
    let ctx = context();
    ctx.register_variable(
        datafusion::variable::VarType::UserDefined,
        std::sync::Arc::new(Least),
    );
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE selected($brush) OR delay >= @least GROUP BY carrier ORDER BY carrier";
    let plans = vec![plan(&ctx, sql).await];
    let selections = [selection("brush", Some(&["delay"]))];
    let graphs = graphs_of(&ctx, plans, &selections, Vec::new(), Vec::new()).await;
    let warnings = &graphs.encoded.warnings;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("the chart 0 reads $brush and does not follow it"),
        "{warnings:?}"
    );
    assert!(warnings[0].contains("Scalar Variable"), "{warnings:?}");
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    assert!(file.charts[0].plan.is_none());
    assert_eq!(graphs.encoded.plans, 0);
    assert!(file.tables.is_empty());

    let decoded = graphs.decoded();
    assert!(decoded.reads().is_empty());
    let empty = inputs(
        &[("year", ScalarValue::from(2023_i64))],
        &[("brush", SelectionState::default())],
    );
    let first = uncut(&ctx, &graphs.plans[0], &empty).await;
    for range in [None, Some((0.0, 40.0))] {
        let outputs = (decoded
            .run(&brushed("brush", range), &BTreeMap::new(), None)
            .await)
            .unwrap();
        assert_eq!(rows(&outputs[0]), first);
    }
}

/// A chart that reads two selections follows each, and a chart that calls a volatile function
/// runs at each run of a baked graph, since no store keeps its result.
#[tokio::test]
async fn a_graph_follows_two_selections_and_runs_a_volatile_chart() {
    let sqls = [
        "SELECT carrier, count(*) AS n FROM flights WHERE selected($brush) AND selected($pick) \
         GROUP BY carrier ORDER BY carrier",
        "SELECT carrier, count(*) AS n FROM flights WHERE selected($brush) AND random() >= 0 \
         GROUP BY carrier ORDER BY carrier",
    ];
    let selections = [
        selection("brush", Some(&["delay"])),
        selection("pick", Some(&["distance"])),
    ];
    let graphs = graphs(&sqls, &selections).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let decoded = graphs.decoded();
    let both = BTreeSet::from(["brush".to_string(), "pick".to_string()]);
    let far = Clause::new("distance").condition(exact("distance", 1000.0, 2500.0));
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        assert_eq!(graph.reads(), both);
        for (range, picked) in [
            (None, false),
            (Some((0.0, 40.0)), false),
            (Some((0.0, 40.0)), true),
        ] {
            let mut clauses = brushed("brush", range);
            let pick = picked.then(|| far.clone()).into_iter().collect();
            clauses.insert("pick".to_string(), pick);
            check(graph, &graphs.plans, &clauses).await;
        }
    }
}

/// A chart that counts the rows of a brushed subquery reads none of the subquery's columns, and
/// follows the brush.
#[tokio::test]
async fn a_chart_reads_only_the_rows_of_a_brushed_subquery() {
    let sql = "SELECT count(*) AS n FROM (SELECT * FROM flights WHERE selected($brush)) AS t \
               WHERE $year > 0";
    let graphs = graphs(&[sql], &[selection("brush", Some(&["delay"]))]).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let decoded = graphs.decoded();
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        for range in [None, Some((0.0, 40.0))] {
            check(graph, &graphs.plans, &brushed("brush", range)).await;
        }
    }
}

/// The charts of the tests of variables: a chart that filters by the variable `least` beside a
/// brush, a chart that filters by the value `far`, which the document computes from `least`, a
/// chart that keeps the carriers of at least `count` flights, and a chart that reads none of
/// them.
const VARIED: [&str; 4] = [
    "SELECT carrier, count(*) AS n FROM flights WHERE delay >= $least AND selected($brush) \
     GROUP BY carrier ORDER BY carrier",
    "SELECT carrier, count(*) AS n FROM flights WHERE distance >= $far GROUP BY carrier \
     ORDER BY carrier",
    "SELECT carrier, count(*) AS n FROM flights WHERE delay >= $least GROUP BY carrier \
     HAVING count(*) >= $count ORDER BY carrier",
    "SELECT year, count(*) AS n FROM flights GROUP BY year ORDER BY year",
];

/// The value `far` of the document of [`VARIED`], as its plan computes it from `least`.
fn far(least: f64) -> f64 {
    least * 20.0 + 500.0
}

/// The graphs of [`VARIED`], with the variables `least` and `count` and the value `far`.
async fn varied() -> Graphs {
    let ctx = context();
    let mut plans = Vec::new();
    for sql in VARIED {
        plans.push(plan(&ctx, sql).await);
    }
    let value = ChartValue {
        name: "far".to_string(),
        placeholder: "far".to_string(),
        plan: plan(&ctx, "SELECT CAST($least AS DOUBLE) * 20.0 + 500.0 AS far").await,
        schedule: None,
    };
    let variables = vec![
        variable("least", ScalarValue::from(0.0_f64)),
        variable("count", ScalarValue::from(5_i64)),
    ];
    let selections = [selection("brush", Some(&["delay"]))];
    graphs_of(&ctx, plans, &selections, variables, vec![value]).await
}

/// Checks the rows of each chart of `graph`, a graph of [`varied`], for `clauses` and the values
/// `least` and `count` of its variables against its plan run uncut.
async fn check_varied(
    graph: &ChartGraph,
    plans: &[LogicalPlan],
    clauses: &BTreeMap<String, Vec<Clause>>,
    least: f64,
    count: i64,
) {
    let ctx = context();
    let states: Vec<(&str, SelectionState)> = (clauses.iter())
        .map(|(name, clauses)| {
            let state = SelectionState::new(Resolution::Intersect, clauses.clone());
            (name.as_str(), state)
        })
        .collect();
    let params = [
        ("least", ScalarValue::from(least)),
        ("count", ScalarValue::from(count)),
        ("far", ScalarValue::from(far(least))),
    ];
    let inputs = inputs(&params, &states);
    let outputs = graph
        .run(clauses, &values(&params[..2]), None)
        .await
        .unwrap();
    for (position, plan) in plans.iter().enumerate() {
        let expected = uncut(&ctx, plan, &inputs).await;
        assert!(!expected.is_empty());
        let label = format!("chart {position} for least {least} and count {count}");
        assert_eq!(rows(&outputs[position]), expected, "{label}");
    }
    let fallbacks = graph.fallbacks();
    assert!(fallbacks.is_empty(), "{fallbacks:?}");
}

/// A graph returns the rows of each plan run uncut for each value of the variables that widgets
/// set: a variable in a filter, two variables in one plan, and a value that the document
/// computes from a variable, for a brush too. The live graph, the graph baked, and the graph that the
/// baked graph's file gives follow them. A chart that reads no variable travels without a plan,
/// and the value travels with its plan.
#[tokio::test]
async fn a_graph_follows_the_variables_of_its_widgets() {
    let graphs = varied().await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    let with_plans: Vec<bool> = (file.charts.iter().map(|chart| chart.plan.is_some())).collect();
    assert_eq!(with_plans, [true, true, true, false]);
    let names: Vec<&str> = (file.variables.iter().map(|v| v.name.as_str())).collect();
    assert_eq!(names, ["least", "count"]);
    assert_eq!(file.values.len(), 1);
    assert_eq!(file.values[0].name, "far");
    assert!(file.values[0].plan.is_some());

    let decoded = graphs.decoded();
    let both = BTreeSet::from(["count".to_string(), "least".to_string()]);
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        assert_eq!(graph.variable_reads(), both);
        assert_eq!(graph.reads(), BTreeSet::from(["brush".to_string()]));
        for (range, least, count) in [
            (None, 0.0, 5),
            (None, 40.0, 5),
            (Some((0.0, 100.0)), 40.0, 55),
            (Some((0.0, 100.0)), 70.0, 30),
            (None, 0.0, 5),
        ] {
            check_varied(graph, &graphs.plans, &brushed("brush", range), least, count).await;
        }
    }
}

/// The first run of a baked graph with variables is a hit for every chart and every value,
/// since its store holds them for the first values of the variables.
#[tokio::test]
async fn the_first_run_of_a_baked_graph_with_variables_computes_nothing() {
    let graphs = varied().await;
    let params = [
        ("least", ScalarValue::from(0.0_f64)),
        ("count", ScalarValue::from(5_i64)),
        ("far", ScalarValue::from(far(0.0))),
    ];
    let inputs = inputs(&params, &[("brush", SelectionState::default())]);
    for baked in [&graphs.baked, &graphs.decoded()] {
        let run = baked.graph().unwrap().run(&inputs).await.unwrap();
        let tops: BTreeSet<&str> = (run.nodes.iter().zip(outcomes(&run)))
            .filter(|(node, _)| !node.top_of().is_empty())
            .map(|(_, outcome)| outcome)
            .collect();
        assert_eq!(tops, BTreeSet::from(["hit"]));
    }
}

/// A value of another type than its variable is no value of a run: the variable keeps its first
/// value, and the run does not fail. A name that the graph does not hold is left out.
#[tokio::test]
async fn a_value_that_its_variable_rejects_leaves_the_first_value() {
    let graphs = varied().await;
    let decoded = graphs.decoded();
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        let first = graph
            .run(&BTreeMap::new(), &BTreeMap::new(), None)
            .await
            .unwrap();
        for wrong in [ScalarValue::from("forty"), ScalarValue::from(40_i64)] {
            let wrong = values(&[("least", wrong), ("other", ScalarValue::from(1_i64))]);
            let ran = graph.run(&BTreeMap::new(), &wrong, None).await.unwrap();
            for (position, first) in first.iter().enumerate() {
                assert_eq!(rows(&ran[position]), rows(first), "chart {position}");
            }
        }
        let moved = values(&[("least", ScalarValue::from(40.0_f64))]);
        let ran = graph.run(&BTreeMap::new(), &moved, None).await.unwrap();
        assert_ne!(rows(&ran[0]), rows(&first[0]));
    }
}

/// A baked graph's tables hold the columns that a plan reads for any value of a variable, also
/// when the optimizer would fold the plan on the variable's first value: with `all` true, the
/// filter of the chart selects every row and reads no column, and with `all` false it reads
/// `delay`.
#[tokio::test]
async fn a_table_holds_the_columns_that_another_value_of_a_variable_reads() {
    let ctx = context();
    let sql =
        "SELECT carrier, count(*) AS n FROM flights WHERE CAST($all AS BOOLEAN) OR delay > 50 \
               GROUP BY carrier ORDER BY carrier";
    let plans = vec![plan(&ctx, sql).await];
    let variables = vec![variable("all", ScalarValue::from(true))];
    let graphs = graphs_of(&ctx, plans, &[], variables, Vec::new()).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let decoded = graphs.decoded();
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        for all in [true, false, true] {
            let params = [("all", ScalarValue::from(all))];
            let ran = graph
                .run(&BTreeMap::new(), &values(&params), None)
                .await
                .unwrap();
            let expected = uncut(&ctx, &graphs.plans[0], &inputs(&params, &[])).await;
            assert_eq!(rows(&ran[0]), expected, "all {all}");
        }
    }
}

/// A limit and an offset by variables follow the variables in a live graph, in a baked graph,
/// and in the graph that the baked graph's file gives. DataFusion's message of a limit holds two
/// numbers, so the codec of the plan writes such a limit as a node of its own.
#[tokio::test]
async fn a_limit_and_an_offset_by_variables_follow_from_the_file() {
    let ctx = context();
    let order = "ORDER BY delay, distance, carrier";
    let sqls = [
        format!("SELECT carrier, delay, distance FROM flights {order} LIMIT $count"),
        format!("SELECT carrier, delay, distance FROM flights {order} LIMIT $count OFFSET $skip"),
        format!("SELECT carrier, delay, distance FROM flights {order} LIMIT 4 OFFSET $skip"),
    ];
    let mut plans = Vec::new();
    for sql in &sqls {
        plans.push(plan(&ctx, sql).await);
    }
    let variables = vec![
        variable("count", ScalarValue::from(5_i64)),
        variable("skip", ScalarValue::from(0_i64)),
    ];
    let graphs = graphs_of(&ctx, plans, &[], variables, Vec::new()).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    assert!(file.charts.iter().all(|chart| chart.plan.is_some()));
    let decoded = graphs.decoded();
    let both = BTreeSet::from(["count".to_string(), "skip".to_string()]);
    assert_eq!(decoded.variable_reads(), both);
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        for (count, skip) in [(5_i64, 0_i64), (2, 0), (9, 3), (5, 0)] {
            let params = [
                ("count", ScalarValue::from(count)),
                ("skip", ScalarValue::from(skip)),
            ];
            let ran = graph
                .run(&BTreeMap::new(), &values(&params), None)
                .await
                .unwrap();
            for (position, plan) in graphs.plans.iter().enumerate() {
                let expected = uncut(&ctx, plan, &inputs(&params, &[])).await;
                assert!(!expected.is_empty());
                let label = format!("chart {position} for count {count} and skip {skip}");
                assert_eq!(rows(&ran[position]), expected, "{label}");
            }
        }
    }
}

/// A plan that reads a table only for its rows, beside a variable: the count of the flights
/// times a variable reads no column. The baked graph holds the first column of the table, as a
/// run keeps one for a reader of rows, and the graph follows the variable from its file.
#[tokio::test]
async fn a_plan_that_reads_only_the_rows_of_a_table_follows_its_variable() {
    let ctx = context();
    let sqls = [
        "SELECT count(*) * $count AS n FROM flights",
        // Beside a reader of a column of the same table, in one plan.
        "SELECT c.n * $count AS n, d.far FROM (SELECT count(*) AS n FROM flights) AS c \
         CROSS JOIN (SELECT max(distance) AS far FROM flights) AS d",
    ];
    let mut plans = Vec::new();
    for sql in sqls {
        plans.push(plan(&ctx, sql).await);
    }
    let variables = vec![variable("count", ScalarValue::from(5_i64))];
    let graphs = graphs_of(&ctx, plans, &[], variables, Vec::new()).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let decoded = graphs.decoded();
    for graph in [&graphs.live, &graphs.baked, &decoded] {
        for count in [5_i64, 2, 9] {
            let params = [("count", ScalarValue::from(count))];
            let ran = graph
                .run(&BTreeMap::new(), &values(&params), None)
                .await
                .unwrap();
            for (position, plan) in graphs.plans.iter().enumerate() {
                let expected = uncut(&ctx, plan, &inputs(&params, &[])).await;
                assert_eq!(
                    rows(&ran[position]),
                    expected,
                    "chart {position} for {count}"
                );
            }
        }
    }
}

/// A recursive query of DataFusion whose term scans a source and reads a variable: the graph
/// cuts the scan of the source and leaves the scan of the work table in the recursion, and it
/// follows the variable live, baked, and from its file.
#[tokio::test]
async fn a_recursive_query_whose_term_scans_a_source_follows_its_variable() {
    let ctx = context();
    let sql = "WITH RECURSIVE w(n, c) AS (SELECT 0 AS n, CAST(0 AS BIGINT) AS c UNION ALL \
               SELECT w.n + 1, f.c FROM w CROSS JOIN \
               (SELECT count(*) AS c FROM flights WHERE delay >= $least) AS f WHERE w.n < 2) \
               SELECT n, c FROM w ORDER BY n";
    let plans = vec![plan(&ctx, sql).await];
    let variables = vec![variable("least", ScalarValue::from(0.0_f64))];
    let graphs = graphs_of(&ctx, plans, &[], variables, Vec::new()).await;
    assert_eq!(graphs.encoded.warnings, Vec::<String>::new());
    let file = ChartGraphFile::from_bytes(&graphs.encoded.bytes).unwrap();
    assert!(file.charts[0].plan.is_some());
    let decoded = graphs.decoded();
    for (kind, graph) in [
        ("live", &graphs.live),
        ("baked", &graphs.baked),
        ("file", &decoded),
    ] {
        for least in [0.0, 40.0, 0.0] {
            let params = [("least", ScalarValue::from(least))];
            let expected = uncut(&ctx, &graphs.plans[0], &inputs(&params, &[])).await;
            let ran = graph
                .run(&BTreeMap::new(), &values(&params), None)
                .await
                .unwrap();
            assert_eq!(rows(&ran[0]), expected, "{kind} for {least}");
        }
        assert!(graph.fallbacks().is_empty(), "{kind}");
    }
}

/// The first run after a tick takes the values that the tick computed, so a value without a
/// schedule that calls a volatile function runs once in the frame. A run without a tick computes
/// it again, and so does the run after a tick with other values of the variables, other clauses
/// of a selection, or a change of a source.
#[tokio::test]
async fn the_run_after_a_tick_takes_the_values_of_the_tick() {
    use std::sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    };

    use avenger_query_graph::chart_graph::{ChartSchedule, Period};
    use datafusion::{
        arrow::datatypes::DataType,
        logical_expr::{create_udf, ColumnarValue, Volatility},
    };

    /// What happens between the tick of a step and its run.
    enum Between {
        /// No tick: the run alone.
        NoTick,
        Nothing,
        Variable,
        Brush,
        Source,
    }

    let ctx = context();
    let calls = Arc::new(AtomicI64::new(0));
    let counter = calls.clone();
    ctx.register_udf(create_udf(
        "calls",
        Vec::new(),
        DataType::Int64,
        Volatility::Volatile,
        Arc::new(move |_| {
            let call = counter.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(ColumnarValue::Scalar(ScalarValue::from(call)))
        }),
    ));
    let chart = plan(
        &ctx,
        "SELECT count(*) + $c + $w AS n FROM flights WHERE selected($brush)",
    )
    .await;
    let beat = ChartValue {
        name: "beat".to_string(),
        placeholder: "beat".to_string(),
        plan: plan(&ctx, "SELECT $beat + 1 AS beat").await,
        schedule: Some(ChartSchedule {
            statement: 0,
            period: Period::Frame,
            enabled: None,
            immediate: false,
            first: ScalarValue::from(0_i64),
            events: false,
            previous: None,
            new_events: None,
            skip_initial_if_empty: false,
        }),
    };
    let c = ChartValue {
        name: "c".to_string(),
        placeholder: "c".to_string(),
        plan: plan(&ctx, "SELECT calls() AS c").await,
        schedule: None,
    };
    let store = store();
    let none = ParamValues::List(Vec::new());
    let selections = vec![selection("brush", Some(&["delay"]))];
    let graph = ChartGraph::new(
        &store,
        &ctx.state(),
        vec![chart.clone()],
        none,
        selections,
        None,
    )
    .unwrap()
    .with_variables(vec![variable("w", ScalarValue::from(0_i64))], vec![beat, c])
    .unwrap();
    assert!(graph.current_values().is_none());
    use avenger_query_graph::chart_graph::InspectionBinding::Parameter;
    let graph = graph.with_inspection(
        ["w", "beat", "c"]
            .into_iter()
            .map(|name| (name.into(), Parameter(name.into())))
            .collect(),
    );
    let steps = [
        // The first run is the start of the graph, which is its first tick.
        (Between::NoTick, 1, 0_i64, None),
        (Between::NoTick, 2, 0, None),
        (Between::Nothing, 3, 0, None),
        (Between::Variable, 5, 7, None),
        (Between::Brush, 7, 7, Some((0.0, 40.0))),
        (Between::Source, 9, 7, Some((0.0, 40.0))),
        (Between::NoTick, 10, 7, Some((0.0, 40.0))),
    ];
    let (mut clauses, mut widgets) = (brushed("brush", None), values(&[]));
    for (frame, (between, count, w, brush)) in (1_u64..).zip(steps) {
        let at = std::time::Duration::from_millis(16 * frame);
        if !matches!(between, Between::NoTick) {
            assert!(graph.tick(at, &clauses, &widgets).await.unwrap());
        }
        match between {
            Between::Variable => widgets = values(&[("w", ScalarValue::from(w))]),
            Between::Brush => clauses = brushed("brush", brush),
            Between::Source => store.table_changed("flights"),
            Between::NoTick | Between::Nothing => {}
        }
        let ran = graph.run(&clauses, &widgets, None).await.unwrap();
        let current = graph.current_values().unwrap();
        assert_eq!(current["w"], ScalarValue::from(w));
        assert_eq!(current["c"], ScalarValue::from(count));
        assert_eq!(current["beat"], graph.scheduled_values()["beat"]);
        assert_eq!(calls.load(Ordering::SeqCst), count, "frame {frame}");
        let state = SelectionState::new(Resolution::Intersect, clauses["brush"].clone());
        let params = [("c", ScalarValue::from(count)), ("w", ScalarValue::from(w))];
        let expected = uncut(&ctx, &chart, &inputs(&params, &[("brush", state)])).await;
        assert_eq!(rows(&ran[0]), expected, "frame {frame}");
    }
    assert!(graph.fallbacks().is_empty());
}
