//! The pass's plans of the sources and the core operators, against the rows of hand-written
//! standard queries that DataFusion plans.

use crate::pass;

use std::sync::Arc;

use arrow::{
    array::{AsArray, Int64Array, RecordBatch},
    datatypes::{DataType, Field, Int64Type, Schema},
};
use avenger_chart::{charts_from_arrow, Decode};
use datafusion::{
    datasource::MemTable,
    prelude::{SessionConfig, SessionContext},
};
use pass::{errors, rows, run, run_in, standard_rows, table_text};

/// A catalog with the table `big` of 200,000 rows, `i` and `y`, whose `y` is a permutation of
/// `i`, in 8 partitions, and a session with 8 partitions.
fn big() -> (SessionContext, avenger_sql::catalog::MemoryCatalog) {
    let schema = Arc::new(Schema::new(vec![
        Field::new("i", DataType::Int64, false),
        Field::new("y", DataType::Int64, false),
    ]));
    let partitions = (0..8)
        .map(|p| {
            let i: Vec<i64> = (p * 25_000..(p + 1) * 25_000).collect();
            let y: Vec<i64> = i.iter().map(|i| (i * 7919) % 200_000).collect();
            let batch = RecordBatch::try_new(
                schema.clone(),
                vec![Arc::new(Int64Array::from(i)), Arc::new(Int64Array::from(y))],
            )
            .unwrap();
            vec![batch]
        })
        .collect();
    let table = Arc::new(MemTable::try_new(schema, partitions).unwrap());
    let ctx = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(8));
    (ctx, pass::catalog().with_table(&["big"], table))
}

/// The column `name` of the result of `query` over `big`, in the order of its rows.
async fn column(query: &str, name: &str) -> Vec<i64> {
    let (ctx, catalog) = big();
    let batches = run_in(&ctx, &catalog, query)
        .await
        .unwrap_or_else(|errors| panic!("{query}: {errors:?}"));
    let mut values = Vec::new();
    for batch in batches {
        let column = batch.column_by_name(name).expect("the column");
        let column = arrow::compute::cast(column, &DataType::Int64).unwrap();
        values.extend(column.as_primitive::<Int64Type>().values().iter().copied());
    }
    values
}

fn descending(values: &[i64]) -> bool {
    values.windows(2).all(|pair| pair[0] >= pair[1])
}

#[tokio::test]
async fn the_order_of_the_rows_survives_computed_projections() {
    let query = "FROM big |> ORDER BY y DESC |> SET i = i * 2 |> EXTEND i + 1 AS w";
    let y = column(query, "y").await;
    assert_eq!(y.len(), 200_000);
    assert!(descending(&y), "{query} is not in order");
    let query = "FROM big |> ORDER BY y |> SELECT i * 3 AS k, y |> DROP y";
    let k = column(query, "k").await;
    let expected: Vec<i64> = {
        let mut pairs: Vec<(i64, i64)> = (0..200_000)
            .map(|i| ((i * 7919) % 200_000, i * 3))
            .collect();
        pairs.sort();
        pairs.into_iter().map(|(_, k)| k).collect()
    };
    assert_eq!(k, expected, "a dropped key orders the rows");
}

#[tokio::test]
async fn a_limit_takes_the_first_rows_in_the_order() {
    let query = "FROM big |> ORDER BY y DESC |> LIMIT 5 |> EXTEND y * 2 AS z";
    assert_eq!(
        column(query, "y").await,
        [199_999, 199_998, 199_997, 199_996, 199_995]
    );
    let query = "FROM big |> ORDER BY y |> LIMIT 2 OFFSET 3";
    assert_eq!(column(query, "y").await, [3, 4]);
}

#[tokio::test]
async fn the_operators_that_keep_the_order_keep_it() {
    for query in [
        "FROM big |> ORDER BY y DESC |> RENAME y AS v |> SELECT v AS y, i",
        "FROM big |> ORDER BY y DESC |> AS b |> SELECT b.y, b.i + 1 AS j",
        "FROM big |> ORDER BY y DESC |> SET y = y * 1 |> DROP i",
        "FROM big |> ORDER BY y DESC |> WHERE i >= 0",
        "FROM big |> ORDER BY MOD(i * 7919, 200000) DESC |> SELECT y",
        "FROM big |> ORDER BY 2 DESC",
        // Two keys of one column, which a query in parentheses carries once.
        "(FROM big |> ORDER BY y DESC, y) |> SELECT y",
    ] {
        let y = column(query, "y").await;
        assert_eq!(y.len(), 200_000, "{query}");
        assert!(descending(&y), "{query} is not in order");
    }
    let query = "FROM big |> ORDER BY y |> SET y = 200000 - y |> SELECT y";
    assert!(
        descending(&column(query, "y").await),
        "the key is the value before SET"
    );
}

#[tokio::test]
async fn a_window_function_orders_the_rows() {
    let text =
        table_text("FROM t |> ORDER BY ROW_NUMBER() OVER (ORDER BY x DESC) |> SELECT x").await;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(&lines[3..6], ["| 3 |", "| 2 |", "| 1 |"]);
}

#[tokio::test]
async fn select_extend_set_drop_and_rename() {
    assert_eq!(
        rows("FROM penguins |> SELECT species, body_mass_g / 1000 AS kg |> EXTEND kg * 2 AS twice |> SET kg = ROUND(kg, 1) |> DROP twice |> RENAME kg AS mass").await,
        standard_rows("SELECT species, round(body_mass_g / 1000, 1) AS mass FROM penguins").await,
    );
    assert_eq!(
        rows("FROM penguins |> LIMIT 3 |> SELECT * EXCEPT (sex) REPLACE (UPPER(island) AS island)").await,
        standard_rows("SELECT species, upper(island) AS island, bill_length_mm, bill_depth_mm, flipper_length_mm, body_mass_g FROM (SELECT * FROM penguins LIMIT 3)").await,
    );
}

#[tokio::test]
async fn rename_and_set_keep_the_place_of_their_column() {
    let text =
        table_text("FROM penguins |> LIMIT 1 |> RENAME island AS isle |> SET species = 'x'").await;
    let header = text.lines().nth(1).unwrap();
    assert!(header.starts_with("| species | isle "), "{header}");
}

#[tokio::test]
async fn errors_of_the_operators_point_at_their_text() {
    for (query, message, at) in [
        (
            "FROM penguins |> SET nope = 1",
            "Column nope in pipe SET does not exist",
            "nope",
        ),
        (
            "FROM penguins |> RENAME nope AS x",
            "Column nope in pipe RENAME does not exist",
            "nope",
        ),
        (
            "FROM penguins |> DROP nope",
            "Column nope in pipe DROP does not exist",
            "nope",
        ),
        (
            "FROM penguins |> SELECT * REPLACE (1 AS nope)",
            "Column nope in SELECT * REPLACE list does not exist",
            "nope",
        ),
        (
            "FROM penguins |> SELECT species, COUNT(*) AS n",
            "Aggregate function COUNT not allowed in pipe SELECT",
            "COUNT(*)",
        ),
        (
            "FROM penguins |> EXTEND MAX(body_mass_g) AS m",
            "Aggregate function MAX not allowed in pipe EXTEND",
            "MAX(body_mass_g)",
        ),
        (
            "FROM penguins |> AGGREGATE species GROUP BY species",
            "Pipe AGGREGATE cannot include non-aggregate expressions",
            "species",
        ),
        (
            "FROM penguins |> AGGREGATE COUNT(*) GROUP BY 1",
            "GROUP BY ordinal not allowed in pipe AGGREGATE",
            "1",
        ),
        (
            "FROM penguins |> WHERE body_mass_g",
            "WHERE clause should return type BOOL, but returns FLOAT64",
            "body_mass_g",
        ),
        (
            "FROM penguins |> LIMIT 1.5",
            "LIMIT ... OFFSET ... expects an INT64 literal or parameter, got FLOAT64",
            "1.5",
        ),
        ("FROM nope", "Table not found: nope", "nope"),
        (
            "FROM penguins |> WHERE species = 1",
            "No matching signature for operator = for argument types: STRING, INT64",
            "species = 1",
        ),
        (
            "FROM penguins |> AGGREGATE SUM(MAX(body_mass_g))",
            "Aggregations of aggregations are not allowed",
            "MAX(body_mass_g)",
        ),
        (
            "FROM penguins |> AGGREGATE SUM(body_mass_g) + bill_depth_mm GROUP BY species",
            "The item reads the column bill_depth_mm, which is neither grouped nor aggregated",
            "SUM(body_mass_g) + bill_depth_mm",
        ),
        (
            "FROM penguins AS p |> JOIN penguins AS p ON TRUE",
            "Duplicate table alias p in the same FROM clause",
            "p",
        ),
        (
            "FROM penguins AS a NATURAL JOIN penguins AS b",
            "Natural join not supported",
            "NATURAL",
        ),
    ] {
        let found = errors(query);
        assert_eq!(
            found.first(),
            Some(&(message.to_string(), at.to_string())),
            "{query}"
        );
    }
}

#[tokio::test]
async fn a_query_in_parentheses_names_its_columns_without_its_tables() {
    assert_eq!(
        rows("FROM penguins |> JOIN (FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY species) USING (species) |> AGGREGATE MAX(n) AS most").await,
        ["+------+", "+------+", "+------+", "| 152  |", "| most |"],
    );
    assert_eq!(
        rows("FROM penguins |> CROSS JOIN (FROM penguins |> LIMIT 1 |> SELECT species AS other) |> AGGREGATE COUNT(*) AS n").await,
        ["+-----+", "+-----+", "+-----+", "| 344 |", "| n   |"],
    );
    assert_eq!(
        rows("(FROM t |> WHERE x > 1) AS u |> SELECT u.x").await,
        ["+---+", "+---+", "+---+", "| 2 |", "| 3 |", "| x |"],
    );
}

#[tokio::test]
async fn each_kind_of_join() {
    let target =
        "(FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY island |> WHERE island <> 'Dream')";
    let standard =
        "(SELECT island, count(*) AS n FROM penguins GROUP BY island HAVING island <> 'Dream')";
    for (kind, standard_kind) in [
        ("JOIN", "JOIN"),
        ("INNER JOIN", "INNER JOIN"),
        ("LEFT JOIN", "LEFT JOIN"),
        ("LEFT OUTER JOIN", "LEFT OUTER JOIN"),
        ("RIGHT JOIN", "RIGHT JOIN"),
        ("FULL OUTER JOIN", "FULL OUTER JOIN"),
    ] {
        assert_eq!(
            rows(&format!("FROM penguins AS p |> {kind} {target} AS c ON p.island = c.island |> AGGREGATE COUNT(*) AS k, SUM(n) AS s GROUP BY species")).await,
            standard_rows(&format!("SELECT species, count(*) AS k, sum(n) AS s FROM penguins AS p {standard_kind} {standard} AS c ON p.island = c.island GROUP BY species")).await,
            "{kind}",
        );
    }
    assert_eq!(
        rows("FROM t AS a, t AS b |> AGGREGATE COUNT(*) AS n").await,
        ["+---+", "+---+", "+---+", "| 9 |", "| n |"],
    );
}

#[tokio::test]
async fn a_join_using_has_each_key_once() {
    let using = "FROM t AS a |> JOIN (FROM t |> SELECT x, s AS y) AS b USING (x)";
    let text = table_text(&format!("{using} |> AS j |> SELECT * |> ORDER BY x")).await;
    assert_eq!(text.lines().nth(1).unwrap(), "| x | s | y |");
    assert_eq!(text.lines().nth(3).unwrap(), "| 1 | a | a |");
    let text = table_text(&format!("{using} |> RENAME x AS key |> ORDER BY 1")).await;
    assert_eq!(text.lines().nth(1).unwrap(), "| key | s | y |");
    let left = "(FROM t |> WHERE x < 3)";
    let right = "(FROM t |> WHERE x > 1 |> SELECT x, s AS y)";
    assert_eq!(
        rows(&format!(
            "FROM {left} AS a |> FULL OUTER JOIN {right} AS b USING (x) |> SELECT x"
        ))
        .await,
        ["+---+", "+---+", "+---+", "| 1 |", "| 2 |", "| 3 |", "| x |"],
    );
    assert_eq!(
        rows(&format!(
            "FROM {left} AS a |> RIGHT JOIN {right} AS b USING (x) |> SELECT x, a.x AS ax"
        ))
        .await,
        [
            "+---+----+",
            "+---+----+",
            "+---+----+",
            "| 2 | 2  |",
            "| 3 |    |",
            "| x | ax |"
        ],
    );
    // The keys take their common type: an INT64 and a FLOAT64 join as FLOAT64s.
    assert_eq!(
        rows("FROM t |> JOIN (FROM t |> SELECT CAST(x AS FLOAT64) AS x) USING (x) |> AGGREGATE COUNT(*) AS n").await,
        ["+---+", "+---+", "+---+", "| 3 |", "| n |"],
    );
}

#[tokio::test]
async fn aggregate_suffixes_order_the_rows() {
    let text = table_text("FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY species DESC").await;
    assert_eq!(text.lines().nth(3).unwrap(), "| Gentoo    | 124 |");
    let text = table_text("FROM penguins |> AGGREGATE COUNT(*) AS n DESC GROUP BY island").await;
    assert_eq!(text.lines().nth(3).unwrap(), "| Biscoe    | 168 |");
    let text =
        table_text("FROM penguins |> AGGREGATE COUNT(*) AS n GROUP AND ORDER BY island").await;
    assert_eq!(text.lines().nth(3).unwrap(), "| Biscoe    | 168 |");
}

#[tokio::test]
async fn aggregates_marks_and_windows_plan_in_items() {
    assert_eq!(
        rows("FROM penguins |> AGGREGATE COUNT(*) AS n, COUNTIF(sex = 'FEMALE') AS f, SUM(body_mass_g) / COUNT(body_mass_g) AS mean GROUP BY species").await,
        standard_rows("SELECT species, count(*) AS n, count(*) FILTER (WHERE sex = 'FEMALE') AS f, sum(body_mass_g) / count(body_mass_g) AS mean FROM penguins GROUP BY species").await,
    );
    assert_eq!(
        rows("FROM penguins |> AGGREGATE SUM(body_mass_g) + flipper_length_mm AS s GROUP BY flipper_length_mm |> WHERE flipper_length_mm = 172").await,
        standard_rows("SELECT flipper_length_mm, sum(body_mass_g) + flipper_length_mm AS s FROM penguins WHERE flipper_length_mm = 172 GROUP BY flipper_length_mm").await,
    );
    let batches = run("FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY species |> AGGREGATE mark_bar(x => species, y => n ORDER BY species) AS chart")
        .await
        .unwrap();
    let column = batches[0].column_by_name("chart").expect("a chart column");
    let charts = charts_from_arrow(column, Decode::Auto).unwrap();
    assert_eq!(charts.len(), 1);
    assert!(charts[0].is_some());
    assert_eq!(
        rows("FROM penguins |> EXTEND ROW_NUMBER() OVER (PARTITION BY species ORDER BY body_mass_g, bill_length_mm) AS r |> WHERE r = 1 |> SELECT species, island, body_mass_g").await,
        // GoogleSQL orders NULL first, where DataFusion's default orders it last.
        standard_rows("SELECT species, island, body_mass_g FROM (SELECT *, row_number() OVER (PARTITION BY species ORDER BY body_mass_g NULLS FIRST, bill_length_mm NULLS FIRST) AS r FROM penguins) WHERE r = 1").await,
    );
    assert_eq!(
        rows("FROM t |> EXTEND SUM(x) OVER (ORDER BY x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS w |> SELECT x, w").await,
        ["+---+---+", "+---+---+", "+---+---+", "| 1 | 1 |", "| 2 | 3 |", "| 3 | 5 |", "| x | w |"],
    );
}

#[tokio::test]
async fn as_keeps_the_key_of_the_order_among_columns_of_one_name() {
    let query = "FROM t |> CROSS JOIN (FROM t |> SELECT x * 10 AS x) AS z |> ORDER BY z.x DESC, t.x |> AS w";
    let text = table_text(query).await;
    let z: Vec<&str> = (text.lines().skip(3).take(9))
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .next_back()
                .unwrap()
                .trim()
        })
        .collect();
    assert_eq!(
        z,
        ["30", "30", "30", "20", "20", "20", "10", "10", "10"],
        "{text}"
    );
    // The two columns named x make `w.x` ambiguous, as in GoogleSQL.
    assert_eq!(
        errors(&format!("{query} |> SELECT w.x")),
        [("Column name x is ambiguous".to_string(), "x".to_string())]
    );
}

#[tokio::test]
async fn distinct_gives_each_row_once() {
    assert_eq!(
        rows("FROM penguins |> SELECT DISTINCT species").await,
        standard_rows("SELECT DISTINCT species FROM penguins").await,
    );
    assert_eq!(
        rows("FROM penguins |> SELECT island, species |> DISTINCT |> AGGREGATE COUNT(*) AS n")
            .await,
        ["+---+", "+---+", "+---+", "| 5 |", "| n |"],
    );
}

#[tokio::test]
async fn a_sample_keeps_about_its_percent_and_repeats_with_a_seed() {
    let count = |text: String| async move { column(&text, "n").await[0] };
    let n =
        count("FROM big |> TABLESAMPLE BERNOULLI (10 PERCENT) |> AGGREGATE COUNT(*) AS n".into())
            .await;
    assert!((19_000..21_000).contains(&n), "{n} of 200,000 rows");
    let n = count("FROM big |> TABLESAMPLE RESERVOIR (100 ROWS PARTITION BY MOD(i, 4)) |> AGGREGATE COUNT(*) AS n".into()).await;
    assert_eq!(n, 400);
    let sample = "FROM t |> ORDER BY x |> TABLESAMPLE BERNOULLI (50 PERCENT) REPEATABLE (3) |> AGGREGATE STRING_AGG(s, ',' ORDER BY s) AS kept";
    assert_eq!(table_text(sample).await, table_text(sample).await);
}

#[tokio::test]
async fn a_limit_in_a_join_target_takes_the_first_rows_in_its_order() {
    assert_eq!(
        rows("FROM one |> CROSS JOIN (FROM penguins |> WHERE body_mass_g IS NOT NULL |> ORDER BY body_mass_g DESC |> LIMIT 2 |> SELECT body_mass_g)").await,
        ["+-----+-------------+", "+-----+-------------+", "+-----+-------------+", "| 1   | 6050.0      |", "| 1   | 6300.0      |", "| one | body_mass_g |"],
    );
}

#[tokio::test]
async fn an_empty_array_literal_coerces_to_any_array() {
    // `[]` is an `ARRAY<INT64>` alone, and an array of the type beside it.
    let analysis = pass::analysis("FROM t |> SELECT [] AS e, IF(x = 1, [], ['a']) AS s");
    let plan = analysis
        .plan
        .unwrap_or_else(|| panic!("{:?}", analysis.diagnostics));
    let types: Vec<String> = (plan.schema().fields().iter())
        .map(|field| avenger_sql::types::googlesql_name(field.data_type()))
        .collect();
    assert_eq!(types, ["ARRAY<INT64>", "ARRAY<STRING>"]);
    assert!(table_text("FROM t |> SELECT IF(x = 1, [], ['a']) AS s")
        .await
        .contains("[]"));
}

#[tokio::test]
async fn a_cast_to_an_integer_rounds_half_away_from_zero() {
    let text = table_text(
        "FROM one |> SELECT CAST(2.5 AS INT64) AS a, CAST(-2.5 AS INT64) AS b, CAST(1.4 AS INT64) AS c, SAFE_CAST(NUMERIC '0.5' AS INT64) AS d",
    )
    .await;
    let row = text.lines().nth(3).expect("a row");
    let cells: Vec<&str> = row.trim_matches('|').split('|').map(str::trim).collect();
    assert_eq!(cells, ["3", "-3", "1", "1"]);
}

#[tokio::test]
async fn a_parenthesized_name_names_its_column() {
    let analysis = pass::analysis(
        "FROM sales |> AGGREGATE COUNT(*) AS n GROUP BY GROUPING SETS ((sp), (isl), ()) |> SELECT (sp), ((isl)), n",
    );
    let plan = analysis.plan.expect("a plan");
    let names: Vec<&str> = (plan.schema().fields().iter())
        .map(|field| field.name().as_str())
        .collect();
    assert_eq!(names, ["sp", "isl", "n"]);
}

#[tokio::test]
async fn functions_fail_where_googlesql_fails_and_safe_gives_null() {
    let cases = [
        ("SQRT(-1)", "Argument to SQRT cannot be negative: -1"),
        (
            "SQRT(NUMERIC '-4')",
            "SQRT is undefined for negative value: SQRT(-4)",
        ),
        ("LN(0)", "Floating point error in function: LN(0)"),
        ("LOG(0)", "Floating point error in function: LN(0)"),
        ("LOG(8, 1)", "Floating point error in function: LOG(8, 1)"),
        (
            "LOG10(-2.25)",
            "Floating point error in function: LOG10(-2.25)",
        ),
        (
            "POW(-8, 0.5)",
            "Floating point error in function: POW(-8, 0.5)",
        ),
        ("POW(NUMERIC '0', -1)", "division by zero: POW(0, -1)"),
        ("[1, 2][OFFSET(5)]", "Array index 5 is out of bounds"),
        ("[1, 2][ORDINAL(0)]", "Array index 0 is out of bounds"),
        (
            "REPEAT('ab', -1)",
            "Second argument (repeat count) for REPEAT cannot be negative",
        ),
        (
            "LPAD('abc', -1)",
            "Second argument (output size) for LPAD/RPAD cannot be negative",
        ),
        (
            "RPAD('abc', 5, '')",
            "Third argument (pad pattern) for LPAD/RPAD cannot be empty",
        ),
        (
            "LEFT('abc', -1)",
            "Second argument in LEFT() cannot be negative",
        ),
        (
            "SUBSTRING('abc', 1, -1)",
            "Third argument in SUBSTR() cannot be negative",
        ),
    ];
    let mut failures = Vec::new();
    for (expr, message) in cases {
        match run(&format!("FROM one |> SELECT {expr} AS v")).await {
            Err(errors) if errors[0].contains(message) => {}
            other => failures.push(format!("{expr}: {other:?}")),
        }
        // `SAFE.` returns `NULL` where the call fails.
        if !expr.starts_with('[') {
            let text = table_text(&format!("FROM one |> SELECT SAFE.{expr} AS v")).await;
            let row = text.lines().nth(3).unwrap_or_default();
            if !row.trim_matches(|c| c == '|' || c == ' ').is_empty() {
                failures.push(format!("SAFE.{expr}: {row}"));
            }
        }
    }
    // The `SAFE_` subscripts are `NULL` out of the array, and a branch that no row takes doesn't
    // fail.
    let text = table_text(
        "FROM t |> WHERE x = 1 |> SELECT [1][SAFE_OFFSET(3)] AS a, IF(x = 2, SQRT(-1), 0.0) AS b",
    )
    .await;
    assert!(text.contains("|   | 0.0 |"), "{text}");
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// The forms that GoogleSQL plans and the pass planned only in part: windows in a pipe `WHERE`,
/// `DISTINCT` windows, `LIKE ANY UNNEST`, array paths in `FROM`, `LEFT JOIN UNNEST ... ON`,
/// `STRICT` unnests, `HAVING MAX` with grouping sets, `BYTES` bitwise operators, pipe `CALL` of
/// a temporary table function, `.*` of an expression, and `SELECT AS STRUCT` and `AS VALUE`.
#[tokio::test]
async fn the_pass_plans_googlesqls_forms() {
    let cases = [
        (
            "FROM t |> WHERE ROW_NUMBER() OVER (ORDER BY x DESC) = 1 |> SELECT x",
            "| x |\n| 3 |",
        ),
        (
            "FROM t |> EXTEND COUNT(DISTINCT s) OVER () AS n |> SELECT x, n",
            "| x | n |\n| 1 | 2 |\n| 2 | 2 |\n| 3 | 2 |",
        ),
        (
            "FROM t |> SELECT x, s LIKE ANY UNNEST(['a%', 'b']) AS any_, s NOT LIKE ALL UNNEST(['a', 'c']) AS all_",
            "| x | any_ | all_  |\n| 1 | true | false |\n| 2 | true | true  |\n| 3 |      |       |",
        ),
        (
            "FROM arrays, arrays.xs AS v WITH OFFSET AS o |> SELECT k, v, o",
            "| k | v | o |\n| 1 | 1 | 0 |\n| 1 | 2 | 1 |",
        ),
        (
            "FROM arrays LEFT JOIN UNNEST(arrays.xs) AS v ON v > 1 |> SELECT k, v",
            "| k | v |\n| 1 | 2 |\n| 2 |   |\n| 3 |   |",
        ),
        (
            "FROM UNNEST([1, 2] AS a, [3, 4] AS b, mode => 'STRICT') |> SELECT a, b",
            "| a | b |\n| 1 | 3 |\n| 2 | 4 |",
        ),
        (
            "FROM sales |> AGGREGATE ANY_VALUE(isl HAVING MAX m) AS top, SUM(m) AS total, GROUPING(sp) AS g GROUP BY ROLLUP(sp)",
            "| sp | top | total | g |\n|    | x   | 11    | 1 |\n| A  | y   | 3     | 0 |\n| B  | x   | 8     | 0 |",
        ),
        (
            r"FROM one |> SELECT b'\x0f' & b'\x3c' AS a, ~b'\x0f' AS n, b'\x01\x00' >> 1 AS r, -8 >> 60 AS i",
            "| a  | n  | r    | i  |\n| 0c | f0 | 0080 | 15 |",
        ),
        (
            "CREATE TABLE FUNCTION top_n(src ANY TABLE, x COLUMN OF src, k INT64) AS (FROM src |> ORDER BY x DESC |> LIMIT k); FROM t |> CALL top_n(x, 2) |> SELECT x",
            "| x |\n| 2 |\n| 3 |",
        ),
        (
            "FROM t |> SELECT STRUCT(x AS a, s AS b, x * 2 AS c).* EXCEPT (b) REPLACE (x AS c)",
            "| a | c |\n| 1 | 1 |\n| 2 | 2 |\n| 3 | 3 |",
        ),
        (
            "FROM t |> AGGREGATE ARRAY_AGG(STRUCT(x AS a, s AS b) ORDER BY x DESC LIMIT 1)[OFFSET(0)].*",
            "| a | b |\n| 3 |   |",
        ),
        (
            "FROM t |> SELECT AS STRUCT x, s |> WHERE x > 1 |> SELECT *",
            "| x | s |\n| 2 | b |\n| 3 |   |",
        ),
        (
            "FROM t |> SELECT AS VALUE x |> SELECT *",
            "| $col_1 |\n| 1      |\n| 2      |\n| 3      |",
        ),
    ];
    let mut failures = Vec::new();
    for (query, expected) in cases {
        let found: Vec<String> = (rows(query).await.into_iter())
            .filter(|line| line.starts_with('|'))
            .collect();
        let mut expected: Vec<String> = expected.lines().map(String::from).collect();
        expected.sort();
        if found != expected {
            failures.push(format!("{query}\n{}", found.join("\n")));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// The errors of those forms, as GoogleSQL's.
#[tokio::test]
async fn the_forms_fail_where_googlesql_fails() {
    let cases = [
        (
            "FROM UNNEST([1, 2] AS a, [3] AS b, mode => 'STRICT')",
            "Unnested arrays under STRICT mode must have equal lengths",
        ),
        (
            r"FROM one |> SELECT b'\x0f' | b'\x3c\x00' AS a",
            "Bitwise binary operator for BYTES requires equal length of the inputs. Got 1 bytes on the left hand side and 2 bytes on the right hand side.",
        ),
        (
            "FROM one |> SELECT 8 >> -1 AS a",
            "Bitwise shift by negative offset.",
        ),
        (
            "CREATE TABLE FUNCTION f(k INT64) AS (FROM t |> LIMIT k); FROM t |> CALL f(2)",
            "Table-valued function cannot be called with pipe CALL syntax because its signature does not include a table-typed argument",
        ),
        (
            "FROM t |> EXTEND COUNT(DISTINCT s) OVER (ORDER BY x) AS n",
            "Window ORDER BY is not allowed if DISTINCT is specified",
        ),
        (
            "FROM t |> SELECT AS VALUE x, s",
            "SELECT AS VALUE query must have exactly one column",
        ),
        ("FROM t WITH OFFSET", "WITH OFFSET can only be used with array scans"),
    ];
    let mut failures = Vec::new();
    for (query, message) in cases {
        match run(query).await {
            Err(errors) if errors[0].contains(message) => {}
            other => failures.push(format!("{query}: {other:?}")),
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

// --- MATCH_RECOGNIZE ---
//
// The queries and their rows are the cases of `execute_query` in the research notes of
// `MATCH_RECOGNIZE`, with the rows as GoogleSQL's `TO_JSON_STRING` writes them.

/// The rows of `text` as a JSON array of objects, in their order.
async fn json(text: &str) -> String {
    use datafusion::arrow::json::{writer::JsonArray, WriterBuilder};
    let batches = run(text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    let mut writer = WriterBuilder::new()
        .with_explicit_nulls(true)
        .build::<_, JsonArray>(Vec::new());
    for batch in &batches {
        writer.write(batch).unwrap();
    }
    writer.finish().unwrap();
    match String::from_utf8(writer.into_inner()).unwrap() {
        text if text.is_empty() => "[]".to_string(),
        text => text,
    }
}

#[tokio::test]
async fn the_clause_follows_a_source_or_a_pipe_operator() {
    // Both forms, an alias, and a clause after another.
    let cases = [
        // pipe_basic
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MIN(a.id) AS s, MAX(b.id) AS e, COUNT(*) AS n PATTERN (a b+) DEFINE a AS TRUE, b AS price < PREV(price)) |> ORDER BY s"#,
            r#"[{"s":1,"e":3,"n":3},{"s":5,"e":7,"n":3}]"#,
        ),
        // from_form
        (
            r#"FROM (FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT *) MATCH_RECOGNIZE(ORDER BY id MEASURES MIN(a.id) AS s, MAX(b.id) AS e PATTERN (a b+) DEFINE a AS TRUE, b AS price < PREV(price)) AS mr |> SELECT mr.s, mr.e |> ORDER BY s"#,
            r#"[{"s":1,"e":3},{"s":5,"e":7}]"#,
        ),
        // pipe_alias
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MIN(id) AS s PATTERN (a b+) DEFINE a AS TRUE, b AS price < PREV(price)) AS mr |> SELECT mr.s |> ORDER BY s"#,
            r#"[{"s":1},{"s":5}]"#,
        ),
        // pipe_mr_twice
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MIN(id) AS s, COUNT(*) AS n PATTERN (a b) DEFINE a AS TRUE, b AS TRUE) |> MATCH_RECOGNIZE(ORDER BY s MEASURES SUM(n) AS total PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"[{"total":6}]"#,
        ),
    ];
    for (query, rows) in cases {
        assert_eq!(json(query).await, rows, "{query}");
    }
}

#[tokio::test]
async fn partitions_match_apart_in_their_order() {
    // Partitions, a NULL key, partition columns in measures, anchors per partition, and NULL order keys first.
    let cases = [
        // partition_by
        (
            r#"FROM UNNEST([STRUCT('a' AS sym, 1 AS id, 5 AS price), STRUCT('b', 2, 50), STRUCT('a', 3, 4), STRUCT('b', 4, 40), STRUCT('a', 5, 6), STRUCT('b', 6, 45), STRUCT('a', 7, 3)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY sym ORDER BY id MEASURES MIN(id) AS s, MAX(id) AS e, MATCH_NUMBER() AS m PATTERN (a b+) DEFINE a AS TRUE, b AS price < PREV(price)) |> ORDER BY sym, s"#,
            r#"[{"sym":"a","s":1,"e":3,"m":1},{"sym":"a","s":5,"e":7,"m":2},{"sym":"b","s":2,"e":4,"m":1}]"#,
        ),
        // partition_by_null_key
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 'x' AS k, 1 AS v), STRUCT(2, 'x', NULL), STRUCT(3, NULL, 3), STRUCT(4, NULL, 4), STRUCT(NULL, 'x', 5)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY k ORDER BY id MEASURES COUNT(*) AS n, ARRAY_AGG(id) AS ids PATTERN (a+) DEFINE a AS TRUE) |> ORDER BY k"#,
            r#"[{"k":null,"n":2,"ids":[3,4]},{"k":"x","n":3,"ids":[null,1,2]}]"#,
        ),
        // partition_column_in_measure
        (
            r#"FROM UNNEST([STRUCT('a' AS sym, 1 AS id, 5 AS price), STRUCT('b', 2, 50), STRUCT('a', 3, 4), STRUCT('b', 4, 40), STRUCT('a', 5, 6), STRUCT('b', 6, 45), STRUCT('a', 7, 3)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY sym ORDER BY id MEASURES sym || CAST(COUNT(*) AS STRING) AS label PATTERN (a+) DEFINE a AS TRUE) |> ORDER BY sym"#,
            r#"[{"sym":"a","label":"a4"},{"sym":"b","label":"b3"}]"#,
        ),
        // anchor_start_per_partition
        (
            r#"FROM UNNEST([STRUCT('a' AS sym, 1 AS id, 5 AS price), STRUCT('b', 2, 50), STRUCT('a', 3, 4), STRUCT('b', 4, 40), STRUCT('a', 5, 6), STRUCT('b', 6, 45), STRUCT('a', 7, 3)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY sym ORDER BY id MEASURES MIN(id) AS first_id PATTERN (^ x) DEFINE x AS TRUE) |> ORDER BY sym"#,
            r#"[{"sym":"a","first_id":1},{"sym":"b","first_id":2}]"#,
        ),
        // order_by_nulls_first_default
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 'x' AS k, 1 AS v), STRUCT(2, 'x', NULL), STRUCT(3, NULL, 3), STRUCT(4, NULL, 4), STRUCT(NULL, 'x', 5)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ARRAY_AGG(v) AS vs PATTERN (a+) DEFINE a AS TRUE)"#,
            r#"[{"vs":[5,1,null,3,4]}]"#,
        ),
    ];
    for (query, rows) in cases {
        assert_eq!(json(query).await, rows, "{query}");
    }
}

#[tokio::test]
async fn matching_resumes_by_the_skip_mode() {
    // Both skip modes, and match numbers that count overlaps.
    let cases = [
        // skip_past_last_row_default
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ARRAY_AGG(id) AS ids PATTERN (u u) DEFINE u AS f = 1) |> ORDER BY ids[OFFSET(0)]"#,
            r#"[{"ids":[1,2]},{"ids":[4,5]}]"#,
        ),
        // skip_to_next_row_overlaps
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ARRAY_AGG(id) AS ids, MATCH_NUMBER() AS m AFTER MATCH SKIP TO NEXT ROW PATTERN (u u) DEFINE u AS f = 1) |> ORDER BY m"#,
            r#"[{"ids":[1,2],"m":1},{"ids":[4,5],"m":2},{"ids":[5,6],"m":3}]"#,
        ),
        // skip_to_next_row_greedy
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ARRAY_AGG(id) AS ids AFTER MATCH SKIP TO NEXT ROW PATTERN (u+) DEFINE u AS f = 1) |> ORDER BY ids[OFFSET(0)]"#,
            r#"[{"ids":[1,2]},{"ids":[2]},{"ids":[4,5,6]},{"ids":[5,6]},{"ids":[6]}]"#,
        ),
        // match_number_counts_overlaps
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MATCH_NUMBER() AS m, ARRAY_AGG(id) AS ids AFTER MATCH SKIP TO NEXT ROW PATTERN (u+) DEFINE u AS f = 1) |> ORDER BY m"#,
            r#"[{"m":1,"ids":[1,2]},{"m":2,"ids":[2]},{"m":3,"ids":[4,5,6]},{"m":4,"ids":[5,6]},{"m":5,"ids":[6]}]"#,
        ),
    ];
    for (query, rows) in cases {
        assert_eq!(json(query).await, rows, "{query}");
    }
}

#[tokio::test]
async fn an_empty_match_is_a_row_of_its_own() {
    // Empty matches, and a variable without rows.
    let cases = [
        // star_yields_empty_matches
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n, MIN(id) AS s, MATCH_NUMBER() AS m PATTERN (d*) DEFINE d AS f = 0) |> ORDER BY m"#,
            r#"[{"n":0,"s":null,"m":1},{"n":0,"s":null,"m":2},{"n":1,"s":3,"m":3},{"n":0,"s":null,"m":4},{"n":0,"s":null,"m":5},{"n":0,"s":null,"m":6},{"n":1,"s":7,"m":7}]"#,
        ),
        // measures_first_of_unmatched_var
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES FIRST(z.price) AS fz, COUNT(z.id) AS nz, SUM(z.price) AS sz, ARRAY_AGG(z.id) AS az, COUNT(*) AS n PATTERN (x z*) DEFINE x AS TRUE, z AS FALSE) |> ORDER BY n |> LIMIT 1"#,
            r#"[{"fz":null,"nz":0,"sz":null,"az":null,"n":1}]"#,
        ),
    ];
    for (query, rows) in cases {
        assert_eq!(json(query).await, rows, "{query}");
    }
}

#[tokio::test]
async fn measures_read_the_rows_of_the_match_or_of_a_variable() {
    // Each form of a measure.
    let cases = [
        // measures_var_scoped_aggs
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MIN(dn.price) AS low, COUNT(dn.id) AS n_dn, SUM(up.price) AS up_sum, COUNT(*) AS n PATTERN (st dn+ up+) DEFINE st AS TRUE, dn AS price < PREV(price), up AS price > PREV(price))"#,
            r#"[{"low":6,"n_dn":2,"up_sum":21,"n":5}]"#,
        ),
        // measures_first_last
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES FIRST(price) AS f, LAST(price) AS l, FIRST(dn.id) AS fdn, LAST(dn.id) AS ldn, LAST(up.price) AS lup PATTERN (st dn+ up+) DEFINE st AS TRUE, dn AS price < PREV(price), up AS price > PREV(price))"#,
            r#"[{"f":10,"l":12,"fdn":2,"ldn":3,"lup":12}]"#,
        ),
        // measures_match_row_number_aggregated
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ARRAY_AGG(MATCH_ROW_NUMBER()) AS rn, ARRAY_AGG(CLASSIFIER()) AS cls, MAX(MATCH_ROW_NUMBER()) AS len PATTERN (st dn+ up) DEFINE st AS TRUE, dn AS price < PREV(price), up AS price > PREV(price))"#,
            r#"[{"rn":[1,2,3,4],"cls":["st","dn","dn","up"],"len":4}]"#,
        ),
        // measures_implicit_row_order
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY price MEASURES ARRAY_AGG(id) AS by_match, ARRAY_AGG(id ORDER BY id) AS by_id, STRING_AGG(CAST(price AS STRING), "<") AS prices PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"[{"by_match":[3,7,2,4,1,6,5],"by_id":[1,2,3,4,5,6,7],"prices":"6<7<8<9<10<11<12"}]"#,
        ),
        // measures_having_and_limit
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ANY_VALUE(id HAVING MAX price) AS id_of_max, STRING_AGG(CAST(id AS STRING), "," LIMIT 3) AS first3 PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"[{"id_of_max":5,"first3":"1,2,3"}]"#,
        ),
        // classifier_spelling_from_define
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES STRING_AGG(CLASSIFIER(), ",") AS cls PATTERN (UP dOwN) DEFINE Up AS f = 1, DOWN AS f = 0)"#,
            r#"[{"cls":"Up,DOWN"},{"cls":"Up,DOWN"}]"#,
        ),
        // measures_input_range_variable
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> AS t |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(t.price) AS mx, MAX(x.price) AS mxx PATTERN (x y) DEFINE x AS TRUE, y AS t.price > 0) |> ORDER BY mx"#,
            r#"[{"mx":9,"mxx":6},{"mx":10,"mxx":10},{"mx":12,"mxx":12}]"#,
        ),
        // measures_var_shadows_range_variable
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> AS x |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(x.price) AS mx, MAX(price) AS m PATTERN (x y) DEFINE x AS price > 9, y AS TRUE) |> ORDER BY mx"#,
            r#"[{"mx":10,"m":10},{"mx":12,"m":12}]"#,
        ),
        // measures_distinct_agg
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(DISTINCT f) AS nd, ARRAY_AGG(DISTINCT f ORDER BY f) AS fs PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"[{"nd":2,"fs":[0,1]}]"#,
        ),
    ];
    for (query, rows) in cases {
        assert_eq!(json(query).await, rows, "{query}");
    }
}

#[tokio::test]
async fn define_reads_the_rows_around_the_row() {
    // PREV at an offset, and use_longest_match.
    let cases = [
        // define_prev_offset
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MIN(id) AS s PATTERN (p) DEFINE p AS price > PREV(price, 2)) |> ORDER BY s"#,
            r#"[{"s":4},{"s":5},{"s":6}]"#,
        ),
        // longest_match_option
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ARRAY_AGG(id) AS ids PATTERN (u | u u) DEFINE u AS f = 1 OPTIONS (use_longest_match = TRUE)) |> ORDER BY ids[OFFSET(0)]"#,
            r#"[{"ids":[1,2]},{"ids":[4,5]},{"ids":[6]}]"#,
        ),
    ];
    for (query, rows) in cases {
        assert_eq!(json(query).await, rows, "{query}");
    }
}

#[test]
fn the_errors_are_googlesqls() {
    // The messages of `execute_query` for each error of the clause that the pass reports.
    let cases = [
        // pipe_no_alias_no_name
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MIN(a.id) AS s PATTERN (a b+) DEFINE a AS TRUE, b AS price < PREV(price)) |> SELECT mr.s"#,
            r#"Unrecognized name: mr"#,
        ),
        // pipe_on_value_table
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 2 AS x)]) |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(a.x) AS m PATTERN (a) DEFINE a AS TRUE)"#,
            r#"Name a.x is a value table field, but a column was expected"#,
        ),
        // input_columns_not_passed_through
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a+) DEFINE a AS TRUE) |> SELECT price"#,
            r#"Unrecognized name: price"#,
        ),
        // order_by_ordinal
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY 1 MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE)"#,
            r#"Ordinals are not allowed in MATCH_RECOGNIZE ORDER BY clause"#,
        ),
        // partition_by_ordinal
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY 1 ORDER BY id MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE)"#,
            r#"Ordinals are not allowed in MATCH_RECOGNIZE PARTITION BY clause"#,
        ),
        // order_by_aggregate
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY MAX(id) MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE)"#,
            r#"Aggregate function MAX not allowed in MATCH_RECOGNIZE ORDER BY clause"#,
        ),
        // partition_by_window
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY ROW_NUMBER() OVER () ORDER BY id MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE)"#,
            r#"Analytic function not allowed in MATCH_RECOGNIZE PARTITION BY clause"#,
        ),
        // order_by_unorderable_type
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY STRUCT(id) MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE)"#,
            r#"Ordering by expressions of type STRUCT is not allowed"#,
        ),
        // bounded_upper_below_lower
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (u{3,1}) DEFINE u AS f = 1)"#,
            r#"Quantifier upper bound cannot be smaller than the lower bound"#,
        ),
        // empty_pattern_alone_impossible
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN () DEFINE z AS TRUE)"#,
            r#"Pattern variable `z` is defined but not used in the pattern"#,
        ),
        // define_prev_negative_offset
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > PREV(price, -1))"#,
            r#"The offset to the function LAG must not be negative"#,
        ),
        // define_prev_column_offset
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > PREV(price, id))"#,
            r#"Argument 2 to PREV must be a literal or query parameter"#,
        ),
        // define_prev_null_offset
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > PREV(price, NULL))"#,
            r#"Argument 2 to PREV must be non-NULL"#,
        ),
        // define_prev_nested
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > PREV(NEXT(price)))"#,
            r#"function NEXT cannot be nested in another PREV() or NEXT() call"#,
        ),
        // define_safe_prev
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > SAFE.PREV(price))"#,
            r#"Function PREV does not support SAFE error mode"#,
        ),
        // define_prev_ignore_nulls
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > PREV(price IGNORE NULLS))"#,
            r#"IGNORE NULLS and RESPECT NULLS are not supported on scalar functions"#,
        ),
        // define_non_bool
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price)"#,
            r#"MATCH_RECOGNIZE DEFINE predicate should return type BOOL, but returns INT64"#,
        ),
        // define_aggregate
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > AVG(price))"#,
            r#"Aggregate function AVG not allowed in MATCH_RECOGNIZE DEFINE predicate"#,
        ),
        // define_window_function
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS price > LAG(price) OVER (ORDER BY id))"#,
            r#"Analytic function not allowed in MATCH_RECOGNIZE DEFINE predicate"#,
        ),
        // define_pattern_variable_column
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a b) DEFINE a AS TRUE, b AS price > a.price)"#,
            r#"Cannot access columns through pattern variables."#,
        ),
        // define_match_number
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS MATCH_NUMBER() > 0)"#,
            r#"function MATCH_NUMBER can only be used inside a MATCH_RECOGNIZE's MEASURES clause"#,
        ),
        // define_classifier
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS CLASSIFIER() = "p")"#,
            r#"function CLASSIFIER can only be used inside a MATCH_RECOGNIZE's MEASURES clause"#,
        ),
        // define_unknown_column
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (p) DEFINE p AS volume > 0)"#,
            r#"Unrecognized name: volume"#,
        ),
        // undefined_variable
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a b) DEFINE a AS TRUE)"#,
            r#"Pattern variable `b` is not defined in the DEFINE clause"#,
        ),
        // unused_define
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE, b AS TRUE)"#,
            r#"Pattern variable `b` is defined but not used in the pattern"#,
        ),
        // duplicate_define
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE, A AS FALSE)"#,
            r#"Pattern variable `A` is defined multiple times"#,
        ),
        // define_prev_in_measures
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(PREV(price)) AS n PATTERN (a) DEFINE a AS TRUE)"#,
            r#"function PREV must be directly inside a MATCH_RECOGNIZE's DEFINE clause, without any enclosing subquery"#,
        ),
        // prev_outside_mr
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> SELECT PREV(price) AS p"#,
            r#"function PREV must be directly inside a MATCH_RECOGNIZE's DEFINE clause, without any enclosing subquery"#,
        ),
        // measures_first_distinct
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES FIRST(DISTINCT price) AS f PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"Aggregate function FIRST does not support DISTINCT in arguments"#,
        ),
        // measures_first_order_by
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES FIRST(price ORDER BY id) AS f PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"FIRST does not support ORDER BY in arguments"#,
        ),
        // first_outside_mr
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> AGGREGATE FIRST(price) AS f"#,
            r#"aggregate function FIRST can only be used inside a MATCH_RECOGNIZE's MEASURES clause"#,
        ),
        // measures_match_row_number_unaggregated
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MATCH_ROW_NUMBER() AS r PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"Function MATCH_ROW_NUMBER must be aggregated"#,
        ),
        // measures_classifier_unaggregated
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES CLASSIFIER() AS c PATTERN (x+) DEFINE x AS TRUE)"#,
            r#"Function CLASSIFIER must be aggregated"#,
        ),
        // measures_non_aggregated_column
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES price AS p PATTERN (x) DEFINE x AS TRUE)"#,
            r#"MATCH_RECOGNIZE MEASURES clause expression references column price which is neither grouped nor aggregated"#,
        ),
        // measures_bare_var_column
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES x.price AS p PATTERN (x) DEFINE x AS TRUE)"#,
            r#"Cannot access columns through pattern variables."#,
        ),
        // measures_var_as_value
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES ANY_VALUE(x) AS p PATTERN (x) DEFINE x AS TRUE)"#,
            r#"Pattern variable x cannot be used as a value table"#,
        ),
        // measures_mixed_ranges_in_one_agg
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(x.price - price) AS p PATTERN (x y) DEFINE x AS TRUE, y AS TRUE)"#,
            r#"Column access ranges over all input rows in an expression that already ranges over a pattern variable x"#,
        ),
        // measures_two_vars_in_one_agg
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(x.price - y.price) AS p PATTERN (x y) DEFINE x AS TRUE, y AS TRUE)"#,
            r#"Column access ranges over pattern variable y in an expression that already ranges over a pattern variable x"#,
        ),
        // measures_window_function
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES SUM(price) OVER () AS w PATTERN (x) DEFINE x AS TRUE)"#,
            r#"Analytic function not allowed in MATCH_RECOGNIZE MEASURES clause"#,
        ),
        // measures_refer_previous_measure
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n, n + 1 AS m PATTERN (x) DEFINE x AS TRUE)"#,
            r#"Unrecognized name: n"#,
        ),
        // measures_grouping
        (
            r#"FROM UNNEST([STRUCT('a' AS sym, 1 AS id, 5 AS price), STRUCT('b', 2, 50), STRUCT('a', 3, 4), STRUCT('b', 4, 40), STRUCT('a', 5, 6), STRUCT('b', 6, 45), STRUCT('a', 7, 3)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY sym ORDER BY id MEASURES GROUPING(sym) AS g PATTERN (x) DEFINE x AS TRUE)"#,
            r#"GROUPING must have an argument that exists within the group-by expression list."#,
        ),
        // measures_order_by_column_unaggregated
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES id AS i PATTERN (x) DEFINE x AS TRUE)"#,
            r#"MATCH_RECOGNIZE MEASURES clause expression references column id which is neither grouped nor aggregated"#,
        ),
        // define_var_shadows_range_variable
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> AS x |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (x y) DEFINE x AS TRUE, y AS x.price > 0)"#,
            r#"Cannot access columns through pattern variables."#,
        ),
        // measures_var_shadows_column
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 2 AS a)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(a) AS m PATTERN (a) DEFINE a AS TRUE)"#,
            r#"Pattern variable a cannot be used as a value table"#,
        ),
        // match_number_outside_mr
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> SELECT MATCH_NUMBER() AS m"#,
            r#"function MATCH_NUMBER can only be used inside a MATCH_RECOGNIZE's MEASURES clause"#,
        ),
        // options_unknown
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (d) DEFINE d AS f = 0 OPTIONS (foo = TRUE))"#,
            r#"Unrecognized MATCH_RECOGNIZE option `foo`"#,
        ),
        // options_non_bool
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (d) DEFINE d AS f = 0 OPTIONS (use_longest_match = 1))"#,
            r#"MATCH_RECOGNIZE option `use_longest_match` requires a boolean value, but found INT64"#,
        ),
        // options_non_literal
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (d) DEFINE d AS f = 0 OPTIONS (use_longest_match = NOT FALSE))"#,
            r#"MATCH_RECOGNIZE option `use_longest_match` requires a boolean literal or parameter"#,
        ),
        // options_null
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (d) DEFINE d AS f = 0 OPTIONS (use_longest_match = CAST(NULL AS BOOL)))"#,
            r#"MATCH_RECOGNIZE option `use_longest_match` cannot be NULL"#,
        ),
        // options_duplicate
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 1 AS f), STRUCT(2, 1), STRUCT(3, 0), STRUCT(4, 1), STRUCT(5, 1), STRUCT(6, 1), STRUCT(7, 0)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (d) DEFINE d AS f = 0 OPTIONS (use_longest_match = TRUE, use_longest_match = FALSE))"#,
            r#"MATCH_RECOGNIZE option `use_longest_match` cannot be specified multiple times"#,
        ),
    ];
    let mut failures = Vec::new();
    for (query, message) in cases {
        let found = errors(query);
        if found.first().map(|(m, _)| m.as_str()) != Some(message) {
            failures.push(format!("{query}: wants {message:?}, has {found:?}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn the_output_is_the_partition_columns_and_the_measures() {
    // partition_by_expression_name, partition_by_duplicate_names and measures_types: GoogleSQL's
    // names and types, where an expression of `PARTITION BY` has no name.
    let cases = [
        (
            r#"FROM UNNEST([STRUCT('a' AS sym, 1 AS id, 5 AS price), STRUCT('b', 2, 50), STRUCT('a', 3, 4), STRUCT('b', 4, 40), STRUCT('a', 5, 6), STRUCT('b', 6, 45), STRUCT('a', 7, 3)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY UPPER(sym) ORDER BY id MEASURES COUNT(*) AS n PATTERN (a+) DEFINE a AS TRUE)"#,
            vec!["$col_1 STRING", "n INT64"],
        ),
        (
            r#"FROM UNNEST([STRUCT('a' AS sym, 1 AS id, 5 AS price), STRUCT('b', 2, 50), STRUCT('a', 3, 4), STRUCT('b', 4, 40), STRUCT('a', 5, 6), STRUCT('b', 6, 45), STRUCT('a', 7, 3)]) |> SELECT * |> MATCH_RECOGNIZE(PARTITION BY sym ORDER BY id MEASURES MAX(price) AS sym PATTERN (a+) DEFINE a AS TRUE)"#,
            vec!["sym STRING", "sym INT64"],
        ),
        (
            r#"FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9), STRUCT(5, 12), STRUCT(6, 11), STRUCT(7, 7)]) |> SELECT * |> MATCH_RECOGNIZE(ORDER BY id MEASURES AVG(price) AS avg_p, SUM(price) AS sum_p, MIN(CAST(price AS FLOAT64)) AS min_f, FIRST(CAST(id AS STRING)) AS first_s, MATCH_NUMBER() AS mn, MAX(MATCH_ROW_NUMBER()) AS mrn, ANY_VALUE(CLASSIFIER()) AS cls, ARRAY_AGG(STRUCT(id, price)) AS rws PATTERN (x x) DEFINE x AS TRUE)"#,
            vec![
                "avg_p FLOAT64",
                "sum_p INT64",
                "min_f FLOAT64",
                "first_s STRING",
                "mn INT64",
                "mrn INT64",
                "cls STRING",
                "rws ARRAY<STRUCT<id INT64, price INT64>>",
            ],
        ),
    ];
    for (query, want) in cases {
        let analysis = pass::analysis(query);
        let plan = (analysis.plan).unwrap_or_else(|| panic!("{query}: {:?}", analysis.diagnostics));
        let found: Vec<String> = (plan.schema().fields().iter())
            .map(|field| {
                let ty = avenger_sql::types::googlesql_name(field.data_type());
                format!("{} {ty}", field.name())
            })
            .collect();
        assert_eq!(found, want, "{query}");
    }
}

#[test]
fn a_pattern_over_the_cap_and_a_parameter_bound_are_errors() {
    // avenger-sql's own errors: GoogleSQL has no cap on a pattern, and reads a parameter bound
    // when the query runs.
    let data = "FROM UNNEST([STRUCT(1 AS id)]) |> SELECT *";
    let cases = [
        (
            format!("{data} |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a{{50000}} a{{50000}}) DEFINE a AS TRUE)"),
            "The PATTERN of MATCH_RECOGNIZE compiles to more than 100000 instructions; write fewer or smaller bounded quantifiers",
            "PATTERN (a{50000} a{50000})",
        ),
        (
            format!("{data} |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a{{@n}}) DEFINE a AS TRUE)"),
            "avenger-sql takes INT64 literals as the bounds of a quantifier, not query parameters",
            "@n",
        ),
    ];
    for (query, message, at) in cases {
        assert_eq!(
            errors(&query).first(),
            Some(&(message.to_string(), at.to_string())),
            "{query}"
        );
    }
}

/// The input of the cases of repeated names, function bodies and correlation: a table of columns,
/// since a pattern variable reads columns, and GoogleSQL rejects `b.price` over a value table.
const PRICES: &str = "FROM UNNEST([STRUCT(1 AS id, 10 AS price), STRUCT(2, 8), STRUCT(3, 6), STRUCT(4, 9)]) |> SELECT *";

#[tokio::test]
async fn repeated_names_repeated_partitions_and_sql_aggregates() {
    // The rows of `execute_query` for an input with two columns of one name, a repeated
    // partition column, an aggregate function of SQL in a measure, and an input column with the
    // name of a column of the node.
    let data = PRICES;
    let cases = [
        (
            format!("{data} |> AS l |> JOIN ({data}) AS r ON l.id = r.id |> MATCH_RECOGNIZE(ORDER BY l.id MEASURES COUNT(*) AS n PATTERN (a+) DEFINE a AS TRUE)"),
            r#"[{"n":4}]"#,
        ),
        (
            format!("{data} |> MATCH_RECOGNIZE(PARTITION BY id, id ORDER BY price MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE) |> ORDER BY 1"),
            r#"[{"id":1,"id":1,"n":1},{"id":2,"id":2,"n":1},{"id":3,"id":3,"n":1},{"id":4,"id":4,"n":1}]"#,
        ),
        (
            format!("CREATE AGGREGATE FUNCTION ag(x INT64) AS (MAX(x)); {data} |> MATCH_RECOGNIZE(ORDER BY id MEASURES ag(b.price) AS m, ag(price) AS n PATTERN (a b) DEFINE a AS TRUE, b AS TRUE) |> ORDER BY m"),
            r#"[{"m":8,"n":10},{"m":9,"n":9}]"#,
        ),
        (
            format!("{data} |> SELECT id, price AS `$match_number` |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS n PATTERN (a+) DEFINE a AS TRUE)"),
            r#"[{"n":4}]"#,
        ),
    ];
    for (query, rows) in cases {
        assert_eq!(json(&query).await, rows, "{query}");
    }
}

#[test]
fn errors_of_names_function_bodies_and_correlation() {
    // GoogleSQL's messages, from `execute_query`, but for the body of a function, whose error
    // avenger-sql writes after the function's name, and for a correlated clause, which
    // avenger-sql doesn't plan.
    let data = PRICES;
    let cases = [
        (
            format!("{data} |> AS l |> JOIN ({data}) AS r ON l.id = r.id |> MATCH_RECOGNIZE(ORDER BY l.id MEASURES MAX(a.price) AS top PATTERN (a+) DEFINE a AS TRUE)"),
            "Name price is ambiguous inside a",
        ),
        (
            format!("{data} |> MATCH_RECOGNIZE(ORDER BY id MEASURES MAX(b.price.x) AS m PATTERN (a b) DEFINE a AS TRUE, b AS TRUE)"),
            "Cannot access field x on a value with type INT64",
        ),
        (
            format!("{data} |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS m PATTERN (a) DEFINE a AS a > 8)"),
            "Cannot access columns through pattern variables.",
        ),
        (
            format!("CREATE FUNCTION f(x ANY TYPE) AS (x > PREV(x)); {data} |> MATCH_RECOGNIZE(ORDER BY id MEASURES COUNT(*) AS m PATTERN (a) DEFINE a AS f(price))"),
            "In f: function PREV must be directly inside a MATCH_RECOGNIZE's DEFINE clause, without any enclosing subquery",
        ),
        (
            format!("{data} |> AS t |> WHERE EXISTS (FROM UNNEST([1, 2, 3]) AS x |> SELECT x |> MATCH_RECOGNIZE(ORDER BY x MEASURES COUNT(*) AS c PATTERN (a) DEFINE a AS x = t.id))"),
            "avenger-sql doesn't plan a MATCH_RECOGNIZE that reads a column of an enclosing query",
        ),
    ];
    for (query, message) in cases {
        let found = errors(&query);
        assert_eq!(found.len(), 1, "{query}: {found:?}");
        assert_eq!(found[0].0, message, "{query}");
    }
}

#[test]
fn a_column_of_a_temporary_table_needs_a_type_of_avenger_sql() {
    let found = errors("CREATE TABLE w (a INT32, b STRING); FROM w");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "`INT32` is not a type of avenger-sql");
}

#[test]
fn a_table_function_of_typed_parameters_has_the_errors_of_its_body_at_its_definition() {
    let text = "CREATE TABLE FUNCTION f(k INT64) AS (FROM nowhere |> LIMIT k)";
    let found = errors(text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0],
        (
            "Table not found: nowhere".to_string(),
            "nowhere".to_string()
        )
    );
    // A parameter of any table plans the body only at a call.
    assert_eq!(
        errors("CREATE TABLE FUNCTION g(src ANY TABLE) AS (FROM nowhere)"),
        Vec::new()
    );
}

#[test]
fn a_pivot_expression_is_an_aggregate_call_without_a_wrapper() {
    let found = errors("FROM UNNEST(['a']) AS s |> PIVOT (CONCAT(ANY_VALUE(s)) FOR s IN ('a'))");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].0,
        "PIVOT expression must be an aggregate function call"
    );
}

#[tokio::test]
async fn trailing_commas_plan_as_their_lists_without_them() {
    let cases = [
        (
            "FROM t |> WHERE x IN (1, 2, 3,) |> SELECT x, CONCAT(s, 'a',) AS c, [x, 1,] AS a, STRUCT(x AS p, 1 AS q,) AS st, (x, 2,) AS tu, CAST(NULL AS STRUCT<a INT64, b STRING,>) AS n |> ORDER BY x",
            "FROM t |> WHERE x IN (1, 2, 3) |> SELECT x, CONCAT(s, 'a') AS c, [x, 1] AS a, STRUCT(x AS p, 1 AS q) AS st, (x, 2) AS tu, CAST(NULL AS STRUCT<a INT64, b STRING>) AS n |> ORDER BY x",
        ),
        (
            "FROM sales |> AGGREGATE SUM(m) AS m, ARRAY_AGG(m ORDER BY m DESC,) AS ms, GROUP BY ROLLUP(sp, isl,), |> ORDER BY sp, isl",
            "FROM sales |> AGGREGATE SUM(m) AS m, ARRAY_AGG(m ORDER BY m DESC) AS ms GROUP BY ROLLUP(sp, isl) |> ORDER BY sp, isl",
        ),
        (
            "FROM sales |> EXTEND SUM(m) OVER (PARTITION BY sp, ORDER BY isl, ROWS UNBOUNDED PRECEDING) AS run |> ORDER BY sp, isl",
            "FROM sales |> EXTEND SUM(m) OVER (PARTITION BY sp ORDER BY isl ROWS UNBOUNDED PRECEDING) AS run |> ORDER BY sp, isl",
        ),
        (
            "CREATE FUNCTION f(a INT64, b INT64,) AS (a + b); FROM t |> SELECT f(x, 1,) AS y |> ORDER BY y",
            "CREATE FUNCTION f(a INT64, b INT64) AS (a + b); FROM t |> SELECT f(x, 1) AS y |> ORDER BY y",
        ),
        (
            "FROM t, u, |> AGGREGATE COUNT(*) AS n",
            "FROM t, u |> AGGREGATE COUNT(*) AS n",
        ),
        (
            "FROM wide |> UNPIVOT (v FOR col IN (a, b,)) |> ORDER BY k, col",
            "FROM wide |> UNPIVOT (v FOR col IN (a, b)) |> ORDER BY k, col",
        ),
        (
            "FROM UNNEST([3, 1, 2,],) AS z |> ORDER BY z",
            "FROM UNNEST([3, 1, 2]) AS z |> ORDER BY z",
        ),
    ];
    for (with_commas, without) in cases {
        assert_eq!(
            json(with_commas).await,
            json(without).await,
            "{with_commas}"
        );
    }
}

/// The values of the one column of the rows of `text`, in their order.
async fn one_column(text: &str) -> Vec<String> {
    (table_text(text).await.lines().skip(3))
        .filter(|line| line.starts_with('|'))
        .map(|line| line.trim_matches(|c| c == '|' || c == ' ').to_string())
        .collect()
}

/// A query over no row gives `NULL`, and DataFusion declares a scalar subquery as never `NULL`
/// when its column is, so its run over no row fails without the nullable value of the analysis.
#[tokio::test]
async fn a_scalar_subquery_over_no_row_is_null_also_of_an_expression_that_is_never_null() {
    // As a value.
    let script = "DECLARE v STRING;\n\
                  SET v = IFNULL((FROM t |> WHERE x > 100 |> SELECT 'a'), 'b');\n\
                  FROM one_row |> SELECT v";
    assert_eq!(one_column(script).await, ["b"]);
    let script = "DECLARE v STRING;\n\
                  SET v = (FROM t |> WHERE x > 100 |> SELECT 'a');\n\
                  FROM one_row |> SELECT v IS NULL AS none";
    assert_eq!(one_column(script).await, ["true"]);
    // As a column of a table.
    let query = "FROM t |> SELECT x, IFNULL((FROM u |> WHERE x > 100 |> SELECT 'a'), 'b') AS v";
    let text = table_text(query).await;
    assert_eq!(text.matches("| b ").count(), 3, "{text}");
    // Over a row, the value is the row's.
    let query = "FROM one_row |> SELECT IFNULL((FROM t |> WHERE x = 1 |> SELECT 'a'), 'b') AS v";
    assert_eq!(one_column(query).await, ["a"]);
}

#[tokio::test]
async fn duplicate_scalar_rows_fail_only_for_a_matching_key() {
    for value in ["id", "CAST(NULL AS INT64)"] {
        let sql=format!("FROM UNNEST([1,3]) AS n |> EXTEND (FROM UNNEST([1,1,3]) AS id |> WHERE id=n |> SELECT {value} AS x) AS v");
        assert!(errors(&sql).is_empty());
        let err = run(&sql).await.unwrap_err();
        assert!(err.join(" ").contains("more than one row"), "{err:?}");
    }
}

// GoogleSQL execute_query, with explicit nulls in the output. In particular,
// constant folding must agree with the same comparison over a column.
#[tokio::test]
async fn in_unnest_distinguishes_an_empty_list_from_a_null_candidate() {
    let query = "FROM UNNEST([1, 2, NULL]) AS x WITH OFFSET AS i
        |> ORDER BY i
        |> SELECT x IN UNNEST([NULL,1]) AS a, x NOT IN UNNEST([1,NULL]) AS b,
            x IN UNNEST(ARRAY<INT64>[]) AS c, x NOT IN UNNEST(CAST(NULL AS ARRAY<INT64>)) AS d,
            2 NOT IN UNNEST([1,NULL]) AS e";
    assert_eq!(
        json(query).await,
        concat!(
            r#"[{"a":true,"b":false,"c":false,"d":true,"e":null},"#,
            r#"{"a":null,"b":null,"c":false,"d":true,"e":null},"#,
            r#"{"a":null,"b":null,"c":false,"d":true,"e":null}]"#,
        )
    );
    let query = "FROM UNNEST([STRUCT(2 AS x, [1,NULL] AS ids), (1,[NULL,1]),
                (NULL,[]), (NULL,NULL), (2,[1])]) AS s WITH OFFSET AS i
        |> ORDER BY i
        |> SELECT s.x IN UNNEST(s.ids) AS a, 2 NOT IN UNNEST(s.ids) AS b";
    assert_eq!(
        json(query).await,
        concat!(
            r#"[{"a":null,"b":null},{"a":true,"b":null},{"a":false,"b":true},"#,
            r#"{"a":false,"b":true},{"a":false,"b":true}]"#,
        )
    );
    for probe in ["2", "x"] {
        let query =
            format!("FROM UNNEST([2]) AS x |> WHERE {probe} NOT IN UNNEST([1,NULL]) |> SELECT x");
        assert_eq!(json(&query).await, "[]");
    }
}

#[tokio::test]
async fn in_unnest_uses_sql_equality() {
    let query = "FROM UNNEST([1]) AS n |> SELECT
        'a' IN UNNEST(['b',NULL]) AS s,
        STRUCT(1 AS x,2 AS y) IN UNNEST([STRUCT(1 AS x,CAST(NULL AS INT64) AS y)]) AS u,
        STRUCT(2 AS x,2 AS y) IN UNNEST([STRUCT(1 AS x,CAST(NULL AS INT64) AS y)]) AS f,
        CAST('NaN' AS FLOAT64) IN UNNEST([CAST('NaN' AS FLOAT64)]) AS nan_match,
        -0.0 IN UNNEST([0.0]) AS z";
    assert_eq!(
        json(query).await,
        r#"[{"s":null,"u":null,"f":false,"nan_match":false,"z":true}]"#
    );
}

#[tokio::test]
async fn projected_membership_keeps_duplicates_and_unknown_results() {
    let query = "FROM UNNEST([1, 2, 2, NULL]) AS x WITH OFFSET AS i
        |> EXTEND x IN (FROM UNNEST([2, 2, NULL]) AS k |> SELECT k) AS hit
        |> SET hit = CASE WHEN i=1 THEN x NOT IN (FROM UNNEST([2, NULL]) AS k |> SELECT k) ELSE hit END
        |> SELECT i, hit, x NOT IN (FROM UNNEST([1]) AS k |> WHERE FALSE |> SELECT k) AS empty_set
        |> ORDER BY i";
    assert_eq!(
        json(query).await,
        r#"[{"i":0,"hit":null,"empty_set":true},{"i":1,"hit":false,"empty_set":true},{"i":2,"hit":true,"empty_set":true},{"i":3,"hit":null,"empty_set":true}]"#
    );
}

#[tokio::test]
async fn projected_membership_respects_ordered_limits_and_empty_aggregates() {
    let query = "FROM UNNEST([0, 1, 2]) AS x
        |> SELECT x,
            x IN (FROM UNNEST([1.0, 0.0, 2.0]) AS k |> SELECT k |> ORDER BY k DESC |> LIMIT 1 OFFSET 1) AS hit,
            x IN (FROM UNNEST([1]) AS k |> WHERE FALSE |> AGGREGATE COUNT(*)) AS is_zero
        |> ORDER BY x";
    assert_eq!(
        json(query).await,
        r#"[{"x":0,"hit":false,"is_zero":true},{"x":1,"hit":true,"is_zero":false},{"x":2,"hit":false,"is_zero":false}]"#
    );
}

#[tokio::test]
async fn projected_membership_limits_candidates_before_collecting_them() {
    let query = "FROM UNNEST([1, 2]) AS x
        |> SELECT x,
            x IN (FROM UNNEST([1, 2]) AS k
                |> SELECT IF(k=1, k, ERROR('late')) AS v |> LIMIT 1) AS hit,
            x NOT IN (FROM UNNEST([1]) AS k
                |> SELECT CAST(ERROR('unused') AS INT64) |> LIMIT 0) AS absent
        |> ORDER BY x";
    assert_eq!(
        json(query).await,
        r#"[{"x":1,"hit":true,"absent":true},{"x":2,"hit":false,"absent":true}]"#
    );
}

#[tokio::test]
async fn one_null_candidate_is_not_an_empty_set() {
    let query = "FROM UNNEST([1, NULL]) AS x
        |> SELECT x IN (FROM UNNEST([CAST(NULL AS INT64)]) AS k |> SELECT k) AS hit,
            x NOT IN (FROM UNNEST([1]) AS k |> WHERE FALSE |> AGGREGATE MAX(k)) AS miss";
    assert_eq!(
        json(query).await,
        r#"[{"hit":null,"miss":null},{"hit":null,"miss":null}]"#
    );
}

#[test]
fn unsupported_correlations_fail_during_analysis() {
    for (sql, at, message) in [
        ("FROM UNNEST([1,2,3]) AS n |> EXTEND [n,n+1] AS a |> SELECT ARRAY(FROM UNNEST(a) AS e |> SELECT e+1 AS v) AS arr", "a", "UNNEST"),
        ("FROM UNNEST([STRUCT(['a','b'] AS tags)]) AS p |> WHERE EXISTS(FROM UNNEST(p.tags) AS t |> WHERE t IN UNNEST(['b'])) |> SELECT p.tags", "p.tags", "UNNEST"),
        ("FROM t |> SELECT t.x IN (FROM u |> WHERE u.x = t.x |> SELECT x) AS hit", "t.x IN", "outer column"),
        ("FROM t |> ORDER BY t.x IN (FROM u |> SELECT x)", "t.x IN", "ORDER BY"),
        ("FROM t |> SELECT ARRAY(FROM u |> WHERE u.x >= t.x |> SELECT x) AS xs", "ARRAY(", "equality"),
        ("FROM t AS a |> WHERE EXISTS(FROM u |> WHERE EXISTS(FROM t AS c |> WHERE c.x = u.x AND c.x = a.x))", "a.x", "one query level"),
        ("FROM t |> SELECT ARRAY(FROM u |> WHERE u.x = t.x |> SELECT x |> LIMIT 1) AS xs", "ARRAY(", "LIMIT"),
        ("FROM t |> SELECT ARRAY(FROM u |> WHERE u.x = t.x |> AGGREGATE COUNT(*) AS c |> LIMIT 1) AS xs", "ARRAY(", "LIMIT"),
        ("CREATE FUNCTION f(v INT64) AS (EXISTS(FROM u |> WHERE EXISTS(FROM t AS c |> WHERE c.x=u.x AND c.x=v))); FROM t |> WHERE f(t.x)", "t.x", "one query level"),
        ("CREATE FUNCTION f(v INT64) AS (EXISTS(FROM u |> WHERE u.x = v)); FROM t |> WHERE f((FROM u |> WHERE u.x = t.x |> AGGREGATE MAX(u.x)))", "(FROM u", "one query level"),
    ] {
        let analysis = pass::analysis(sql);
        let d = analysis.diagnostics.first().unwrap_or_else(|| panic!("{sql}"));
        let range = std::ops::Range::<usize>::from(d.range);
        assert!(sql[range].starts_with(at), "{sql}: {d:?}");
        assert!(d.message.contains(message) && d.help.is_some(), "{sql}: {d:?}");
    }
}

#[tokio::test]
async fn adjacent_correlations_and_local_unnests_still_run() {
    let query = "FROM UNNEST([1,2]) AS n |> WHERE EXISTS(FROM UNNEST([1,2]) AS k
        |> WHERE k=n AND EXISTS(FROM UNNEST([2]) AS j |> WHERE j=k)) |> SELECT n";
    assert_eq!(json(query).await, r#"[{"n":2}]"#);
    let query = "FROM UNNEST([1,2]) AS x |> SELECT x,
        ARRAY(FROM UNNEST([1,2]) AS k |> WHERE k=x |> SELECT k) AS v |> ORDER BY x";
    assert_eq!(json(query).await, r#"[{"x":1,"v":[1]},{"x":2,"v":[2]}]"#);
}

#[tokio::test]
async fn a_lateral_join_inside_an_array_reads_its_own_left_input() {
    for (condition, limit, want) in [
        ("<", "", r#"[{"xs":[1]}]"#),
        ("=", "|> LIMIT 1", r#"[{"xs":[2]}]"#),
    ] {
        let query = format!(
            "FROM UNNEST([1]) AS d |> SELECT ARRAY(
            FROM UNNEST([2]) AS t |> JOIN LATERAL (
                FROM UNNEST([1,2]) AS u |> WHERE u {condition} t |> SELECT u AS y
            ) ON TRUE |> SELECT y {limit}) AS xs"
        );
        assert_eq!(json(&query).await, want);
    }
    let query = "FROM UNNEST([1,2]) AS x |> CROSS JOIN UNNEST(
        ARRAY(FROM UNNEST([1,2]) AS k |> WHERE k=x |> SELECT k)
    ) AS y |> ORDER BY x |> SELECT x,y";
    assert_eq!(json(query).await, r#"[{"x":1,"y":1},{"x":2,"y":2}]"#);
}

#[tokio::test]
async fn group_keys_remain_local_in_unnest_and_function_arguments() {
    let query = "FROM UNNEST([STRUCT([1,2] AS tags, 10 AS x)]) AS t
        |> AGGREGATE (FROM GROUP ROWS |> SELECT x |> CROSS JOIN UNNEST(tags) AS tag
            |> AGGREGATE COUNT(*) AS n) AS cnt GROUP BY tags";
    assert_eq!(json(query).await, r#"[{"tags":[1,2],"cnt":2}]"#);
    let query =
        "CREATE FUNCTION has_key(v INT64) AS (EXISTS(FROM UNNEST([1,2]) AS u |> WHERE u=v));
        FROM UNNEST([STRUCT(1 AS k, 10 AS x)]) AS t
        |> AGGREGATE (FROM GROUP ROWS |> SELECT x |> WHERE has_key(k)
            |> AGGREGATE COUNT(*) AS n) AS cnt GROUP BY k";
    assert_eq!(json(query).await, r#"[{"k":1,"cnt":1}]"#);
}

// The GoogleSQL evaluator omits null fields from JSON. Keep them explicit
// here to distinguish an unknown comparison from false.
#[tokio::test]
async fn struct_comparison_is_positional_and_preserves_nulls() {
    let query = "FROM UNNEST([1, 2, 3]) AS n |> ORDER BY n
        |> SELECT STRUCT(n AS x, 2 AS y) = STRUCT(1 AS y, 2 AS x) AS eq,
          STRUCT(n AS x, 2 AS y) <> (1, 2) AS ne,
          STRUCT(n AS x, 2 AS y) IN ((1, CAST(NULL AS INT64)), (2, 2)) AS member,
          (n, 2) NOT IN UNNEST([STRUCT(1 AS a, CAST(NULL AS INT64) AS b), (2, 2)]) AS excluded";
    assert_eq!(
        json(query).await,
        concat!(
            r#"[{"eq":true,"ne":false,"member":null,"excluded":null},"#,
            r#"{"eq":false,"ne":true,"member":true,"excluded":false},"#,
            r#"{"eq":false,"ne":true,"member":false,"excluded":true}]"#
        )
    );
    let query = "FROM UNNEST([1]) AS n |> SELECT
        STRUCT(n AS x) = CAST(NULL AS STRUCT<y INT64>) AS missing,
        CAST(NULL AS STRUCT<x INT64>) IS DISTINCT FROM STRUCT(CAST(NULL AS INT64) AS y) AS different,
        STRUCT(n AS x) IN UNNEST([CAST(NULL AS STRUCT<y INT64>), STRUCT(n AS z)]) AS found,
        STRUCT(n AS x) IN UNNEST(ARRAY<STRUCT<y INT64>>[]) AS empty_set";
    assert_eq!(
        json(query).await,
        r#"[{"missing":null,"different":true,"found":true,"empty_set":false}]"#
    );
}

#[tokio::test]
async fn struct_membership_preserves_field_order_in_columns_and_subqueries() {
    let query = "FROM UNNEST([1,2,3]) AS n |> EXTEND [STRUCT(n AS y,2 AS x)] AS points
        |> ORDER BY n |> SELECT STRUCT(1 AS x,2 AS y) IN UNNEST(points) AS found";
    assert_eq!(
        json(query).await,
        r#"[{"found":true},{"found":false},{"found":false}]"#
    );
    let query = "FROM UNNEST([1,2,3]) AS x |> WHERE STRUCT(x AS a,2 AS b) NOT IN
        (FROM UNNEST([1,2]) AS y |> SELECT (y, IF(y=1,NULL,2))) |> SELECT x";
    assert_eq!(json(query).await, r#"[{"x":3}]"#);
}

#[tokio::test]
async fn struct_join_keys_exclude_null_fields_but_keep_signed_zero() {
    let query = "FROM UNNEST([1, 2, NULL]) AS x |> EXTEND STRUCT(x AS a) AS s
        |> SELECT x, ARRAY(FROM UNNEST([1, 2, NULL]) AS y |> EXTEND STRUCT(y AS b) AS t
            |> WHERE s=t |> SELECT y) AS matches |> ORDER BY x";
    assert_eq!(
        json(query).await,
        r#"[{"x":null,"matches":[]},{"x":1,"matches":[1]},{"x":2,"matches":[2]}]"#
    );
    let query = "FROM UNNEST([-0.0, 1.0]) AS x
        |> WHERE STRUCT(x AS a) IN (FROM UNNEST([0.0]) AS z |> SELECT STRUCT(z AS k))
        |> SELECT 1 AS v";
    assert_eq!(json(query).await, r#"[{"v":1}]"#);
}

#[test]
fn struct_matching_still_requires_compatible_fields() {
    for predicate in [
        "STRUCT(x AS a) = (x, x)",
        "STRUCT(x AS a) IN (STRUCT('text' AS b), STRUCT(x AS c))",
        "STRUCT(x AS a) IN UNNEST([STRUCT('text' AS b)])",
        "STRUCT(x AS a, s AS b) = STRUCT(s AS b, x AS a)",
    ] {
        let query = format!("FROM t |> WHERE {predicate}");
        assert!(
            pass::errors(&query)
                .iter()
                .any(|(message, _)| message.contains("No matching signature")),
            "{query}"
        );
    }
}

#[test]
fn membership_converts_only_literals_and_reports_the_bad_element() {
    // Element widening remains legal for explicitly typed, nonliteral arrays.
    assert!(pass::errors("FROM t |> WHERE 1.5 IN UNNEST(ARRAY<INT64>[x])").is_empty());
    for predicate in [
        "DATE '2025-01-01' IN UNNEST(ARRAY<STRING>['2025-01-01'])",
        "DATE '2025-01-01' IN UNNEST([CAST('2025-01-01' AS STRING)])",
        "DATE '2025-01-01' IN UNNEST(['2025-01-01',s])",
    ] {
        assert!(
            pass::errors(&format!("FROM t |> WHERE {predicate}"))
                .iter()
                .any(|(msg, _)| msg.contains("No matching signature")),
            "{predicate}"
        );
    }
    let bad = "FROM t |> WHERE DATE '2025-01-01' NOT IN UNNEST(['2025-01-01', '2025-02-30'])";
    assert!(pass::errors(bad)
        .iter()
        .any(|(msg, at)| msg.contains("Invalid DATE") && at == "'2025-02-30'"));
}

#[test]
fn decimal_membership_validates_each_literal_even_for_null_probes() {
    for token in ["1e40", "1e400"] {
        let sql = format!("FROM t |> WHERE CAST(NULL AS NUMERIC) NOT IN UNNEST([0.0,{token}])");
        assert!(pass::errors(&sql)
            .iter()
            .any(|(msg, at)| msg.contains("NUMERIC") && at == token));
    }
}

#[test]
fn with_diagnoses_invalid_references() {
    for (expr, message) in [
        (
            "WITH(a AS later, later AS 1, 2)",
            "Unrecognized name: later",
        ),
        ("WITH(a AS x, A AS a+1, a)", "ambiguous"),
        ("WITH(a AS x, SUM(a) OVER ())", "aggregate or analytic"),
        ("WITH(a AS x, a) + a", "Unrecognized name: a"),
    ] {
        let errors = pass::errors(&format!("FROM t |> SELECT {expr} AS v"));
        assert!(
            errors.iter().any(|(msg, _)| msg.contains(message)),
            "{expr}: {errors:?}"
        );
    }
}

#[test]
fn interval_aggregates_check_the_written_window_modifiers() {
    for f in ["ARRAY_AGG", "MIN", "MAX"] {
        let q = format!("FROM UNNEST([INTERVAL 1 DAY]) AS d WITH OFFSET AS i |> SELECT {f}(DISTINCT d) OVER (ORDER BY i) AS v");
        assert!(
            pass::errors(&q)
                .iter()
                .any(|(msg, _)| msg.contains("DISTINCT")),
            "{q}"
        );
    }
    let q = "CREATE FUNCTION running(x INT64) OVER w AS (SUM(x) OVER (w RANGE BETWEEN 1 PRECEDING AND CURRENT ROW));
        FROM UNNEST([INTERVAL 1 DAY]) AS d |> SELECT running(1) OVER (ORDER BY d) AS v";
    assert!(
        pass::errors(q)
            .iter()
            .any(|(msg, _)| msg.contains("numeric ORDER BY")),
        "{:?}",
        pass::errors(q)
    );
}

#[tokio::test]
async fn by_returns_the_original_value_at_the_extreme_key() {
    let source = "FROM UNNEST([STRUCT('a' AS g, 1 AS y, 2 AS seq), STRUCT('a',2,1), STRUCT('b',7,8)]) AS cmd";
    for group in [
        "",
        " GROUP BY g",
        " GROUP BY ROLLUP(g)",
        " GROUP BY CUBE(g)",
        " GROUP BY GROUPING SETS ((g), ())",
    ] {
        let call = |min: &str, max: &str| {
            format!(
                "{source} |> AGGREGATE {min} AS first_cmd, {max} AS latest, COUNT(*) AS n{group}"
            )
        };
        assert_eq!(
            rows(&call("min_by(cmd,cmd.seq)", "MAX_BY([y],seq)")).await,
            rows(&call(
                "ANY_VALUE(cmd HAVING MIN cmd.seq)",
                "ANY_VALUE([y] HAVING MAX seq)"
            ))
            .await,
            "{group}"
        );
    }
    let grouped = format!("{source} |> AGGREGATE MIN_BY(y, seq) + 0 AS winner, GROUPING(g) AS total GROUP BY ROLLUP(g)");
    assert_eq!(
        rows(&grouped).await,
        rows(&grouped.replace("MIN_BY(y, seq)", "ANY_VALUE(y HAVING MIN seq)")).await
    );
    let shadow = "CREATE FUNCTION min_by(a INT64, b INT64) AS (a+b);";
    assert_eq!(
        rows(&format!(
            "{shadow} {source} |> AGGREGATE MIN_BY(SUM(y),1) AS n GROUP BY ROLLUP(g)"
        ))
        .await,
        rows(&format!(
            "{source} |> AGGREGATE SUM(y)+1 AS n GROUP BY ROLLUP(g)"
        ))
        .await
    );
    let sql = format!(
        "{source} |> AGGREGATE MIN_BY(cmd,seq) AS tap, MAX_BY(cmd,seq) AS latest
        |> SELECT tap.y,latest.seq"
    );
    let batch = run(&sql).await.unwrap();
    assert_eq!(batch[0].column(0).as_primitive::<Int64Type>().value(0), 2);
    assert_eq!(batch[0].column(1).as_primitive::<Int64Type>().value(0), 8);
    assert_eq!(
        column("FROM big |> AGGREGATE MAX_BY(y,i) AS winner", "winner").await,
        [200000 - 7919]
    );
}

#[tokio::test]
async fn by_in_a_function_and_group_rows_uses_the_group_of_the_call() {
    let query =
        "CREATE AGGREGATE FUNCTION pick(label STRING, score INT64) AS (MAX_BY(label,score));
        FROM sales |> AGGREGATE pick(isl,m) AS winner,
            (FROM GROUP ROWS |> AGGREGATE MIN_BY(isl,m)) AS other GROUP BY sp";
    let expected = "FROM sales |> AGGREGATE ANY_VALUE(isl HAVING MAX m) AS winner,
        ANY_VALUE(isl HAVING MIN m) AS other GROUP BY sp";
    assert_eq!(rows(query).await, rows(expected).await);
}

#[tokio::test]
async fn by_handles_empty_groups_nulls_ties_and_nan() {
    for (source, expr, expected) in [
        ("[1,2]", "MIN_BY(NULL,NULL)", "NULL"),
        (
            "[1,2]",
            "MIN_BY(CAST(NULL AS STRUCT<k STRING>),x) IS NULL",
            "TRUE",
        ),
        ("[1,2]", "MAX_BY(STRUCT(STRUCT(x AS i) AS s),x).s.i", "2"),
        ("[2,1]", "MIN_BY(IF(x=2,NULL,x),1)", "1"),
        (
            "[2,1]",
            "MAX_BY(x,IF(x=1,CAST('NaN' AS FLOAT64),1.0))",
            "NULL",
        ),
        ("[1,2]", "MIN_BY(x, x WHERE RAND()<1)", "1"),
        (
            "[1,2]",
            "COUNT(* HAVING MIN IF(x=1,INTERVAL 720 HOUR,INTERVAL 30 DAY))",
            "2",
        ),
        ("[1,2]", "MIN_BY(x,CAST(NULL AS INT64))", "NULL"),
        ("[1,2]", "MAX_BY(x, IF(x=2,NULL,x))", "1"),
        ("[1,2]", "MIN_BY(IF(x=1,NULL,x),x)", "NULL"),
        ("[1,2]", "MAX_BY(IF(x=1,NULL,x),1)", "2"),
        ("[1,2]", "MIN_BY(x,1) IN (1,2)", "TRUE"),
        ("[1,2]", "MIN_BY(x,INTERVAL x DAY)", "1"),
        (
            "[1,2]",
            "MAX_BY(x,IF(x=1,INTERVAL 720 HOUR,INTERVAL 31 DAY))",
            "2",
        ),
        (
            "[1,2]",
            "MIN_BY(x,IF(x=1,NUMERIC '9007199254740993',NUMERIC '9007199254740992'))",
            "2",
        ),
        ("[1,2]", "MAX_BY(x,x=1)", "1"),
        (
            "[1,2]",
            "MAX_BY(x,IF(x=1,DATE '2026-01-01',DATE '2025-01-01'))",
            "1",
        ),
        ("[1,2]", "MIN_BY(x,IF(x=1,'z','a'))", "2"),
        ("ARRAY<INT64>[]", "MIN_BY(x,x)", "NULL"),
        ("[1,2]", "MAX_BY(x,x WHERE FALSE)", "NULL"),
        ("[1,2]", "MIN_BY(x,CAST('NaN' AS FLOAT64))", "NULL"),
        (
            "[1,2]",
            "MAX_BY(x,IF(x=1,CAST('NaN' AS FLOAT64),1.0))",
            "NULL",
        ),
        (
            "[1,2]",
            "MIN_BY(x,IF(x=1,CAST('NaN' AS FLOAT64),1.0))",
            "NULL",
        ),
        (
            "[1,2]",
            "MIN_BY(x,IF(x=1,CAST('NaN' AS FLOAT64),1.0) WHERE x>1)",
            "2",
        ),
        ("[1,2]", "MIN_BY(x,IF(x=1,CAST('inf' AS FLOAT64),1.0))", "2"),
        ("[1,2]", "COUNT(* HAVING MIN IF(x=1,0.0,-0.0))", "2"),
        (
            "[1,2]",
            "COUNT(* HAVING MAX IF(x=1,CAST('NaN' AS FLOAT64),2.0))",
            "0",
        ),
        ("[1,2]", "MAX_BY(x,RAND()) IN (1,2)", "TRUE"),
        ("[1,2]", "ANY_VALUE(x HAVING MIN RAND()) IN (1,2)", "TRUE"),
    ] {
        let sql = format!("FROM UNNEST({source}) AS x |> AGGREGATE {expr} AS v");
        let b = run(&sql).await.unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        assert_eq!(pass::values::literal(b[0].column(0), 0), expected, "{sql}");
    }
}

#[test]
fn by_requires_a_scalar_key_and_an_aggregate_context() {
    for (sql, message) in [
        (
            "FROM t |> AGGREGATE mark_bar(x=>s,y=>x) AS chart |> AGGREGATE MIN_BY(1,chart) AS v",
            "orderable",
        ),
        (
            "FROM t |> AGGREGATE MIN_BY(x,RAND()) AS v GROUP BY ROLLUP(s)",
            "EXTEND",
        ),
        (
            "FROM t |> EXTEND lump(s, keep => MIN_BY(x,x)>0) OVER () AS kept",
            "lump",
        ),
    ] {
        let diagnostics = errors(sql);
        assert!(
            diagnostics.iter().any(|(msg, _)| msg.contains(message)),
            "{diagnostics:?}"
        );
    }
    for key in ["STRUCT(x AS field)", "[x]"] {
        let e = errors(&format!("FROM t |> AGGREGATE MIN_BY(s,{key}) AS v"));
        assert!(
            e.iter()
                .any(|(msg, span)| span == key && msg.contains("orderable")),
            "{e:?}"
        );
    }
    for call in [
        "MIN_BY(x)",
        "MAX_BY(x,x,x)",
        "MIN_BY(DISTINCT x,x)",
        "MAX_BY(x,x ORDER BY x)",
        "MIN_BY(x,x LIMIT 1)",
        "MIN_BY(x,x HAVING MIN x)",
        "MIN_BY(x,x IGNORE NULLS)",
        "MAX_BY(x,key=>x)",
        "MIN_BY(*)",
        "SAFE.MAX_BY(x,x)",
        "MIN_BY(SUM(x),x)",
    ] {
        assert!(
            !errors(&format!("FROM t |> AGGREGATE {call} AS v")).is_empty(),
            "{call}"
        );
    }
    for sql in [
        "FROM t |> SELECT MAX_BY(s,x) AS v",
        "FROM t |> SELECT MIN_BY(s,x) OVER() AS v",
        "FROM t |> WHERE MIN_BY(x,x)=1",
    ] {
        assert!(!errors(sql).is_empty(), "{sql}");
    }
}
