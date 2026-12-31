//! Calendar arithmetic and fixed durations have different comparison domains.
use crate::pass;

use arrow::{
    array::{
        ArrayRef, AsArray, DurationNanosecondArray, DurationSecondArray, IntervalDayTimeArray,
        IntervalMonthDayNanoArray, RecordBatch,
    },
    datatypes::{DataType, IntervalDayTime, IntervalMonthDayNano, IntervalUnit, TimeUnit},
};
use datafusion::datasource::MemTable;
use std::sync::Arc;

#[tokio::test]
async fn declared_family_survives_set_and_nullable_positional_fields() {
    let sql = "DECLARE d INTERVAL DEFAULT INTERVAL 1 DAY; SET d = INTERVAL 48 HOUR; FROM UNNEST([STRUCT(d AS f, INTERVAL 1 YEAR AS c),NULL]) AS v |> SELECT v.f = INTERVAL 2 DAY AND v.c = INTERVAL 12 MONTH AS ok";
    let batches = pass::run(sql).await.unwrap();

    assert_eq!(
        batches[0].column(0).as_boolean().iter().collect::<Vec<_>>(),
        [Some(true), None]
    );
    assert!(
        pass::run("FROM one |> SELECT INTERVAL 0 DAY = INTERVAL 0 MONTH")
            .await
            .is_err()
    );
}

fn rejects(sql: &str) {
    let errors = pass::analysis(sql).diagnostics;
    assert!(
        errors
            .iter()
            .any(|d| d.message.contains("INTERVAL") && !d.range.is_empty()),
        "{sql}: {errors:?}"
    );
}

#[test]
fn comparison_uses_units_even_for_dead_branches_and_zero() {
    for expr in [
        "INTERVAL 0 MONTH = INTERVAL 0 DAY",
        "INTERVAL 1 MONTH - INTERVAL 1 MONTH < INTERVAL 0 WEEK",
        "INTERVAL 1 MONTH + INTERVAL 1 DAY = INTERVAL 1 MONTH + INTERVAL 2 DAY",
        "INTERVAL 2 MONTH / 2 = INTERVAL 1 MONTH",
        "CAST(NULL AS INTERVAL) IS DISTINCT FROM INTERVAL 0 DAY",
        "IF(TRUE,INTERVAL 1 MONTH,INTERVAL 0 SECOND) = INTERVAL 1 MONTH",
        "INTERVAL 1 MONTH BETWEEN INTERVAL 1 YEAR AND INTERVAL 30 DAY",
        "INTERVAL 1 MONTH IN (INTERVAL 0 DAY,INTERVAL 1 MONTH)",
        "INTERVAL 1 MONTH IN UNNEST([INTERVAL 30 DAY])",
        "CASE INTERVAL 1 MONTH WHEN INTERVAL 30 DAY THEN TRUE END",
        "NULLIF(INTERVAL 0 MONTH,INTERVAL 0 SECOND)",
        "SAFE.LEAST(INTERVAL 1 MONTH,INTERVAL 30 DAY)",
        "STRUCT([INTERVAL 1 MONTH] AS m) = STRUCT([INTERVAL 30 DAY] AS d)",
        "INTERVAL '0:0:0.000000001' HOUR TO SECOND",
    ] {
        rejects(&format!("FROM one |> SELECT {expr} AS v"))
    }
    rejects("DECLARE d INTERVAL DEFAULT INTERVAL 0 DAY; SET d = INTERVAL 0 MONTH;");
    rejects("CREATE FUNCTION f(d INTERVAL) AS (d = INTERVAL 1 DAY); FROM one |> SELECT f(INTERVAL 1 DAY)");
}

#[test]
fn assignment_reports_the_incompatible_leaf() {
    let errors = pass::analysis("DECLARE d STRUCT<t INTERVAL> DEFAULT STRUCT(INTERVAL 0 MONTH AS t); SET d = STRUCT(INTERVAL 1 DAY AS t);").diagnostics;
    assert!(
        errors.iter().any(|d| d
            .message
            .contains("at .t. Expected calendar months, found a fixed duration")),
        "{errors:?}"
    );
}

#[test]
fn a_mixed_value_is_never_a_key() {
    let mixed = "FROM UNNEST([INTERVAL 1 MONTH,INTERVAL 0 DAY]) AS d";
    for op in [
        "ORDER BY d",
        "AGGREGATE ANY_VALUE(d) AS v ASC",
        "SELECT lump(d, n => 1) OVER () AS l",
        "EXTEND 1 AS v |> CALL impute(d, [], v, value => 0)",
        "EXTEND 1 AS v, 2 AS k |> CALL impute(k, [d], v, value => 0)",
        "EXTEND 1 AS v, 2 AS k |> CALL impute(k, [], v, value => 0, partition_by => [d])",
        "EXTEND 1 AS x |> AGGREGATE mark_symbol(x => x, keys => ['d']) AS chart",
        "SELECT DISTINCT d",
        "AGGREGATE COUNT(*) AS n GROUP BY d",
        "AGGREGATE MIN(d) AS v",
        "AGGREGATE MAX(d) AS v",
        "AGGREGATE COUNT(DISTINCT d) AS n",
        "AGGREGATE ARRAY_AGG(d ORDER BY d) AS a",
        "SELECT DENSE_RANK() OVER(ORDER BY d) AS r",
        "SELECT COUNT(*) OVER(PARTITION BY d) AS n",
        "SELECT PERCENTILE_DISC(d,0.5) OVER () AS v",
        "WHERE d IN (FROM UNNEST([INTERVAL 1 DAY]) AS v |> SELECT v)",
        "SELECT d |> RECURSIVE UNION DISTINCT (|> SELECT d)",
        "SELECT d, 1 AS x |> PIVOT(COUNT(*) FOR x IN (1 AS one))",
    ] {
        rejects(&format!("{mixed} |> {op}"))
    }
    rejects(&format!("DECLARE s SELECTION; SET s = d = INTERVAL 1 MONTH + INTERVAL 1 DAY; {mixed} |> WHERE selected(s)"));
    rejects("DECLARE s SELECTION; SET s = d = INTERVAL 1 MONTH; FROM UNNEST([INTERVAL 1 DAY]) AS d |> WHERE selected(s)");
    for op in ["UNION DISTINCT", "EXCEPT ALL", "INTERSECT ALL", "JOIN"] {
        let tail = if op == "JOIN" { " USING(d)" } else { "" };
        rejects(&format!("FROM one |> SELECT INTERVAL 1 DAY AS d |> {op} (FROM one |> SELECT INTERVAL 1 MONTH AS d){tail}"));
    }
}

#[tokio::test]
async fn temporal_arithmetic_and_common_results() {
    for expr in [
        "CASE INTERVAL 1 DAY WHEN INTERVAL 24 HOUR THEN TRUE ELSE 1 / 0 = 1 END",
        "INTERVAL 1 YEAR = INTERVAL 4 QUARTER",
        "INTERVAL 1 WEEK = INTERVAL 168 HOUR",
        "INTERVAL '1-2' YEAR TO MONTH = INTERVAL 14 MONTH",
        "INTERVAL '0:0:0.000001000' HOUR TO SECOND = INTERVAL 1 MICROSECOND",
        "TIMESTAMP '2025-01-03 01:00:00+00' - TIMESTAMP '2025-01-01 00:00:00+00' > INTERVAL 1 DAY",
        "DATETIME '2025-01-03 01:00:00' - DATETIME '2025-01-01 00:00:00' = INTERVAL 49 HOUR",
        "TIME '01:00:00' - TIME '03:00:00' = -INTERVAL 2 HOUR",
        "DATE '2025-01-02' - DATE '2025-01-01' = INTERVAL 24 HOUR",
        "DATE_ADD(DATE '2025-01-01', INTERVAL 365000 DAY) = DATE '3024-05-04'",
        "DATE_ADD(DATE '2025-01-31',INTERVAL 1 MONTH) = DATE '2025-02-28'",
        "DATE_ADD(DATE '2025-01-31',INTERVAL 30 DAY) = DATE '2025-03-02'",
        "DATE_ADD(DATE '2025-01-31',INTERVAL 1 MONTH + INTERVAL 1 DAY) = DATE '2025-03-01'",
        "DATE_ADD(DATE '2025-01-01', INTERVAL 1 MONTH / 2) = DATE '2025-01-16'",
        "CAST(INTERVAL 1 DAY AS INTERVAL) = SAFE_CAST(INTERVAL 24 HOUR AS INTERVAL)",
        "INTERVAL 1 DAY / 2 = INTERVAL 12 HOUR",
        "INTERVAL 3 MONTH * 4 = INTERVAL 1 YEAR",
        "CAST(INTERVAL 24 HOUR AS STRING) = '0-0 1 0:0:0'",
        "STRUCT<d INTERVAL>(INTERVAL 1 DAY) = STRUCT(INTERVAL 24 HOUR AS other)",
        "INTERVAL 1 YEAR IN UNNEST(ARRAY<INTERVAL>[INTERVAL 12 MONTH,NULL])",
    ] {
        let result = pass::value(expr)
            .await
            .unwrap_or_else(|e| panic!("{expr}: {e:?}"));
        assert_eq!(
            result.as_boolean().iter().next(),
            Some(Some(true)),
            "{expr}"
        );
    }
    for expr in [
        "INTERVAL 1 DAY / 0",
        "INTERVAL 2147483648 MONTH",
        "INTERVAL 1000000000 DAY",
        "INTERVAL 2147483647 MONTH * 2",
    ] {
        assert!(pass::value(expr).await.is_err(), "{expr}");
    }
}

#[tokio::test]
async fn large_values_widen_without_overflow() {
    for expr in [
        "IF(TRUE,INTERVAL 365000 DAY,INTERVAL 1 MONTH)",
        "CASE WHEN TRUE THEN INTERVAL 365000 DAY ELSE INTERVAL 1 MONTH END",
        "[INTERVAL 365000 DAY,INTERVAL 1 MONTH][OFFSET(0)]",
        "IF(TRUE,STRUCT(INTERVAL 365000 DAY AS d),STRUCT(INTERVAL 1 YEAR AS d)).d",
        "INTERVAL 365000 DAY + INTERVAL 0 MONTH",
    ] {
        let result = pass::value(expr)
            .await
            .unwrap_or_else(|e| panic!("{expr}: {e:?}"));
        assert_eq!(
            result.data_type(),
            &DataType::Interval(IntervalUnit::MonthDayNano)
        );
        assert_eq!(pass::values::cell(&result, 0), "0-0 365000 0:0:0", "{expr}");
    }
    for expr in [
        "INTERVAL 0 MONTH",
        "INTERVAL -25 HOUR",
        "INTERVAL '0-0 0 -0:0:0.000000001' YEAR TO SECOND",
        "INTERVAL 1 MONTH - INTERVAL 1 SECOND",
    ] {
        let literal = pass::value(&format!("FORMAT('%T',{expr})")).await.unwrap();
        let original = pass::value(expr).await.unwrap();
        let parsed = pass::value(&pass::values::cell(&literal, 0)).await.unwrap();
        assert_eq!(original.as_ref(), parsed.as_ref());
    }
}

#[tokio::test]
async fn typed_tables_and_literal_positions() {
    for (schema, expr, field) in [
        ("INTERVAL", "INTERVAL 365000 DAY", "d"),
        (
            "STRUCT<v INTERVAL>",
            "STRUCT(INTERVAL 365000 DAY AS v)",
            "d.v",
        ),
    ] {
        let sql=format!("CREATE TABLE t (d {schema}) AS (FROM one |> SELECT {expr} AS d); FROM t |> SELECT CAST({field} AS STRING) AS v");
        let batches = pass::run(&sql).await.unwrap();
        assert_eq!(
            pass::values::cell(batches[0].column(0), 0),
            "0-0 365000 0:0:0"
        );
    }
    for sql in [
        "FROM UNNEST([INTERVAL 1 DAY, INTERVAL 2 DAY]) AS d WITH OFFSET AS i |> SELECT LAG(d, 1, INTERVAL 0 DAY) OVER (ORDER BY i) AS x",
        "CREATE FUNCTION f(step INTERVAL DEFAULT -INTERVAL 1 DAY) AS (step); FROM one |> SELECT f() AS x",
        "CREATE FUNCTION f(step INTERVAL DEFAULT INTERVAL 1 MONTH) AS (step); FROM one |> SELECT f() AS x",
        "FROM UNNEST([INTERVAL 1 DAY, INTERVAL 2 DAY]) AS d |> SELECT lump(d, n => 1) OVER () AS l",
        "FROM UNNEST([INTERVAL 1 MONTH, INTERVAL 1 YEAR]) AS d |> SELECT lump(d, n => 1) OVER () AS l",
    ] {
        pass::run(sql).await.unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
}

#[tokio::test]
async fn external_interval_columns_are_canonical_before_grouping() {
    let run = |input: ArrayRef, sql: &'static str| async move {
        let batch = RecordBatch::try_from_iter([("d", input)]).unwrap();
        let table = MemTable::try_new(batch.schema(), vec![vec![batch.clone(), batch]]).unwrap();
        let catalog = pass::catalog().with_table(&["spans"], Arc::new(table));
        pass::run_in(&pass::session(), &catalog, sql).await
    };
    let data = IntervalDayTimeArray::from(vec![
        IntervalDayTime::new(1, 0),
        IntervalDayTime::new(0, 86_400_000),
    ]);
    let result = run(
        Arc::new(data),
        "FROM spans |> AGGREGATE COUNT(*) AS n GROUP BY d |> SELECT d,n",
    )
    .await
    .unwrap();
    assert_eq!(
        result[0].column(0).data_type(),
        &DataType::Duration(TimeUnit::Microsecond)
    );
    assert_eq!(pass::values::cell(result[0].column(1), 0), "4");
    for input in [
        Arc::new(DurationNanosecondArray::from(vec![1])) as ArrayRef,
        Arc::new(DurationSecondArray::from(vec![i64::MAX])),
    ] {
        let err = run(input, "FROM spans |> SELECT d").await.unwrap_err();
        assert!(err[0].contains("INTERVAL"), "{err:?}");
    }
    // An invalid physical value beneath a null parent does not participate in conversion.
    let field = Arc::new(arrow::datatypes::Field::new(
        "span",
        DataType::Duration(TimeUnit::Second),
        false,
    ));
    let child = Arc::new(DurationSecondArray::from(vec![i64::MAX, 86400])) as ArrayRef;
    let rows = arrow::array::StructArray::new(
        vec![field].into(),
        vec![child],
        Some(vec![false, true].into()),
    );
    let batches = run(
        Arc::new(rows),
        "FROM spans |> SELECT d.span = INTERVAL 1 DAY AS ok",
    )
    .await
    .unwrap();
    assert_eq!(
        batches[0].column(0).as_boolean().iter().collect::<Vec<_>>(),
        [None, Some(true)]
    );
    let child = arrow::array::StructArray::from(vec![(
        Arc::new(arrow::datatypes::Field::new(
            "v",
            DataType::Duration(TimeUnit::Second),
            false,
        )),
        Arc::new(DurationSecondArray::from(vec![i64::MAX, 86400])) as ArrayRef,
    )]);
    let outer = arrow::array::StructArray::new(
        vec![Arc::new(arrow::datatypes::Field::new(
            "inner",
            arrow::array::Array::data_type(&child).clone(),
            false,
        ))]
        .into(),
        vec![Arc::new(child)],
        Some(vec![false, true].into()),
    );
    let dict = arrow::array::DictionaryArray::<arrow::datatypes::Int32Type>::try_new(
        arrow::array::Int32Array::from(vec![0, 1]),
        Arc::new(outer),
    )
    .unwrap();
    let batches = run(
        Arc::new(dict),
        "FROM spans |> SELECT d.inner.v = INTERVAL 1 DAY AS ok",
    )
    .await
    .unwrap();
    assert_eq!(
        batches[0].column(0).as_boolean().iter().collect::<Vec<_>>(),
        [None, Some(true)]
    );
    let data = IntervalMonthDayNanoArray::from(vec![IntervalMonthDayNano::new(0, 1, 0)]);
    let err = run(Arc::new(data), "FROM spans |> ORDER BY d")
        .await
        .unwrap_err();
    assert!(err[0].contains("INTERVAL"), "{err:?}");
}

#[tokio::test]
async fn by_checks_the_key_and_keeps_a_general_value() {
    let from = "FROM UNNEST([INTERVAL 1 MONTH,INTERVAL 30 DAY]) AS d WITH OFFSET AS i";
    rejects(&format!("{from} |> AGGREGATE MAX_BY(i,d) AS v"));
    let bs = pass::run(&format!("{from} |> AGGREGATE MIN_BY(d,i) AS v"))
        .await
        .unwrap();
    assert_eq!(pass::values::cell(bs[0].column(0), 0), "0-1 0 0:0:0");
}

#[tokio::test]
async fn lambdas_can_carry_general_intervals_but_cannot_compare_them() {
    let mixed = "ARRAY_TRANSFORM([TRUE, FALSE], f -> IF(f, INTERVAL 1 MONTH, INTERVAL 1 DAY))";
    pass::value(mixed).await.unwrap();
    rejects(&format!("FROM one |> SELECT ARRAY_MIN({mixed}) AS v"));
    rejects(&format!(
        "FROM one |> SELECT RANGE_BUCKET(INTERVAL 1 DAY,{mixed}) AS v"
    ));
    rejects("FROM one |> SELECT SAFE.ARRAY_FILTER([INTERVAL 1 MONTH,INTERVAL 1 DAY],x -> x = INTERVAL 1 DAY) AS a");
    let v = pass::value(
        "ARRAY_LENGTH(ARRAY_FILTER([INTERVAL 1 MONTH,INTERVAL 1 DAY], x -> x IS NOT NULL))",
    )
    .await
    .unwrap();
    assert_eq!(pass::values::cell(&v, 0), "2");
}
