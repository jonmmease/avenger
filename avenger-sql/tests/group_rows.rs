//! `GROUP ROWS` in the items of a pipe `AGGREGATE`: the results of its subqueries against those of
//! GoogleSQL's `execute_query` over the same rows, and its errors, each at its place.
//!
//! The rows of `sales` are `(sp, isl, m)`: `('A', 'x', 1)`, `('A', 'y', 2)`, `('B', 'x', 5)`, and
//! `('B', 'y', 3)`. Those of `t` are `(x, s)`: `(1, 'a')`, `(2, 'b')`, and `(3, NULL)`.

mod pass;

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
