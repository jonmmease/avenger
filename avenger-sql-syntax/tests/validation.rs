//! The checks of the validation pass: the rules that GoogleSQL checks after its parser, with
//! the message and the range of each diagnostic.

mod common;

use avenger_sql_syntax::{parse, parse_data, parse_module, DiagnosticCode, Parse};
use common::*;

#[test]
fn rejects_what_googlesql_rejects_after_parsing() {
    for (text, message, at) in VALIDATED {
        rejects(text, message, at);
    }
    for (text, message, at) in VALIDATED_MODULES {
        rejects_module(text, message, at);
    }
    for (text, message, at) in VALIDATED_DATA {
        rejects_data(text, message, at);
    }
}

#[test]
fn the_parser_accepts_what_only_validation_rejects() {
    // A text that only validation rejects has a tree without ERROR nodes.
    let parses = (VALIDATED.iter().map(|(text, _, _)| (*text, parse(text))))
        .chain((VALIDATED_MODULES.iter()).map(|(text, _, _)| (*text, parse_module(text))))
        .chain((VALIDATED_DATA.iter()).map(|(text, _, _)| (*text, parse_data(text))));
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
    // The statements of a data script in a script or a module, whose help names the data
    // scripts. GoogleSQL takes them in a script, so they are unsupported there.
    let data_statements = [
        "CREATE PUBLIC EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv'])",
        "CREATE PRIVATE VIEW IF NOT EXISTS v AS FROM t",
        "CREATE OR REPLACE SCHEMA s OPTIONS (description = 'x')",
        "LOAD DATA OVERWRITE t FROM FILES (format = 'CSV', uris = ['t.csv'])",
    ];
    for statement in data_statements {
        for (text, parse) in [
            (statement.to_string(), parse(statement)),
            (
                format!("MODULE m; {statement}"),
                parse_module(&format!("MODULE m; {statement}")),
            ),
        ] {
            let diagnostic = only_diagnostic(&text, &parse);
            assert_eq!(diagnostic.code, DiagnosticCode::Unsupported, "{text}");
            let help = diagnostic.help.unwrap_or_default();
            assert!(help.contains("data scripts"), "{text}: {help}");
        }
    }
    // A script's own tables of files are TEMP, and the help of the forms without TEMP names
    // the TEMP form.
    for (text, form) in [
        (
            "CREATE EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv'])",
            "CREATE TEMP EXTERNAL TABLE",
        ),
        (
            "LOAD DATA OVERWRITE t FROM FILES (format = 'CSV', uris = ['t.csv'])",
            "LOAD DATA OVERWRITE TEMP TABLE",
        ),
    ] {
        let diagnostic = only_diagnostic(text, &parse(text));
        assert!(diagnostic.message.contains("shares no table"), "{text}");
        assert!(diagnostic.help.unwrap_or_default().contains(form), "{text}");
    }
    let diagnostic = only_diagnostic(
        "CREATE TABLE t (a INT64)",
        &parse("CREATE TABLE t (a INT64)"),
    );
    assert!(diagnostic.message.contains("so its tables are TEMP"));
    assert!(diagnostic
        .help
        .unwrap_or_default()
        .contains("CREATE TEMP TABLE"));
    // The statements of a script in a data script, whose help names the chart scripts.
    for text in [
        "FROM t",
        "DECLARE x DEFAULT 1",
        "SET x = 1",
        "CREATE TABLE t (a INT64)",
    ] {
        let diagnostic = only_diagnostic(text, &parse_data(text));
        assert_eq!(diagnostic.code, DiagnosticCode::InvalidStatement, "{text}");
        let help = diagnostic.help.unwrap_or_default();
        assert!(help.contains("chart script"), "{text}: {help}");
    }
    // A DECLARE after another statement has its role's error alone.
    let text = "CREATE SCHEMA s; DECLARE x INT64";
    only_diagnostic(text, &parse_data(text));
}

#[test]
fn a_chart_script_takes_its_own_tables_of_files() {
    for text in [
        "CREATE TEMP EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv']); FROM t",
        "CREATE TEMPORARY EXTERNAL TABLE IF NOT EXISTS t (a INT64) OPTIONS (format = 'CSV', uris = ['t.csv'])",
        "LOAD DATA OVERWRITE TEMP TABLE t FROM FILES (format = 'CSV', uris = ['t.csv']); FROM t",
        "LOAD DATA INTO TEMP TABLE t (a INT64) FROM FILES (format = 'CSV', uris = ['t.csv'])",
    ] {
        accepts(text);
    }
    // A module holds no tables, TEMP or not.
    let text = "MODULE m; CREATE TEMP EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv'])";
    assert!(!parse_module(text).ok());
}

#[test]
fn a_data_script_takes_tables_with_or_without_temp() {
    for text in [
        "CREATE TABLE t AS (FROM u)",
        "CREATE TEMP TABLE t (a INT64) AS FROM u",
        "CREATE OR REPLACE TABLE t AS FROM u",
        "CREATE TEMP TABLE FUNCTION f(x INT64) AS FROM u |> LIMIT x",
        "CREATE TEMPORARY AGGREGATE FUNCTION f(x INT64) AS (SUM(x))",
        "IMPORT MODULE charts.scales",
    ] {
        accepts_data(text);
    }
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
fn a_cell_of_a_document_starts_with_its_declares() {
    use avenger_sql_syntax::{parse_cells, Offset};
    let text = "DECLARE a INT64 DEFAULT 1;\nFROM t;\nDECLARE b INT64 DEFAULT 2;\nFROM t;\nDECLARE c INT64 DEFAULT 3;\n";
    let second = text.find("DECLARE b").unwrap();
    // A `DECLARE` at the start of the second cell is in order, and one after another statement
    // of its cell is not.
    let parse = parse_cells(text, &[Offset::from(0), Offset::from(second as u32)]);
    let late: Vec<(&str, &str)> = (parse.diagnostics().iter())
        .map(|diagnostic| {
            assert_eq!(diagnostic.code, DiagnosticCode::DeclareOrder);
            let range = std::ops::Range::<usize>::from(diagnostic.range);
            (&text[range], diagnostic.message.as_str())
        })
        .collect();
    assert_eq!(
        late,
        [(
            "DECLARE c INT64 DEFAULT 3",
            "a DECLARE comes before the other statements of its cell"
        )]
    );
    // A script without cells has GoogleSQL's rule.
    let script = avenger_sql_syntax::parse(text);
    assert_eq!(script.diagnostics().len(), 2);
}

#[test]
fn the_words_of_components_are_names_outside_their_places() {
    use avenger_sql_syntax::ast::{AstNode, Parameter};
    use avenger_sql_syntax::SyntaxKind;
    for text in [
        "FROM t |> SELECT out, inout, component, tool, begin, `end` AS e",
        "DECLARE component, tool, begin, out INT64 DEFAULT 0; SET out = begin + component + tool",
        "CREATE TEMP FUNCTION f(out INT64, inout ARRAY<INT64>, component STRING, tool STRING, begin INT64) AS (1)",
        "CREATE TEMP FUNCTION f(out ANY TYPE) AS (1)",
        "CREATE TEMP FUNCTION f(out STRING(10)) AS (1)",
        "CREATE TEMP TABLE FUNCTION f(out ANY TABLE) AS (FROM out)",
    ] {
        let parse = parse(text);
        assert!(parse.ok(), "{text}: {:#?}", parse.diagnostics());
        for parameter in nodes(&parse.syntax(), SyntaxKind::PARAMETER) {
            let parameter = Parameter::cast(parameter).expect("a parameter");
            assert!(parameter.mode().is_none(), "{text}");
        }
    }
    // A mode before a name that is one of the words of components.
    let text =
        "CREATE TEMP COMPONENT component(OUT out INT64, INOUT inout SELECTION, IN begin INT64) \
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
    use avenger_sql_syntax::{format, indent, parse_data, parse_module, Role, SyntaxKind};

    let script = "CREATE TEMP TOOL annotator(OUT boxes INT64, label STRING NOT AGGREGATE)\n\
                  BEGIN\n\
                      DECLARE k INT64 DEFAULT 0;\n\
                      SET boxes = k;\n\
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

    let module = "MODULE tools; CREATE PUBLIC TOOL pen(OUT n INT64) BEGIN FROM t; END; \
                  CREATE PRIVATE TOOL helper() BEGIN FROM t; END";
    let parsed_mod = parse_module(module);
    assert!(parsed_mod.ok(), "{:#?}", parsed_mod.diagnostics());

    // Script tool without TEMP is an error naming tools.
    let bad_script = parse("CREATE TOOL a() BEGIN FROM t; END");
    assert!(bad_script
        .diagnostics()
        .iter()
        .any(|d| d.message.contains("a chart script shares no tool")));

    // Data script tool is an error naming tools.
    let bad_data = parse_data("CREATE TEMP TOOL a() BEGIN FROM t; END");
    assert!(bad_data.diagnostics().iter().any(|d| d
        .message
        .contains("a data script draws no chart, so it defines no tool")));

    // Body without a view query is an error naming tools.
    let bad_body = parse("CREATE TEMP TOOL a() BEGIN SET x = 1; END");
    assert!(bad_body
        .diagnostics()
        .iter()
        .any(|d| d.message.contains("a tool's body ends with a query")));

    // Formatter uppercases TOOL and indents the body.
    let formatted = format::format(
        "create temp tool a(out n int64) begin set n = 1; from t; end;",
        Role::Script,
    );
    assert!(formatted.starts_with("CREATE TEMP TOOL a("), "{formatted}");
    assert!(formatted.contains("BEGIN\n    SET n = 1;"), "{formatted}");

    // Indentation recognizes CREATE TEMP TOOL ... BEGIN.
    let text = "CREATE TEMP TOOL a()\nBEGIN\n\nEND";
    assert_eq!(indent::depth(text, text.find("\n\n").unwrap() + 1), Some(4));

    // A component or tool named `begin` opens only one indent block at its `BEGIN`.
    for kind in ["COMPONENT", "TOOL"] {
        let named_begin = format!("CREATE TEMP {kind} begin(x INT64)\nBEGIN\n\nEND");
        assert_eq!(
            indent::depth(&named_begin, named_begin.find("\n\n").unwrap() + 1),
            Some(4),
            "{named_begin}"
        );
    }

    // Tool bodies report tool-specific messages for procedural statements and EXCEPTION.
    let bad_if = parse("CREATE TEMP TOOL a() BEGIN IF TRUE THEN SET x = 1; END IF; FROM t; END");
    assert!(
        bad_if
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("a tool's body has no IF statement")),
        "{:#?}",
        bad_if.diagnostics()
    );
    let bad_exc =
        parse("CREATE TEMP TOOL a() BEGIN FROM t; EXCEPTION WHEN ERROR THEN SELECT 1; END");
    assert!(
        bad_exc
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("a tool's body has no EXCEPTION")),
        "{:#?}",
        bad_exc.diagnostics()
    );

    // Non-TEMP CREATE TABLE or PUBLIC/PRIVATE CREATE FUNCTION inside a component body emits one
    // diagnostic rather than both a file-level scope error and a body-level error.
    let bad_table =
        parse("CREATE TEMP COMPONENT c() BEGIN CREATE TABLE t AS (FROM u); FROM t; END");
    assert_eq!(
        bad_table.diagnostics().len(),
        1,
        "{:#?}",
        bad_table.diagnostics()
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
        "CREATE TEMP COMPONENT c(\
            a INT64, \
            IN b INT64, \
            IN c INT64 NOT AGGREGATE, \
            d INT64 NOT AGGREGATE, \
            IN s SELECTION, \
            OUT o INT64, \
            INOUT io INT64\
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
