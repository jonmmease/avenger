//! The `WHERE` modifier of aggregates, where the examples and the lifting tests do not reach: its
//! values as GoogleSQL computes them, with `OVER`, `HAVING MAX`, `COUNTIF`, the clauses of
//! `ARRAY_AGG` and `STRING_AGG`, and the measures of `MATCH_RECOGNIZE`, its errors, a selection
//! as its condition, a composition, and a mark of a baked plan.

use crate::pass;

use std::sync::Arc;

use avenger_chart::{charts_from_arrow, Chart, Decode};
use avenger_chart_datafusion::codec::{Hosts, PlanCodec};
use avenger_selection::{Clause, Condition, Resolution, SelectionState};
use avenger_sql::{
    analysis::Overrides,
    bake::{bake_plan, baked_session},
};
use datafusion::{
    arrow::{array::StringArray, util::pretty::pretty_format_batches},
    catalog::TableProvider,
    common::tree_node::TreeNodeRecursion,
    dataframe::DataFrame,
    datasource::source_as_provider,
    logical_expr::LogicalPlan,
};

/// The rows of `text` as lines of cells, in their order.
async fn lines(text: &str) -> Vec<String> {
    let table = pass::table_text(text).await;
    (table.lines().filter(|line| !line.starts_with('+')))
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            cells.join(" ")
        })
        .collect()
}

#[tokio::test]
async fn aggregates_read_the_rows_that_the_condition_selects() {
    let text = "FROM UNNEST([1, 2, 2, 3, NULL]) AS x
|> AGGREGATE SUM(x WHERE x > 1) AS s, COUNT(* WHERE x > 1) AS c,
     COUNT(DISTINCT x WHERE x > 1) AS d, SUM(x WHERE NULL) AS none, COUNT(* WHERE FALSE) AS zero";
    assert_eq!(lines(text).await, ["s c d none zero", "7 3 2  0"]);
    let text = "FROM UNNEST([1.0, 2.0, 4.0]) AS x
|> AGGREGATE PERCENTILE_CONT(x, 0.5 WHERE x > 1) AS p, PERCENTILE_CONT(x, 0.5 WHERE FALSE) AS e,
     PERCENTILE_DISC(x, 0.5 WHERE x > 1) AS d";
    assert_eq!(lines(text).await, ["p e d", "3.0  2.0"]);
    // `HAVING MAX` finds the greatest value of the selected rows, and `COUNTIF` counts the rows
    // of its condition among them.
    let text = "FROM UNNEST([1, 2, 3]) AS x
|> AGGREGATE ANY_VALUE(x WHERE x < 3 HAVING MAX x) AS v, COUNTIF(x > 1 WHERE x < 3) AS c";
    assert_eq!(lines(text).await, ["v c", "2 1"]);
    let text = "FROM UNNEST(['a', 'b', 'c']) AS s
|> AGGREGATE STRING_AGG(s, ',' WHERE s != 'b' ORDER BY s) AS v,
     ARRAY_AGG(s WHERE s != 'b' ORDER BY s DESC LIMIT 1) AS a,
     STRING_AGG(s, ',' WHERE s != 'c' ORDER BY s DESC LIMIT 1) AS l";
    assert_eq!(lines(text).await, ["v a l", "a,c [c] b"]);
}

#[tokio::test]
async fn windows_read_the_rows_of_their_frames_that_the_condition_selects() {
    let text = "FROM UNNEST([1, 2, 3]) AS x
|> EXTEND SUM(x WHERE x > 1) OVER (ORDER BY x) AS s |> ORDER BY x";
    assert_eq!(lines(text).await, ["x s", "1 ", "2 2", "3 5"]);
    let text = "FROM UNNEST([1, 2, 3, 4]) AS x
|> EXTEND SUM(x WHERE x != 2) OVER (ORDER BY x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS s
|> ORDER BY x";
    assert_eq!(lines(text).await, ["x s", "1 1", "2 1", "3 3", "4 7"]);
    let text = "FROM UNNEST([1, 2, 2, 3]) AS x
|> EXTEND COUNT(DISTINCT x WHERE x > 1) OVER () AS c |> ORDER BY x |> LIMIT 1";
    assert_eq!(lines(text).await, ["x c", "1 2"]);
    let text = "FROM UNNEST([1.0, 2.0, 4.0]) AS x
|> EXTEND PERCENTILE_CONT(x, 0.5 WHERE x > 1) OVER () AS p,
     PERCENTILE_DISC(x, 0.5 WHERE x > 1) OVER () AS d |> ORDER BY x |> LIMIT 1";
    assert_eq!(lines(text).await, ["x p d", "1.0 3.0 2.0"]);
}

#[tokio::test]
async fn measures_select_rows_of_the_range_that_their_arguments_choose() {
    // The arguments of an aggregate choose its range, the rows of a pattern variable or of the
    // match, and the condition selects rows of the range by their own columns and markers.
    let text = "FROM UNNEST([1, 2, 3, 4, 5]) AS x
|> MATCH_RECOGNIZE(
  ORDER BY x
  MEASURES SUM(x WHERE x > 2) AS s, ARRAY_AGG(b.x WHERE x < 5) AS bs, SUM(a.x WHERE x > 2) AS ax,
    COUNT(* WHERE x > 1) AS c, SUM(x WHERE MATCH_NUMBER() = 1) AS m,
    SUM(x WHERE CLASSIFIER() = 'b') AS k, SUM(x WHERE MATCH_ROW_NUMBER() > 3) AS r,
    ANY_VALUE(b.x WHERE x < 5 HAVING MIN b.x) AS h, COUNTIF(a.x > 1 WHERE x < 3) AS ci,
    MIN_BY(b.x,b.x WHERE x < 5) AS first_b, MAX_BY(a.x,a.x) AS last_a
  PATTERN (a+ b+)
  DEFINE a AS x < 4, b AS TRUE
)";
    assert_eq!(
        lines(text).await,
        [
            "s bs ax c m k r h ci first_b last_a",
            "12 [4] 3 4 15 9 9 4 1 4 3"
        ]
    );
}

#[test]
fn errors_follow_googlesql() {
    #[rustfmt::skip]
    let cases = [
        ("FROM t |> AGGREGATE SUM(x WHERE SUM(x) > 1) AS s", "Aggregate function SUM not allowed in WHERE modifier", "SUM(x)"),
        ("FROM t |> AGGREGATE SUM(x WHERE x) AS s", "WHERE modifier should return type BOOL, but returns INT64", "x"),
        ("FROM t |> EXTEND ABS(x WHERE x > 1) AS s", "WHERE in arguments is not supported on scalar functions", "WHERE x > 1"),
        ("FROM t |> EXTEND LAG(x WHERE x > 1) OVER (ORDER BY x) AS s", "WHERE modifier is not supported for non-aggregate function calls", "WHERE x > 1"),
        ("FROM t |> EXTEND stack(x WHERE x > 1) OVER (ORDER BY x) AS s", "WHERE modifier is not supported for non-aggregate function calls", "WHERE x > 1"),
        ("FROM t |> SELECT * |> PIVOT(SUM(x WHERE x > 1) AS v FOR s IN ('a'))", "PIVOT expression cannot use aggregate filtering WHERE clause", "WHERE x > 1"),
        ("CREATE FUNCTION f(v INT64) AS (v); FROM t |> EXTEND f(x WHERE x > 1) AS s", "WHERE in arguments is not supported on scalar functions", "WHERE x > 1"),
        ("CREATE AGGREGATE FUNCTION g(v INT64) AS (SUM(v)); FROM t |> AGGREGATE g(x WHERE x > 1) AS s", "Aggregate function g is a SQL function, so it takes no WHERE modifier", "WHERE x > 1"),
        // GoogleSQL inlines no other clause of an aggregate's arguments into a SQL function.
        ("CREATE AGGREGATE FUNCTION g(v INT64) AS (SUM(v)); FROM t |> AGGREGATE g(DISTINCT x) AS s", "Aggregate function g is a SQL function, so it takes no DISTINCT", "DISTINCT"),
        ("CREATE AGGREGATE FUNCTION g(v INT64) AS (SUM(v)); FROM t |> AGGREGATE g(x IGNORE NULLS) AS s", "Aggregate function g is a SQL function, so it takes no IGNORE NULLS or RESPECT NULLS", "IGNORE NULLS"),
        ("CREATE AGGREGATE FUNCTION g(v INT64) AS (SUM(v)); FROM t |> AGGREGATE g(x ORDER BY x) AS s", "Aggregate function g is a SQL function, so it takes no ORDER BY in its arguments", "ORDER BY x"),
        ("CREATE AGGREGATE FUNCTION g(v INT64) AS (SUM(v)); FROM t |> AGGREGATE g(x HAVING MAX x) AS s", "Aggregate function g is a SQL function, so it takes no HAVING MAX or HAVING MIN", "HAVING MAX x"),
        ("CREATE AGGREGATE FUNCTION g(v INT64) AS (SUM(v)); FROM t |> AGGREGATE g(x LIMIT 1) AS s", "Aggregate function g is a SQL function, so it takes no LIMIT in its arguments", "LIMIT 1"),
        ("CREATE FUNCTION f(v INT64) AS (v); FROM t |> EXTEND f(DISTINCT x) AS s", "Function f is a SQL function, so it takes no DISTINCT", "DISTINCT"),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(text);
        assert_eq!(
            errors,
            vec![(message.to_string(), at.to_string())],
            "{text}"
        );
    }
    // A pattern variable chooses the range of an aggregate in its arguments only, and `selected`
    // takes no clause.
    #[rustfmt::skip]
    let cases = [
        ("FROM t |> MATCH_RECOGNIZE(ORDER BY x MEASURES COUNT(* WHERE a.x > 1) AS c PATTERN (a+) DEFINE a AS TRUE)", "Pattern variable a cannot qualify a column of a WHERE modifier", "a.x"),
        ("DECLARE b SELECTION; FROM t |> WHERE selected(b WHERE x > 1)", "selected takes its selection and named arguments, and no other clause", "selected(b WHERE x > 1)"),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(text);
        assert_eq!(
            errors,
            vec![(message.to_string(), at.to_string())],
            "{text}"
        );
    }
    // GoogleSQL names the analytic function of its condition with no name.
    let errors = pass::errors("FROM t |> AGGREGATE SUM(x WHERE ROW_NUMBER() OVER () > 1) AS s");
    assert_eq!(
        errors[0].0,
        "Analytic function ROW_NUMBER not allowed in WHERE modifier"
    );
}

/// The batches of the last query of `text`, with the Adelie penguins in the selection `brush`.
async fn with_adelie_brush(text: &str) -> Vec<datafusion::arrow::record_batch::RecordBatch> {
    let session = pass::session();
    let mut query = pass::analysis(text)
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await
        .unwrap();
    query
        .selections
        .insert("brush".to_string(), species_brush("Adelie"));
    query
        .dataframe(&session)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap()
}

fn species_brush(species: &str) -> SelectionState {
    let condition = Condition::values("species", None, Arc::new(StringArray::from(vec![species])));
    SelectionState::new(
        Resolution::Global,
        vec![Clause::new("scatter").condition(condition)],
    )
}

/// The charts of the column `chart` of `batches`.
fn charts_of(batches: &[datafusion::arrow::record_batch::RecordBatch]) -> Vec<Chart> {
    (batches.iter())
        .flat_map(|batch| {
            let column = batch.column_by_name("chart").expect("a chart column");
            charts_from_arrow(column, Decode::Auto).unwrap()
        })
        .map(Option::unwrap)
        .collect()
}

/// The rows of the tables of `chart`, sorted, since the rows of a group's chart come in no fixed
/// order.
fn sorted_rows(chart: &Chart) -> Vec<String> {
    let text = pretty_format_batches(chart.tables()).unwrap().to_string();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    lines.sort();
    lines
}

#[tokio::test]
async fn a_selection_with_rows_selects_the_rows_of_an_aggregate_and_of_a_mark() {
    let text = "DECLARE brush SELECTION;
FROM penguins |> AGGREGATE COUNT(* WHERE brush) AS adelie, COUNT(* WHERE NOT brush) AS others";
    let batches = with_adelie_brush(text).await;
    let table = pretty_format_batches(&batches).unwrap().to_string();
    assert!(table.contains("| 152    | 192    |"), "{table}");
    // A mark reads the rows of the selection, as after a pipe WHERE.
    let tables = |text: &'static str| async move {
        sorted_rows(&charts_of(&with_adelie_brush(text).await)[0])
    };
    let found = tables(
        "DECLARE brush SELECTION;
FROM penguins |> AGGREGATE mark_bar(x => island, y => COUNT(*) WHERE brush) AS chart",
    )
    .await;
    let expected = tables(
        "DECLARE brush SELECTION;
FROM penguins |> WHERE brush |> AGGREGATE mark_bar(x => island, y => COUNT(*)) AS chart",
    )
    .await;
    assert_eq!(found, expected);
    let all = tables(
        "DECLARE brush SELECTION;
FROM penguins |> AGGREGATE mark_bar(x => island, y => COUNT(*)) AS chart",
    )
    .await;
    assert_ne!(found, all);
}

#[tokio::test]
async fn a_selection_is_a_condition_of_marks_and_compositions_read_their_rows() {
    // An empty selection selects every row, in a mark without statistics and in one with them.
    for (filtered, all) in [
        (
            "mark_symbol(x => bill_length_mm, y => body_mass_g WHERE brush)",
            "mark_symbol(x => bill_length_mm, y => body_mass_g)",
        ),
        (
            "mark_bar(x => species, y => COUNT(*) WHERE brush)",
            "mark_bar(x => species, y => COUNT(*))",
        ),
    ] {
        let query = |mark: &str| {
            format!("DECLARE brush SELECTION; FROM penguins |> AGGREGATE {mark} AS chart")
        };
        let found = pass::charts(&query(filtered)).await;
        let expected = pass::charts(&query(all)).await;
        assert_eq!(
            sorted_rows(&found[0]),
            sorted_rows(&expected[0]),
            "{filtered}"
        );
    }
    // A composition composes the charts of the rows that its condition selects.
    let charts = "FROM penguins
|> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart GROUP BY island";
    let found = pass::charts(&format!(
        "{charts} |> AGGREGATE facet_wrap(chart, island WHERE island != 'Dream') AS chart"
    ))
    .await;
    let expected = pass::charts(&format!(
        "{charts} |> WHERE island != 'Dream' |> AGGREGATE facet_wrap(chart, island) AS chart"
    ))
    .await;
    assert_eq!(sorted_rows(&found[0]), sorted_rows(&expected[0]));
}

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

#[tokio::test]
async fn a_mark_with_a_condition_travels_and_runs_in_a_baked_session() {
    let text = "FROM penguins
|> AGGREGATE mark_bar(x => sex, y => COUNT(*) WHERE species = 'Gentoo') AS chart GROUP BY island
|> ORDER BY island";
    let session = pass::session();
    let analysis = pass::analysis(text);
    let query = (analysis.planned_query(&Default::default(), &session, &Overrides::new()))
        .await
        .unwrap();
    let expected = (query.dataframe(&session).await.unwrap().collect())
        .await
        .unwrap();
    let sent = bake_plan(query.plan.clone(), &Default::default(), &session.state()).unwrap();
    let tables = tables(&sent);
    let hosts = Hosts::of(session.state().config());
    let bytes = PlanCodec::new(hosts, tables.clone()).encode(&sent).unwrap();
    let runner = baked_session().unwrap();
    let hosts = Hosts::of(runner.state().config());
    let decoded = PlanCodec::new(hosts, tables)
        .decode(&bytes, &runner.task_ctx())
        .unwrap();
    // DataFusion's type coercion builds the inputs of the branch's union without the functional
    // dependencies that the decoder computes for them, which their display leaves out.
    assert_eq!(
        decoded.display_indent_schema().to_string(),
        sent.display_indent_schema().to_string()
    );
    let ran = DataFrame::new(runner.state(), decoded)
        .collect()
        .await
        .unwrap();
    let rows = |batches: &[datafusion::arrow::record_batch::RecordBatch]| {
        charts_of(batches)
            .iter()
            .map(sorted_rows)
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(&ran), rows(&expected));
}

#[tokio::test]
async fn by_only_considers_rows_in_the_selection() {
    let text = "DECLARE brush SELECTION;
        FROM penguins |> AGGREGATE MAX_BY(species, species WHERE brush) AS picked";
    let session = pass::session();
    let mut query = pass::analysis(text)
        .planned_query(&Default::default(), &session, &Overrides::new())
        .await
        .unwrap();
    for species in ["Adelie", "Gentoo", "Chinstrap"] {
        query
            .selections
            .insert("brush".into(), species_brush(species));
        let selected = query
            .dataframe(&session)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(
            pass::values::literal(selected[0].column(0), 0),
            format!("'{species}'")
        );
    }
}

#[test]
fn channel_restyle_rejects_selection_inside_arm_or_aggregate_arg() {
    let nested_in_arm = pass::errors(
        "DECLARE brush SELECTION;
         FROM penguins |> AGGREGATE mark_bar(
           x => species,
           y => CASE WHEN brush THEN COUNT(* WHERE brush) ELSE COUNT(*) END
         ) AS chart",
    );
    assert!(
        nested_in_arm.iter().any(|(msg, _)| msg.contains(
            "the values of a restyle are values of the channel, which read no selection"
        )),
        "{nested_in_arm:?}"
    );

    let in_agg_arg = pass::errors(
        "DECLARE brush SELECTION;
         FROM penguins |> AGGREGATE mark_bar(
           x => species,
           y => SUM(CASE WHEN brush THEN 1 ELSE 0 END)
         ) AS chart",
    );
    assert!(
        in_agg_arg.iter().any(|(msg, _)| msg
            .contains("a channel reads a selection through a CASE WHEN or an IF of selections")),
        "{in_agg_arg:?}"
    );
}
