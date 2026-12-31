//! The pipe `CASE`: the branch that each scalar condition selects, the branch of each row of the
//! per-row conditions, the order and the types of the rows, the range variables inside and after
//! it, and its errors, each at its place.

use crate::pass;

use avenger_sql::analysis::Overrides;
use datafusion::{arrow::util::pretty::pretty_format_batches, common::ScalarValue};

/// The lines of a table of rows, without its borders, each with its cells trimmed and joined by a
/// space, in their order.
fn lines(table: &str) -> Vec<String> {
    (table.lines().filter(|line| !line.starts_with('+')))
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            cells.join(" ")
        })
        .collect()
}

/// The header and the rows of `text`, in their order.
async fn ordered(text: &str) -> Vec<String> {
    lines(&pass::table_text(text).await)
}

/// The header and the rows of `text`, the rows sorted.
async fn sorted(text: &str) -> Vec<String> {
    let mut lines = ordered(text).await;
    lines[1..].sort();
    lines
}

/// The header and the rows of the script `text` with the values `overrides` of its variables, the
/// rows sorted.
async fn sorted_with(text: &str, overrides: &[(&str, i64)]) -> Vec<String> {
    let mut lines = ordered_with(text, overrides).await;
    if lines.len() > 1 {
        lines[1..].sort();
    }
    lines
}

/// The header and the rows of the script `text` with the values `overrides` of its variables, in
/// their order, or no lines for no rows.
async fn ordered_with(text: &str, overrides: &[(&str, i64)]) -> Vec<String> {
    let overrides: Overrides = (overrides.iter())
        .map(|(name, value)| (name.to_string(), ScalarValue::from(*value)))
        .collect();
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    let frame = (analysis.dataframe_with(&pass::session(), &overrides).await)
        .unwrap_or_else(|error| panic!("{text}: {error}"));
    let batches = (frame.collect().await).unwrap_or_else(|error| panic!("{text}: {error}"));
    match batches.iter().map(|batch| batch.num_rows()).sum::<usize>() {
        0 => Vec::new(),
        _ => lines(&pretty_format_batches(&batches).unwrap().to_string()),
    }
}

/// The one error of `text`: its message, and the text at it.
fn error(text: &str) -> (String, String) {
    let errors = pass::errors(text);
    assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    errors.into_iter().next().unwrap()
}

#[tokio::test]
async fn each_condition_selects_its_branch() {
    let branches = "THEN (|> WHERE x = 1) WHEN {second} THEN (|> WHERE x = 2) ELSE (|> WHERE x = 3) END |> SELECT x";
    for (first, second, want) in [
        // Literals: a `NULL` condition passes on, as a `FALSE` one does.
        ("TRUE", "TRUE", "1"),
        ("FALSE", "TRUE", "2"),
        ("NULL", "FALSE", "3"),
        // Uncorrelated subqueries: scalar, `EXISTS`, and `IN`.
        ("(FROM u |> AGGREGATE MAX(x)) > 3", "TRUE", "1"),
        (
            "EXISTS (FROM u |> WHERE x > 10)",
            "4 IN (FROM u |> SELECT x)",
            "2",
        ),
        (
            "EXISTS (FROM u |> WHERE x > 10)",
            "5 IN (FROM u |> SELECT x)",
            "3",
        ),
    ] {
        let text = format!(
            "FROM t |> CASE WHEN {first} {}",
            branches.replace("{second}", second)
        );
        assert_eq!(sorted(&text).await, ["x", want], "{text}");
    }
    // A pipe `WITH` name of the same query.
    let text = "FROM t |> WITH w AS (FROM u |> WHERE x = 4) |> CASE WHEN EXISTS (FROM w) THEN (|> WHERE x = 1) ELSE () END |> SELECT x";
    assert_eq!(sorted(text).await, ["x", "1"], "{text}");
}

#[tokio::test]
async fn a_variable_and_a_parameter_select_a_branch() {
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t |> CASE WHEN pick = 1 THEN (|> WHERE x = 1) WHEN pick = 2 THEN (|> WHERE x = 2) ELSE (|> WHERE x = 3) END |> SELECT x";
    for (pick, want) in [(1, "1"), (2, "2"), (7, "3")] {
        assert_eq!(
            sorted_with(text, &[("pick", pick)]).await,
            ["x", want],
            "{pick}"
        );
    }
    let text =
        "FROM t |> CASE WHEN @pick = 1 THEN (|> WHERE x = 1) ELSE (|> WHERE x = 3) END |> SELECT x";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ctx = pass::session();
    let query = (analysis
        .planned_query(&Default::default(), &ctx, &Overrides::new())
        .await)
        .unwrap();
    for (pick, want) in [(1, "1"), (2, "3")] {
        let params = datafusion::common::ParamValues::Map(
            [("pick".to_string(), ScalarValue::from(pick).into())].into(),
        );
        let plan = query.plan.clone().with_param_values(params).unwrap();
        let batches = (ctx
            .execute_logical_plan(plan)
            .await
            .unwrap()
            .collect()
            .await)
            .unwrap();
        let table = pretty_format_batches(&batches).unwrap().to_string();
        assert_eq!(lines(&table), ["x", want], "{pick}");
    }
}

#[tokio::test]
async fn the_rows_keep_the_order_of_the_selected_branch() {
    for (text, want) in [
        (
            "FROM t |> CASE WHEN TRUE THEN (|> ORDER BY x DESC) ELSE (|> ORDER BY s) END |> SELECT x",
            vec!["x", "3", "2", "1"],
        ),
        // An operator after the `CASE` keeps the order, and a `LIMIT` takes its first rows.
        (
            "FROM t |> CASE WHEN TRUE THEN (|> ORDER BY x DESC) ELSE (|> ORDER BY s) END |> WHERE x < 3 |> SELECT x",
            vec!["x", "2", "1"],
        ),
        (
            "FROM t |> CASE WHEN FALSE THEN () ELSE (|> ORDER BY x DESC) END |> LIMIT 1 |> SELECT x",
            vec!["x", "3"],
        ),
        // A branch keeps the order of the input.
        (
            "FROM t |> ORDER BY x DESC |> CASE WHEN TRUE THEN (|> LIMIT 2) ELSE () END |> SELECT x",
            vec!["x", "3", "2"],
        ),
        (
            "FROM t |> ORDER BY x DESC |> CASE WHEN TRUE THEN () ELSE () END |> SELECT x",
            vec!["x", "3", "2", "1"],
        ),
    ] {
        assert_eq!(ordered(text).await, want, "{text}");
    }
}

#[tokio::test]
async fn the_branches_share_names_and_types() {
    for (text, want) in [
        // An empty input still gives the one row of an aggregate.
        (
            "FROM t |> WHERE x > 10 |> CASE WHEN TRUE THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) + 100 AS n) END",
            vec!["n", "0"],
        ),
        // Each column takes the common type of its columns.
        (
            "FROM t |> CASE WHEN TRUE THEN (|> SELECT x) ELSE (|> SELECT 1.5 AS x) END",
            vec!["x", "1.0", "2.0", "3.0"],
        ),
        (
            "FROM t |> CASE WHEN FALSE THEN (|> SELECT x) ELSE (|> SELECT 1.5 AS x |> LIMIT 1) END",
            vec!["x", "1.5"],
        ),
        // A nested `CASE`.
        (
            "FROM t |> CASE WHEN TRUE THEN (|> CASE WHEN FALSE THEN (|> WHERE x = 1) ELSE (|> WHERE x = 2) END) ELSE () END |> SELECT x",
            vec!["x", "2"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
}

#[tokio::test]
async fn the_range_variables_of_the_input_end_at_the_case() {
    for (text, want) in [
        // Two range variables, with columns of the same names, and a hidden column of one.
        (
            "FROM t AS a CROSS JOIN u AS b |> DROP s |> CASE WHEN TRUE THEN (|> WHERE a.x = 1 AND b.x = 2 |> SELECT a.s AS sa, b.s AS sb, b.x) ELSE (|> SELECT 'n' AS sa, 'n' AS sb, 0 AS x) END",
            vec!["sa sb x", "a b 2"],
        ),
        (
            "FROM t AS a |> DROP s |> CASE WHEN FALSE THEN (|> SELECT 'z' AS s) ELSE (|> SELECT a.s) END",
            vec!["s", "", "a", "b"],
        ),
        // `AS` names the result again.
        (
            "FROM t AS a |> CASE WHEN TRUE THEN () ELSE () END |> AS a |> WHERE a.x = 2 |> SELECT a.s",
            vec!["s", "b"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
    let text = "FROM t AS a |> CASE WHEN TRUE THEN () ELSE () END |> SELECT a.x";
    assert_eq!(
        error(text),
        (
            "CASE ends the range variables of its input".into(),
            "a".into()
        )
    );
    let analysis = pass::analysis(text);
    assert_eq!(
        analysis.diagnostics[0].help.as_deref(),
        Some("add `|> AS a` after the CASE")
    );
}

#[tokio::test]
async fn a_case_in_a_recursive_term_runs_over_each_run() {
    let text = "DECLARE step INT64 DEFAULT 1;\nFROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> CASE WHEN step = 1 THEN (|> SELECT n + 1 AS n) ELSE (|> SELECT n + 2 AS n) END)";
    assert_eq!(
        sorted_with(text, &[("step", 1)]).await,
        ["n", "0", "1", "2", "3"]
    );
    assert_eq!(
        sorted_with(text, &[("step", 2)]).await,
        ["n", "0", "2", "4"]
    );
    // The rules of the term apply inside each branch.
    assert_eq!(
        error("FROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> CASE WHEN TRUE THEN (|> AGGREGATE COUNT(*) AS n) ELSE () END)"),
        (
            "A subquery containing a recursive reference must not use DISTINCT, GROUP BY, or any aggregate function".into(),
            "(".into()
        )
    );
}

#[test]
fn each_error_is_at_its_place() {
    let enclosing = "avenger-sql runs no pipe CASE that reads a column of an enclosing query";
    for (text, message, at) in [
        (
            "FROM t |> CASE WHEN 1 THEN () ELSE () END",
            "Pipe CASE condition expression should return type BOOL, but returns INT64",
            "1",
        ),
        (
            "FROM t |> CASE WHEN COUNT(*) > 1 THEN () ELSE () END",
            "Aggregate function COUNT not allowed in Pipe CASE condition expression",
            "COUNT(*)",
        ),
        (
            "FROM t |> CASE WHEN ROW_NUMBER() OVER () = 1 THEN () ELSE () END",
            "Analytic function ROW_NUMBER not allowed in Pipe CASE condition expression",
            "ROW_NUMBER() OVER ()",
        ),
        (
            "FROM t |> CASE WHEN TRUE THEN () WHEN EXISTS (FROM u |> WHERE u.x = t.x) THEN () ELSE () END",
            "CASE runs no condition with a subquery that reads a column of its input",
            "EXISTS (FROM u |> WHERE u.x = t.x)",
        ),
        (
            "FROM t |> CASE WHEN TRUE THEN (|> SELECT x AS size) ELSE (|> SELECT x AS sizes) END",
            "Branch 2 of CASE has column sizes where branch 1 has size",
            "(|> SELECT x AS sizes)",
        ),
        (
            "FROM t |> CASE WHEN TRUE THEN (|> SELECT x) WHEN FALSE THEN () ELSE () END",
            "Branch 2 of CASE has 2 columns where branch 1 has 1 column",
            "()",
        ),
        (
            "FROM t |> CASE WHEN TRUE THEN (|> SELECT x) ELSE (|> SELECT s AS x) END",
            "Column x of the branches of CASE has incompatible types: INT64, STRING",
            "CASE",
        ),
        (
            "FROM t |> WHERE EXISTS (FROM u |> CASE WHEN t.x > 1 THEN () ELSE () END)",
            enclosing,
            "t.x > 1",
        ),
        (
            "FROM t |> WHERE EXISTS (FROM u |> CASE WHEN TRUE THEN (|> WHERE u.x = t.x) ELSE () END)",
            enclosing,
            "CASE",
        ),
    ] {
        assert_eq!(error(text), (message.into(), at.into()), "{text}");
    }
}

#[tokio::test]
async fn a_branch_runs_a_subquery_that_reads_its_rows() {
    let text =
        "FROM t |> CASE WHEN TRUE THEN (|> WHERE EXISTS (FROM u |> WHERE u.x = t.x)) ELSE () END |> SELECT x";
    assert_eq!(sorted(text).await, ["x", "2", "3"], "{text}");
}

#[tokio::test]
async fn the_case_of_a_view_of_another_script_keeps_its_own_choice() {
    use avenger_sql::library::Library;
    let parse = avenger_sql_syntax::parse_module(
        "MODULE views; CREATE PUBLIC VIEW v AS FROM t |> CASE WHEN TRUE THEN (|> WHERE x = 1) ELSE (|> WHERE x = 2) END",
    );
    let analysis = avenger_sql::analyze_module(
        &parse.syntax(),
        &pass::catalog(),
        &Library::new(),
        &Default::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let plan = (analysis.relations.into_iter().map(|(_, d)| d))
        .find_map(|definition| match definition.kind {
            avenger_sql::data::DefinitionKind::View { plan } => plan,
            _ => None,
        })
        .expect("the plan of the view");
    let view = datafusion::datasource::ViewTable::new(plan, None);
    let catalog = pass::catalog().with_table(&["v"], std::sync::Arc::new(view));
    // Both CASE operators are outermost, so their selectors run in the same round of the choice.
    let text = "FROM t |> CASE WHEN FALSE THEN (|> WHERE x = 1) ELSE (|> WHERE x = 3) END |> SELECT x AS q |> CROSS JOIN v AS w |> SELECT q, w.x AS wx";
    let batches = (pass::run_in(&pass::session(), &catalog, text).await)
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    let table = pretty_format_batches(&batches).unwrap().to_string();
    assert_eq!(lines(&table), ["q wx", "3 1"]);
}

#[tokio::test]
async fn a_per_row_condition_sends_each_row_to_one_branch() {
    for (text, want) in [
        (
            "FROM t |> CASE WHEN x = 1 THEN (|> SELECT x, 'one' AS w) WHEN x = 2 THEN (|> SELECT x, 'two' AS w) ELSE (|> SELECT x, 'other' AS w) END",
            vec!["x w", "1 one", "2 two", "3 other"],
        ),
        // `NULL` passes the row on, as `FALSE` does.
        (
            "FROM t |> CASE WHEN s = 'a' THEN (|> SELECT x, 'a' AS w) ELSE (|> SELECT x, 'else' AS w) END",
            vec!["x w", "1 a", "2 else", "3 else"],
        ),
        // A row goes to the first branch whose condition holds, and to no other.
        (
            "FROM t |> CASE WHEN x >= 2 THEN () WHEN x >= 1 THEN () ELSE () END",
            vec!["x s", "1 a", "2 b", "3 "],
        ),
        // A scalar condition after a per-row one stays per-row.
        (
            "FROM t |> CASE WHEN x = 1 THEN (|> SELECT x, 'p' AS w) WHEN TRUE THEN (|> SELECT x, 's' AS w) ELSE (|> SELECT x, 'e' AS w) END",
            vec!["x w", "1 p", "2 s", "3 s"],
        ),
        // A branch that no row reaches gives no row of an aggregate, and one with groups needs no
        // guard.
        (
            "FROM t |> CASE WHEN x > 10 THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) AS n) END",
            vec!["n", "3"],
        ),
        (
            "FROM t |> CASE WHEN x > 1 THEN (|> AGGREGATE COUNT(*) AS n GROUP BY s |> SELECT n) WHEN x > 10 THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) + 10 AS n) END",
            vec!["n", "1", "1", "11"],
        ),
        // A branch sees the range variables of the input.
        (
            "FROM t AS a |> DROP s |> CASE WHEN a.x = 1 THEN (|> SELECT a.s) ELSE (|> SELECT 'z' AS s) END",
            vec!["s", "a", "z", "z"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
    // An `ORDER BY` that ends a per-row branch has a warning.
    let text = "FROM t |> CASE WHEN x = 1 THEN (|> ORDER BY x) ELSE () END";
    let analysis = pass::analysis(text);
    let warnings: Vec<(&str, &str)> = (analysis.warnings.iter())
        .map(|warning| {
            let range = std::ops::Range::<usize>::from(warning.range);
            (warning.message.as_str(), &text[range])
        })
        .collect();
    assert_eq!(
        warnings,
        [(
            "The rows of a branch of a per-row CASE have no order after the CASE",
            "|> ORDER BY x"
        )]
    );
}

#[tokio::test]
async fn a_mixed_case_selects_by_its_scalar_conditions_first() {
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t AS a |> CASE WHEN pick = 1 THEN (|> ORDER BY a.x DESC |> SELECT a.s) WHEN a.x = 1 THEN (|> SELECT a.s) ELSE (|> SELECT 'z' AS s) END";
    // The scalar branch keeps its order, and the per-row part reads the leaf.
    assert_eq!(
        ordered_with(text, &[("pick", 1)]).await,
        ["s", "", "b", "a"]
    );
    assert_eq!(
        sorted_with(text, &[("pick", 2)]).await,
        ["s", "a", "z", "z"]
    );
    // A scalar branch over no rows gives its row of an aggregate, and a per-row one gives none.
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t |> WHERE x > 10 |> CASE WHEN pick = 1 THEN (|> AGGREGATE COUNT(*) AS n) WHEN x = 1 THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) + 100 AS n) END";
    assert_eq!(sorted_with(text, &[("pick", 1)]).await, ["n", "0"]);
    assert!(sorted_with(text, &[("pick", 2)]).await.is_empty());
    // A scalar `CASE` inside a per-row branch selects by its variable.
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t |> CASE WHEN x = 1 THEN (|> CASE WHEN pick = 1 THEN (|> SELECT x, 'a' AS w) ELSE (|> SELECT x, 'b' AS w) END) ELSE (|> SELECT x, 'e' AS w) END";
    assert_eq!(
        sorted_with(text, &[("pick", 1)]).await,
        ["x w", "1 a", "2 e", "3 e"]
    );
    assert_eq!(
        sorted_with(text, &[("pick", 2)]).await,
        ["x w", "1 b", "2 e", "3 e"]
    );
}

#[test]
fn a_per_row_case_takes_no_input_of_the_recursive_reference() {
    let message = "A per-row CASE takes no input that reads the recursive reference";
    for (text, at) in [
        (
            "FROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> CASE WHEN n = 1 THEN (|> SELECT n + 1 AS n) ELSE (|> SELECT n + 2 AS n) END)",
            "n = 1",
        ),
        (
            "DECLARE pick INT64 DEFAULT 1;\nFROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> CASE WHEN pick = 1 THEN (|> SELECT n + 1 AS n) WHEN n > 1 THEN (|> SELECT n + 2 AS n) ELSE (|> SELECT n + 3 AS n) END)",
            "n > 1",
        ),
    ] {
        assert_eq!(error(text), (message.into(), at.into()), "{text}");
        let analysis = pass::analysis(text);
        assert_eq!(
            analysis.diagnostics[0].help.as_deref(),
            Some("write the choice with a CASE expression or WHERE")
        );
    }
}

#[test]
fn a_per_row_condition_takes_no_in_or_exists_of_a_subquery() {
    let message = "A per-row condition of CASE takes no IN or EXISTS of a subquery";
    for (text, at) in [
        (
            "FROM t |> CASE WHEN x IN (FROM u |> SELECT x) THEN () ELSE () END",
            "x IN (FROM u |> SELECT x)",
        ),
        (
            "FROM t |> CASE WHEN x = 1 OR x NOT IN (FROM u |> SELECT x) THEN () ELSE () END",
            "x = 1 OR x NOT IN (FROM u |> SELECT x)",
        ),
        // A condition after a per-row one is per-row, so its `EXISTS` is too.
        (
            "FROM t |> CASE WHEN x = 1 THEN () WHEN EXISTS (FROM u |> WHERE x > 10) THEN () ELSE () END",
            "EXISTS (FROM u |> WHERE x > 10)",
        ),
    ] {
        assert_eq!(error(text), (message.into(), at.into()), "{text}");
        let analysis = pass::analysis(text);
        assert_eq!(
            analysis.diagnostics[0].help.as_deref(),
            Some("join the rows of the subquery before the CASE, and test a column of the join")
        );
    }
}

#[tokio::test]
async fn a_per_row_condition_runs_scalar_subqueries_and_nests() {
    for (text, want) in [
        // An `EXISTS` before the first per-row condition is scalar.
        (
            "FROM t |> CASE WHEN EXISTS (FROM u |> WHERE x > 10) THEN (|> SELECT x, 'big' AS w) WHEN x = 1 THEN (|> SELECT x, 'one' AS w) ELSE (|> SELECT x, 'else' AS w) END",
            vec!["x w", "1 one", "2 else", "3 else"],
        ),
        (
            "FROM t |> CASE WHEN x > (FROM u |> AGGREGATE MIN(x)) THEN (|> SELECT x, 'above' AS w) ELSE (|> SELECT x, 'not' AS w) END",
            vec!["x w", "1 not", "2 not", "3 above"],
        ),
        // The same over an input that stays shared, which no rule computes again in place.
        (
            "FROM t |> AGGREGATE COUNT(*) AS c GROUP BY x |> CASE WHEN x > (FROM u |> AGGREGATE MIN(x)) THEN (|> SELECT x, 'above' AS w) WHEN x = (FROM u |> AGGREGATE MIN(x)) THEN (|> SELECT x, 'at' AS w) ELSE (|> SELECT x, 'below' AS w) END",
            vec!["x w", "1 below", "2 at", "3 above"],
        ),
        // A per-row `CASE` in a per-row branch.
        (
            "FROM t |> CASE WHEN x > 1 THEN (|> CASE WHEN x = 2 THEN (|> SELECT x, 'two' AS w) ELSE (|> SELECT x, 'three' AS w) END) ELSE (|> SELECT x, 'one' AS w) END",
            vec!["x w", "1 one", "2 two", "3 three"],
        ),
        // A subquery of a branch that reads the rows of its arm.
        (
            "FROM t |> CASE WHEN x > 1 THEN (|> WHERE EXISTS (FROM u |> WHERE u.x = t.x)) ELSE () END |> SELECT x",
            vec!["x", "1", "2", "3"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
    let text = "DECLARE pick INT64 DEFAULT 2;\nFROM t |> CASE WHEN pick = 1 THEN () WHEN x > 2 THEN (|> WHERE EXISTS (FROM u |> WHERE u.x = t.x)) ELSE (|> WHERE x = 1) END |> SELECT x";
    assert_eq!(sorted_with(text, &[("pick", 2)]).await, ["x", "1", "3"]);
}

#[tokio::test]
async fn omitted_case_fallback_uses_only_unmatched_rows() {
    assert_eq!(
        sorted("FROM t |> CASE WHEN x = 1 THEN (|> WHERE FALSE) END |> SELECT x").await,
        ["x", "2", "3"]
    );
    assert_eq!(ordered("FROM t |> LIMIT 1 |> SELECT 1 AS x |> CASE WHEN NULL THEN () WHEN TRUE THEN (|> CASE WHEN FALSE THEN (|> WHERE FALSE) END) END").await, ["x","1"]);
    for field in ["1 AS y", "'a' AS x"] {
        let sql = format!(
            "FROM t |> LIMIT 1 |> SELECT 1 AS x |> CASE WHEN TRUE THEN (|> SELECT {field}) END"
        );
        let (message, at) = error(&sql);
        assert!(message.contains("Omitting ELSE"), "{message}");
        assert_eq!(at, "END");
    }
    let (message, at) = error(
        "FROM t |> SELECT x |> CASE WHEN TRUE THEN () WHEN FALSE THEN (|> SELECT 'a' AS x) END",
    );
    assert!(message.contains("incompatible types"), "{message}");
    assert_eq!(at, "CASE");
}

#[tokio::test]
async fn static_if_splices_one_branch() {
    for test in [
        "TRUE",
        "5 / 2 = 2.5",
        "1 / 0 > 2.0",
        "CAST(1.5 AS INT64) = 2",
        "CAST(1.0 AS STRING) = '1'",
        "9223372036854775807 + 1 < 0",
        "SAFE_CAST('x' AS INT64) IS NULL",
    ] {
        let text = format!("FROM t AS a |> ORDER BY x DESC |> IF {test} THEN (|> SELECT a.x AS n) ELSEIF CAST('x' AS INT64) = 1 THEN (|> SELECT absent) |> LIMIT 1");
        assert_eq!(ordered(&text).await, ["n", "3"], "{test}");
    }
    assert_eq!(ordered("FROM t AS a |> IF NULL THEN (|> CROSS JOIN absent) ELSEIF FALSE THEN (|> SELECT missing) |> SELECT a.x |> ORDER BY x").await, ["x","1","2","3"]);
    for guard in [
        "1",
        "NULL = 1",
        "NOT NULL",
        "x > 0",
        "TRUE OR RAND() > 0",
        "EXISTS (FROM u)",
        "@unknown",
    ] {
        let sql = format!("FROM t |> IF TRUE THEN () ELSEIF {guard} THEN ()");
        assert!(!pass::errors(&sql).is_empty(), "{guard}");
    }
    assert!(!pass::errors("FROM t |> IF CAST('x' AS INT64) = 1 THEN ()").is_empty());
}

#[tokio::test]
async fn specialize_each_call_and_preserve_argument_provenance() {
    let defs = "CREATE TABLE FUNCTION pick(detail BOOL DEFAULT FALSE) AS (FROM t |> IF detail THEN (|> SELECT x) ELSE (|> AGGREGATE COUNT(*) AS n));
        CREATE TABLE FUNCTION forward(flag BOOL) AS (FROM pick(detail => flag));";
    let sql = format!(
        "{defs} FROM forward(TRUE) AS a |> CROSS JOIN forward(FALSE) AS b |> SELECT x, n |> ORDER BY x"
    );
    assert_eq!(ordered(&sql).await, ["x n", "1 3", "2 3", "3 3"]);
    for call in ["pick()", "forward(NULL)"] {
        assert_eq!(ordered(&format!("{defs} FROM {call}")).await, ["n", "3"]);
    }
    let dynamic = format!("DECLARE show BOOL DEFAULT TRUE; {defs} FROM forward(show)");
    let (message, location) = error(&dynamic);
    assert!(message.contains("pipe CASE"), "{message}");
    assert_eq!(location, "show");
    for sql in [
        "CREATE TABLE FUNCTION f(flag BOOL) AS (FROM t |> IF flag THEN () ELSEIF 1 THEN ());",
        "CREATE TABLE FUNCTION f(flag BOOL) AS (FROM missing |> IF flag THEN ());",
        "CREATE FUNCTION g() AS (TRUE); CREATE TABLE FUNCTION f(b BOOL DEFAULT g()) AS (FROM t |> IF b THEN ()); FROM f()",
    ] {
        assert!(!pass::errors(sql).is_empty(), "{sql}");
    }
    let hidden = format!("CREATE FUNCTION f() AS (TRUE); {defs} FROM forward(f())");
    assert!(!pass::errors(&hidden).is_empty());
}

#[tokio::test]
async fn inactive_arms_create_no_reads_or_instances() {
    let text = "CREATE COMPONENT child() BEGIN DECLARE local_value INT64 DEFAULT 1; FROM t |> AGGREGATE mark_text(text => 'hi') AS chart; END;
    FROM t |> IF FALSE THEN (|> SELECT child() AS chart) ELSE (|> SELECT x)";
    let skipped = pass::analysis(text);
    assert!(skipped.diagnostics.is_empty(), "{:?}", skipped.diagnostics);
    let direct = pass::analysis(&format!(
        "{}SELECT x",
        text.split("IF FALSE").next().unwrap()
    ));
    assert_eq!(skipped.statements.len(), direct.statements.len());
    let selected = pass::analysis(&text.replace("IF FALSE", "IF TRUE"));
    assert!(
        selected.diagnostics.is_empty(),
        "{:?}",
        selected.diagnostics
    );
    assert!(selected.statements.len() > skipped.statements.len());
    let recursive = "FROM t |> WITH RECURSIVE r AS (FROM t |> IF FALSE THEN (|> CROSS JOIN r)) |> CROSS JOIN r AS a |> AGGREGATE COUNT(*) AS n";
    assert_eq!(ordered(recursive).await, ["n", "9"]);
}

#[test]
fn imported_constants_preserve_static_eligibility() {
    let catalog = pass::catalog().with_module(&["m"], "MODULE m; CREATE PRIVATE CONSTANT detail = TRUE; CREATE PUBLIC TABLE FUNCTION pick(flag BOOL) AS (FROM t |> IF detail AND flag THEN (|> SELECT x) ELSE (|> SELECT missing));");
    let script = "IMPORT MODULE m; DECLARE detail BOOL DEFAULT FALSE; FROM m.pick(TRUE)";
    let called = pass::analysis_in(&catalog, script);
    assert!(called.diagnostics.is_empty(), "{:?}", called.diagnostics);

    let module = avenger_sql_syntax::parse_module("MODULE m; CREATE PUBLIC VIEW v AS FROM t |> IF detail THEN (|> SELECT x) ELSE (|> SELECT absent); CREATE PUBLIC CONSTANT detail = TRUE;");
    assert!(module.ok(), "{:?}", module.diagnostics());
    let analysis = avenger_sql::analyze_module(
        &module.syntax(),
        &pass::catalog(),
        &avenger_sql::library::Library::new(),
        &Default::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}
