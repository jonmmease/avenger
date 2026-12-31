//! `GROUP ROWS` in the items of a pipe `AGGREGATE`: the results of its subqueries against those of
//! GoogleSQL's `execute_query` over the same rows, and its errors, each at its place.
//!
//! The rows of `sales` are `(sp, isl, m)`: `('A', 'x', 1)`, `('A', 'y', 2)`, `('B', 'x', 5)`, and
//! `('B', 'y', 3)`. Those of `t` are `(x, s)`: `(1, 'a')`, `(2, 'b')`, and `(3, NULL)`.

use crate::pass;

use avenger_chart::proto;

/// The lines of a table of rows, without its borders, each with its cells trimmed and joined by a
/// space, sorted. A `NULL` is an empty cell.
fn sorted<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut lines: Vec<String> = (lines.filter(|line| !line.starts_with('+')))
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            cells.join(" ")
        })
        .collect();
    lines.sort();
    lines
}

/// The rows of `text`, sorted, beside the header and the rows `want`, each a line of cells joined
/// by a space.
async fn check(text: &str, want: &[&str]) {
    let mut want: Vec<String> = want.iter().map(|line| line.to_string()).collect();
    want.sort();
    let rows = pass::rows(text).await;
    assert_eq!(sorted(rows.iter().map(String::as_str)), want, "{text}");
}

/// The one error of `text`: its message, and the text at it.
fn error(text: &str) -> (String, String) {
    let errors = pass::errors(text);
    assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    errors.into_iter().next().unwrap()
}

#[tokio::test]
async fn subqueries_over_the_rows_of_each_group_give_the_rows_of_googlesql() {
    for (text, want) in [
        // A value, an array in the subquery's order, and whether any row passes, beside an
        // aggregate.
        (
            "FROM sales |> AGGREGATE COUNT(*) AS c, (FROM GROUP ROWS |> AGGREGATE SUM(m)) AS s, \
             ARRAY(FROM GROUP ROWS |> SELECT m |> ORDER BY m DESC) AS a, \
             EXISTS(FROM GROUP ROWS |> WHERE m > 4) AS e GROUP BY sp",
            vec!["sp c s a e", "A 2 3 [2, 1] false", "B 2 8 [5, 3] true"],
        ),
        // The group of the key NULL.
        (
            "FROM t |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE MAX(x)) AS mx GROUP BY s",
            vec!["s mx", " 3", "a 1", "b 2"],
        ),
        // Without GROUP BY, the rows of the input are one group.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n, \
             (FROM GROUP ROWS |> AGGREGATE MIN(m)) AS mn",
            vec!["n mn", "4 1"],
        ),
        // Two keys.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE SUM(m)) AS n GROUP BY sp, isl",
            vec!["sp isl n", "A x 1", "A y 2", "B x 5", "B y 3"],
        ),
        // A subquery inside an expression with an aggregate.
        (
            "FROM sales |> AGGREGATE SUM(m) + (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n GROUP BY sp",
            vec!["sp n", "A 5", "B 10"],
        ),
        // A `GROUP ROWS` in an item of an `AGGREGATE` of the subquery reads the rows of the group
        // of that `AGGREGATE`.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE (FROM GROUP ROWS |> \
             AGGREGATE COUNT(*)) AS c GROUP BY isl |> AGGREGATE SUM(c)) AS n GROUP BY sp",
            vec!["sp n", "A 2", "B 2"],
        ),
    ] {
        check(text, &want).await;
    }
}

#[tokio::test]
async fn a_subquery_without_rows_gives_null_and_false() {
    // A group whose rows the subquery filters away: the value and the array are NULL, as in
    // GoogleSQL, and EXISTS is false.
    check(
        "FROM sales |> AGGREGATE (FROM GROUP ROWS |> WHERE m > 4 |> SELECT isl) AS i, \
         ARRAY(FROM GROUP ROWS |> WHERE m > 4 |> SELECT m) IS NULL AS a, \
         EXISTS(FROM GROUP ROWS |> WHERE m > 4) AS e GROUP BY sp",
        &["sp i a e", "A  true false", "B x false true"],
    )
    .await;
    // Without GROUP BY, an input without rows is one group without rows.
    check(
        "FROM sales |> WHERE false |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n, \
         ARRAY(FROM GROUP ROWS |> SELECT m) IS NULL AS a, EXISTS(FROM GROUP ROWS) AS e, \
         (FROM GROUP ROWS |> SELECT m) AS v",
        &["n a e v", "0 true false "],
    )
    .await;
}

#[tokio::test]
async fn a_value_of_more_than_one_row_is_an_error() {
    let errors =
        pass::run("FROM sales |> AGGREGATE (FROM GROUP ROWS |> SELECT m) AS v GROUP BY sp")
            .await
            .unwrap_err();
    assert!(
        errors[0].contains("Scalar subquery produced more than one element"),
        "{errors:?}"
    );
}

#[tokio::test]
async fn names_read_the_rows_of_the_group_and_its_keys() {
    for (text, want) in [
        // Without an alias, the range variable of the input reads the rows of the group.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> WHERE sales.m > 4 |> SELECT isl) AS k \
             GROUP BY sp",
            vec!["sp k", "A ", "B x"],
        ),
        // With an alias, the range variable of the input is the aggregate's, whose group
        // expression is the key of the group.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS AS g |> WHERE g.m > 4 \
             |> SELECT sales.sp || g.isl) AS k GROUP BY sp",
            vec!["sp k", "A ", "B Bx"],
        ),
        // The key of a group whose rows the subquery filters away.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS AS g |> WHERE false |> SELECT sales.sp) AS k, \
             (FROM GROUP ROWS AS g |> SELECT sp |> LIMIT 1) AS j GROUP BY sp",
            vec!["sp k j", "A  A", "B  B"],
        ),
        // The key in a subquery of the subquery.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS AS g \
             |> WHERE EXISTS(FROM u |> WHERE u.s = LOWER(sales.sp)) |> AGGREGATE COUNT(*)) AS n \
             GROUP BY sp",
            vec!["sp n", "A 0", "B 2"],
        ),
        // A computed group expression, whose rows hold their columns.
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE STRING_AGG(isl, ',' ORDER BY isl)) \
             AS n GROUP BY LOWER(sp) AS l",
            vec!["l n", "a x,y", "b x,y"],
        ),
    ] {
        check(text, &want).await;
    }
}

#[tokio::test]
async fn the_input_runs_once_for_the_aggregate_and_the_groups() {
    // A volatile column takes one value in each row, which the aggregate and the subqueries read.
    // Integers sum to one total in any order.
    check(
        "FROM UNNEST(GENERATE_ARRAY(1, 20)) AS i |> EXTEND CAST(FLOOR(RAND() * 1000000) AS INT64) AS r \
         |> AGGREGATE SUM(r) = (FROM GROUP ROWS |> AGGREGATE SUM(r)) AS same GROUP BY MOD(i, 2) AS p",
        &["p same", "0 true", "1 true"],
    )
    .await;
}

#[tokio::test]
async fn a_group_rows_item_beside_a_lifted_mark() {
    let rows = pass::rows(
        "FROM penguins |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n, \
         mark_bar(x => species, y => COUNT(*)) AS chart GROUP BY island",
    )
    .await;
    // The header and one row for each island.
    assert_eq!(rows.iter().filter(|line| line.starts_with('|')).count(), 4);
}

#[tokio::test]
async fn a_chart_of_a_subquery_over_group_rows_is_a_chart() {
    const PENGUINS: &str = "FROM penguins |> WHERE body_mass_g IS NOT NULL";
    let plots = |chart: &avenger_chart::Chart| match &chart.root().node {
        Some(proto::node::Node::Plot(proto::Plot {
            coord: Some(proto::plot::Coord::Cartesian(cartesian)),
            ..
        })) => cartesian.layers.len(),
        node => panic!("a plot: {node:?}"),
    };
    // The chart of the subquery alone.
    let charts = pass::charts(&format!(
        "{PENGUINS} |> AGGREGATE \
         (FROM GROUP ROWS |> AGGREGATE mark_bar(x => species, y => COUNT(*))) AS chart"
    ))
    .await;
    assert_eq!(charts.len(), 1);
    assert_eq!(plots(&charts[0]), 1);
    // `layer` composes it with a mark of the same item.
    let charts = pass::charts(&format!(
        "{PENGUINS} |> AGGREGATE layer(\
           (FROM GROUP ROWS |> AGGREGATE mark_bar(x => species, y => COUNT(*))), \
           mark_rule(y => AVG(body_mass_g))\
         ) AS chart"
    ))
    .await;
    assert_eq!(charts.len(), 1);
    assert_eq!(plots(&charts[0]), 2);
    // `facet_wrap` arranges the charts of a GROUP BY.
    let charts = pass::charts(&format!(
        "{PENGUINS} |> AGGREGATE \
         (FROM GROUP ROWS |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm)) AS chart \
         GROUP BY species \
         |> AGGREGATE facet_wrap(chart, species) AS chart"
    ))
    .await;
    assert_eq!(charts.len(), 1);
    let Some(proto::node::Node::Wrap(wrap)) = &charts[0].root().node else {
        panic!("a wrap");
    };
    assert_eq!(wrap.children.len(), 3);
    // The chart of an aggregate function whose body is a subquery over its rows, in `layer` and in
    // `vconcat`.
    const BARS: &str = "CREATE AGGREGATE FUNCTION bars(k ANY TYPE) AS ((\
        FROM GROUP ROWS |> AGGREGATE mark_bar(x => k, y => COUNT(*))));";
    let charts = pass::charts(&format!(
        "{BARS} {PENGUINS} |> AGGREGATE layer(bars(species), mark_rule(y => AVG(body_mass_g))) AS chart"
    ))
    .await;
    assert_eq!(charts.len(), 1);
    assert_eq!(plots(&charts[0]), 2);
    let charts = pass::charts(&format!(
        "{BARS} {PENGUINS} |> AGGREGATE vconcat(bars(species), bars(island)) AS chart"
    ))
    .await;
    assert_eq!(charts.len(), 1);
    let Some(proto::node::Node::Concat(concat)) = &charts[0].root().node else {
        panic!("a concat");
    };
    assert_eq!(concat.children.len(), 2);
}

#[test]
fn the_errors_of_group_rows_are_at_their_places() {
    for (text, message, at) in [
        (
            "FROM sales |> WHERE EXISTS(FROM GROUP ROWS)",
            "GROUP ROWS is not allowed in pipe WHERE clause",
            "GROUP ROWS",
        ),
        (
            "FROM sales |> SELECT (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n",
            "GROUP ROWS is not allowed in pipe SELECT",
            "GROUP ROWS",
        ),
        (
            "FROM sales |> EXTEND (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n",
            "GROUP ROWS is not allowed in pipe EXTEND",
            "GROUP ROWS",
        ),
        (
            "FROM sales |> AGGREGATE COUNT(*) GROUP BY (FROM GROUP ROWS |> AGGREGATE COUNT(*))",
            "GROUP ROWS is not allowed in GROUP BY",
            "GROUP ROWS",
        ),
        (
            "FROM GROUP ROWS",
            "GROUP ROWS is not supported in this (sub)query.",
            "GROUP ROWS",
        ),
        (
            "FROM sales |> AGGREGATE (FROM (FROM GROUP ROWS) |> AGGREGATE COUNT(*)) AS n GROUP BY sp",
            "GROUP ROWS is not supported in this (sub)query.",
            "GROUP ROWS",
        ),
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> CROSS JOIN (FROM GROUP ROWS) \
             |> AGGREGATE COUNT(*)) AS n GROUP BY sp",
            "GROUP ROWS is not supported in this (sub)query.",
            "GROUP ROWS",
        ),
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> WHERE EXISTS(FROM GROUP ROWS) \
             |> AGGREGATE COUNT(*)) AS n GROUP BY sp",
            "GROUP ROWS is not allowed in pipe WHERE clause",
            "GROUP ROWS",
        ),
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS AS g |> WHERE sales.m > 0 \
             |> AGGREGATE COUNT(*)) AS n GROUP BY sp",
            "pipe WHERE clause expression references sales.m which is neither grouped nor aggregated",
            "sales.m",
        ),
        (
            "FROM sales |> AGGREGATE 1 IN (FROM GROUP ROWS |> SELECT m) AS n GROUP BY sp",
            "avenger-sql runs no IN subquery over GROUP ROWS",
            "1 IN (FROM GROUP ROWS |> SELECT m)",
        ),
        (
            "FROM sales |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n \
             GROUP BY ROLLUP(sp, isl)",
            "avenger-sql runs no GROUP ROWS in a pipe AGGREGATE with GROUPING SETS, ROLLUP, CUBE, or ()",
            "(FROM GROUP ROWS |> AGGREGATE COUNT(*))",
        ),
        (
            "FROM sales |> AGGREGATE SUM((FROM GROUP ROWS |> AGGREGATE COUNT(*))) AS n GROUP BY sp",
            "GROUP ROWS is not allowed in an aggregate's argument",
            "GROUP ROWS",
        ),
        (
            "FROM penguins |> AGGREGATE mark_bar(x => species, \
             y => (FROM GROUP ROWS |> AGGREGATE COUNT(*))) AS chart GROUP BY island",
            "GROUP ROWS is not allowed in a mark's channel",
            "GROUP ROWS",
        ),
        (
            "FROM t AS o |> EXTEND (FROM t |> WHERE t.s = o.s \
             |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n) AS n",
            "avenger-sql runs no GROUP ROWS in a pipe AGGREGATE whose input reads a column of a query around it",
            "(FROM GROUP ROWS |> AGGREGATE COUNT(*))",
        ),
        (
            "FROM t AS o |> EXTEND (FROM t |> WHERE t.s = o.s \
             |> AGGREGATE (FROM GROUP ROWS |> WHERE x = o.x |> AGGREGATE COUNT(*)) AS n) AS n",
            "A subquery over GROUP ROWS reads no column of a query around its pipe AGGREGATE",
            "o.x",
        ),
    ] {
        let (found, found_at) = error(text);
        assert_eq!(found, message, "{text}");
        assert_eq!(found_at, at, "{text}");
    }
}

#[test]
fn an_in_subquery_over_group_rows_has_a_help() {
    let analysis = pass::analysis(
        "FROM sales |> AGGREGATE 1 IN (FROM GROUP ROWS |> SELECT m) AS n GROUP BY sp",
    );
    let help = analysis.diagnostics[0].help.as_deref().unwrap_or_default();
    assert!(
        help.contains("EXISTS(FROM GROUP ROWS |> WHERE column = value)"),
        "{help}"
    );
}

/// A SQL aggregate function whose body counts the distinct names of the rows of its call whose
/// amount is above a constant.
const BIG: &str = "CREATE AGGREGATE FUNCTION big(name STRING, amount INT64, \
                   threshold INT64 NOT AGGREGATE) AS (\
                   (FROM GROUP ROWS |> WHERE amount > threshold |> AGGREGATE COUNT(DISTINCT name)));";

#[tokio::test]
async fn an_aggregate_function_reads_the_rows_of_its_call() {
    for (text, want) in [
        (
            format!("{BIG} FROM sales |> AGGREGATE big(isl, m, 2) AS n GROUP BY sp"),
            vec!["sp n", "A 0", "B 2"],
        ),
        // Without GROUP BY, with another constant of the NOT AGGREGATE parameter.
        (
            format!("{BIG} FROM sales |> AGGREGATE big(isl, m, 4) AS n"),
            vec!["n", "1"],
        ),
        // Arguments that are expressions, beside an aggregate.
        (
            format!("{BIG} FROM sales |> AGGREGATE big(LOWER(sp), m * 2, 2) AS n, COUNT(*) AS c GROUP BY isl"),
            vec!["isl n c", "x 1 2", "y 2 2"],
        ),
        // A parameter of any type takes the type of its argument.
        (
            "CREATE AGGREGATE FUNCTION least_of(v ANY TYPE) AS (\
             (FROM GROUP ROWS |> ORDER BY v |> SELECT v |> LIMIT 1)); \
             FROM sales |> AGGREGATE least_of(m) AS l, least_of(isl) AS i GROUP BY sp"
                .to_string(),
            vec!["sp l i", "A 1 x", "B 3 x"],
        ),
        // An alias of the rows of the call.
        (
            "CREATE AGGREGATE FUNCTION total(v INT64) AS (\
             (FROM GROUP ROWS AS r |> AGGREGATE SUM(r.v))); \
             FROM sales |> AGGREGATE total(m) AS t GROUP BY sp"
                .to_string(),
            vec!["sp t", "A 3", "B 8"],
        ),
        // A bin without an extent, whose extent is of the rows of each group.
        (
            "CREATE AGGREGATE FUNCTION spans(v INT64) AS (\
             (FROM GROUP ROWS |> EXTEND bin(v, maxbins => 2) OVER () AS b \
              |> AGGREGATE CAST(MIN(b.start) AS INT64))); \
             FROM sales |> AGGREGATE spans(m) AS low, MIN(m) AS least GROUP BY sp"
                .to_string(),
            vec!["sp low least", "A 1 1", "B 3 3"],
        ),
    ] {
        check(&text, &want).await;
    }
}

#[test]
fn the_errors_of_group_rows_in_an_aggregate_function() {
    for (text, message, at) in [
        // The check of the body at its definition: an operator drops the column of a parameter.
        (
            "CREATE AGGREGATE FUNCTION f(name STRING, amount INT64) AS (\
             (FROM GROUP ROWS |> SELECT name |> WHERE amount > 0 |> AGGREGATE COUNT(*)));"
                .to_string(),
            "Unrecognized name: amount",
            "amount",
        ),
        // The rows of the call hold no column of the caller.
        (
            "CREATE AGGREGATE FUNCTION f(amount INT64) AS (\
             (FROM GROUP ROWS |> SELECT sp |> LIMIT 1));"
                .to_string(),
            "Unrecognized name: sp",
            "sp",
        ),
        (
            format!("{BIG} FROM sales |> AGGREGATE big(isl, m, 2) OVER () AS n"),
            "Function big reads GROUP ROWS, so a call takes no OVER",
            "OVER ()",
        ),
        (
            format!(
                "{BIG} FROM sales |> AGGREGATE mark_bar(x => sp, y => big(isl, m, 2)) AS chart GROUP BY isl"
            ),
            "In big: GROUP ROWS is not allowed in a mark's channel",
            "big(isl, m, 2)",
        ),
        // A scalar function's body has no rows of a group.
        (
            "CREATE FUNCTION f(amount INT64) AS ((FROM GROUP ROWS |> AGGREGATE COUNT(*)));"
                .to_string(),
            "GROUP ROWS is not allowed in the function's body",
            "GROUP ROWS",
        ),
    ] {
        let (found, found_at) = error(&text);
        assert_eq!(found, message, "{text}");
        assert_eq!(found_at, at, "{text}");
    }
}

#[test]
fn the_help_of_a_dropped_parameter_names_the_operator() {
    for (text, op) in [
        (
            "|> SELECT name |> WHERE amount > 0 |> AGGREGATE COUNT(*)",
            "the pipe SELECT",
        ),
        (
            "|> DROP amount |> LIMIT 1 |> AGGREGATE SUM(amount)",
            "the pipe DROP",
        ),
    ] {
        let text = format!(
            "CREATE AGGREGATE FUNCTION f(name STRING, amount INT64) AS ((FROM GROUP ROWS {text}));"
        );
        let analysis = pass::analysis(&text);
        let help = analysis.diagnostics[0].help.as_deref().unwrap_or_default();
        assert!(
            help.contains(&format!("which {op} before this place drops")),
            "{text}: {help}"
        );
    }
}

#[test]
fn a_module_checks_the_group_rows_of_its_aggregate_functions() {
    use avenger_sql::{analysis::Options, analyze_module, library::Library};
    let analyze = |text: &str| {
        let parse = avenger_sql_syntax::parse_module(text);
        assert!(parse.ok(), "{text}: {:?}", parse.diagnostics());
        analyze_module(
            &parse.syntax(),
            &pass::catalog(),
            &Library::new(),
            &Options::default(),
        )
    };
    let analysis = analyze(
        "MODULE m;
CREATE PUBLIC AGGREGATE FUNCTION total(v INT64) AS ((FROM GROUP ROWS |> AGGREGATE SUM(v)));",
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let analysis = analyze(
        "MODULE m;
CREATE PUBLIC AGGREGATE FUNCTION total(v INT64) AS ((FROM GROUP ROWS |> SELECT 1 AS one |> AGGREGATE SUM(v)));",
    );
    let messages: Vec<&str> = (analysis.diagnostics.iter())
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(messages, ["Unrecognized name: v"]);
}

#[tokio::test]
async fn group_rows_keeps_equivalent_calendar_values() {
    check(
        "FROM UNNEST([INTERVAL 1 YEAR,INTERVAL 12 MONTH]) AS d
        |> AGGREGATE (FROM GROUP ROWS |> AGGREGATE COUNT(*) AS c) AS n GROUP BY d
        |> SELECT n",
        &["n", "2"],
    )
    .await;
}
