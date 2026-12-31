//! The checks of the validation pass: the rules that GoogleSQL checks after its parser, with
//! the message and the range of each diagnostic.

mod common;

use avenger_sql_syntax::{parse, parse_module, Parse};
use common::*;

#[test]
fn rejects_what_googlesql_rejects_after_parsing() {
    for (text, message, at) in VALIDATED {
        rejects(text, message, at);
    }
    for (text, message, at) in VALIDATED_MODULES {
        rejects_module(text, message, at);
    }
}

#[test]
fn the_parser_accepts_what_only_validation_rejects() {
    // A text that only validation rejects has a tree without ERROR nodes.
    let parses = (VALIDATED.iter().map(|(text, _, _)| (*text, parse(text))))
        .chain((VALIDATED_MODULES.iter()).map(|(text, _, _)| (*text, parse_module(text))));
    for (text, parse) in parses {
        let root = parse.syntax();
        assert!(
            nodes(&root, avenger_sql_syntax::SyntaxKind::ERROR).is_empty(),
            "{text}: {root:#?}"
        );
    }
}

/// The one diagnostic of `parse`, the parse of `text`.
fn only_diagnostic(text: &str, parse: &Parse) -> avenger_sql_syntax::Diagnostic {
    let diagnostics = parse.diagnostics();
    let described: Vec<String> = diagnostics.iter().map(|d| describe(text, d)).collect();
    assert_eq!(diagnostics.len(), 1, "{text}: {described:#?}");
    diagnostics[0].clone()
}

#[test]
fn a_statement_out_of_its_role_has_one_error_that_names_its_place() {
    for text in [
        "CREATE SCHEMA s",
        "CREATE PUBLIC EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv'])",
    ] {
        let diagnostic = only_diagnostic(text, &parse(text));
        assert!(diagnostic.message.contains("module"), "{text}");
    }
}

#[test]
fn a_chart_script_takes_its_own_tables_of_files() {
    for text in [
        "CREATE EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv']); FROM t",
        "CREATE EXTERNAL TABLE IF NOT EXISTS t (a INT64) OPTIONS (format = 'CSV', uris = ['t.csv'])",
        "LOAD DATA OVERWRITE t FROM FILES (format = 'CSV', uris = ['t.csv']); FROM t",
        "LOAD DATA INTO t (a INT64) FROM FILES (format = 'CSV', uris = ['t.csv'])",
    ] {
        accepts(text);
    }
    // A module requires PUBLIC or PRIVATE on external tables.
    let text = "MODULE m; CREATE TEMP EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv'])";
    assert!(!parse_module(text).ok());
}

#[test]
fn an_unclosed_string_adds_no_errors_of_its_literal() {
    // The open quote ends at the line end, and the lexer reads `b' AS s` as the start of an
    // unclosed bytes literal. Each unclosed part has its lexer error, and the literal has no
    // others.
    let text = "FROM t |> SELECT 'a\nb' AS s";
    let messages: Vec<String> = parse(text)
        .diagnostics()
        .iter()
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert_eq!(
        messages,
        [
            "this quoted literal has no closing quote",
            "this quoted literal has no closing quote"
        ]
    );
}

#[test]
fn declare_is_order_independent_in_scripts_cells_and_components() {
    use avenger_sql_syntax::{parse_cells, Offset};
    let text = "DECLARE a INT64 DEFAULT 1;\nFROM t;\nDECLARE b INT64 DEFAULT 2;\nFROM t;\nDECLARE c INT64 DEFAULT 3;\n";
    let second = text.find("DECLARE b").unwrap();
    let cell_parse = parse_cells(text, &[Offset::from(0), Offset::from(second as u32)]);
    assert!(cell_parse.ok(), "{:?}", cell_parse.diagnostics());
    let script_parse = parse(text);
    assert!(script_parse.ok(), "{:?}", script_parse.diagnostics());
    let comp_parse =
        parse("CREATE COMPONENT c() BEGIN SET x = 1; DECLARE k INT64 DEFAULT 0; FROM t; END");
    assert!(comp_parse.ok(), "{:?}", comp_parse.diagnostics());
}

#[test]
fn the_words_of_components_are_names_outside_their_places() {
    use avenger_sql_syntax::ast::{AstNode, Parameter};
    use avenger_sql_syntax::SyntaxKind;
    for text in [
        "FROM t |> SELECT out, inout, component, tool, begin, `end` AS e",
        "DECLARE component, tool, begin, out INT64 DEFAULT 0; SET out = begin + component + tool",
        "CREATE FUNCTION f(out INT64, inout ARRAY<INT64>, component STRING, tool STRING, begin INT64) AS (1)",
        "CREATE FUNCTION f(out ANY TYPE) AS (1)",
        "CREATE FUNCTION f(out STRING(10)) AS (1)",
        "CREATE TABLE FUNCTION f(out ANY TABLE) AS (FROM out)",
    ] {
        let parse = parse(text);
        assert!(parse.ok(), "{text}: {:#?}", parse.diagnostics());
        for parameter in nodes(&parse.syntax(), SyntaxKind::PARAMETER) {
            let parameter = Parameter::cast(parameter).expect("a parameter");
            assert!(parameter.mode().is_none(), "{text}");
        }
    }
    // A mode before a name that is one of the words of components.
    let text = "CREATE COMPONENT component(OUT out STREAM (value INT64), INOUT inout SELECTION, IN begin INT64) \
        BEGIN DECLARE k INT64 DEFAULT 0; FROM t |> SELECT begin, out; END";
    let parse = parse(text);
    assert!(parse.ok(), "{text}: {:#?}", parse.diagnostics());
    let parameters: Vec<(String, String)> = nodes(&parse.syntax(), SyntaxKind::PARAMETER)
        .into_iter()
        .filter_map(Parameter::cast)
        .map(|p| {
            let mode = p.mode().map(|m| m.text().to_string()).unwrap_or_default();
            let name = p
                .name()
                .map(|n| n.syntax().text().to_string())
                .unwrap_or_default();
            (mode, name)
        })
        .collect();
    assert_eq!(
        parameters,
        [("OUT", "out"), ("INOUT", "inout"), ("IN", "begin")]
            .map(|(m, n)| (m.to_string(), n.to_string()))
    );
}

#[test]
fn create_tool_syntax_validation_and_format() {
    use avenger_sql_syntax::ast::{AstNode, CreateComponentStmt};
    use avenger_sql_syntax::{format, indent, parse_module, Role, SyntaxKind};

    let script =
        "CREATE TOOL annotator(OUT boxes STREAM (value INT64), label STRING NOT AGGREGATE)\n\
                  BEGIN\n\
                      DECLARE k INT64 DEFAULT 0;\n\
                      INSERT INTO boxes SELECT k AS value;\n\
                      FROM t |> SELECT label;\n\
                  END";
    let parsed = parse(script);
    assert!(parsed.ok(), "{:#?}", parsed.diagnostics());
    let stmt = nodes(&parsed.syntax(), SyntaxKind::CREATE_COMPONENT_STMT)
        .into_iter()
        .find_map(CreateComponentStmt::cast)
        .expect("a tool statement");
    assert!(stmt.is_tool());
    assert_eq!(
        stmt.kind_kw().map(|t| t.text().to_string()),
        Some("TOOL".to_string())
    );

    let module =
        "MODULE tools; CREATE PUBLIC TOOL pen(OUT n STREAM (value INT64)) BEGIN FROM t; END; \
                  CREATE PRIVATE TOOL helper() BEGIN FROM t; END";
    let parsed_mod = parse_module(module);
    assert!(parsed_mod.ok(), "{:#?}", parsed_mod.diagnostics());

    // Body without a view query is an error naming tools.
    let bad_body = parse("CREATE TOOL a() BEGIN SET x = 1; END");
    assert!(bad_body
        .diagnostics()
        .iter()
        .any(|d| d.message.contains("a tool's body ends with a query")));

    // Formatter uppercases TOOL and indents the body.
    let formatted = format::format(
        "create tool a(out n stream (value int64)) begin set n = 1; from t; end;",
        Role::Script,
    );
    assert!(formatted.starts_with("CREATE TOOL a("), "{formatted}");
    assert!(formatted.contains("BEGIN\n    SET n = 1;"), "{formatted}");

    // Indentation recognizes CREATE TOOL ... BEGIN.
    let text = "CREATE TOOL a()\nBEGIN\n\nEND";
    assert_eq!(indent::depth(text, text.find("\n\n").unwrap() + 1), Some(4));

    // A component or tool named `begin` opens only one indent block at its `BEGIN`.
    for kind in ["COMPONENT", "TOOL"] {
        let named_begin = format!("CREATE {kind} begin(x INT64)\nBEGIN\n\nEND");
        assert_eq!(
            indent::depth(&named_begin, named_begin.find("\n\n").unwrap() + 1),
            Some(4),
            "{named_begin}"
        );
    }

    // Tool bodies report tool-specific messages for procedural statements and EXCEPTION.
    let bad_if = parse("CREATE TOOL a() BEGIN IF TRUE THEN SET x = 1; END IF; FROM t; END");
    assert!(
        bad_if
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("a tool's body has no IF statement")),
        "{:#?}",
        bad_if.diagnostics()
    );
    let bad_exc = parse("CREATE TOOL a() BEGIN FROM t; EXCEPTION WHEN ERROR THEN SELECT 1; END");
    assert!(
        bad_exc
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("a tool's body has no EXCEPTION")),
        "{:#?}",
        bad_exc.diagnostics()
    );

    let bad_fn = parse_module(
        "MODULE m; CREATE PUBLIC COMPONENT c() BEGIN CREATE PUBLIC FUNCTION f() AS (1); FROM t; END",
    );
    assert_eq!(bad_fn.diagnostics().len(), 1, "{:#?}", bad_fn.diagnostics());
}

#[test]
fn parameter_reads_rows_matches_in_row_parameters() {
    use avenger_sql_syntax::ast::{AstNode, Parameter};
    use avenger_sql_syntax::SyntaxKind;

    let parsed = parse(
        "CREATE COMPONENT c(\
            a INT64, \
            IN b INT64, \
            IN c INT64 NOT AGGREGATE, \
            d INT64 NOT AGGREGATE, \
            IN s SELECTION, \
            OUT o STREAM (value INT64), \
            INOUT io SELECTION\
        ) BEGIN FROM t; END",
    );
    assert!(parsed.ok(), "{:#?}", parsed.diagnostics());
    let flags: Vec<(String, bool)> = nodes(&parsed.syntax(), SyntaxKind::PARAMETER)
        .into_iter()
        .filter_map(Parameter::cast)
        .map(|p| {
            (
                p.name().unwrap().syntax().text().to_string(),
                p.reads_rows(),
            )
        })
        .collect();
    assert_eq!(
        flags,
        vec![
            ("a".into(), true),
            ("b".into(), true),
            ("c".into(), false),
            ("d".into(), false),
            ("s".into(), false),
            ("o".into(), false),
            ("io".into(), false),
        ]
    );
}

#[test]
fn migration_fixes_reparse_and_only_plain_queries_offer_a_view() {
    for (text, count) in [
        ("CREATE TEMP TABLE t AS (FROM u)", 2),
        ("CREATE TEMP TABLE t (a INT64) AS (FROM u)", 1),
        (
            "CREATE TEMP TABLE t (a INT64) OPTIONS (every = 1000) AS (FROM u)",
            1,
        ),
        ("CREATE TEMPORARY FUNCTION f() AS (1)", 1),
        (
            "LOAD DATA INTO TEMP TABLE t FROM FILES (format = 'CSV', uris = ['t.csv'])",
            1,
        ),
        (
            "CREATE COMPONENT c() BEGIN CREATE TEMP TABLE t AS (FROM u); FROM t; END",
            2,
        ),
    ] {
        let d = only_diagnostic(text, &parse(text));
        assert_eq!(d.fixes.len(), count, "{text}");
        for fix in d.fixes {
            let mut fixed = text.to_owned();
            for edit in fix.edits.iter().rev() {
                fixed.replace_range(
                    usize::from(edit.range.start())..usize::from(edit.range.end()),
                    &edit.replacement,
                );
            }
            accepts(&fixed);
        }
    }
}

#[test]
fn a_stylesheet_import_takes_one_literal_in_a_script() {
    accepts("IMPORT STYLESHEET 'a.css'; DECLARE x INT64; FROM t; IMPORT STYLESHEET 'std:base.css'");
    accepts("FROM t |> SELECT stylesheet");
    for text in [
        "IMPORT STYLESHEET name",
        "IMPORT STYLESHEET 'a.css' AS x",
        "IMPORT PUBLIC STYLESHEET 'a.css'",
        "IMPORT STYLESHEET 'a.css' OPTIONS (x=1)",
        "CREATE COMPONENT c() BEGIN IMPORT STYLESHEET 'a.css'; FROM t; END",
    ] {
        assert!(!avenger_sql_syntax::parse(text).ok(), "{text}");
    }
    assert!(!parse_module("MODULE m; IMPORT STYLESHEET 'a.css'").ok());
}

#[test]
fn column_modifies_only_row_parameters_of_components_and_tools() {
    for head in [
        "COMPONENT picker(out STRING COLUMN)",
        "TOOL brush(IN x ANY TYPE column)",
    ] {
        let text = format!("CREATE {head} BEGIN FROM GROUP ROWS |> SELECT 1; END");
        let parsed = parse(&text);
        assert!(parsed.ok(), "{text}: {:?}", parsed.diagnostics());
    }
    for text in [
        "CREATE FUNCTION f(x STRING COLUMN) AS (x)",
        "CREATE AGGREGATE FUNCTION f(x INT64 COLUMN) AS (SUM(x))",
        "CREATE COMPONENT c(OUT x STRING COLUMN) BEGIN FROM t; END",
        "CREATE TOOL c(INOUT s SELECTION COLUMN) BEGIN FROM t; END",
        "CREATE TOOL c(x STRING COLUMN NOT AGGREGATE) BEGIN FROM t; END",
    ] {
        assert!(!parse(text).ok(), "{text}");
    }
}

#[test]
fn zip_alias_is_a_single_field() {
    assert!(parse("FROM t |> SELECT SAFE.ARRAY_ZIP(a AS id, b AS label)").ok());
    let parse = parse("FROM t |> SELECT ARRAY_ZIP(a AS x.y, b)");
    assert!(parse
        .diagnostics()
        .iter()
        .any(|d| d.message.contains("single field name")));
}

#[test]
fn reduce_accepts_two_lambdas_and_a_named_flag() {
    let sql="FROM t |> SELECT SAFE.ARRAY_REDUCE(a, 0, (s,x,i) -> s+x*i, s -> s>0, ignore_nulls => TRUE)";
    let parsed = parse(sql);
    assert!(parsed.ok(), "{:?}", parsed.diagnostics());
    assert_eq!(parsed.syntax().to_string(), sql);
}

#[test]
fn array_sort_element_alias() {
    assert!(parse("FROM t |> SELECT SAFE.ARRAY_SORT(a AS p ORDER BY p.id DESC, p.name)").ok());
    assert!(parse("FROM t |> SELECT (a).ARRAY_SORT(ORDER BY a)").ok());
    let bad = parse("FROM t |> SELECT ARRAY_SORT(a AS p.id ORDER BY p)");
    assert_eq!(
        bad.diagnostics()
            .iter()
            .filter(|d| d.message.contains("single element name"))
            .count(),
        1
    );
}

#[test]
fn table_selectors_are_distinct_from_component_modes() {
    use avenger_sql_syntax::{format, Role};
    for parameter in [
        "out COLUMN OF src",
        "out COLUMNS OF src",
        "in COLUMN<FLOAT64> OF src",
        "out COLUMN NAME",
        "fields COLUMNS<ARRAY<FLOAT64>> OF src DEFAULT []",
    ] {
        let sql=format!("CREATE TABLE FUNCTION f(src ANY TABLE, {parameter}) RETURNS TABLE<src.*, x FLOAT64> AS (FROM src);");
        let parsed = parse(&sql);
        assert!(parsed.ok(), "{sql} {:?}", parsed.diagnostics());
        let formatted = format::format(&sql, Role::Script);
        assert!(parse(&formatted).ok(), "{formatted}");
        assert_eq!(formatted, format::format(&formatted, Role::Script));
    }
}

#[test]
fn group_rows_columns_selector_validation() {
    for text in [
        "CREATE MARK m(x FLOAT64, detail COLUMNS DEFAULT []) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => x, detail => detail); END",
        "CREATE COMPONENT c(x FLOAT64, detail COLUMNS<STRING> DEFAULT [a, b]) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => x, detail => detail); END",
        "CREATE TOOL t(x FLOAT64, cols COLUMNS) BEGIN FROM GROUP ROWS |> SELECT COLUMNS(cols); END",
        "CREATE AGGREGATE FUNCTION f(x FLOAT64, cols COLUMNS<STRING> DEFAULT []) AS ((FROM GROUP ROWS |> SELECT COLUMNS(cols) |> LIMIT 1));",
        "CREATE MARK m(in COLUMNS DEFAULT []) BEGIN FROM GROUP ROWS |> SELECT 1; END",
    ] {
        let parsed = parse(text);
        assert!(parsed.ok(), "{text}: {:#?}", parsed.diagnostics());
    }

    for (text, needle) in [
        (
            "CREATE MARK m(x FLOAT64, detail COLUMNS OF src) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "belongs to a TABLE FUNCTION",
        ),
        (
            "CREATE COMPONENT c(x FLOAT64, detail COLUMNS<STRING> OF src) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "belongs to a TABLE FUNCTION",
        ),
        (
            "CREATE TOOL t(x FLOAT64, detail COLUMN OF src) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "belongs to a TABLE FUNCTION",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(x FLOAT64, cols COLUMNS OF src) AS (COUNT(x));",
            "belongs to a TABLE FUNCTION",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, cols COLUMNS) RETURNS TABLE<src.*> AS (FROM src);",
            "requires OF <table_param>",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, col COLUMN<FLOAT64>) RETURNS TABLE<src.*> AS (FROM src);",
            "requires OF <table_param>",
        ),
        (
            "CREATE MARK m(x FLOAT64, k COLUMN) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "name T COLUMN",
        ),
        (
            "CREATE COMPONENT c(x FLOAT64, k COLUMN<FLOAT64>) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "name T COLUMN",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(x FLOAT64, k COLUMN) AS (COUNT(x));",
            "name T",
        ),
        (
            "CREATE MARK m(OUT detail COLUMNS DEFAULT []) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "must be IN",
        ),
        (
            "CREATE MARK m(INOUT detail COLUMNS DEFAULT []) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "must be IN",
        ),
        (
            "CREATE MARK m(detail COLUMNS DEFAULT [] NOT AGGREGATE) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "NOT AGGREGATE",
        ),
        (
            "CREATE MARK m(detail COLUMNS DEFAULT [] COLUMN) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "COLUMN requires a row parameter",
        ),
        (
            "CREATE FUNCTION f(cols COLUMNS) AS (1);",
            "belongs to a TABLE FUNCTION, AGGREGATE FUNCTION",
        ),
        (
            "CREATE FUNCTION f(cols COLUMNS) OVER w AS (1);",
            "belongs to a TABLE FUNCTION, AGGREGATE FUNCTION",
        ),
        (
            "CREATE MARK m(tools TOOL) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "write `TOOLS`",
        ),
        (
            "CREATE MARK m(tools ARRAY<TOOL>) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "write `TOOLS`",
        ),
        (
            "CREATE MARK m(OUT tools TOOLS) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "must be IN",
        ),
        (
            "CREATE MARK m(INOUT tools TOOLS) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "must be IN",
        ),
        (
            "CREATE MARK m(tools TOOLS DEFAULT [] NOT AGGREGATE) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "NOT AGGREGATE",
        ),
        (
            "CREATE MARK m(tools TOOLS DEFAULT [] COLUMN) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "COLUMN requires a row parameter",
        ),
        (
            "CREATE TOOL t(tools TOOLS DEFAULT []) BEGIN FROM GROUP ROWS |> SELECT 1; END",
            "cannot declare a TOOLS parameter",
        ),
        (
            "CREATE FUNCTION f(tools TOOLS) AS (1);",
            "belongs to a component or mark",
        ),
        (
            "CREATE FUNCTION f(tools ARRAY<TOOL>) AS (1);",
            "belongs to a component or mark",
        ),
        (
            "CREATE FUNCTION f(tools TOOL) AS (1);",
            "belongs to a component or mark",
        ),
    ] {
        let parsed = parse(text);
        let msgs: Vec<_> = parsed
            .diagnostics()
            .iter()
            .map(|d| format!("{} (help: {:?})", d.message, d.help))
            .collect();
        assert!(
            msgs.iter().any(|m| m.contains(needle)),
            "expected `{needle}` for `{text}`, got {msgs:#?}"
        );
    }
}

#[test]
fn tools_parameter_valid_on_mark_and_component() {
    for text in [
        "CREATE MARK m(x FLOAT64, tools TOOLS DEFAULT []) BEGIN FROM GROUP ROWS |> SELECT 1; END",
        "CREATE COMPONENT c(tools TOOLS DEFAULT []) BEGIN FROM one_row |> SELECT 1; END",
        "CREATE MARK m(x FLOAT64, IN tools tools DEFAULT []) BEGIN FROM GROUP ROWS |> SELECT 1; END",
    ] {
        let parsed = parse(text);
        assert!(
            parsed.diagnostics().is_empty(),
            "unexpected diagnostics for `{text}`: {:?}",
            parsed.diagnostics()
        );
    }
}

#[test]
fn struct_field_defaults_and_options_validation() {
    use avenger_sql_syntax::{format, Role};
    for sql in [
        "CREATE TYPE Opts AS STRUCT<a INT64 DEFAULT 1, b STRING DEFAULT 'x' OPTIONS (description = 'd')>;",
        "CREATE TYPE Nested AS STRUCT<sub STRUCT<a INT64 DEFAULT 1>>;",
        "CREATE TYPE Cmp AS STRUCT<ok BOOL DEFAULT (1 < 2)>;",
        "CREATE TYPE EnumField AS STRUCT<kind 'a' | 'b' DEFAULT 'a'>;",
        "CREATE TYPE UnionField AS STRUCT<u INT64 | STRING DEFAULT 1>;",
        "FROM t |> SELECT STRUCT<a INT64 DEFAULT 1, b STRING OPTIONS (description = 'b')> { a: 2 };",
    ] {
        let parsed = parse(sql);
        assert!(parsed.ok(), "{sql}: {:?}", parsed.diagnostics());
        let formatted = format::format(sql, Role::Script);
        assert!(parse(&formatted).ok(), "{formatted}: {:?}", parse(&formatted).diagnostics());
        assert_eq!(formatted, format::format(&formatted, Role::Script));
    }

    for (sql, want) in [
        (
            "CREATE TYPE Bad AS STRUCT<INT64 DEFAULT 1>;",
            "Unnamed struct field",
        ),
        (
            "CREATE TYPE Bad AS STRUCT<INT64 OPTIONS (description = 'x')>;",
            "Unnamed struct field",
        ),
        (
            "CREATE FUNCTION f(s STRUCT<a INT64 DEFAULT 1, ...>) AS (s.a);",
            "Open STRUCT<..., ...> bound field",
        ),
        (
            "CREATE TYPE Bad AS STRUCT<kind 'a' DEFAULT 'a'>;",
            "Singleton literal struct field",
        ),
    ] {
        let parsed = parse(sql);
        assert!(
            parsed
                .diagnostics()
                .iter()
                .any(|d| d.message.contains(want)),
            "{sql}: expected {want:?}, got {:?}",
            parsed.diagnostics()
        );
    }
}
