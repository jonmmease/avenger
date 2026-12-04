//! Recursive queries: the `RECURSIVE UNION` pipe operator, its results against those of
//! GoogleSQL's `execute_query`, and the rules of its term, each at the place that GoogleSQL names.

mod pass;

use avenger_sql::{analysis::Options, analyze_data, library::Library};
use avenger_sql_syntax::parse_data;

/// A line of a table of rows, with its cells trimmed and joined by a space.
fn cells(line: &str) -> String {
    let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
    cells.join(" ")
}

/// The rows of `text`, sorted, without the lines of the table's borders.
async fn rows(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = (pass::rows(text).await.into_iter())
        .filter(|line| !line.starts_with('+'))
        .map(|line| cells(&line))
        .collect();
    lines.sort();
    lines
}

/// The rows of `text`, sorted, as `rows` gives them, beside the header and the rows `want`.
async fn check(text: &str, want: &[&str]) {
    let mut want: Vec<String> = want.iter().map(|line| cells(line)).collect();
    want.sort();
    assert_eq!(rows(text).await, want, "{text}");
}

/// The one error of `text`: its message, and the text at it.
fn error(text: &str) -> (String, String) {
    let errors = pass::errors(text);
    assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    errors.into_iter().next().unwrap()
}

#[tokio::test]
async fn a_recursive_union_gives_the_rows_of_googlesql() {
    let base = "FROM one |> SELECT 1 AS n";
    for (term, want) in [
        // A subpipeline, over the rows of the last run.
        (
            "RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n)",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // A query, which reads the rows of the last run by the alias, before the table `t` of
        // the catalog. The term's columns take the names of the input.
        (
            "RECURSIVE UNION ALL (FROM t |> WHERE n < 3 |> SELECT n + 1) AS t",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        (
            "RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS m)",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // The alias names the rows inside the subpipeline and after the operator.
        (
            "RECURSIVE UNION ALL (|> WHERE r.n < 3 |> SELECT r.n + 1 AS n) AS r |> SELECT r.n",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // A recursive union in the term of a recursive union.
        (
            "RECURSIVE UNION ALL (|> WHERE n < 2 |> SELECT n + 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n))",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // The reference on the side of a join whose rows the join keeps.
        (
            "RECURSIVE UNION ALL (FROM one |> CROSS JOIN r |> WHERE n < 3 |> SELECT n + 1 AS n) AS r",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> LEFT JOIN u ON u.x = r.n |> WHERE n < 3 |> SELECT n + 1 AS n) AS r",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        (
            "RECURSIVE UNION ALL (FROM r, UNNEST([1, 2]) AS a |> WHERE n < 3 |> SELECT n + a AS n) AS r",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |", "| 3 |", "| 4 |"],
        ),
        // An expression subquery that doesn't read the reference.
        (
            "RECURSIVE UNION ALL (|> WHERE n IN (FROM u |> SELECT x - 2) |> SELECT n + 1 AS n)",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // The rows of a query without the reference join each run.
        (
            "RECURSIVE UNION DISTINCT (|> WHERE n < 3 |> SELECT n + 1 AS n |> UNION ALL (FROM one |> SELECT 10 AS n))",
            vec!["| n  |", "| 1  |", "| 10 |", "| 2  |", "| 3  |"],
        ),
        (
            "RECURSIVE UNION ALL (FROM one |> SELECT 0 AS n |> WHERE FALSE |> UNION ALL (FROM r |> WHERE n < 3 |> SELECT n + 1 AS n)) AS r",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        (
            "RECURSIVE UNION ALL (|> WHERE n < 5 |> SELECT n + 1 AS n |> EXCEPT ALL (FROM one |> SELECT 3 AS n))",
            vec!["| n |", "| 1 |", "| 2 |"],
        ),
        (
            "RECURSIVE UNION ALL (|> WHERE n < 5 |> SELECT n + 1 AS n |> INTERSECT ALL (FROM u |> SELECT x))",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |", "| 4 |"],
        ),
        // A pipe `WITH` in the term reads the reference.
        (
            "RECURSIVE UNION ALL (FROM one |> WITH w AS (FROM r |> WHERE n < 3 |> SELECT n + 1 AS n) |> CROSS JOIN w |> SELECT n) AS r",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // With `DISTINCT`, a row that the result holds goes to no run.
        (
            "RECURSIVE UNION DISTINCT ()",
            vec!["| n |", "| 1 |"],
        ),
    ] {
        check(&format!("{base} |> {term}"), &want).await;
    }
    for (text, want) in [
        (
            "FROM one |> SELECT 0 AS n |> RECURSIVE UNION DISTINCT (|> SELECT MOD(n + 1, 5))",
            vec!["| n |", "| 0 |", "| 1 |", "| 2 |", "| 3 |", "| 4 |"],
        ),
        // The term takes the types of the input.
        (
            "FROM one |> SELECT 1.0 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT CAST(n AS INT64) + 1 AS n)",
            vec!["| n   |", "| 1.0 |", "| 2.0 |", "| 3.0 |"],
        ),
        // By name, the term's columns in another order.
        (
            "FROM one |> SELECT 1 AS a, 10 AS b |> RECURSIVE UNION ALL BY NAME (|> WHERE a < 3 |> SELECT b, a + 1 AS a)",
            vec!["| a | b  |", "| 1 | 10 |", "| 2 | 10 |", "| 3 | 10 |"],
        ),
        (
            "FROM one |> SELECT 1 AS a, 10 AS b |> RECURSIVE UNION ALL STRICT CORRESPONDING (|> WHERE a < 3 |> SELECT b, a + 1 AS a)",
            vec!["| a | b  |", "| 1 | 10 |", "| 2 | 10 |", "| 3 | 10 |"],
        ),
        // An input with two columns of one name.
        (
            "FROM one |> SELECT 1 AS n, 2 AS n |> RECURSIVE UNION DISTINCT ()",
            vec!["| n | n |", "| 1 | 2 |"],
        ),
        // A value table gives a value table.
        (
            "FROM one |> SELECT AS STRUCT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT AS STRUCT n + 1 AS n) |> SELECT n",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // The alias of the operator hides the alias of the input.
        (
            "FROM (FROM one |> SELECT 1 AS n) AS t |> RECURSIVE UNION ALL (FROM t |> WHERE n < 3 |> SELECT n + 1) AS t",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // An input of a table's columns, with its range variable, and a string column of the
        // table's layout.
        (
            "FROM t |> WHERE x = 1 |> RECURSIVE UNION ALL (|> WHERE x < 3 |> SELECT x + 1 AS x, CONCAT(s, 'z') AS s)",
            vec!["| x | s   |", "| 1 | a   |", "| 2 | az  |", "| 3 | azz |"],
        ),
        // The rows of the input without their order, and a recursion in an expression subquery.
        (
            "FROM one |> SELECT 1 AS n |> ORDER BY n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n)",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        (
            "FROM u |> WHERE x IN (FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n)) |> SELECT x",
            vec!["| x |", "| 2 |", "| 3 |"],
        ),
        // A subquery of the term that reads the columns of the last run.
        (
            "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE EXISTS (FROM u |> WHERE u.x = n + 1) |> SELECT n + 1 AS n)",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |", "| 4 |"],
        ),
        // The reference on the right of a `RIGHT JOIN`, whose rows the join keeps.
        (
            "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (FROM one |> SELECT 1 AS k |> RIGHT JOIN r ON k = r.n |> WHERE n < 3 |> SELECT n + 1 AS n) AS r",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // `UNPIVOT` over the reference has no rule.
        (
            "FROM one |> SELECT 1 AS n, 2 AS m |> RECURSIVE UNION DISTINCT (|> WHERE n < 3 |> UNPIVOT (v FOR k IN (n, m)) |> SELECT v + 1 AS n, v AS m)",
            vec!["| n | m |", "| 1 | 2 |", "| 2 | 1 |", "| 3 | 2 |"],
        ),
        // A recursive union in the body of a table function, over its argument.
        (
            "CREATE TEMP TABLE FUNCTION upto(k INT64) AS (FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < k |> SELECT n + 1 AS n)); FROM upto(3)",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |"],
        ),
        // A variable in the term.
        (
            "DECLARE k INT64 DEFAULT 4; FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < k |> SELECT n + 1 AS n)",
            vec!["| n |", "| 1 |", "| 2 |", "| 3 |", "| 4 |"],
        ),
    ] {
        check(text, &want).await;
    }
}

#[tokio::test]
async fn with_depth_gives_the_number_of_the_run_of_each_row() {
    let base = "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ";
    for (term, want) in [
        (
            "ALL WITH DEPTH (|> WHERE n < 3 |> SELECT n * 10)",
            vec!["n depth", "1 0", "10 1"],
        ),
        (
            "ALL WITH DEPTH AS d MAX 2 (|> SELECT n + 1 AS n)",
            vec!["n d", "1 0", "2 1", "3 2"],
        ),
        // The rows of the runs before the lower bound go to the next run, and not out.
        (
            "ALL WITH DEPTH AS d BETWEEN 1 AND 3 (|> SELECT n + 1 AS n)",
            vec!["n d", "2 1", "3 2", "4 3"],
        ),
        (
            "ALL WITH DEPTH AS d BETWEEN 2 AND UNBOUNDED (|> WHERE n < 5 |> SELECT n + 1 AS n)",
            vec!["n d", "3 2", "4 3", "5 4"],
        ),
        (
            "ALL WITH DEPTH MAX 0 (|> SELECT n + 1 AS n)",
            vec!["n depth", "1 0"],
        ),
        // A row of an arm without the reference has the depth of its run.
        (
            "ALL WITH DEPTH MAX 2 (FROM t |> WHERE n < 3 |> SELECT n + 1 |> UNION ALL (FROM one |> SELECT 99)) AS t",
            vec!["n depth", "1 0", "2 1", "99 1", "3 2", "99 2"],
        ),
    ] {
        check(&format!("{base}{term}"), &want).await;
    }
    for (text, want) in [
        // `DISTINCT` doesn't compare the depth.
        (
            "FROM one |> SELECT 0 AS n |> RECURSIVE UNION DISTINCT WITH DEPTH (|> SELECT MOD(n + 1, 3))",
            vec!["n depth", "0 0", "1 1", "2 2"],
        ),
        // Beyond GoogleSQL, a variable is a bound, which a widget can set.
        (
            "DECLARE k INT64 DEFAULT 2; FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL WITH DEPTH MAX k (|> SELECT n + 1 AS n)",
            vec!["n depth", "1 0", "2 1", "3 2"],
        ),
    ] {
        check(text, &want).await;
    }
    // A query parameter is a bound.
    let text =
        "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL WITH DEPTH MAX ? (|> SELECT n + 1 AS n)";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[tokio::test]
async fn a_recursion_that_does_not_end_stops_at_the_limit() {
    let text = "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL ()";
    let errors = pass::run(text).await.expect_err(text);
    assert!(
        errors[0].contains("needs more than 500 iterations"),
        "{errors:?}"
    );
}

/// A flood fill over a grid of 4 by 3 cells, from the cell (0, 0), through the open cells: a
/// recursion whose term joins the rows of the last run with the grid.
#[tokio::test]
async fn a_flood_fill_reaches_the_open_cells_of_a_grid() {
    let grid = "
        FROM UNNEST([
          STRUCT(0 AS x, 0 AS y), (1, 0), (3, 0),
          (1, 1), (3, 1),
          (0, 2), (1, 2), (3, 2)
        ]) AS c
        |> SELECT c.x, c.y";
    let text = format!(
        "{grid}
        |> WHERE x = 0 AND y = 0
        |> RECURSIVE UNION DISTINCT (
             FROM filled
             |> CROSS JOIN UNNEST([STRUCT(1 AS dx, 0 AS dy), (-1, 0), (0, 1), (0, -1)]) AS step
             |> SELECT x + step.dx AS x, y + step.dy AS y
             |> JOIN ({grid}) AS cell USING (x, y)
           ) AS filled
        |> SELECT FORMAT('%d,%d', x, y) AS cell"
    );
    check(
        &text,
        &[
            "| cell |", "| 0,0  |", "| 1,0  |", "| 1,1  |", "| 1,2  |", "| 0,2  |",
        ],
    )
    .await;
}

#[test]
fn the_rules_of_the_term_are_errors_at_the_reference() {
    let base = "FROM one |> SELECT 1 AS n |> ";
    for (term, message, at) in [
        (
            "RECURSIVE UNION ALL (FROM one |> SELECT 1 AS n |> WHERE FALSE)",
            "The subquery input of RECURSIVE UNION must have an alias",
            "",
        ),
        (
            "RECURSIVE UNION ALL (FROM one |> SELECT 2 AS n |> WHERE FALSE) AS r",
            "Recursive union subquery must contain a reference to the recursive input table r",
            "(FROM one |> SELECT 2 AS n |> WHERE FALSE)",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> JOIN r AS u USING (n) |> WHERE n < 3) AS r",
            "Multiple recursive references to table 'r' are not allowed",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> WHERE n IN (FROM r |> SELECT n) |> SELECT n + 1) AS r",
            "Multiple recursive references to table 'r' are not allowed",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM one |> SELECT 1 AS n |> WHERE EXISTS (FROM r)) AS r",
            "A recursive reference from inside an expression subquery is not allowed",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> WHERE n < 3 |> AGGREGATE MAX(n) + 1 AS n) AS r",
            "A subquery containing a recursive reference must not use DISTINCT, GROUP BY, or any aggregate function",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> WHERE n < 3 |> SELECT DISTINCT n + 1 AS n) AS r",
            "A subquery containing a recursive reference must not use DISTINCT, GROUP BY, or any aggregate function",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (|> WHERE n < 3 |> DISTINCT |> SELECT n + 1 AS n)",
            "A subquery containing a recursive reference must not use DISTINCT, GROUP BY, or any aggregate function",
            "(",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> WHERE n < 3 |> SELECT ROW_NUMBER() OVER () + n AS n) AS r",
            "A subquery containing a recursive reference must not use an analytic function",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (|> WHERE n < 3 |> LIMIT 1 |> SELECT n + 1 AS n)",
            "A query containing a recursive reference must not use a LIMIT clause",
            "(",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> WHERE n < 3 |> ORDER BY n |> SELECT n + 1 AS n) AS r",
            "A subquery containing a recursive reference must not contain an ORDER BY clause",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> WHERE n < 3 |> TABLESAMPLE BERNOULLI (50 PERCENT) |> SELECT n + 1 AS n) AS r",
            "A subquery containing a recursive reference must not use the TABLESAMPLE operator",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r TABLESAMPLE BERNOULLI (50 PERCENT) |> WHERE n < 3 |> SELECT n + 1 AS n) AS r",
            "A subquery containing a recursive reference must not use the TABLESAMPLE operator",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM one |> SELECT 1 AS n |> LEFT JOIN r USING (n) |> WHERE n < 3) AS r",
            "A query containing a recursive reference must not be used as the right operand of a LEFT JOIN",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> RIGHT JOIN (FROM one |> SELECT 1 AS n) USING (n) |> WHERE n < 3) AS r",
            "A query containing a recursive reference must not be used as the left operand of a RIGHT JOIN",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> FULL JOIN (FROM one |> SELECT 1 AS n) USING (n) |> WHERE n < 3) AS r",
            "A query containing a recursive reference must not be used as an operand of a FULL OUTER JOIN",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM one |> SELECT 1 AS n |> EXCEPT ALL (FROM r) |> WHERE n < 3) AS r",
            "A subquery containing a recursive reference must not be used as the right operand of EXCEPT",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM r |> WHERE n < 3 |> UNION DISTINCT (FROM one |> SELECT 5 AS n)) AS r",
            "A subquery containing a recursive reference must not use INTERSECT, UNION, or EXCEPT with the DISTINCT modifier",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (FROM one |> SELECT 5 AS n |> UNION DISTINCT (FROM r |> WHERE n < 3)) AS r",
            "A subquery containing a recursive reference must not use INTERSECT, UNION, or EXCEPT with the DISTINCT modifier",
            "r",
        ),
        (
            "RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT 1.5 AS n)",
            "Cannot coerce type (FLOAT64) of column 1 in the recursive term to type (INT64) of column 1 in pipe input table",
            "(|> WHERE n < 3 |> SELECT 1.5 AS n)",
        ),
        (
            "RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n, n)",
            "Queries in UNION ALL have mismatched column count; pipe input table has 1 column, pipe recursive term has 2 columns",
            "(|> WHERE n < 3 |> SELECT n, n)",
        ),
        (
            "RECURSIVE UNION ALL WITH DEPTH BETWEEN 3 AND 2 (|> WHERE n < 3)",
            "WITH DEPTH expects lower bound (3) no larger than upper bound (2)",
            "WITH DEPTH BETWEEN 3 AND 2",
        ),
        (
            "RECURSIVE UNION ALL WITH DEPTH AS n (|> WHERE n < 3)",
            "WITH DEPTH modifier depth column is named 'n' which collides with one of the existing names.",
            "WITH DEPTH AS n",
        ),
        (
            "RECURSIVE UNION ALL WITH DEPTH AS d (|> WHERE d < 3 |> SELECT n + 1 AS n)",
            "Unrecognized name: d",
            "d",
        ),
    ] {
        let text = format!("{base}{term}");
        assert_eq!(
            error(&text),
            (message.to_string(), at.to_string()),
            "{text}"
        );
    }
}

#[test]
fn a_recursive_union_takes_by_name_and_strict_corresponding_alone() {
    let base = "FROM one |> SELECT 1 AS a, 10 AS b |> RECURSIVE ";
    for (term, message, at) in [
        (
            "FULL UNION ALL BY NAME (|> WHERE a < 3)",
            "Only BY NAME is supported in recursive queries",
            "FULL",
        ),
        (
            "UNION ALL BY NAME ON (b, a) (|> WHERE a < 3)",
            "Only BY NAME is supported in recursive queries",
            "UNION",
        ),
        (
            "UNION ALL CORRESPONDING (|> WHERE a < 3)",
            "Only STRICT CORRESPONDING is supported in recursive queries",
            "UNION",
        ),
        (
            "UNION ALL STRICT CORRESPONDING BY (a, b) (|> WHERE a < 3)",
            "Only STRICT CORRESPONDING is supported in recursive queries",
            "UNION",
        ),
        (
            "UNION ALL BY NAME (|> WHERE a < 3 |> SELECT a + 1 AS a)",
            "BY NAME requires all input queries to have identical column names, but pipe input table has [a, b] and pipe recursive term has [a]",
            "UNION",
        ),
    ] {
        let text = format!("{base}{term}");
        assert_eq!(
            error(&text),
            (message.to_string(), at.to_string()),
            "{text}"
        );
    }
}

#[test]
fn the_rules_reach_a_table_function_and_the_alias_of_the_input() {
    let text = "CREATE TEMP TABLE FUNCTION same(src ANY TABLE) AS (FROM src); FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> CALL same() |> SELECT n + 1 AS n)";
    assert_eq!(
        error(text),
        (
            "A query containing a recursive reference must not be used as an argument to a table-valued function".to_string(),
            "(".to_string()
        )
    );
    // The alias of the input is not a name in the term, and the alias of the operator is not a
    // table after it.
    let text = "FROM (FROM one |> SELECT 1 AS n) AS q |> RECURSIVE UNION ALL (|> WHERE q.n < 3)";
    assert_eq!(error(text).1, "q");
    let text = "FROM (FROM one |> SELECT 1 AS n) AS q |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n) |> SELECT q.n";
    assert_eq!(error(text).1, "q");
    let text = "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n) AS r |> JOIN r AS u USING (n)";
    assert_eq!(
        pass::errors(text)[0],
        ("Table not found: r".to_string(), "r".to_string())
    );
    // A table argument is not a reference.
    let text = "CREATE TEMP TABLE FUNCTION same(src ANY TABLE) AS (FROM src); FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (FROM same(TABLE r)) AS r";
    assert!(
        pass::errors(text)
            .iter()
            .any(|(message, _)| message
                .contains("Recursive union subquery must contain a reference")),
        "{:?}",
        pass::errors(text)
    );
}

/// A query parameter in the term stays a placeholder of the plan.
#[test]
fn a_parameter_in_the_term_is_a_placeholder() {
    let text =
        "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < ? |> SELECT n + 1 AS n)";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let plan = analysis.plan.expect("a plan");
    let shown = plan.display_indent().to_string();
    assert!(shown.contains("$1"), "{shown}");
}

/// The work tables of a plan have names of their own, the same for the same script, since the
/// executor binds a scan by its name.
#[test]
fn each_recursion_has_a_work_table_of_its_own() {
    let text = "FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < 2 |> SELECT n + 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n))";
    let plan = |text: &str| {
        let plan = pass::analysis(text).plan.expect("a plan");
        let shown = plan.display_indent().to_string();
        shown
    };
    let shown = plan(text);
    assert!(shown.contains("Recursive: name=recursion,"), "{shown}");
    assert!(shown.contains("Recursive: name=recursion_2,"), "{shown}");
    assert_eq!(shown, plan(text));
}

#[test]
fn a_recursion_reads_no_column_of_an_enclosing_query() {
    for text in [
        "FROM u |> WHERE EXISTS (FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < u.x |> SELECT n + 1 AS n))",
        "FROM u |> WHERE EXISTS (FROM one |> SELECT u.x AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> SELECT n + 1 AS n))",
        "FROM u |> CROSS JOIN LATERAL (FROM one |> SELECT 1 AS n |> RECURSIVE UNION ALL (|> WHERE n < u.x |> SELECT n + 1 AS n))",
    ] {
        assert_eq!(
            error(text),
            (
                "avenger-sql runs no recursive union that reads a column of an enclosing query"
                    .to_string(),
                "RECURSIVE".to_string()
            ),
            "{text}"
        );
    }
}

#[tokio::test]
async fn a_pipe_with_recursive_gives_the_rows_of_googlesql() {
    let base = "FROM one |> SELECT 1 AS z |> WITH RECURSIVE";
    let term = "UNION ALL (FROM t |> WHERE key <= 3 |> SELECT key + 1)";
    for (with, after, want) in [
        (
            format!("t AS (FROM one |> SELECT 2 AS key |> {term})"),
            "JOIN t ON TRUE",
            vec!["| z | key |", "| 1 | 2 |", "| 1 | 3 |", "| 1 | 4 |"],
        ),
        (
            "t AS (FROM one |> SELECT 2 AS key |> UNION DISTINCT (FROM t |> SELECT 3 AS key))"
                .to_string(),
            "JOIN t ON TRUE",
            vec!["| z | key |", "| 1 | 2 |", "| 1 | 3 |"],
        ),
        // A base in parentheses, and a query that reads a recursive query before it.
        (
            format!("t AS ((FROM one |> SELECT 2 AS key) |> {term}), u AS (FROM t |> SELECT key * 10 AS key)"),
            "JOIN u ON TRUE",
            vec!["| z | key |", "| 1 | 20 |", "| 1 | 30 |", "| 1 | 40 |"],
        ),
        // With `RECURSIVE`, a query reads a name after it.
        (
            "a AS (FROM b), b AS (FROM one |> SELECT 5 AS x)".to_string(),
            "JOIN a ON TRUE",
            vec!["| z | x |", "| 1 | 5 |"],
        ),
        (
            format!("t AS (FROM one |> SELECT 2 AS key |> {term}) WITH DEPTH AS d MAX 1"),
            "JOIN t ON TRUE",
            vec!["| z | key | d |", "| 1 | 2 | 0 |", "| 1 | 3 | 1 |"],
        ),
        // A pipe `WITH` inside a query hides the names of the queries around it.
        (
            "t AS (FROM one |> SELECT 1 AS k |> WITH t AS (FROM one |> SELECT 2 AS k) |> JOIN t ON TRUE)".to_string(),
            "JOIN t ON TRUE",
            vec!["| z | k | k |", "| 1 | 1 | 2 |"],
        ),
        (
            "a AS (FROM one |> SELECT 1 AS k |> WITH b AS (FROM one |> SELECT 2 AS k) |> JOIN b ON TRUE), b AS (FROM a)".to_string(),
            "JOIN b ON TRUE",
            vec!["| z | k | k |", "| 1 | 1 | 2 |"],
        ),
    ] {
        check(&format!("{base} {with} |> {after}"), &want).await;
    }
    // Without `RECURSIVE`, a recursive union reads its own alias.
    check(
        "FROM one |> SELECT 1 AS z |> WITH t AS (FROM one |> SELECT 2 AS key |> RECURSIVE UNION ALL (FROM t |> WHERE key <= 3 |> SELECT key + 1) AS t) |> JOIN t ON TRUE",
        &["| z | key |", "| 1 | 2 |", "| 1 | 3 |", "| 1 | 4 |"],
    )
    .await;
}

#[test]
fn the_forms_of_a_pipe_with_recursive_are_errors_where_googlesql_reports_them() {
    let base = "FROM one |> SELECT 2 AS key";
    let term = "(FROM t |> WHERE key <= 3 |> SELECT key + 1)";
    let form = "Recursive query does not have the form <non-recursive-term> UNION [ALL|DISTINCT] <recursive-term> or the pipe form <non-recursive-term> |> UNION [ALL|DISTINCT] <recursive-term>";
    for (with, want) in [
        (
            format!("RECURSIVE t AS ({base} |> UNION ALL {term} |> WHERE key > 0)"),
            (form, format!("{base} |> UNION ALL {term} |> WHERE key > 0")),
        ),
        (
            format!("RECURSIVE t AS ({base} |> INTERSECT ALL {term})"),
            (form, format!("{base} |> INTERSECT ALL {term}")),
        ),
        (
            format!("RECURSIVE t AS ({base} |> UNION ALL {term}, (FROM one |> SELECT 9))"),
            (
                "The final UNION in a recursive query is the recursive term and must have only one query argument",
                "(FROM one |> SELECT 9)".to_string(),
            ),
        ),
        (
            format!("RECURSIVE t AS ({base} |> UNION ALL {term} |> UNION ALL (FROM one |> SELECT 5))"),
            ("Recursive reference is not allowed in non-recursive UNION term", "t".to_string()),
        ),
        // The alias of a recursive union hides no name of a query around it.
        (
            format!("RECURSIVE t AS ({base} |> RECURSIVE UNION ALL {term} AS t)"),
            (form, format!("{base} |> RECURSIVE UNION ALL {term} AS t")),
        ),
        (
            "RECURSIVE a AS (FROM b), b AS (FROM c), c AS (FROM b)".to_string(),
            ("Unsupported WITH entry dependency cycle: c => b => c", "WITH".to_string()),
        ),
        (
            "RECURSIVE a AS (FROM b), b AS (FROM a)".to_string(),
            ("Unsupported WITH entry dependency cycle: b => a => b", "WITH".to_string()),
        ),
        (
            format!("RECURSIVE t AS ({base}) WITH DEPTH"),
            ("Recursion depth modifier is not allowed for non-recursive CTE named t", "WITH DEPTH".to_string()),
        ),
        (
            format!("t AS ({base}) WITH DEPTH"),
            ("Recursion depth modifier is not allowed for non-recursive CTE named t", "WITH DEPTH".to_string()),
        ),
        (
            format!("RECURSIVE t AS ({base} |> UNION ALL {term}) WITH DEPTH AS key"),
            (
                "WITH DEPTH modifier depth column is named 'key' which collides with one of the existing names.",
                "WITH DEPTH AS key".to_string(),
            ),
        ),
        // Without `RECURSIVE`, the query reads a table of its name.
        (
            "r AS (FROM r)".to_string(),
            (
                "Table not found: r, and a query of WITH reads its own name r only after WITH RECURSIVE",
                "r".to_string(),
            ),
        ),
    ] {
        let text = format!("FROM one |> WITH {with} |> SELECT 1 AS z");
        let (message, at) = error(&text);
        assert_eq!((message.as_str(), at), (want.0, want.1), "{text}");
    }
}

/// The view `v` of the data script `text`, and the messages of its diagnostics.
fn view(text: &str) -> (Option<datafusion::logical_expr::LogicalPlan>, Vec<String>) {
    let parse = parse_data(text);
    assert!(parse.ok(), "{:?}", parse.diagnostics());
    let analysis = analyze_data(
        &parse.syntax(),
        &pass::catalog(),
        &Library::new(),
        &Options::default(),
    );
    let errors = (analysis.diagnostics.iter())
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    let plan = (analysis.definitions.into_iter()).find_map(|definition| match definition.kind {
        avenger_sql::data::DefinitionKind::View { plan } => plan,
        _ => None,
    });
    (plan, errors)
}

#[tokio::test]
async fn a_recursive_view_reads_its_own_path() {
    // The path of a view in a schema.
    let (plan, errors) = view("CREATE SCHEMA s;\nCREATE RECURSIVE VIEW s.v AS FROM one |> SELECT 2 AS key |> UNION ALL (FROM s.v |> WHERE key <= 3 |> SELECT key + 1)");
    assert!(plan.is_some() && errors.is_empty(), "{errors:?}");
    let text = "CREATE RECURSIVE VIEW v AS FROM one |> SELECT 2 AS key |> UNION ALL (FROM v |> WHERE key <= 3 |> SELECT key + 1)";
    let (plan, errors) = view(text);
    assert!(errors.is_empty(), "{errors:?}");
    let batches = pass::session()
        .execute_logical_plan(plan.expect("the plan of the view"))
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let text = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string();
    let mut lines: Vec<String> = (text.lines())
        .filter(|line| !line.starts_with('+'))
        .map(cells)
        .collect();
    lines.sort();
    assert_eq!(lines, ["2", "3", "4", "key"]);
    // A recursive view that doesn't read its path is a view, and the rule of the form holds.
    assert!(
        view("CREATE RECURSIVE VIEW v AS FROM one |> SELECT 2 AS key")
            .1
            .is_empty()
    );
    let (_, errors) = view("CREATE RECURSIVE VIEW v AS FROM one |> SELECT 2 AS key |> UNION ALL (FROM v) |> WHERE key > 2");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("Recursive query does not have the form"),
        "{errors:?}"
    );
}
