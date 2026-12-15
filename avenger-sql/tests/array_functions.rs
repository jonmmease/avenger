//! Row-wise operations on SQL arrays.
mod pass;

use arrow::{
    array::AsArray,
    datatypes::{Float64Type, IntervalMonthDayNanoType},
};
use pass::{value, values::literal};

async fn check(cases: &[(&str, &str)]) {
    for &(sql, expected) in cases {
        let a = value(sql).await.unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        assert_eq!(literal(&a, 0), expected, "{sql}");
    }
}

#[tokio::test]
async fn access() {
    check(&[
        ("ARRAY_FIRST([NULL, 1])", "NULL"),
        ("ARRAY_LAST([1,NULL])", "NULL"),
        ("ARRAY_FIRST(NULL)", "NULL"),
        ("SAFE.ARRAY_LAST([])", "NULL"),
        ("ARRAY_FIRST([STRUCT(3 AS x)]).x", "3"),
        ("ARRAY_SLICE([1,NULL,3],1,-1)", "[NULL, 3]"),
        ("ARRAY_SLICE([1,2,3],-4,0)", "[1]"),
        ("ARRAY_SLICE([1,2,3],0,-4)", "[]"),
        ("ARRAY_SLICE([1,2,3],5,10)", "[]"),
        (
            "ARRAY_SLICE([1,2],-9223372036854775808,9223372036854775807)",
            "[1, 2]",
        ),
        ("ARRAY_SLICE([1],NULL,0)", "NULL"),
        ("ARRAY_REMOVE_FIRST_N([1,2],0)", "[1, 2]"),
        ("ARRAY_REMOVE_LAST_N([1,2],9)", "[]"),
        ("ARRAY_LAST_N([1,2],9223372036854775807)", "[1, 2]"),
        ("ARRAY_FIRST_N([1,2],0)", "[]"),
        ("ARRAY_FIRST_N(CAST(NULL AS ARRAY<INT64>),-1)", "NULL"),
        ("SAFE.ARRAY_REMOVE_FIRST_N([], -1)", "NULL"),
        ("IF(FALSE,ARRAY_FIRST([]),7)", "7"),
    ])
    .await;
    for sql in [
        "ARRAY_FIRST([])",
        "ARRAY_LAST([])",
        "ARRAY_FIRST_N([], -1)",
        "SAFE.ARRAY_FIRST(CAST(ERROR('boom') AS ARRAY<INT64>))",
    ] {
        assert!(value(sql).await.is_err(), "{sql}");
    }
    let b=pass::run("FROM t |> SELECT SAFE.ARRAY_LAST_N([1,2,3], IF(x=2,-1,x)) AS part, SAFE.ARRAY_FIRST(IF(x=2,[],[x])) AS head |> ORDER BY head NULLS LAST").await.unwrap();
    let rows: Vec<_> = b
        .iter()
        .flat_map(|b| (0..b.num_rows()).map(|i| literal(b.column(0), i)))
        .collect();
    assert_eq!(rows, ["[3]", "[1, 2, 3]", "NULL"]);
}

#[tokio::test]
async fn search() {
    check(&[
        ("ARRAY_INCLUDES([NULL,1],2)", "FALSE"),
        ("ARRAY_INCLUDES([],NULL)", "NULL"),
        (
            "ARRAY_INCLUDES([CAST('NaN' AS FLOAT64)],CAST('NaN' AS FLOAT64))",
            "FALSE",
        ),
        ("ARRAY_INCLUDES([0.0],-0.0)", "TRUE"),
        ("ARRAY_INCLUDES_ANY([NULL],[NULL])", "FALSE"),
        ("ARRAY_INCLUDES_ALL([1,NULL],[1,NULL])", "FALSE"),
        ("ARRAY_INCLUDES_ALL([1],[1,1])", "TRUE"),
        ("ARRAY_INCLUDES_ALL([],[])", "TRUE"),
        ("ARRAY_INCLUDES_ANY([],[])", "FALSE"),
        ("ARRAY_INCLUDES_ANY(NULL,[])", "NULL"),
        (
            "ARRAY_INCLUDES_ANY([DATE '2025-01-01'],['2025-01-01'])",
            "TRUE",
        ),
        (
            "ARRAY_INCLUDES([STRUCT(1 AS a,2 AS b)],STRUCT(1 AS b,2 AS a))",
            "TRUE",
        ),
        (
            "ARRAY_INCLUDES([(1,CAST(NULL AS INT64))],(1,CAST(NULL AS INT64)))",
            "FALSE",
        ),
        (
            "ARRAY_FIND([STRUCT(1 AS a, 2.0 AS b)], STRUCT(1.0 AS c, 2 AS d)).a",
            "1.0",
        ),
        ("ARRAY_FIND([1,2],1.0)", "1.0"),
        ("ARRAY_FIND([++1,+-2],1.0)", "1.0"),
        ("ARRAY_INCLUDES([(1, 2.0)], (1.0, 2))", "TRUE"),
        ("ARRAY_INCLUDES([STRUCT(1, [2])], STRUCT(1.0, [2]))", "TRUE"),
        ("ARRAY_FIND([1,NULL],2)", "NULL"),
        ("ARRAY_FIND_ALL([1,NULL],2)", "[]"),
        ("ARRAY_FIND_ALL([1,NULL],NULL)", "NULL"),
        ("ARRAY_OFFSET([2,1,2],2)", "0"),
        ("ARRAY_OFFSET([2,1,2],2,2)", "2"),
        ("ARRAY_OFFSET([2,1,2],2,+(+2))", "2"),
        ("ARRAY_INCLUDES_ANY([1.0], ARRAY<NUMERIC>[1])", "TRUE"),
        (
            "ARRAY_INCLUDES([STRUCT([1] AS a)], STRUCT([1] AS b))",
            "TRUE",
        ),
        ("ARRAY_OFFSET([2,1,2],2,'FIRST')", "0"),
        ("ARRAY_OFFSET([2,1,2],2,NULL)", "NULL"),
        ("ARRAY_OFFSETS([2,1,2],2)", "[0, 2]"),
        ("ARRAY_OFFSETS([1,2],3)", "[]"),
        (
            "ARRAY_INCLUDES([NUMERIC '9007199254740993'],9007199254740993.0)",
            "TRUE",
        ),
        (
            "ARRAY_INCLUDES([9007199254740993.0],NUMERIC '9007199254740993')",
            "FALSE",
        ),
    ])
    .await;
    let a = value("ARRAY_FIND([INTERVAL 1 YEAR],INTERVAL 12 MONTH)")
        .await
        .unwrap();
    assert_eq!(
        a.as_primitive::<arrow::datatypes::IntervalYearMonthType>()
            .value(0),
        12
    );
    assert!(
        value("ARRAY_FIND(CAST(ERROR('boom') AS ARRAY<INT64>),1,NULL)")
            .await
            .unwrap_err()
            .join("")
            .contains("boom")
    );
}

#[test]
fn search_errors() {
    for arg in [
        "'last'",
        "'2'",
        "0",
        "3",
        "CAST(NULL AS STRING)",
        "s",
        "1+0",
        "+2.0",
        "-(-2)",
        "find_mode=>'LAST'",
    ] {
        let e = pass::errors(&format!("FROM t |> SELECT ARRAY_OFFSET([1],1,{arg}) AS i"));
        assert!(e.iter().any(|(_, s)| s == arg), "{arg}: {e:?}");
    }
    for sql in [
        "ARRAY_FIND(ARRAY<INT64>[1],1.5)",
        "ARRAY_INCLUDES_ANY([NUMERIC '1'],ARRAY<FLOAT64>[1.0])",
        "ARRAY_INCLUDES_ALL([NUMERIC '1'],[BIGNUMERIC '1'])",
        "ARRAY_FIND([DATE '2025-01-01'],DATETIME '2025-01-01 00:00:00')",
        "ARRAY_INCLUDES([],[1])",
        "ARRAY_INCLUDES([STRUCT(1, INTERVAL 1 DAY)], STRUCT(1.0, INTERVAL 1 DAY))",
        "ARRAY_INCLUDES([-(1)],1.0)",
        "ARRAY_FIND_ALL(NULL,[1])",
        "ARRAY_INCLUDES([x],1.5)",
        "ARRAY_INCLUDES_ALL(['a'],[NULL])",
        "ARRAY_INCLUDES_ANY(ARRAY<INT64>[],[1.5])",
        "ARRAY_FIND(ARRAY<STRUCT<a INT64,b FLOAT64>>[(1,2.0)], STRUCT(1.0 AS c,2 AS d))",
        "ARRAY_MAX([STRUCT(x)])",
        "ARRAY_AVG([TRUE])",
    ] {
        assert!(
            !pass::errors(&format!("FROM t |> SELECT {sql} AS v")).is_empty(),
            "{sql}"
        );
    }
}

#[tokio::test]
async fn extrema() {
    check(&[
        ("ARRAY_MAX([])", "NULL"),
        ("ARRAY_MIN([NULL,NULL])", "NULL"),
        ("ARRAY_MAX([TRUE,NULL,FALSE])", "TRUE"),
        ("ARRAY_MIN(['z','a'])", "'a'"),
        (
            "ARRAY_MAX([DATE '2022-02-01',DATE '2021-01-01'])",
            "DATE '2022-02-01'",
        ),
        ("ARRAY_MIN([b'b', b'a'])=b'a'", "TRUE"),
    ])
    .await;
    for name in ["ARRAY_MIN", "ARRAY_MAX"] {
        let a = value(&format!("{name}([1.0,CAST('NaN' AS FLOAT64),-1.0])"))
            .await
            .unwrap();
        assert!(a.as_primitive::<Float64Type>().value(0).is_nan());
        let a = value(&format!("{name}([INTERVAL 1 YEAR,INTERVAL 12 MONTH])"))
            .await
            .unwrap();
        assert_eq!(
            a.as_primitive::<arrow::datatypes::IntervalYearMonthType>()
                .value(0),
            12
        );
        let a = value(&format!("{name}([-0.0,0.0])")).await.unwrap();
        assert!(a.as_primitive::<Float64Type>().value(0).is_sign_negative());
    }
}

#[tokio::test]
async fn arithmetic() {
    check(&[
        ("ARRAY_SUM([NULL,1,2])", "3"),
        ("ARRAY_AVG([NULL,1,2])", "1.5"),
        ("ARRAY_AVG([])", "NULL"),
        ("ARRAY_SUM([NULL,NULL])", "NULL"),
        (
            "ARRAY_SUM([9223372036854775807,1,-1])",
            "9223372036854775807",
        ),
        ("SAFE.ARRAY_SUM([9223372036854775807,1])", "NULL"),
        ("SAFE.ARRAY_SUM([INTERVAL 10000 YEAR,INTERVAL 1 MONTH])", "NULL"),
        ("SAFE.ARRAY_SUM([INTERVAL -3660000 DAY,INTERVAL -1 DAY])", "NULL"),
        ("ARRAY_SUM([INTERVAL 10000 YEAR,INTERVAL 1 MONTH,INTERVAL -1 MONTH])=INTERVAL 10000 YEAR", "TRUE"),
        (
            "ARRAY_AVG([9223372036854775807,1,-9223372036854775807])",
            "0.0",
        ),
        ("ARRAY_SUM([1e308,1,-1e308])", "1.0"),
        ("ARRAY_SUM([1e308,1e308,-1e308])=1e308", "TRUE"),
        ("ARRAY_AVG([1e308,1e308])=1e308", "TRUE"),
        ("SAFE.ARRAY_SUM([1e308,1e308])", "NULL"),
        ("SAFE.ARRAY_SUM([1.7976931348623157e308,1.0])", "NULL"),
        ("ARRAY_AVG([9007199254740993,-9007199254740992])", "0.0"),
        ("SAFE.ARRAY_AVG([1e308,-1e308])", "NULL"),
        (
            "ARRAY_AVG([NUMERIC '-0.000000001',NUMERIC '0'])=NUMERIC '-0.000000001'",
            "TRUE",
        ),
        (
            "ARRAY_AVG([BIGNUMERIC '1',BIGNUMERIC '2'])=BIGNUMERIC '1.5'",
            "TRUE",
        ),
        (
            "DATE_ADD(DATE '2025-01-01',ARRAY_AVG([INTERVAL 1 MONTH,INTERVAL 0 MONTH]))=DATE '2025-01-16'",
            "TRUE",
        ),
    ])
    .await;
    assert!(value("ARRAY_SUM([9223372036854775807,1])").await.is_err());
    let a = value("ARRAY_SUM([INTERVAL 1 MONTH,INTERVAL 30 DAY])")
        .await
        .unwrap();
    let iv = a.as_primitive::<IntervalMonthDayNanoType>().value(0);
    assert_eq!((iv.months, iv.days), (1, 30));
    let a = value("ARRAY_AVG([INTERVAL -1 MICROSECOND,INTERVAL 0 DAY])")
        .await
        .unwrap();
    assert_eq!(
        a.as_primitive::<arrow::datatypes::DurationMicrosecondType>()
            .value(0),
        0
    );
}

#[tokio::test]
async fn update_a_trail() {
    let rows = pass::run(
        "DECLARE trail ARRAY<INT64> DEFAULT [1,2,3];
        SET trail=ARRAY_LAST_N(ARRAY_CONCAT(trail,[4]),3) OPTIONS(every='frame');
        FROM one |> SELECT trail, ARRAY_AVG(trail) AS mean",
    )
    .await
    .unwrap();
    assert_eq!(literal(rows[0].column(0), 0), "[2, 3, 4]");
    assert_eq!(literal(rows[0].column(1), 0), "3.0");
}

#[tokio::test]
async fn scalar_and_column_inputs() {
    let rows = pass::run(
        "FROM t |> ORDER BY x |> SELECT ARRAY_OFFSETS([1,2,1],x) AS hits,
        ARRAY_INCLUDES_ANY([x,NULL],[2,NULL]) AS hit,
        SAFE.ARRAY_SUM([x,IF(x=2,9223372036854775807,1)]) AS total,
        ARRAY_FIRST_N(CAST(NULL AS ARRAY<INT64>),-1) AS empty,
        ARRAY_FIND([1,2,3],x) AS found",
    )
    .await
    .unwrap();
    let values: Vec<_> = rows
        .iter()
        .flat_map(|b| {
            (0..b.num_rows()).map(|i| {
                b.columns()
                    .iter()
                    .map(|a| literal(a, i))
                    .collect::<Vec<_>>()
                    .join("/")
            })
        })
        .collect();
    assert_eq!(
        values,
        [
            "[0, 2]/FALSE/2/NULL/1",
            "[1]/TRUE/NULL/NULL/2",
            "[]/FALSE/4/NULL/3"
        ]
    );
}

#[tokio::test]
async fn host_inputs() {
    use arrow::{
        array::{
            ArrayRef, Decimal128Array, DictionaryArray, FixedSizeListArray, Float32Array,
            Int32Array, Int8Array, IntervalDayTimeArray, LargeListArray, ListArray, RecordBatch,
            StringArray, TimestampNanosecondArray,
        },
        buffer::OffsetBuffer,
        datatypes::{DataType, Field, Int8Type, IntervalDayTime},
    };
    use datafusion::datasource::MemTable;
    use std::sync::Arc;
    let ints: ArrayRef = Arc::new(Int32Array::from(vec![5, 6, 3, 4]));
    let field = Arc::new(Field::new("element", DataType::Int32, false));
    let fixed = FixedSizeListArray::new(field.clone(), 2, ints.clone(), None).slice(1, 1);
    let large = LargeListArray::new(
        field,
        OffsetBuffer::new(vec![0i64, 2, 4].into()),
        ints,
        None,
    )
    .slice(1, 1);
    let list = |values: ArrayRef| -> ArrayRef {
        Arc::new(ListArray::new(
            Arc::new(Field::new("element", values.data_type().clone(), false)),
            OffsetBuffer::new(vec![0, 2].into()),
            values,
            None,
        ))
    };
    let columns: Vec<(&str, ArrayRef)> = vec![
        (
            "encoded",
            Arc::new(DictionaryArray::<Int8Type>::new(
                Int8Array::from(vec![0]),
                list(Arc::new(Int32Array::from(vec![7, 8]))),
            )),
        ),
        (
            "encoded_floats",
            list(Arc::new(DictionaryArray::<Int8Type>::new(
                Int8Array::from(vec![0, 1]),
                Arc::new(Float32Array::from(vec![1., f32::NAN])),
            ))),
        ),
        (
            "charts",
            Arc::new(ListArray::new(
                Arc::new(avenger_chart::chart_field("element", true)),
                OffsetBuffer::new(vec![0, 0].into()),
                arrow::array::new_empty_array(&DataType::BinaryView),
                None,
            )),
        ),
        ("fixed", Arc::new(fixed)),
        ("big", Arc::new(large)),
        ("words", list(Arc::new(StringArray::from(vec!["x", "y"])))),
        (
            "prices",
            list(Arc::new(
                Decimal128Array::from(vec![100, 250])
                    .with_precision_and_scale(10, 2)
                    .unwrap(),
            )),
        ),
        (
            "halves",
            list(
                arrow::compute::cast(&Float32Array::from(vec![1., f32::NAN]), &DataType::Float16)
                    .unwrap(),
            ),
        ),
        ("floats", list(Arc::new(Float32Array::from(vec![1.5, 0.5])))),
        (
            "times",
            list(Arc::new(
                TimestampNanosecondArray::from(vec![2002, 1001]).with_timezone("UTC"),
            )),
        ),
        (
            "periods",
            list(Arc::new(IntervalDayTimeArray::from(vec![
                IntervalDayTime::new(1, 0),
                IntervalDayTime::new(2, 0),
            ]))),
        ),
    ];
    let batch = RecordBatch::try_from_iter(columns).unwrap();
    let table = MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap();
    let catalog = pass::catalog().with_table(&["host"], Arc::new(table));
    let errors =
        pass::analysis_in(&catalog, "FROM host |> SELECT ARRAY_MIN(charts) AS m").diagnostics;
    assert!(
        errors.iter().any(|e| e.message.contains("orderable")),
        "{errors:?}"
    );
    let errors = pass::analysis_in(
        &catalog,
        "FROM host |> SELECT RANGE_BUCKET(NULL,charts) AS n",
    )
    .diagnostics;
    assert!(
        errors.iter().any(|e| e.message.contains("orderable")),
        "{errors:?}"
    );
    let bins = pass::run_in(&pass::session(), &catalog,
        "FROM host |> SELECT RANGE_BUCKET(3,big) AS a, RANGE_BUCKET(4,fixed) AS b,
         RANGE_BUCKET('y',words) AS c, RANGE_BUCKET(6,encoded) AS d, SAFE.RANGE_BUCKET(0.0,floats) AS e",
    ).await.unwrap();
    assert_eq!(
        bins[0]
            .columns()
            .iter()
            .map(|a| literal(a, 0))
            .collect::<Vec<_>>(),
        ["1", "2", "2", "0", "NULL"]
    );
    let b=pass::run_in(&pass::session(),&catalog,"FROM host |> SELECT ARRAY_FIRST(ARRAY_LAST_N(fixed,1)) AS f,
        ARRAY_SUM(big) AS n, ARRAY_INCLUDES(words,'y') AS hit, ARRAY_SUM(prices)=NUMERIC '3.5' AS correct,
        ARRAY_AVG(floats) AS mean, ARRAY_MIN(times)=ARRAY_LAST(times) AS earliest, ARRAY_MIN(periods)=INTERVAL 1 DAY AS shortest,
        IS_NAN(ARRAY_MIN(halves)) AS contains_nan, ARRAY_SUM(periods)=INTERVAL 3 DAY AS total,
        ARRAY_FIRST(encoded) AS first_value, IS_NAN(ARRAY_MIN(encoded_floats)) AS has_nan").await.unwrap();
    assert_eq!(
        b[0].columns()
            .iter()
            .map(|a| literal(a, 0))
            .collect::<Vec<_>>(),
        ["4", "7", "TRUE", "TRUE", "1.0", "TRUE", "TRUE", "TRUE", "TRUE", "7", "TRUE"]
    );
}

#[tokio::test]
async fn arithmetic_limits() {
    for (name, digits) in [("NUMERIC", 29), ("BIGNUMERIC", 38)] {
        let x = format!("{name} '{}'", "9".repeat(digits));
        let a = format!("[{x},{x}]");
        check(&[
            (&format!("ARRAY_AVG({a})={x}"), "TRUE"),
            (&format!("SAFE.ARRAY_SUM({a})"), "NULL"),
        ])
        .await;
    }
    for (sql, expected) in [
        ("ARRAY_SUM([1.0,1.1102230246251565e-16])", 1.0),
        (
            "ARRAY_SUM([1.0,1.1102230246251565e-16,1e-30])",
            1.0 + f64::EPSILON,
        ),
        ("ARRAY_SUM([1e-320,-2e-320])", -1e-320),
        ("ARRAY_AVG([1.0,CAST('inf' AS FLOAT64)])", f64::INFINITY),
    ] {
        let a = value(sql).await.unwrap();
        assert_eq!(a.as_primitive::<Float64Type>().value(0), expected, "{sql}");
    }
    let a = value("ARRAY_AVG([CAST('inf' AS FLOAT64),1.0])")
        .await
        .unwrap();
    assert!(a.as_primitive::<Float64Type>().value(0).is_nan());
}

#[tokio::test]
async fn array_interval_domains() {
    for expr in [
        "ARRAY_MIN([INTERVAL 1 MONTH,INTERVAL 1 DAY])",
        "SAFE.ARRAY_MAX([INTERVAL 0 MONTH,INTERVAL 0 DAY])",
        "ARRAY_AVG([INTERVAL 2 MONTH]) = INTERVAL 2 MONTH",
        "ARRAY_FIND([INTERVAL 1 MONTH],INTERVAL 30 DAY)",
        "ARRAY_INCLUDES_ALL([INTERVAL 1 DAY],[INTERVAL 0 MONTH])",
    ] {
        let err = value(expr).await.unwrap_err();
        assert!(err[0].contains("calendar months"), "{expr} {err:?}");
    }
    let mean = value("ARRAY_AVG([INTERVAL 1 MONTH,INTERVAL 2 MONTH])")
        .await
        .unwrap();
    let v = mean.as_primitive::<IntervalMonthDayNanoType>().value(0);
    assert_eq!((v.months, v.days), (1, 15));
}

#[tokio::test]
async fn bucket() {
    check(&[
        ("RANGE_BUCKET(3,[])", "0"),
        ("RANGE_BUCKET(-1,[0,10])", "0"),
        ("RANGE_BUCKET(0,[0,10])", "1"),
        ("RANGE_BUCKET(10,[0,10,10,40])", "3"),
        ("RANGE_BUCKET(11,[0,10,10,40])", "3"),
        ("RANGE_BUCKET(40,[0,10,10,40])", "4"),
        ("RANGE_BUCKET(41,[0,10,10,40])", "4"),
        ("RANGE_BUCKET(NULL,[2,1])", "NULL"),
        ("RANGE_BUCKET(1,CAST(NULL AS ARRAY<INT64>))", "NULL"),
        ("RANGE_BUCKET(CAST('NaN' AS FLOAT64),[2.0,1.0])", "NULL"),
        (
            "RANGE_BUCKET(CAST('inf' AS FLOAT64),[0.0,CAST('inf' AS FLOAT64)])",
            "2",
        ),
        ("RANGE_BUCKET(-0.0,[0.0,-0.0])", "2"),
        ("RANGE_BUCKET('b',['a','b'])", "2"),
        ("RANGE_BUCKET(b'b',[b'a',b'c'])", "1"),
        ("RANGE_BUCKET(TRUE,[FALSE,TRUE])", "2"),
        (
            "RANGE_BUCKET(INTERVAL 1 YEAR,[INTERVAL 12 MONTH,INTERVAL 1 YEAR])",
            "2",
        ),
        ("RANGE_BUCKET('2025-01-01',[DATE '2025-01-01'])", "1"),
        ("RANGE_BUCKET(DATE '2025-01-01',['2025-01-01'])", "1"),
        ("RANGE_BUCKET(1.2,[1,2])", "1"),
        ("RANGE_BUCKET(1.1,[NUMERIC '1.1'])", "1"),
        ("RANGE_BUCKET(0.5,[+1,++2])", "0"),
        (
            "RANGE_BUCKET(NUMERIC '9007199254740992',[9007199254740993.0])",
            "1",
        ),
        ("SAFE.RANGE_BUCKET(1,[2,3,NULL])", "NULL"),
        (
            "SAFE.RANGE_BUCKET(1.0,[2.0,CAST('NaN' AS FLOAT64)])",
            "NULL",
        ),
        ("IF(FALSE,RANGE_BUCKET(1,[2,1]),9)", "9"),
    ])
    .await;
    for expr in [
        "RANGE_BUCKET(1,[2,4,3])",
        "RANGE_BUCKET(1,[2,3,NULL])",
        "RANGE_BUCKET(1.0,[2.0,3.0,CAST('NaN' AS FLOAT64)])",
    ] {
        assert!(value(expr)
            .await
            .unwrap_err()
            .join("")
            .contains("position 3"));
    }
    assert!(
        value("SAFE.RANGE_BUCKET(1,CAST(ERROR('argument') AS ARRAY<INT64>))")
            .await
            .unwrap_err()
            .join("")
            .contains("argument")
    );
}

#[test]
fn bucket_errors() {
    for (expr, at) in [
        ("RANGE_BUCKET(2,NULL)", "NULL"),
        ("RANGE_BUCKET([1],[])", "[1]"),
        (
            "RANGE_BUCKET(CAST(1.1 AS FLOAT64),[NUMERIC '1.1'])",
            "[NUMERIC '1.1']",
        ),
        (
            "RANGE_BUCKET(DATETIME '2025-01-01 00:00:00',[DATE '2025-01-01'])",
            "[DATE '2025-01-01']",
        ),
        ("RANGE_BUCKET(1,2)", "2"),
        ("RANGE_BUCKET(1.2,ARRAY<INT64>[1,2])", "ARRAY<INT64>[1,2]"),
        ("RANGE_BUCKET(1.2,[x,2])", "[x,2]"),
        ("RANGE_BUCKET(STRUCT(1),[STRUCT(1)])", "STRUCT(1)"),
        ("RANGE_BUCKET(1,boundaries=>[1])", "boundaries=>[1]"),
        ("RANGE_BUCKET(DATE '2025-01-01',['invalid'])", "'invalid'"),
    ] {
        let errors = pass::errors(&format!("FROM t |> SELECT {expr} AS v"));
        assert!(
            errors.iter().any(|(_, loc)| loc == at),
            "{expr}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn bucket_batches() {
    let rows = pass::run(
        "FROM t |> ORDER BY x |> SELECT RANGE_BUCKET(x,[1,2,2,3]) AS fixed,
       SAFE.RANGE_BUCKET(x,IF(x=2,[1,4,3],[1,x])) AS varying,
       SAFE.RANGE_BUCKET(IF(x=1,NULL,x),[3,2]) AS invalid,
       RANGE_BUCKET(IF(x>0,NULL,x),[3,2]) AS skipped,
       RANGE_BUCKET(x,[1.5,2.5]) AS widened",
    )
    .await
    .unwrap();
    let values: Vec<_> = rows
        .iter()
        .flat_map(|b| {
            (0..b.num_rows()).map(|i| {
                b.columns()
                    .iter()
                    .map(|a| literal(a, i))
                    .collect::<Vec<_>>()
                    .join("/")
            })
        })
        .collect();
    assert_eq!(
        values,
        ["1/2/NULL/NULL/0", "3/NULL/NULL/NULL/1", "4/2/NULL/NULL/2"]
    );
}

#[tokio::test]
async fn bucket_requires_compatible_units_even_for_nulls() {
    let e = value("SAFE.RANGE_BUCKET(CAST(NULL AS INTERVAL),[INTERVAL 1 MONTH])")
        .await
        .unwrap_err();
    assert!(e[0].contains("calendar months"), "{e:?}");
}
