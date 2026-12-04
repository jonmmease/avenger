//! The pipe `IF` of scalar conditions: the branch that each condition selects, the order and the
//! types of its rows, the range variables inside and after it, and its errors, each at its place.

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
    let mut lines = lines(&pretty_format_batches(&batches).unwrap().to_string());
    lines[1..].sort();
    lines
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
    let per_row = "avenger-sql runs no pipe IF with a condition that reads its rows yet";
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
            "FROM t |> IF TRUE THEN () ELSEIF EXISTS (FROM u |> WHERE u.x = t.x) THEN () ELSE ()",
            "IF runs no condition with a subquery that reads a column of its input",
            "EXISTS (FROM u |> WHERE u.x = t.x)",
        ),
        ("FROM t |> IF x > 1 THEN () ELSE ()", per_row, "x > 1"),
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
    use avenger_sql::{analyze_data, library::Library};
    let parse = avenger_sql_syntax::parse_data(
        "CREATE VIEW v AS FROM t |> IF TRUE THEN (|> WHERE x = 1) ELSE (|> WHERE x = 2)",
    );
    let analysis = analyze_data(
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
    let plan = (analysis.definitions.into_iter())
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
