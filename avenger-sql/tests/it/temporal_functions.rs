//! GoogleSQL calendar and instant functions.
use crate::pass;
use pass::{value, values::literal};

async fn check(sql: &str, expected: &str) {
    let a = value(sql).await.unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    assert_eq!(literal(&a, 0), expected, "{sql}");
}

#[tokio::test]
async fn generate_inclusive_steps() {
    for (expr, expected) in [
        ("GENERATE_DATE_ARRAY('2024-02-28','2024-03-01')", "[DATE '2024-02-28', DATE '2024-02-29', DATE '2024-03-01']"),
        ("(DATE '2024-04-30').GENERATE_DATE_ARRAY('2024-01-31', INTERVAL -1 MONTH)", "[DATE '2024-04-30', DATE '2024-03-30', DATE '2024-02-29']"),
        ("GENERATE_DATE_ARRAY('2024-01-01','2023-12-01')", "[]"),
        ("GENERATE_DATE_ARRAY('2024-02-29','2025-02-28',INTERVAL 1 YEAR)", "[DATE '2024-02-29', DATE '2025-02-28']"),
        ("GENERATE_DATE_ARRAY('2024-01-31','2024-04-30',INTERVAL 1 QUARTER)", "[DATE '2024-01-31', DATE '2024-04-30']"),
        ("GENERATE_DATE_ARRAY('2024-01-31','0001-01-31',INTERVAL -9223372036854775808 YEAR)", "[DATE '2024-01-31']"),
        ("SAFE.ARRAY_TRANSFORM([1,0,2], n -> ARRAY_LENGTH(GENERATE_DATE_ARRAY('2024-01-01','2024-01-03',INTERVAL n DAY)))", "NULL"),
        ("GENERATE_DATE_ARRAY('2024-01-01','2024-01-02',INTERVAL CAST('2' AS STRING) DAY)", "[DATE '2024-01-01']"),
        ("SAFE.GENERATE_DATE_ARRAY('0000-12-31','0001-01-01')", "NULL"),
        ("SAFE.GENERATE_TIMESTAMP_ARRAY(TIMESTAMP_MICROS(0),TIMESTAMP_MICROS(253402300800000000),INTERVAL 1 DAY)", "NULL"),
        ("GENERATE_DATE_ARRAY('0001-01-02','0001-01-01', INTERVAL -5 DAY)", "[DATE '0001-01-02']"),
        ("GENERATE_DATE_ARRAY('9999-12-30','9999-12-31', INTERVAL 2 DAY)", "[DATE '9999-12-30']"),
        ("GENERATE_DATE_ARRAY('2024-01-01','2024-12-31', INTERVAL 9223372036854775807 YEAR)", "[DATE '2024-01-01']"),
        ("GENERATE_DATE_ARRAY(NULL,'2024-01-01',INTERVAL 0 DAY)", "NULL"),
        ("GENERATE_DATE_ARRAY('2024-01-01','2024-01-01',INTERVAL NULL WEEK)", "NULL"),
        ("GENERATE_TIMESTAMP_ARRAY('2024-03-10 01:30:00-08','2024-03-11 02:30:00-07',INTERVAL 1 DAY)", "[TIMESTAMP '2024-03-10 09:30:00+00', TIMESTAMP '2024-03-11 09:30:00+00']"),
        ("ARRAY_LENGTH(GENERATE_TIMESTAMP_ARRAY(TIMESTAMP_MICROS(0), TIMESTAMP_MICROS(15999), INTERVAL 1 MICROSECOND))", "16000"),
        ("SAFE.GENERATE_TIMESTAMP_ARRAY(TIMESTAMP_MICROS(0), TIMESTAMP_MICROS(16000), INTERVAL 1 MICROSECOND)", "NULL"),
     ] {
        check(expr, expected).await;
    }
}

#[tokio::test]
async fn generate_failures_are_local() {
    let rows = pass::run("FROM UNNEST([1,0,20000]) AS n |> SELECT SAFE.GENERATE_DATE_ARRAY('2024-01-01','2024-01-03',INTERVAL n DAY) AS d,
      SAFE.GENERATE_TIMESTAMP_ARRAY(TIMESTAMP_MICROS(0), TIMESTAMP_MICROS(n), INTERVAL 1 MICROSECOND) AS t").await.unwrap();
    let d = rows[0].column(0);
    assert_eq!(literal(d, 1), "NULL");
    assert_eq!(literal(d, 2), "[DATE '2024-01-01']");
    let t = rows[0].column(1);
    assert_eq!(literal(t, 1), "[TIMESTAMP '1970-01-01 00:00:00+00']");
    assert_eq!(literal(t, 2), "NULL");
    for (sql, reason) in [
        (
            "GENERATE_DATE_ARRAY('2024-01-01','2024-01-01',INTERVAL 0 DAY)",
            "step",
        ),
        ("GENERATE_DATE_ARRAY('2024-01-01','2124-01-01')", "16000"),
        (
            "SAFE.GENERATE_DATE_ARRAY('2024-01-01','2024-01-02',INTERVAL CAST('bad' AS INT64) DAY)",
            "bad",
        ),
    ] {
        let errors = value(sql).await.unwrap_err();
        assert!(errors.join(" ").contains(reason), "{errors:?}");
    }
}

#[test]
fn generate_unit_diagnostics() {
    for (expr, at) in [
        ("GENERATE_DATE_ARRAY(NULL,NULL,INTERVAL 24 HOUR)", "HOUR"),
        (
            "GENERATE_TIMESTAMP_ARRAY(NULL,NULL,INTERVAL 1 WEEK)",
            "WEEK",
        ),
        (
            "GENERATE_DATE_ARRAY(NULL,NULL,INTERVAL 1 DAY + INTERVAL 1 DAY)",
            "INTERVAL 1 DAY + INTERVAL 1 DAY",
        ),
        ("GENERATE_DATE_ARRAY(NULL,NULL,INTERVAL 1.5 DAY)", "1.5"),
        (
            "GENERATE_DATE_ARRAY(NULL,NULL,INTERVAL CONCAT('1','2') DAY)",
            "CONCAT('1','2')",
        ),
        (
            "SAFE.GENERATE_DATE_ARRAY('not-a-date',NULL)",
            "'not-a-date'",
        ),
    ] {
        let errors = pass::errors(&format!("FROM one |> SELECT {expr} AS result"));
        assert!(
            errors.iter().any(|(_, place)| place == at),
            "{expr}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn bucket_calendar_anchor_and_elapsed_floor() {
    for (expr, expected) in [
        ("DATE_BUCKET('2024-02-29',INTERVAL 1 MONTH, DATE '2024-01-30')", "DATE '2024-01-30'"),
        ("DATE_BUCKET('2024-03-01',INTERVAL 1 MONTH, DATE '2024-01-30')", "DATE '2024-02-29'"),
        ("DATE_BUCKET('2024-02-29',INTERVAL 2 MONTH, DATE '2024-04-30')", "DATE '2024-02-29'"),
        ("DATE_BUCKET('1949-12-31',INTERVAL 2 DAY)", "DATE '1949-12-30'"),
        ("DATETIME_BUCKET('2024-02-29 12:00:00.123455', INTERVAL 1 MONTH, DATETIME '2024-01-31 12:00:00.123456')", "DATETIME '2024-01-31 12:00:00.123456'"),
        ("DATETIME_BUCKET('2024-03-31 11:00:00', INTERVAL 1 MONTH, DATETIME '2024-02-29 12:00:00')", "DATETIME '2024-02-29 12:00:00'"),
        ("TIMESTAMP_BUCKET('1949-12-31 23:59:59.999999+00',INTERVAL 7 MICROSECOND)", "TIMESTAMP '1949-12-31 23:59:59.999993+00'"),
        ("(DATE '2024-01-31').TIMESTAMP_BUCKET(INTERVAL 3 DAY)", "DATE '2024-01-30'"),
        ("DATE_BUCKET(DATE '2024-01-31',INTERVAL 3 DAY,DATETIME '2024-02-29 12:34:56.123456')", "DATETIME '2024-01-30 12:34:56.123456'"),
        ("DATE_BUCKET('2024-01-31',INTERVAL 0 DAY,NULL)", "NULL"),
        ("DATE_BUCKET('2024-01-31',INTERVAL 24 HOUR)", "DATE '2024-01-31'"),
        ("SAFE.ARRAY_TRANSFORM([1,0,2],n->DATE_BUCKET('2024-01-01',INTERVAL n DAY))", "NULL"),
        ("SAFE.DATE_BUCKET('2024-01-31', INTERVAL 12 HOUR)", "NULL"),
        ("SAFE.DATE_BUCKET('0001-01-01',INTERVAL 2 DAY,DATE '0001-01-02')", "NULL"),
        ("SAFE.TIMESTAMP_BUCKET('2024-01-01',INTERVAL 1 MONTH)", "NULL"),
        ("SAFE.DATE_BUCKET('2024-01-01',INTERVAL 1 DAY,DATE '0000-12-31')", "NULL"),
        ("SAFE.DATETIME_BUCKET('2024-01-01',INTERVAL 1 MONTH + INTERVAL 1 DAY)", "NULL"),
        ("DATE_BUCKET('2024-02-29',INTERVAL 1 MONTH + INTERVAL 0 DAY)", "DATE '2024-02-01'"),
     ] {
        check(expr, expected).await;
    }
    let typed = value("DATETIME_BUCKET(NULL,INTERVAL 1 DAY,DATE '2024-01-31')")
        .await
        .unwrap();
    assert_eq!(typed.data_type(), &arrow::datatypes::DataType::Date32);
    for (sql, reason) in [
        ("DATE_BUCKET('2024-02-29',INTERVAL -1 DAY)", "positive"),
        (
            "DATE_BUCKET('2024-02-29',INTERVAL 1 DAY,DATETIME '2024-02-29 01:00:00')",
            "compatible",
        ),
        (
            "DATE_BUCKET(DATE '2024-01-01',INTERVAL 1 DAY, origin => DATE '2000-01-01')",
            "positional",
        ),
        (
            "TIMESTAMP_BUCKET(TIMESTAMP '2024-01-01 00:00:00+00', INTERVAL 1 YEAR)",
            "fixed",
        ),
    ] {
        let errors = value(sql).await.unwrap_err();
        assert!(errors.join(" ").contains(reason), "{errors:?}");
    }
}

#[tokio::test]
async fn bucket_dynamic_widths_and_equivalent_intervals() {
    let rows = pass::run("FROM UNNEST([1,0,2]) AS n
    |> EXTEND INTERVAL n DAY AS w, TIMESTAMP '2024-03-10 09:30:00+00' AS t
    |> SELECT SAFE.DATE_BUCKET(DATE '1950-01-02', w) AS d,
       TIMESTAMP_BUCKET(t, w + INTERVAL 1 HOUR) = TIMESTAMP_BUCKET(t,INTERVAL (24*n+1) HOUR) AS equal").await.unwrap();
    let d = rows[0].column(0);
    for (i, s) in ["DATE '1950-01-02'", "NULL", "DATE '1950-01-01'"]
        .iter()
        .enumerate()
    {
        assert_eq!(&literal(d, i), s);
        assert_eq!(literal(rows[0].column(1), i), "TRUE");
    }
}

#[tokio::test]
async fn buckets_widen_host_date_encodings_to_civil_midnight() {
    use arrow::{
        array::{ArrayRef, Date32Array, Date64Array, DictionaryArray, Int8Array, RecordBatch},
        datatypes::Int8Type,
    };
    use datafusion::datasource::MemTable;
    use std::sync::Arc;
    let dates = RecordBatch::try_from_iter([
        (
            "d",
            Arc::new(Date64Array::from(vec![86_400_000])) as ArrayRef,
        ),
        (
            "origin",
            Arc::new(DictionaryArray::<Int8Type>::new(
                Int8Array::from(vec![0]),
                Arc::new(Date32Array::from(vec![1])),
            )) as ArrayRef,
        ),
    ])
    .unwrap();
    let table = MemTable::try_new(dates.schema(), vec![vec![dates]]).unwrap();
    let catalog = pass::catalog().with_table(&["dates"], Arc::new(table));
    let rows = pass::run_in(
        &pass::session(),
        &catalog,
        "FROM dates |> SELECT DATE_BUCKET(d, INTERVAL 1 DAY, DATETIME '1970-01-01 00:00:00') AS a,
        DATETIME_BUCKET(DATETIME '1970-01-03 01:00:00', INTERVAL 2 DAY, origin) AS b",
    )
    .await
    .unwrap();
    for column in rows[0].columns() {
        assert_eq!(literal(column, 0), "DATETIME '1970-01-02 00:00:00'");
    }
}
