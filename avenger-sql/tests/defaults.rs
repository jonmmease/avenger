//! The defaults of the parameters of SQL functions: a call that omits an argument takes its
//! parameter's `DEFAULT`, by place or past a named argument, in scalar, aggregate, window, and
//! table functions and in the functions of modules, and the errors of a default that is not a
//! literal of its parameter's type. The values are GoogleSQL's. avenger-sql-syntax checks that no
//! parameter without a default follows one with a default.

mod pass;

use avenger_sql::catalog::MemoryCatalog;

/// A module with a function whose parameters have defaults.
const STATS: &str = "MODULE stats;
CREATE PUBLIC AGGREGATE FUNCTION quantile(x FLOAT64, p FLOAT64 DEFAULT 0.5 NOT AGGREGATE) AS (PERCENTILE_CONT(x, p));";

fn catalog() -> MemoryCatalog {
    pass::catalog().with_module(&["stats"], STATS)
}

/// The rows of `text` as lines of cells, in their order.
async fn lines(text: &str) -> Vec<String> {
    let batches = pass::run_in(&pass::session(), &catalog(), text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    let table = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string();
    (table.lines().filter(|line| !line.starts_with('+')))
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            cells.join(" ")
        })
        .collect()
}

#[tokio::test]
async fn an_omitted_argument_takes_its_default() {
    let text = "CREATE TEMP FUNCTION f(x INT64, y INT64 DEFAULT 2) AS (x + y);
CREATE TEMP FUNCTION g(x INT64, y INT64 DEFAULT 2, z INT64 DEFAULT 3) AS (x + y * z);
FROM one |> SELECT f(1) AS a, f(1, 5) AS b, f(1, y => 7) AS c, g(1, z => 10) AS d";
    assert_eq!(lines(text).await, ["a b c d", "3 6 8 21"]);
}

#[tokio::test]
async fn a_default_is_a_literal_in_the_type_of_its_parameter() {
    let text = "CREATE TEMP FUNCTION f(
    x FLOAT64 DEFAULT 1,
    d DATE DEFAULT '2020-01-02',
    a ARRAY<INT64> DEFAULT [1, 2],
    n INT64 DEFAULT -1,
    s STRUCT<a INT64> DEFAULT STRUCT(1 AS a),
    t ANY TYPE DEFAULT 3,
    u STRING DEFAULT NULL
) AS (FORMAT('%T %T %T %T %T %T %T', x, d, a, n, s.a, t, u));
FROM one |> SELECT f() AS v, f(t => 'a') AS w";
    assert_eq!(
        lines(text).await,
        [
            "v w",
            "1.0 DATE \"2020-01-02\" [1, 2] -1 1 3 NULL 1.0 DATE \"2020-01-02\" [1, 2] -1 1 \"a\" NULL"
        ]
    );
}

#[tokio::test]
async fn aggregate_window_and_table_functions_take_defaults() {
    let text = "CREATE TEMP AGGREGATE FUNCTION quantile(x FLOAT64, p FLOAT64 DEFAULT 0.5 NOT AGGREGATE) AS (PERCENTILE_CONT(x, p));
FROM UNNEST([1, 2, 3, 40]) AS x |> AGGREGATE quantile(x) AS median, quantile(x, 0.25) AS lower_quartile";
    assert_eq!(lines(text).await, ["median lower_quartile", "2.5 1.75"]);
    let text = "CREATE TEMP FUNCTION scaled_total(x INT64, k FLOAT64 DEFAULT 2) OVER w AS (SUM(x * k) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));
FROM UNNEST([1, 2]) AS x |> EXTEND scaled_total(x) OVER () AS s |> ORDER BY x";
    assert_eq!(lines(text).await, ["x s", "1 6.0", "2 6.0"]);
    let text = "CREATE TEMP TABLE FUNCTION upto(n INT64 DEFAULT 2) AS (FROM UNNEST(GENERATE_ARRAY(1, n)) AS v);
FROM upto() |> AGGREGATE COUNT(*) AS two |> CROSS JOIN (FROM upto(3) |> AGGREGATE COUNT(*) AS three)";
    assert_eq!(lines(text).await, ["two three", "2 3"]);
    let text = "IMPORT MODULE stats;
FROM UNNEST([1, 2, 3, 40]) AS x |> AGGREGATE stats.quantile(x) AS median";
    assert_eq!(lines(text).await, ["median", "2.5"]);
}

#[test]
fn errors_follow_googlesql() {
    #[rustfmt::skip]
    let cases = [
        ("CREATE TEMP FUNCTION f(x INT64 DEFAULT 1 + 1) AS (x)", "Function parameter default value must be a literal", "1 + 1"),
        ("CREATE TEMP FUNCTION f(x INT64 DEFAULT DATE '2020-01-01') AS (x)", "Default argument value does not match the argument type. Got: DATE, expected: INT64", "DATE '2020-01-01'"),
        ("CREATE TEMP FUNCTION f(x INT64, y INT64 DEFAULT 2) AS (x + y); FROM one |> SELECT f() AS v", "No matching signature for function f: the argument x is missing", "f()"),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(text);
        assert_eq!(
            errors,
            vec![(message.to_string(), at.to_string())],
            "{text}"
        );
    }
}
