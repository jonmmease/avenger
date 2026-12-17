//! The pipe `IF`: the branch that each scalar condition selects, the branch of each row of the
//! per-row conditions, the order and the types of the rows, the range variables inside and after
//! it, and its errors, each at its place.

mod pass;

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
    let branches = "THEN (|> WHERE x = 1) ELSEIF {second} THEN (|> WHERE x = 2) ELSE (|> WHERE x = 3) |> SELECT x";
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
            "FROM t |> IF {first} {}",
            branches.replace("{second}", second)
        );
        assert_eq!(sorted(&text).await, ["x", want], "{text}");
    }
    // A pipe `WITH` name of the same query.
    let text = "FROM t |> WITH w AS (FROM u |> WHERE x = 4) |> IF EXISTS (FROM w) THEN (|> WHERE x = 1) ELSE () |> SELECT x";
    assert_eq!(sorted(text).await, ["x", "1"], "{text}");
}

#[tokio::test]
async fn a_variable_and_a_parameter_select_a_branch() {
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t |> IF pick = 1 THEN (|> WHERE x = 1) ELSEIF pick = 2 THEN (|> WHERE x = 2) ELSE (|> WHERE x = 3) |> SELECT x";
    for (pick, want) in [(1, "1"), (2, "2"), (7, "3")] {
        assert_eq!(
            sorted_with(text, &[("pick", pick)]).await,
            ["x", want],
            "{pick}"
        );
    }
    let text = "FROM t |> IF @pick = 1 THEN (|> WHERE x = 1) ELSE (|> WHERE x = 3) |> SELECT x";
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
            "FROM t |> IF TRUE THEN (|> ORDER BY x DESC) ELSE (|> ORDER BY s) |> SELECT x",
            vec!["x", "3", "2", "1"],
        ),
        // An operator after the `IF` keeps the order, and a `LIMIT` takes its first rows.
        (
            "FROM t |> IF TRUE THEN (|> ORDER BY x DESC) ELSE (|> ORDER BY s) |> WHERE x < 3 |> SELECT x",
            vec!["x", "2", "1"],
        ),
        (
            "FROM t |> IF FALSE THEN () ELSE (|> ORDER BY x DESC) |> LIMIT 1 |> SELECT x",
            vec!["x", "3"],
        ),
        // A branch keeps the order of the input.
        (
            "FROM t |> ORDER BY x DESC |> IF TRUE THEN (|> LIMIT 2) ELSE () |> SELECT x",
            vec!["x", "3", "2"],
        ),
        (
            "FROM t |> ORDER BY x DESC |> IF TRUE THEN () ELSE () |> SELECT x",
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
            "FROM t |> WHERE x > 10 |> IF TRUE THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) + 100 AS n)",
            vec!["n", "0"],
        ),
        // Each column takes the common type of its columns.
        (
            "FROM t |> IF TRUE THEN (|> SELECT x) ELSE (|> SELECT 1.5 AS x)",
            vec!["x", "1.0", "2.0", "3.0"],
        ),
        (
            "FROM t |> IF FALSE THEN (|> SELECT x) ELSE (|> SELECT 1.5 AS x |> LIMIT 1)",
            vec!["x", "1.5"],
        ),
        // A nested `IF`.
        (
            "FROM t |> IF TRUE THEN (|> IF FALSE THEN (|> WHERE x = 1) ELSE (|> WHERE x = 2)) ELSE () |> SELECT x",
            vec!["x", "2"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
}

#[tokio::test]
async fn the_range_variables_of_the_input_end_at_the_if() {
    for (text, want) in [
        // Two range variables, with columns of the same names, and a hidden column of one.
        (
            "FROM t AS a CROSS JOIN u AS b |> DROP s |> IF TRUE THEN (|> WHERE a.x = 1 AND b.x = 2 |> SELECT a.s AS sa, b.s AS sb, b.x) ELSE (|> SELECT 'n' AS sa, 'n' AS sb, 0 AS x)",
            vec!["sa sb x", "a b 2"],
        ),
        (
            "FROM t AS a |> DROP s |> IF FALSE THEN (|> SELECT 'z' AS s) ELSE (|> SELECT a.s)",
            vec!["s", "", "a", "b"],
        ),
        // `AS` names the result again.
        (
            "FROM t AS a |> IF TRUE THEN () ELSE () |> AS a |> WHERE a.x = 2 |> SELECT a.s",
            vec!["s", "b"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
    let text = "FROM t AS a |> IF TRUE THEN () ELSE () |> SELECT a.x";
    assert_eq!(
        error(text),
        (
            "IF ends the range variables of its input".into(),
            "a".into()
        )
    );
    let analysis = pass::analysis(text);
    assert_eq!(
        analysis.diagnostics[0].help.as_deref(),
        Some("add `|> AS a` after the IF")
    );
}

#[tokio::test]
async fn an_if_in_a_recursive_term_runs_over_each_run() {
    let text = "DECLARE step INT64 DEFAULT 1;\nFROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> IF step = 1 THEN (|> SELECT n + 1 AS n) ELSE (|> SELECT n + 2 AS n))";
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
        error("FROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> IF TRUE THEN (|> AGGREGATE COUNT(*) AS n) ELSE ())"),
        (
            "A subquery containing a recursive reference must not use DISTINCT, GROUP BY, or any aggregate function".into(),
            "(".into()
        )
    );
}

#[test]
fn each_error_is_at_its_place() {
    let enclosing = "avenger-sql runs no pipe IF that reads a column of an enclosing query";
    for (text, message, at) in [
        (
            "FROM t |> IF 1 THEN () ELSE ()",
            "Pipe IF condition expression should return type BOOL, but returns INT64",
            "1",
        ),
        (
            "FROM t |> IF COUNT(*) > 1 THEN () ELSE ()",
            "Aggregate function COUNT not allowed in Pipe IF condition expression",
            "COUNT(*)",
        ),
        (
            "FROM t |> IF ROW_NUMBER() OVER () = 1 THEN () ELSE ()",
            "Analytic function ROW_NUMBER not allowed in Pipe IF condition expression",
            "ROW_NUMBER() OVER ()",
        ),
        (
            "FROM t |> IF TRUE THEN () ELSEIF EXISTS (FROM u |> WHERE u.x = t.x) THEN () ELSE ()",
            "IF runs no condition with a subquery that reads a column of its input",
            "EXISTS (FROM u |> WHERE u.x = t.x)",
        ),
        (
            "FROM t |> IF TRUE THEN (|> SELECT x AS size) ELSE (|> SELECT x AS sizes)",
            "Branch 2 of IF has column sizes where branch 1 has size",
            "(|> SELECT x AS sizes)",
        ),
        (
            "FROM t |> IF TRUE THEN (|> SELECT x) ELSEIF FALSE THEN () ELSE ()",
            "Branch 2 of IF has 2 columns where branch 1 has 1 column",
            "()",
        ),
        (
            "FROM t |> IF TRUE THEN (|> SELECT x) ELSE (|> SELECT s AS x)",
            "Column x of the branches of IF has incompatible types: INT64, STRING",
            "IF",
        ),
        (
            "FROM t |> WHERE EXISTS (FROM u |> IF t.x > 1 THEN () ELSE ())",
            enclosing,
            "t.x > 1",
        ),
        (
            "FROM t |> WHERE EXISTS (FROM u |> IF TRUE THEN (|> WHERE u.x = t.x) ELSE ())",
            enclosing,
            "IF",
        ),
    ] {
        assert_eq!(error(text), (message.into(), at.into()), "{text}");
    }
}

#[test]
fn an_if_without_else_has_a_fix() {
    let text = "FROM t |> IF TRUE THEN (|> WHERE x = 1) |> SELECT x";
    assert_eq!(error(text), ("IF requires ELSE".into(), "IF".into()));
    let analysis = pass::analysis(text);
    let diagnostic = &analysis.diagnostics[0];
    assert_eq!(diagnostic.help.as_deref(), Some("add `ELSE ()`"));
    let [fix] = diagnostic.fixes.as_slice() else {
        panic!("{:?}", diagnostic.fixes);
    };
    let mut fixed = text.to_string();
    for edit in fix.edits.iter().rev() {
        fixed.replace_range(
            std::ops::Range::<usize>::from(edit.range),
            &edit.replacement,
        );
    }
    assert_eq!(
        fixed,
        "FROM t |> IF TRUE THEN (|> WHERE x = 1) ELSE () |> SELECT x"
    );
    assert!(pass::errors(&fixed).is_empty(), "{fixed}");
}

#[tokio::test]
async fn a_branch_runs_a_subquery_that_reads_its_rows() {
    let text =
        "FROM t |> IF TRUE THEN (|> WHERE EXISTS (FROM u |> WHERE u.x = t.x)) ELSE () |> SELECT x";
    assert_eq!(sorted(text).await, ["x", "2", "3"], "{text}");
}

#[tokio::test]
async fn the_if_of_a_view_of_another_script_keeps_its_own_choice() {
    use avenger_sql::library::Library;
    let parse = avenger_sql_syntax::parse_module(
        "MODULE views; CREATE PUBLIC VIEW v AS FROM t |> IF TRUE THEN (|> WHERE x = 1) ELSE (|> WHERE x = 2)",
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
    // Both IFs are outermost, so their selectors run in the same round of the choice.
    let text = "FROM t |> IF FALSE THEN (|> WHERE x = 1) ELSE (|> WHERE x = 3) |> SELECT x AS q |> CROSS JOIN v AS w |> SELECT q, w.x AS wx";
    let batches = (pass::run_in(&pass::session(), &catalog, text).await)
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    let table = pretty_format_batches(&batches).unwrap().to_string();
    assert_eq!(lines(&table), ["q wx", "3 1"]);
}

#[tokio::test]
async fn a_per_row_condition_sends_each_row_to_one_branch() {
    for (text, want) in [
        (
            "FROM t |> IF x = 1 THEN (|> SELECT x, 'one' AS w) ELSEIF x = 2 THEN (|> SELECT x, 'two' AS w) ELSE (|> SELECT x, 'other' AS w)",
            vec!["x w", "1 one", "2 two", "3 other"],
        ),
        // `NULL` passes the row on, as `FALSE` does.
        (
            "FROM t |> IF s = 'a' THEN (|> SELECT x, 'a' AS w) ELSE (|> SELECT x, 'else' AS w)",
            vec!["x w", "1 a", "2 else", "3 else"],
        ),
        // A row goes to the first branch whose condition holds, and to no other.
        (
            "FROM t |> IF x >= 2 THEN () ELSEIF x >= 1 THEN () ELSE ()",
            vec!["x s", "1 a", "2 b", "3 "],
        ),
        // A scalar condition after a per-row one stays per-row.
        (
            "FROM t |> IF x = 1 THEN (|> SELECT x, 'p' AS w) ELSEIF TRUE THEN (|> SELECT x, 's' AS w) ELSE (|> SELECT x, 'e' AS w)",
            vec!["x w", "1 p", "2 s", "3 s"],
        ),
        // A branch that no row reaches gives no row of an aggregate, and one with groups needs no
        // guard.
        (
            "FROM t |> IF x > 10 THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) AS n)",
            vec!["n", "3"],
        ),
        (
            "FROM t |> IF x > 1 THEN (|> AGGREGATE COUNT(*) AS n GROUP BY s |> SELECT n) ELSEIF x > 10 THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) + 10 AS n)",
            vec!["n", "1", "1", "11"],
        ),
        // A branch sees the range variables of the input.
        (
            "FROM t AS a |> DROP s |> IF a.x = 1 THEN (|> SELECT a.s) ELSE (|> SELECT 'z' AS s)",
            vec!["s", "a", "z", "z"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
    // An `ORDER BY` that ends a per-row branch has a warning.
    let text = "FROM t |> IF x = 1 THEN (|> ORDER BY x) ELSE ()";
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
            "The rows of a branch of a per-row IF have no order after the IF",
            "|> ORDER BY x"
        )]
    );
}

#[tokio::test]
async fn a_mixed_if_selects_by_its_scalar_conditions_first() {
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t AS a |> IF pick = 1 THEN (|> ORDER BY a.x DESC |> SELECT a.s) ELSEIF a.x = 1 THEN (|> SELECT a.s) ELSE (|> SELECT 'z' AS s)";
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
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t |> WHERE x > 10 |> IF pick = 1 THEN (|> AGGREGATE COUNT(*) AS n) ELSEIF x = 1 THEN (|> AGGREGATE COUNT(*) AS n) ELSE (|> AGGREGATE COUNT(*) + 100 AS n)";
    assert_eq!(sorted_with(text, &[("pick", 1)]).await, ["n", "0"]);
    assert!(sorted_with(text, &[("pick", 2)]).await.is_empty());
    // A scalar `IF` inside a per-row branch selects by its variable.
    let text = "DECLARE pick INT64 DEFAULT 1;\nFROM t |> IF x = 1 THEN (|> IF pick = 1 THEN (|> SELECT x, 'a' AS w) ELSE (|> SELECT x, 'b' AS w)) ELSE (|> SELECT x, 'e' AS w)";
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
fn a_per_row_if_takes_no_input_of_the_recursive_reference() {
    let message = "A per-row IF takes no input that reads the recursive reference";
    for (text, at) in [
        (
            "FROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> IF n = 1 THEN (|> SELECT n + 1 AS n) ELSE (|> SELECT n + 2 AS n))",
            "n = 1",
        ),
        (
            "DECLARE pick INT64 DEFAULT 1;\nFROM one |> SELECT 0 AS n |> RECURSIVE UNION ALL (|> WHERE n < 3 |> IF pick = 1 THEN (|> SELECT n + 1 AS n) ELSEIF n > 1 THEN (|> SELECT n + 2 AS n) ELSE (|> SELECT n + 3 AS n))",
            "n > 1",
        ),
    ] {
        assert_eq!(error(text), (message.into(), at.into()), "{text}");
        let analysis = pass::analysis(text);
        assert_eq!(
            analysis.diagnostics[0].help.as_deref(),
            Some("write the choice with CASE or WHERE")
        );
    }
}

#[test]
fn a_per_row_condition_takes_no_in_or_exists_of_a_subquery() {
    let message = "A per-row condition of IF takes no IN or EXISTS of a subquery";
    for (text, at) in [
        (
            "FROM t |> IF x IN (FROM u |> SELECT x) THEN () ELSE ()",
            "x IN (FROM u |> SELECT x)",
        ),
        (
            "FROM t |> IF x = 1 OR x NOT IN (FROM u |> SELECT x) THEN () ELSE ()",
            "x = 1 OR x NOT IN (FROM u |> SELECT x)",
        ),
        // A condition after a per-row one is per-row, so its `EXISTS` is too.
        (
            "FROM t |> IF x = 1 THEN () ELSEIF EXISTS (FROM u |> WHERE x > 10) THEN () ELSE ()",
            "EXISTS (FROM u |> WHERE x > 10)",
        ),
    ] {
        assert_eq!(error(text), (message.into(), at.into()), "{text}");
        let analysis = pass::analysis(text);
        assert_eq!(
            analysis.diagnostics[0].help.as_deref(),
            Some("join the rows of the subquery before the IF, and test a column of the join")
        );
    }
}

#[tokio::test]
async fn a_per_row_condition_runs_scalar_subqueries_and_nests() {
    for (text, want) in [
        // An `EXISTS` before the first per-row condition is scalar.
        (
            "FROM t |> IF EXISTS (FROM u |> WHERE x > 10) THEN (|> SELECT x, 'big' AS w) ELSEIF x = 1 THEN (|> SELECT x, 'one' AS w) ELSE (|> SELECT x, 'else' AS w)",
            vec!["x w", "1 one", "2 else", "3 else"],
        ),
        (
            "FROM t |> IF x > (FROM u |> AGGREGATE MIN(x)) THEN (|> SELECT x, 'above' AS w) ELSE (|> SELECT x, 'not' AS w)",
            vec!["x w", "1 not", "2 not", "3 above"],
        ),
        // The same over an input that stays shared, which no rule computes again in place.
        (
            "FROM t |> AGGREGATE COUNT(*) AS c GROUP BY x |> IF x > (FROM u |> AGGREGATE MIN(x)) THEN (|> SELECT x, 'above' AS w) ELSEIF x = (FROM u |> AGGREGATE MIN(x)) THEN (|> SELECT x, 'at' AS w) ELSE (|> SELECT x, 'below' AS w)",
            vec!["x w", "1 below", "2 at", "3 above"],
        ),
        // A per-row `IF` in a per-row branch.
        (
            "FROM t |> IF x > 1 THEN (|> IF x = 2 THEN (|> SELECT x, 'two' AS w) ELSE (|> SELECT x, 'three' AS w)) ELSE (|> SELECT x, 'one' AS w)",
            vec!["x w", "1 one", "2 two", "3 three"],
        ),
        // A subquery of a branch that reads the rows of its arm.
        (
            "FROM t |> IF x > 1 THEN (|> WHERE EXISTS (FROM u |> WHERE u.x = t.x)) ELSE () |> SELECT x",
            vec!["x", "1", "2", "3"],
        ),
    ] {
        assert_eq!(sorted(text).await, want, "{text}");
    }
    let text = "DECLARE pick INT64 DEFAULT 2;\nFROM t |> IF pick = 1 THEN () ELSEIF x > 2 THEN (|> WHERE EXISTS (FROM u |> WHERE u.x = t.x)) ELSE (|> WHERE x = 1) |> SELECT x";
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
