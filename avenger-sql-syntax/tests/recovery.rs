//! Recovery: after an error, the parser reports it, skips what it cannot read, and goes on.

mod common;

use avenger_sql_syntax::{parse, DiagnosticCode, Parse, SyntaxKind::*};
use common::*;

fn recovered(text: &str, errors: usize) -> avenger_sql_syntax::SyntaxNode {
    checked(text, parse(text), errors)
}

/// As [`recovered`], for a data script.
fn recovered_data(text: &str, errors: usize) -> avenger_sql_syntax::SyntaxNode {
    checked(text, parse(text), errors)
}

fn checked(text: &str, parse: Parse, errors: usize) -> avenger_sql_syntax::SyntaxNode {
    assert_eq!(parse.syntax().text().to_string(), text);
    let messages: Vec<_> = parse
        .diagnostics()
        .iter()
        .map(|d| describe(text, d))
        .collect();
    assert_eq!(messages.len(), errors, "{text}: {messages:#?}");
    parse.syntax()
}

#[test]
fn a_missing_expression_leaves_the_next_operator() {
    let root = recovered("FROM t |> WHERE |> SELECT a", 1);
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT a");
}

#[test]
fn a_bad_item_leaves_the_other_items() {
    let root = recovered("FROM t |> SELECT a, , b", 1);
    let items: Vec<_> = nodes(&root, SELECT_ITEM)
        .iter()
        .map(|item| item.text().to_string().trim().to_string())
        .collect();
    assert_eq!(items.last().map(String::as_str), Some("b"));
}

#[test]
fn a_term_that_is_not_closed_keeps_its_operators() {
    let root = recovered("FROM t |> RECURSIVE UNION ALL (|> WHERE x |> SELECT y", 1);
    assert_eq!(nodes(&root, SUBPIPELINE).len(), 1);
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT y");
    let root = recovered("FROM t |> RECURSIVE UNION ALL (FROM u |> WHERE x", 1);
    assert_eq!(text_of(&root, PIPE_WHERE), "|> WHERE x");
}

#[test]
fn a_hint_after_if_is_unsupported_and_leaves_the_if() {
    let text = "FROM t |> IF @{hint=1} x = y THEN () ELSE ()";
    let diagnostics = parse(text).diagnostics().to_vec();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].code, DiagnosticCode::Unsupported);
    assert!(
        diagnostics[0].message.contains("no hints"),
        "{diagnostics:?}"
    );
    let root = recovered(text, 1);
    assert_eq!(nodes(&root, PIPE_IF).len(), 1);
    assert_eq!(nodes(&root, SUBPIPELINE).len(), 2);
    assert_eq!(text_of(&root, IF_ELSE), "ELSE ()");
}

#[test]
fn a_branch_that_is_not_closed_keeps_its_operators() {
    let root = recovered("FROM t |> IF a THEN (|> WHERE x |> SELECT y", 1);
    assert_eq!(nodes(&root, SUBPIPELINE).len(), 1);
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT y");
}

#[test]
fn an_error_in_a_pipe_if_leaves_the_next_operator() {
    for text in [
        "FROM t |> IF a = 1 (|> WHERE x) ELSE () |> SELECT a",
        "FROM t |> IF a THEN (FROM u) ELSE () |> SELECT a",
        "FROM t |> IF a THEN () ELSEIF b = 2 (|> WHERE x) ELSE () |> SELECT a",
        "FROM t |> IF a THEN () ELSE IF b THEN () |> SELECT a",
        "FROM t |> IF a THEN () ELSE |> SELECT a",
        "FROM t |> IF a THEN () |> ELSE () |> SELECT a",
    ] {
        let root = recovered(text, 1);
        assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT a", "{text}");
    }
}

#[test]
fn a_bad_operator_of_a_subpipeline_leaves_the_alias_and_the_next_operator() {
    let root = recovered(
        "FROM t |> RECURSIVE UNION ALL (|> WHERE x |> ) AS r |> SELECT a",
        1,
    );
    let union = nodes(&root, PIPE_RECURSIVE_UNION).remove(0);
    assert_eq!(text_of(&union, ALIAS), "AS r");
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT a");
}

#[test]
fn an_error_before_a_recursive_term_leaves_the_next_operator() {
    for text in [
        "FROM t |> RECURSIVE (FROM u) AS u |> SELECT a",
        "FROM t |> RECURSIVE UNION ALL WITH DEPTH MAX (FROM u) AS u |> SELECT a",
        "FROM t |> RECURSIVE UNION ALL WITH DEPTH BETWEEN 1 (FROM u) AS u |> SELECT a",
        "FROM t |> RECURSIVE UNION ALL WITH DEPTH d (FROM u) AS u |> SELECT a",
    ] {
        let root = recovered(text, 1);
        assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT a");
    }
}

#[test]
fn an_unknown_operator_leaves_the_next_operator() {
    let root = recovered("FROM t |> FOO x y |> SELECT a", 1);
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT a");
}

#[test]
fn an_unterminated_string_ends_at_its_line() {
    let root = recovered("FROM t |> WHERE x = 'abc\n|> SELECT b", 1);
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT b");
}

#[test]
fn a_missing_parenthesis_leaves_the_next_operator() {
    let root = recovered("FROM t |> WHERE (a + b |> SELECT c", 1);
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT c");
}

#[test]
fn a_bad_statement_leaves_the_next_statement() {
    let root = recovered("SELECT a FROM t; FROM u |> SELECT b", 1);
    assert_eq!(text_of(&root, PIPE_SELECT), "|> SELECT b");
}

#[test]
fn an_unclosed_options_list_leaves_the_next_statement() {
    let root = recovered_data(
        "CREATE EXTERNAL TABLE t OPTIONS (format = 'CSV';\n\
         LOAD DATA INTO u FROM FILES (format = 'CSV')",
        1,
    );
    assert_eq!(text_of(&root, FROM_FILES), "FROM FILES (format = 'CSV')");
    assert_eq!(nodes(&root, CREATE_EXTERNAL_TABLE_STMT).len(), 1);
}

#[test]
fn unfinished_statements_of_a_data_script_are_one_error_each() {
    for text in [
        "LOAD DATA INTO t FROM FILES (",
        "LOAD DATA INTO t FROM FILES (format =",
        "LOAD DATA INTO t FROM FILES",
        "LOAD DATA",
        "LOAD DATA OVERWRITE",
        "CREATE EXTERNAL TABLE t OPTIONS (",
        "CREATE EXTERNAL TABLE t (a INT64",
        "CREATE EXTERNAL TABLE t WITH PARTITION COLUMNS (",
        "CREATE EXTERNAL TABLE",
        "CREATE VIEW v AS",
        "CREATE VIEW v AS (FROM t",
    ] {
        recovered_data(text, 1);
    }
}

#[test]
fn an_unclosed_list_at_the_end_is_one_error() {
    for text in [
        "CREATE TABLE t (",
        "CREATE TABLE t (a INT64) OPTIONS (",
        "IMPORT MODULE m OPTIONS (",
    ] {
        recovered(text, 1);
    }
}

#[test]
fn a_bad_clause_leaves_the_next_statement() {
    let root = recovered_data(
        "LOAD DATA INTO t CLUSTER BY a, b FROM FILES (format = 'CSV'); CREATE VIEW w AS FROM t",
        1,
    );
    assert_eq!(text_of(&root, FROM_FILES), "FROM FILES (format = 'CSV')");
    assert_eq!(
        nodes(&root, CREATE_VIEW_STMT)
            .last()
            .unwrap()
            .text()
            .to_string(),
        "CREATE VIEW w AS FROM t"
    );
    let root = recovered_data(
        "CREATE VIEW v AS FROM t |> WHERE; CREATE VIEW w AS FROM t",
        1,
    );
    assert_eq!(
        nodes(&root, CREATE_VIEW_STMT)
            .last()
            .unwrap()
            .text()
            .to_string(),
        "CREATE VIEW w AS FROM t"
    );
}

#[test]
fn deep_nesting_is_one_diagnostic() {
    let text = format!("FROM t |> WHERE {}1{}", "(".repeat(2000), ")".repeat(2000));
    let parse = parse(&text);
    assert_eq!(parse.syntax().text().to_string(), text);
    let deep: Vec<_> = parse
        .diagnostics()
        .iter()
        .filter(|d| d.code == DiagnosticCode::TooDeep)
        .collect();
    assert_eq!(deep.len(), 1);
}

/// A standard query of another shape keeps its diagnostic, without a rewrite.
#[test]
fn standard_queries_with_aggregates_or_grouping_have_no_rewrite() {
    for text in [
        "SELECT COUNT(*) FROM t",
        "SELECT a FROM t GROUP BY a",
        "SELECT a FROM t UNION ALL SELECT b FROM u",
        "SELECT a FROM t |> WHERE a > 1",
    ] {
        let parse = parse(text);
        let diagnostic = &parse.diagnostics()[0];
        assert_eq!(diagnostic.code, DiagnosticCode::NotPipeSyntax, "{text}");
        assert!(
            diagnostic.fixes.is_empty(),
            "{text}: {:?}",
            diagnostic.fixes
        );
    }
}

/// GoogleSQL's long form of the rows of a group, `WITH g() AS GROUP ROWS`, is a standard
/// `WITH`, whose help names the short form.
#[test]
fn the_long_form_of_group_rows_helps_to_the_short_form() {
    for (text, help) in [
        (
            "FROM t |> AGGREGATE (WITH g() AS GROUP ROWS FROM g() |> AGGREGATE COUNT(*)) AS n",
            "`(FROM GROUP ROWS |> AGGREGATE COUNT(*))`",
        ),
        (
            "WITH u AS (FROM t) FROM u",
            "`FROM t |> WITH u AS (FROM v) |> JOIN u USING (k)`",
        ),
    ] {
        let parse = parse(text);
        let diagnostic = &parse.diagnostics()[0];
        assert_eq!(diagnostic.code, DiagnosticCode::NotPipeSyntax, "{text}");
        let found = diagnostic.help.as_deref().unwrap_or_default();
        assert!(found.contains(help), "{text}: {found}");
    }
}

#[test]
fn fixes_repair_the_text() {
    for (text, fixed) in [
        ("FROM t |> DROP order", "FROM t |> DROP `order`"),
        ("FROM t |> WHERE a = NOT b", "FROM t |> WHERE a = (NOT b)"),
        ("FROM t |> SELECT 5abc", "FROM t |> SELECT `5abc`"),
        ("FROM t |> WHERE x = 'a''b'", "FROM t |> WHERE x = 'a' 'b'"),
        // A standard query of a simple shape, rewritten as a pipe query.
        (
            "SELECT a, b + 1 AS c FROM t JOIN u USING (k) WHERE a > 1 ORDER BY c DESC LIMIT 5",
            "FROM t JOIN u USING (k) |> WHERE a > 1 |> SELECT a, b + 1 AS c |> ORDER BY c DESC |> LIMIT 5",
        ),
        (
            "FROM t |> WHERE x IN (SELECT DISTINCT y FROM u)",
            "FROM t |> WHERE x IN (FROM u |> SELECT DISTINCT y)",
        ),
        ("SELECT * FROM t;", "FROM t |> SELECT *;"),
        (
            "FROM t |> RECURSIVE UNION ALL (FROM u) u",
            "FROM t |> RECURSIVE UNION ALL (FROM u) AS u",
        ),
        (
            "FROM t |> IF a THEN () else  if b THEN () ELSE ()",
            "FROM t |> IF a THEN () ELSEIF b THEN () ELSE ()",
        ),
    ] {
        let parse = parse(text);
        let fix = &parse.diagnostics()[0].fixes[0];
        let mut repaired = text.to_string();
        for edit in fix.edits.iter().rev() {
            repaired.replace_range(
                std::ops::Range::<usize>::from(edit.range),
                &edit.replacement,
            );
        }
        assert_eq!(repaired, fixed);
        accepts(&repaired);
    }
}

#[test]
fn a_statement_that_a_component_body_does_not_hold_leaves_the_rest_of_the_script() {
    for (text, errors) in [
        (
            "CREATE COMPONENT c() BEGIN IF a THEN SET x = 1; END IF; FROM t; END; FROM u",
            1,
        ),
        (
            "CREATE COMPONENT c() BEGIN WHILE a DO SET x = 1; END WHILE; FROM t; END; FROM u",
            1,
        ),
        (
            "CREATE COMPONENT c() BEGIN FROM t; EXCEPTION WHEN ERROR THEN SELECT 1; END; FROM u",
            1,
        ),
        // A missing `;` after a statement of the body.
        (
            "CREATE COMPONENT c() BEGIN SET x = 1 FROM t; END; FROM u",
            2,
        ),
    ] {
        let root = recovered(text, errors);
        assert_eq!(nodes(&root, CREATE_COMPONENT_STMT).len(), 1, "{text}");
        let last = nodes(&root, QUERY).pop().expect("a query");
        assert_eq!(last.text(), "FROM u", "{text}");
    }
}

#[test]
fn a_broken_lambda_leaves_the_next_statement() {
    for arg in [
        "x ->",
        "(x,i) ->",
        "(x,) -> x",
        "(x i) -> x",
        "x - > x",
        "(x,i) x",
    ] {
        let sql = format!("FROM t |> SELECT f(a, {arg}); FROM u |> SELECT n");
        let parsed = parse(&sql);
        assert!(!parsed.ok(), "{sql}");
        assert!(
            parsed
                .diagnostics()
                .iter()
                .all(|d| usize::from(d.range.start()) < sql.find(';').unwrap()),
            "{:?}",
            parsed.diagnostics()
        );
        assert_eq!(
            parsed
                .syntax()
                .descendants()
                .filter(|n| n.kind() == QUERY)
                .count(),
            2
        );
    }
}

#[test]
fn invalid_chains_retain_the_source_and_report_an_error() {
    for sql in [
        "FROM t |> SELECT (x).COUNT(*)",
        "FROM t |> SELECT 1 .ABS()",
        "FROM t |> SELECT (x).(SAFE.)()",
        "FROM t |> SELECT (x).(f)",
        "FROM t |> SELECT (x).f(,1)",
    ] {
        let parsed = parse(sql);
        assert!(!parsed.ok(), "{sql}");
        assert_eq!(parsed.syntax().to_string(), sql);
    }
    let sql = format!("FROM t |> SELECT (x){}", ".f()".repeat(300));
    let parsed = parse(&sql);
    assert!(!parsed.ok());
    assert_eq!(parsed.syntax().to_string(), sql);
}

#[test]
fn bare_select_parses_pipe_select_forms_and_keeps_tool_calls() {
    for sql in [
        "SELECT 1",
        "SELECT 1 AS a, 2 AS b",
        "SELECT DISTINCT 1 AS a",
        "SELECT AS STRUCT 1 AS a",
        "SELECT AS VALUE 1",
        "SELECT 1 AS a |> EXTEND a + 1 AS b |> WHERE b > 1",
        "SELECT (1 + 2) AS three",
        "SELECT 1 IS DISTINCT FROM 2, 1 IS NOT DISTINCT FROM 1",
        "SELECT 1 AS a |> UNION ALL (SELECT 2 AS a)",
        "FROM (SELECT 1 AS a) |> SELECT a",
        "SELECT ARRAY(SELECT 1), EXISTS(SELECT 1), 1 IN (SELECT 1), (SELECT 1)",
        "INSERT INTO t SELECT 1 AS a, 2 AS b",
        "CREATE VIEW v AS (SELECT 1 AS a)",
        "SELECT MATCH 1 WHEN _ AS x WHERE x > 0 THEN x ELSE 0 END",
        "SELECT STRUCT<a INT64, b INT64> { a: 1, b: 2 }",
        "FROM t |> AGGREGATE mark_symbol(x => a, tools => [(select(&brush))])",
    ] {
        let parsed = parse(sql);
        assert!(parsed.ok(), "{sql}: {:?}", parsed.diagnostics());
    }
    let parsed = parse("SELECT match FROM t");
    assert_eq!(parsed.diagnostics()[0].code, DiagnosticCode::NotPipeSyntax);
    let fix = &parsed.diagnostics()[0].fixes[0];
    let mut repaired = "SELECT match FROM t".to_string();
    for edit in fix.edits.iter().rev() {
        repaired.replace_range(
            std::ops::Range::<usize>::from(edit.range),
            &edit.replacement,
        );
    }
    assert_eq!(repaired, "FROM t |> SELECT match");
}
