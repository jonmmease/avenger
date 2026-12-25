//! Syntax, formatting, and validation tests for `AGGREGATE<T>` and `AGGREGATE<ANY TYPE>`
//! parameters on components, tools, and aggregate functions.

use avenger_sql_syntax::{format, parse, parse_module, Role};

#[test]
fn parses_and_formats_aggregate_params() {
    let sql = "\
CREATE COMPONENT mark_datashade(
    x ANY TYPE,
    y ANY TYPE,
    agg AGGREGATE<ANY TYPE> DEFAULT COUNT(*),
    opacity AGGREGATE<FLOAT64> DEFAULT NULL,
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE agg AS chart;
END;
";
    let parsed = parse(sql);
    assert!(
        parsed.diagnostics().is_empty(),
        "unexpected diagnostics: {:?}",
        parsed.diagnostics()
    );
    let formatted = format::format(sql, Role::Script);
    assert!(
        formatted.contains("AGGREGATE<ANY TYPE>") && formatted.contains("AGGREGATE<FLOAT64>"),
        "formatted:\n{formatted}"
    );
    let reparsed = parse(&formatted);
    assert!(
        reparsed.diagnostics().is_empty(),
        "reparsed diagnostics: {:?}",
        reparsed.diagnostics()
    );
}

#[test]
fn allows_aggregate_params_on_aggregate_functions_and_tools() {
    let module = "\
MODULE m;
CREATE PUBLIC AGGREGATE FUNCTION my_metric<T>(agg AGGREGATE<T>) RETURNS T AS (agg);
CREATE PUBLIC TOOL my_tool(agg AGGREGATE<ANY TYPE> DEFAULT COUNT(*))
BEGIN
    FROM GROUP ROWS |> AGGREGATE agg AS chart;
END;
";
    let parsed = parse_module(module);
    assert!(
        parsed.diagnostics().is_empty(),
        "unexpected diagnostics: {:?}",
        parsed.diagnostics()
    );
}

#[test]
fn rejects_invalid_aggregate_param_positions() {
    let cases = [
        (
            "CREATE COMPONENT c(OUT agg AGGREGATE<INT64>) BEGIN FROM GROUP ROWS |> AGGREGATE agg AS chart; END;",
            "must be IN",
        ),
        (
            "CREATE COMPONENT c(INOUT agg AGGREGATE<INT64>) BEGIN FROM GROUP ROWS |> AGGREGATE agg AS chart; END;",
            "must be IN",
        ),
        (
            "CREATE COMPONENT c(agg AGGREGATE<INT64> NOT AGGREGATE) BEGIN FROM GROUP ROWS |> AGGREGATE agg AS chart; END;",
            "NOT AGGREGATE",
        ),
        (
            "CREATE COMPONENT c(agg AGGREGATE<INT64> COLUMN) BEGIN FROM GROUP ROWS |> AGGREGATE agg AS chart; END;",
            "COLUMN",
        ),
        (
            "CREATE FUNCTION s(agg AGGREGATE<INT64>) RETURNS INT64 AS (agg);",
            "belongs to a component, tool, or aggregate function",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(agg AGGREGATE<INT64> NOT AGGREGATE) RETURNS INT64 AS (agg);",
            "NOT AGGREGATE",
        ),
    ];
    for (sql, expected) in cases {
        let parsed = parse(sql);
        assert!(
            parsed
                .diagnostics()
                .iter()
                .any(|d| d.message.contains(expected)),
            "expected `{expected}` for:\n{sql}\ngot: {:?}",
            parsed.diagnostics()
        );
    }
}
