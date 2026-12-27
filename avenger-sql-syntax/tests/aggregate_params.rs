//! Syntax, formatting, and validation tests for `MEASURE<T>` and `MEASURE<ANY TYPE>`
//! parameters on components, tools, and aggregate functions.

use avenger_sql_syntax::{format, parse, parse_module, Role};

#[test]
fn parses_and_formats_measure_params() {
    let sql = "\
CREATE COMPONENT mark_datashade(
    x ANY TYPE,
    y ANY TYPE,
    measure MEASURE<ANY TYPE> DEFAULT COUNT(*),
    opacity MEASURE<FLOAT64> DEFAULT NULL,
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE AGG(measure) AS chart;
END;
";
    let parsed = parse(sql);
    assert!(
        parsed.diagnostics().is_empty(),
        "{:?}",
        parsed.diagnostics()
    );
    let formatted = format::format(sql, Role::Script);
    assert!(
        formatted.contains("MEASURE<ANY TYPE>") && formatted.contains("MEASURE<FLOAT64>"),
        "formatted:\n{formatted}"
    );
    let reparsed = parse(&formatted);
    assert!(
        reparsed.diagnostics().is_empty(),
        "{:?}",
        reparsed.diagnostics()
    );

    let module = "\
MODULE m;
CREATE PUBLIC AGGREGATE FUNCTION my_metric<T>(m MEASURE<T>) RETURNS T AS (AGG(m));
CREATE PUBLIC TOOL my_tool(m MEASURE<ANY TYPE> DEFAULT COUNT(*))
BEGIN
    FROM GROUP ROWS |> AGGREGATE AGG(m) AS chart;
END;
";
    let parsed_mod = parse_module(module);
    assert!(
        parsed_mod.diagnostics().is_empty(),
        "{:?}",
        parsed_mod.diagnostics()
    );

    // `measure` remains usable as a normal column and alias identifier.
    let ident_sql = "FROM t |> WHERE measure > 0 |> SELECT measure, x AS measure;";
    let parsed_ident = parse(ident_sql);
    assert!(
        parsed_ident.diagnostics().is_empty(),
        "{:?}",
        parsed_ident.diagnostics()
    );
}

#[test]
fn rejects_invalid_measure_param_positions() {
    for (sql, expected) in [
        (
            "CREATE COMPONENT c(OUT m MEASURE<INT64>) BEGIN FROM GROUP ROWS |> AGGREGATE AGG(m) AS chart; END;",
            "must be IN",
        ),
        (
            "CREATE COMPONENT c(INOUT m MEASURE<INT64>) BEGIN FROM GROUP ROWS |> AGGREGATE AGG(m) AS chart; END;",
            "must be IN",
        ),
        (
            "CREATE COMPONENT c(m MEASURE<INT64> NOT AGGREGATE) BEGIN FROM GROUP ROWS |> AGGREGATE AGG(m) AS chart; END;",
            "NOT AGGREGATE",
        ),
        (
            "CREATE COMPONENT c(m MEASURE<INT64> COLUMN) BEGIN FROM GROUP ROWS |> AGGREGATE AGG(m) AS chart; END;",
            "COLUMN",
        ),
        (
            "CREATE FUNCTION s(m MEASURE<INT64>) RETURNS INT64 AS (AGG(m));",
            "belongs to a component, tool, or aggregate function",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(m MEASURE<INT64> NOT AGGREGATE) RETURNS INT64 AS (AGG(m));",
            "NOT AGGREGATE",
        ),
    ] {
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
