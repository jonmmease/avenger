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
async fn concat_propagates_null_arrays_but_keeps_null_elements() {
    check(&[
        ("ARRAY_CONCAT(CAST(NULL AS ARRAY<INT64>),[1])", "NULL"),
        (
            "SAFE.ARRAY_CONCAT([1],CAST(NULL AS ARRAY<INT64>),[2])",
            "NULL",
        ),
        ("[1] || CAST(NULL AS ARRAY<INT64>)", "NULL"),
        ("ARRAY_CONCAT([1,NULL],[],[2])", "[1, NULL, 2]"),
        ("ARRAY_CONCAT([1,2])", "[1, 2]"),
    ])
    .await;
    let empty = pass::analysis("FROM one |> SELECT ARRAY_CONCAT() AS v");
    assert!(empty
        .diagnostics
        .iter()
        .any(|d| d.message.contains("at least one array")));
    for sql in ["ARRAY_CONCAT([1],NULL,[2])", "ARRAY_CONCAT(NULL,NULL)"] {
        assert!(
            value(sql)
                .await
                .unwrap_err()
                .join("")
                .contains("requires an array"),
            "{sql}"
        );
    }
    let err = value("ARRAY_CONCAT(CAST(NULL AS ARRAY<INT64>),[CAST(ERROR('boom') AS INT64)])")
        .await
        .unwrap_err();
    assert!(err.join("").contains("boom"), "{err:?}");
}

#[tokio::test]
async fn concat_uses_the_declared_element_field_for_null_host_lists() {
    use arrow::{
        array::{ListArray, RecordBatch},
        datatypes::{DataType, Field},
    };
    use std::sync::Arc;
    let field = Arc::new(Field::new("element", DataType::Int64, false));
    let lists = ListArray::new_null(field, 2);
    let batch =
        RecordBatch::try_from_iter([("xs", Arc::new(lists) as arrow::array::ArrayRef)]).unwrap();
    let table =
        datafusion::datasource::MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap();
    let catalog = pass::catalog().with_table(&["host"], Arc::new(table));
    let batches = pass::run_in(
        &pass::session(),
        &catalog,
        "FROM host |> SELECT ARRAY_CONCAT(xs,xs) AS v",
    )
    .await
    .unwrap();
    assert_eq!(
        batches
            .iter()
            .map(|b| b.column(0).null_count())
            .sum::<usize>(),
        2
    );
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
    let field = Arc::new(
        Field::new("element", DataType::Int32, false)
            .with_metadata([("unit".into(), "px".into())].into()),
    );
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
            "flag",
            Arc::new(DictionaryArray::<Int8Type>::new(
                Int8Array::from(vec![0]),
                Arc::new(arrow::array::BooleanArray::from(vec![true])),
            )),
        ),
        (
            "view_list",
            Arc::new(arrow::array::ListViewArray::new(
                Arc::new(Field::new("item", DataType::Int32, false)),
                vec![1].into(),
                vec![2].into(),
                Arc::new(Int32Array::from(vec![5, 6, 7])),
                None,
            )),
        ),
        (
            "encoded",
            Arc::new(DictionaryArray::<Int8Type>::new(
                Int8Array::from(vec![0]),
                list(Arc::new(Int32Array::from(vec![7, 8]))),
            )),
        ),
        (
            "mixed_sign",
            list(Arc::new(IntervalDayTimeArray::from(vec![
                IntervalDayTime::new(0, 1),
                IntervalDayTime::new(1, -86_400_000),
            ]))),
        ),
        (
            "seconds",
            list(Arc::new(arrow::array::DurationSecondArray::from(vec![
                60, -1,
            ]))),
        ),
        (
            "encoded_strings",
            list(Arc::new(DictionaryArray::<Int8Type>::new(
                Int8Array::from(vec![0, 1]),
                Arc::new(arrow::array::StringArray::from(vec!["z", "a"])),
            ))),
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
    let times = pass::run_in(
        &pass::session(),
        &catalog,
        "FROM host |> SELECT ARRAY_SORT(mixed_sign)[OFFSET(0)]=INTERVAL 0 DAY AS first_day,
         ARRAY_SORT(seconds)[OFFSET(0)]=INTERVAL -1 SECOND AS first_second",
    )
    .await
    .unwrap();
    for column in times[0].columns() {
        assert_eq!(literal(column, 0), "TRUE");
    }
    let sorted=pass::run_in(&pass::session(),&catalog,
        "FROM host |> SELECT ARRAY_SORT(encoded_strings)[OFFSET(0)]='a' AS first_string, ARRAY_SORT(big AS e ORDER BY e DESC) AS by_key, ARRAY_SORT(big) AS by_value").await.unwrap();
    assert_eq!(literal(sorted[0].column(0), 0), "TRUE");
    for column in &sorted[0].columns()[1..] {
        let DataType::List(item) = column.data_type() else {
            panic!("expected list")
        };
        assert_eq!(item.data_type(), &DataType::Int32);
        assert_eq!(item.metadata()["unit"], "px");
        assert!(!item.is_nullable());
    }
    // A scan normalizes host DayTime intervals to microseconds.
    // Both forms should preserve the resulting values and child fields.
    let scanned = pass::run_in(
        &pass::session(),
        &catalog,
        "FROM host |> SELECT periods, ARRAY_ZIP(fixed, big, (x,y)->x+y) AS pairs",
    )
    .await
    .unwrap();
    assert_eq!(literal(scanned[0].column(1), 0), "[6, 8]");
    let concatenated = pass::run_in(
        &pass::session(),
        &catalog,
        "FROM host |> AGGREGATE ARRAY_CONCAT_AGG(periods ORDER BY ARRAY_FIRST(periods)) AS a,
         ARRAY_CONCAT_AGG(DISTINCT periods ORDER BY periods) AS b,
         ARRAY_CONCAT_AGG(big) AS ints",
    )
    .await
    .unwrap();
    for column in &concatenated[0].columns()[..2] {
        assert_eq!(column, scanned[0].column(0));
    }
    let DataType::List(item) = concatenated[0].column(2).data_type() else {
        panic!("expected list")
    };
    assert_eq!(item.data_type(), &DataType::Int32);
    assert_eq!(item.metadata()["unit"], "px");
    assert!(!item.is_nullable());
    for query in [
        "SELECT ARRAY_DISTINCT(charts)",
        "SELECT ARRAY_IS_DISTINCT(charts)",
        "SELECT ARRAY_ZIP(charts, big)",
        "AGGREGATE ARRAY_CONCAT_AGG(charts)",
        "AGGREGATE ARRAY_CONCAT_AGG(big ORDER BY charts)",
    ] {
        let sql = format!("FROM host |> {query}");
        assert!(
            !pass::analysis_in(&catalog, &sql).diagnostics.is_empty(),
            "{sql}"
        );
    }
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
    let lambdas = pass::run_in(
        &pass::session(),
        &catalog,
        "FROM host |> SELECT ARRAY_TRANSFORM(fixed, (x,i)->x+i) AS mapped,
        ARRAY_FILTER(big, x->x=4) AS kept, ARRAY_INCLUDES(encoded, x->x=8) AS hit,
        ARRAY_INCLUDES(encoded_floats,x -> x=1) AS floats_hit,
        SAFE.ARRAY_FILTER(prices,x->x>2) AS money, ARRAY_FILTER(words, x->x='x') AS strings,
        SAFE.ARRAY_TRANSFORM(times,x->x) AS stamps,
        ARRAY_FILTER(view_list,x->flag) AS flagged,
        ARRAY_FIND(big,x -> x=4) AS found,
        ARRAY_OFFSET(view_list,x -> flag,'LAST') AS pos",
    )
    .await
    .unwrap();
    let row = &lambdas[0];
    assert_eq!(literal(row.column(7), 0), "[6, 7]");
    assert_eq!(row.column(8).data_type(), &DataType::Int32);
    assert_eq!(literal(row.column(8), 0), "4");
    assert_eq!(row.column(9).data_type(), &DataType::Int64);
    assert_eq!(literal(row.column(9), 0), "1");
    assert_eq!(literal(row.column(0), 0), "[3, 5]");
    assert_eq!(row.column(1).as_list::<i32>().value_type(), DataType::Int32);
    assert_eq!(literal(row.column(1), 0), "[4]");
    assert_eq!(literal(row.column(2), 0), "TRUE");
    assert_eq!(literal(row.column(3), 0), "TRUE");
    assert_eq!(
        row.column(4).as_list::<i32>().value_type(),
        DataType::Decimal128(10, 2)
    );
    assert_eq!(
        row.column(6).as_list::<i32>().value_type(),
        DataType::Timestamp(arrow::datatypes::TimeUnit::Nanosecond, Some("UTC".into()))
    );
    assert!(
        !pass::analysis_in(&catalog, "FROM host |> SELECT ARRAY_TRANSFORM(charts,x->x)")
            .diagnostics
            .is_empty()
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
async fn lambda_basics() {
    check(&[
        ("ARRAY_TRANSFORM([1,2,NULL],(x,i)->x+i)", "[1, 3, NULL]"),
        ("ARRAY_FILTER([1,2,NULL], x->x is null)", "[NULL]"),
        ("ARRAY_INCLUDES([NULL,1], x->x=2)", "FALSE"),
        (
            "ARRAY_INCLUDES([1,2], x -> IF(x=1,TRUE,ERROR('late')))",
            "TRUE",
        ),
        ("ARRAY_TRANSFORM([NULL], x -> NULL)", "[NULL]"),
        ("ARRAY_FILTER([NULL,2], x -> NULL)", "[]"),
        (
            "ARRAY_TRANSFORM(ARRAY<STRING>[], x -> CAST('bad' AS INT64))",
            "[]",
        ),
        (
            "SAFE.ARRAY_TRANSFORM([1], x -> CAST('bad' AS INT64))",
            "NULL",
        ),
        ("SAFE.ARRAY_FILTER([1], x -> ERROR('bad'))", "NULL"),
        (
            "ARRAY_TRANSFORM([1,2],x->ARRAY_FIRST(ARRAY_TRANSFORM([3],y->x+y)))",
            "[4, 5]",
        ),
        ("ARRAY_TRANSFORM([1,2],x->WITH(y AS x+1, y+y))", "[4, 6]"),
        ("WITH(y AS 1, ARRAY_TRANSFORM([1,2],x -> x+y))", "[2, 3]"),
    ])
    .await;
}

#[test]
fn lambda_diagnostics() {
    for (expr, message) in [
        ("ARRAY_FILTER([],x->TRUE)", "element type"),
        ("ARRAY_TRANSFORM(NULL,x->x)", "element type"),
        ("ARRAY_TRANSFORM([1],(x,X)->1)", "Duplicate"),
        ("ARRAY_INCLUDES([1],(x,i)->TRUE)", "one parameter"),
        ("ARRAY_FILTER([1],()->TRUE)", "one or two"),
        ("ARRAY_TRANSFORM([1],(x,y,z)->x)", "one or two"),
        ("ARRAY_FILTER([1],42)", "lambda"),
        ("ARRAY_TRANSFORM([1],x->[x])", "array of arrays"),
        ("ARRAY_FILTER([1],x->CAST(NULL AS INT64))", "BOOL"),
        ("ARRAY_INCLUDES([1],x->1)", "BOOL"),
        ("ABS(x->x)", "lambda"),
        ("ARRAY_OFFSETS([1],(x,i)->i=0)", "one parameter"),
        ("ARRAY_FIND([1],x->x,NULL)", "BOOL"),
        ("ARRAY_FIND([],x->TRUE)", "element type"),
        ("ARRAY_FIND(NULL,x->TRUE)", "element type"),
        ("ARRAY_OFFSET([1], x->TRUE, 'last')", "find mode"),
        ("ARRAY_OFFSET([1], x->TRUE, 3)", "find mode"),
        ("ARRAY_FIND([1], v->TRUE, +'FIRST')", "unary +"),
        ("ARRAY_FIND([1], v->TRUE, +NULL)", "unary +"),
        ("ARRAY_FIND([1], scoped->TRUE, scoped)", "scoped"),
        (
            "ARRAY_FIND([1], x->TRUE, CAST(NULL AS STRING))",
            "find mode",
        ),
        ("ARRAY_FIND([1], x->TRUE, x)", "find mode"),
        ("ARRAY_FIND([1], x->TRUE, find_mode=>'LAST')", "positional"),
        ("ARRAY_FIND([1], x->TRUE, z->TRUE)", "positional"),
        ("ARRAY_FIND_ALL([1],x->TRUE,'LAST')", "Too many"),
        ("ARRAY_OFFSETS([1],x->TRUE,1)", "Too many"),
        ("SAFE.ARRAY_FILTER([1],x -> missing_name)", "missing_name"),
        ("ARRAY_TRANSFORM([1],v->(FROM t |> SELECT v))", "Subqueries"),
        (
            "ARRAY_TRANSFORM([1],v->ARRAY(FROM t |> SELECT v))",
            "Subqueries",
        ),
        (
            "ARRAY_FILTER([1],v->EXISTS(FROM t |> SELECT v))",
            "Subqueries",
        ),
        (
            "ARRAY_FILTER([1],v->v IN (FROM t |> SELECT x))",
            "Subqueries",
        ),
        ("ARRAY_TRANSFORM([1],v->SUM(x))", "aggregate"),
        ("ARRAY_TRANSFORM([1],v->ROW_NUMBER() OVER ())", "analytic"),
        ("ARRAY_TRANSFORM([1],v->v)+v", "v"),
    ] {
        let errors = pass::errors(&format!("FROM t |> SELECT {expr} AS v1"));
        assert!(
            errors
                .iter()
                .any(|(msg, _)| msg.to_lowercase().contains(&message.to_lowercase())),
            "{expr} {errors:?}"
        );
    }
}

#[tokio::test]
async fn lambda_evaluation_boundaries() {
    use arrow::datatypes::DataType;
    assert_eq!(
        value("ARRAY_TRANSFORM([NULL],x->x)")
            .await
            .unwrap()
            .as_list::<i32>()
            .value_type(),
        DataType::Int64
    );
    assert_eq!(
        value("ARRAY_TRANSFORM(ARRAY<STRING>[],x->ERROR('no'))")
            .await
            .unwrap()
            .as_list::<i32>()
            .value_type(),
        DataType::Int64
    );
    check(&[
        ("ARRAY_TRANSFORM(IF(TRUE,[],[]),x->1)","[]"),
        ("ARRAY_TRANSFORM(ARRAY<INT64>[], x -> CAST(IF(TRUE,'bad',CAST(x AS STRING)) AS INT64))","[]"),
        ("ARRAY_TRANSFORM(ARRAY<INT64>[],x->WITH(s AS 'bad', CAST(s AS INT64)))","[]"),
        ("ARRAY_TRANSFORM([1,2],x->CASE WHEN x=1 THEN x ELSE 2*x END)","[1, 4]"),
        ("ARRAY_FILTER([1,2],x->x IN UNNEST([1,3]))","[1]"),
        ("ARRAY_FILTER([1,2],x->SAFE.ARRAY_INCLUDES([2],y->IF(x=y,TRUE,ERROR('inner'))))","[2]"),
        ("SAFE.ARRAY_FILTER([1,2],x->ARRAY_INCLUDES([2],y->IF(x=y,TRUE,ERROR('outer'))))","NULL"),
        ("ARRAY_INCLUDES([1,2],x->IF(x=1,TRUE,CAST(CONCAT('ba','d') AS INT64)>0))","TRUE"),
        ("SAFE.ARRAY_TRANSFORM([1],x->ARRAY_FIRST(ARRAY<INT64>[]))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([1],x->DIV(1,x-1))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([2],x->ACOS(x))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([-9223372036854775808],x->ABS(x))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([31],d->DATE(2020,2,d))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([31],d->DATETIME(2020,2,d,0,0,0))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([0],s->ARRAY_LENGTH(GENERATE_ARRAY(1,5,s)))","NULL"),
        ("SAFE.ARRAY_TRANSFORM(['9999-01-01'],s->TIMESTAMP(s))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([1],x->ARRAY_FIRST(ARRAY_TRANSFORM([31],d->DATE(2020,2,d))))","NULL"),
        ("SAFE.ARRAY_TRANSFORM(['bad'],x->PARSE_DATE('%F',x))","NULL"),
        ("SAFE.ARRAY_TRANSFORM([STRUCT(CAST(NULL AS STRUCT<x INT64>) AS p)],s -> REPLACE_FIELDS(s,2 AS p.x))","NULL"),
        ("ARRAY_TRANSFORM([1,2],(x,i)->ARRAY_INCLUDES([x],y->i+y>1))","[FALSE, TRUE]"),
        ("ARRAY_FILTER([INTERVAL 1 DAY],x -> x=INTERVAL 24 HOUR) IS NOT NULL","TRUE"),
        ("ARRAY_INCLUDES(CAST(NULL AS ARRAY<INT64>),x->ERROR('skip'))","NULL"),
        ("WITH(r AS RAND(), ARRAY_TRANSFORM([1,2],x->r)=[r,r])","TRUE"),
        ("ARRAY_TRANSFORM([1,2],x->RAND())=ARRAY_TRANSFORM([1,2],x->RAND())","FALSE"),
    ]).await;
    for sql in [
        "SAFE.ARRAY_TRANSFORM(CAST(ERROR('argument') AS ARRAY<INT64>),x->x)",
        "ARRAY_TRANSFORM([1,2],x->IF(x=1,x,ERROR('late')))",
        "ARRAY_FILTER([1,2],x->IF(x=1,TRUE,ERROR('late')))",
    ] {
        let error = value(sql).await.unwrap_err().join(" ");
        assert!(
            error.contains("Execution error:")
                && (error.contains("late") || error.contains("argument")),
            "{sql}: {error}"
        );
    }
}

#[tokio::test]
async fn lambda_captures_and_safe_errors_are_per_parent() {
    let rows=pass::run("FROM t |> ORDER BY x |> SELECT
      ARRAY_TRANSFORM([1,2],(v,i)->v+i+x) AS mapped,
      ARRAY_INCLUDES([1,2],v -> v=x) AS found,
      SAFE.ARRAY_FILTER([1,2],v -> IF(x=2,ERROR('bad'),v=1)) AS kept,
      SAFE.ARRAY_TRANSFORM([1,2],v -> CASE WHEN x=2 THEN CAST('bad' AS INT64) ELSE v+x END) AS guarded,
      SAFE.ARRAY_INCLUDES([1,2],v -> IF(x=2,ERROR('bad'),x=v)) AS hit").await.unwrap();
    let found: Vec<_> = rows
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
        found,
        [
            "[2, 4]/TRUE/[1]/[2, 3]/TRUE",
            "[3, 5]/TRUE/NULL/NULL/NULL",
            "[4, 6]/FALSE/[1]/[4, 5]/FALSE"
        ]
    );
    for sql in ["FROM t |> AGGREGATE ARRAY_TRANSFORM(ARRAY_AGG(x),v->v+x) AS arr GROUP BY x",
        "FROM t |> AGGREGATE SUM(ARRAY_LENGTH(ARRAY_FILTER([x,2], v->v=x))) AS n",
        "CREATE FUNCTION inc(x INT64) AS (x+1); FROM t |> SELECT ARRAY_TRANSFORM([x],x->inc(x)) AS arr",
        "CREATE FUNCTION f(x INT64) AS (ARRAY_TRANSFORM([x],x->x+1)); FROM t |> SELECT f(x) AS arr"]{
        pass::run(sql).await.unwrap_or_else(|e|panic!("{sql}: {e:?}"));
    }
    assert!(
        !pass::errors("FROM t |> AGGREGATE ARRAY_TRANSFORM(ARRAY_AGG(x),v->v+x) AS arr").is_empty()
    );
}

#[tokio::test]
async fn sliced_arrays_ignore_hidden_children() {
    use arrow::{
        array::{ArrayRef, Int64Array, ListArray, RecordBatch},
        buffer::{NullBuffer, OffsetBuffer},
        datatypes::{DataType, Field},
    };
    use datafusion::datasource::MemTable;
    use std::sync::Arc;
    let lists = ListArray::new(
        Arc::new(Field::new("item", DataType::Int64, true)),
        OffsetBuffer::new(vec![0, 1, 3, 4, 4, 6, 7].into()),
        Arc::new(Int64Array::from(vec![
            Some(99),
            Some(1),
            Some(2),
            Some(99),
            None,
            Some(4),
            Some(99),
        ])),
        Some(NullBuffer::from(vec![true, true, false, true, true, true])),
    )
    .slice(1, 4);
    let batch = RecordBatch::try_from_iter([
        ("a", Arc::new(lists) as ArrayRef),
        (
            "n",
            Arc::new(Int64Array::from(vec![1, 2, 3, 4])) as ArrayRef,
        ),
    ])
    .unwrap();
    let table = MemTable::try_new(batch.schema(), vec![vec![batch.clone(), batch]]).unwrap();
    let catalog = pass::catalog().with_table(&["host"], Arc::new(table));
    let rows = pass::run_in(
        &pass::session(),
        &catalog,
        "FROM host |> SELECT
        ARRAY_TRANSFORM(a,(x,i)->IF(x=99,ERROR('hidden'),x+i+n)) AS val,
        ARRAY_FILTER(a,x->x IS NULL OR x=n) AS kept,
        ARRAY_INCLUDES(a,x -> x=n) AS hit,
        SAFE.ARRAY_FILTER(a,x->x IS NULL OR x=n) AS safe_kept,
        ARRAY_FIND(a,x->IF(x=99,ERROR('hidden'),TRUE),'LAST') AS found,
        SAFE.ARRAY_OFFSET(a,x->TRUE,2) AS pos,
        ARRAY_OFFSETS(a,x->x IS NULL OR x=n) AS positions,
        ARRAY_SORT(a) AS natural_order,
        ARRAY_SORT(a AS e ORDER BY IF(e=99,ERROR('hidden'),e) DESC) AS by_key",
    )
    .await
    .unwrap();
    let found: Vec<_> = rows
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
        found,
        [
            "[2, 4]/[1]/TRUE/[1]/2/1/[0]/[1, 2]/[2, 1]",
            "NULL/NULL/NULL/NULL/NULL/NULL/NULL/NULL/NULL",
            "[]/[]/FALSE/[]/NULL/NULL/[]/[]/[]",
            "[NULL, 9]/[NULL, 4]/TRUE/[NULL, 4]/4/1/[0, 1]/[NULL, 4]/[4, NULL]"
        ]
        .repeat(2)
    );
}

#[tokio::test]
async fn bucket_requires_compatible_units_even_for_nulls() {
    let e = value("SAFE.RANGE_BUCKET(CAST(NULL AS INTERVAL),[INTERVAL 1 MONTH])")
        .await
        .unwrap_err();
    assert!(e[0].contains("calendar months"), "{e:?}");
}

#[tokio::test]
async fn predicate_search() {
    check(&[
        ("ARRAY_FIND([NULL,1], x -> TRUE)", "NULL"),
        ("ARRAY_OFFSET([NULL,1], x -> TRUE, +1)", "0"),
        ("ARRAY_FIND([NULL,1], x -> TRUE, 2)", "1"),
        ("ARRAY_FIND([1,2], x -> x>2)", "NULL"),
        ("ARRAY_FIND([1,2], x -> NULL)", "NULL"),
        (
            "ARRAY_FIND_ALL([1,NULL,1,NULL], x -> x IS NULL)",
            "[NULL, NULL]",
        ),
        ("ARRAY_OFFSETS([1,NULL], NULL)", "NULL"),
        ("ARRAY_OFFSETS([1,NULL], x -> x IS NULL)", "[1]"),
        ("ARRAY_OFFSETS([NULL], x -> TRUE)", "[0]"),
        ("ARRAY_OFFSETS([1,2], x -> NULL)", "[]"),
        (
            "ARRAY_OFFSETS(ARRAY<INT64>[], x -> CAST('bad' AS INT64)=0)",
            "[]",
        ),
        (
            "ARRAY_FIND_ALL(CAST(NULL AS ARRAY<INT64>), x -> ERROR('skip'))",
            "NULL",
        ),
        ("ARRAY_FIND([1], x -> CAST('bad' AS INT64)=0, NULL)", "NULL"),
        ("ARRAY_OFFSET([1], x -> ERROR('skip'), NULL)", "NULL"),
        ("ARRAY_FIND([STRUCT(1 AS a,[2] AS b)],s->s.a=1).b", "[2]"),
        (
            "ARRAY_OFFSETS([INTERVAL 1 MONTH,INTERVAL 30 DAY],x->x IS NOT NULL)",
            "[0, 1]",
        ),
        (
            "ARRAY_TRANSFORM([1,3], n->ARRAY_FIND([1,2], x->x>=n,'LAST'))",
            "[2, NULL]",
        ),
        (
            "SAFE.ARRAY_FIND(['1','bad'], x->CAST(x AS INT64)=1)",
            "NULL",
        ),
        (
            "SAFE.ARRAY_OFFSET([1,2],x->IF(x=2,TRUE,ERROR('early')),'LAST')",
            "NULL",
        ),
        (
            "ARRAY_FILTER([1,2], x->SAFE.ARRAY_FIND([x],y->IF(y=2,ERROR('bad'),TRUE)) IS NULL)",
            "[2]",
        ),
    ])
    .await;
    for (expr, error) in [
        ("ARRAY_FIND([1,2], x->IF(x=1,TRUE,ERROR('late')))", "late"),
        (
            "ARRAY_OFFSET([1,2], x->IF(x=2,TRUE,ERROR('early')),'LAST')",
            "early",
        ),
        (
            "SAFE.ARRAY_FIND(CAST(ERROR('input') AS ARRAY<INT64>), x->TRUE,NULL)",
            "input",
        ),
        (
            "ARRAY_FIND([INTERVAL 1 MONTH], x->x=INTERVAL 30 DAY)",
            "calendar months",
        ),
    ] {
        let errors = value(expr).await.unwrap_err();
        assert!(
            errors.iter().any(|m| m.contains(error)),
            "{expr}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn predicate_search_isolates_failed_rows() {
    let rows = pass::run(
        "FROM t |> ORDER BY x |> SELECT
        ARRAY_FIND([1,2,3], v -> v<=x, ('LAST')) AS found,
        ARRAY_OFFSET([1,2], v -> v>=x) AS pos,
        SAFE.ARRAY_FIND([1,2],v -> IF(x=v,ERROR('bad'),TRUE)) AS hit,
        SAFE.ARRAY_OFFSETS([1,2],v -> IF(x=v,ERROR('bad'),TRUE)) AS positions",
    )
    .await
    .unwrap();
    let found: Vec<_> = rows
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
    assert_eq!(found, ["1/0/NULL/NULL", "2/1/NULL/NULL", "3/NULL/1/[0, 1]"]);
}

#[tokio::test]
async fn missed_searches_keep_nullable_result_fields() {
    use arrow::datatypes::DataType;
    let rows = pass::run(
        "FROM one_row |> SELECT
        ARRAY_FIND(ARRAY<STRING>[], x -> TRUE) AS empty_match,
        ARRAY_FIND(['a'], x -> TRUE, NULL) AS no_mode,
        ARRAY_OFFSET(['a'], x -> FALSE) AS pos",
    )
    .await
    .unwrap();
    let row = &rows[0];
    for (i, field) in row.schema().fields().iter().enumerate() {
        assert!(field.is_nullable() && row.column(i).is_null(0), "{field:?}");
    }
    assert_eq!(row.column(0).data_type(), row.column(1).data_type());
    assert!(matches!(
        row.column(0).data_type(),
        DataType::Utf8View | DataType::Utf8
    ));
    assert_eq!(row.column(2).data_type(), &DataType::Int64);
}

#[tokio::test]
async fn zip() {
    check(&[
        ("ARRAY_ZIP([1], [2] AS y)[OFFSET(0)].y", "2"),
        ("ARRAY_ZIP([1], [2], [3])[OFFSET(0)]._field_3", "3"),
        ("ARRAY_ZIP([NULL],[NULL])[OFFSET(0)] IS NULL", "FALSE"),
        ("ARRAY_ZIP([],[])", "[]"),
        ("ARRAY_ZIP(NULL, [2])", "NULL"),
        ("ARRAY_ZIP([1],[2],[3],[4],(w,x,y,z)->w+x+y+z)", "[10]"),
        ("ARRAY_ZIP([1],[2],[3],(x,y,z)->z)", "[3]"),
        (
            "ARRAY_ZIP([1,2],[3],mode=>'PAD', transformation=>(a,b)->a+COALESCE(b,0))",
            "[4, 2]",
        ),
        (
            "ARRAY_ZIP([1],[3,4],(x,y)->IF(y=4,ERROR('unused'),x+y),mode=>2)",
            "[4]",
        ),
        ("ARRAY_ZIP([NULL],[2],(x,y)->x)", "[NULL]"),
        ("ARRAY_ZIP([1],[2],(x,y)->NULL)", "[NULL]"),
        ("ARRAY_ZIP(ARRAY<INT64>[],[1],(x,y)->y,mode=>1)", "[1]"),
        ("ARRAY_ZIP([1],[2,3],(x,y)->ERROR('no'),mode=>NULL)", "NULL"),
        ("SAFE.ARRAY_ZIP([1],[2,3])", "NULL"),
        (
            "SAFE.ARRAY_ZIP([1],[2],(x,y)->CAST('bad' AS INT64))",
            "NULL",
        ),
        ("ARRAY_ZIP([1],[2],(x,y)->ARRAY_FIND([x,y],v->v>x))", "[2]"),
        (
            "SAFE.ARRAY_FILTER([1],v->ARRAY_LENGTH(ARRAY_ZIP([v],[1,2]))>0)",
            "NULL",
        ),
    ])
    .await;
    for sql in [
        "ARRAY_ZIP([1],[2,3])",
        "ARRAY_ZIP([1],[2],mode=>'pad')",
        "ARRAY_ZIP([1],[2],(x,y,i)->i)",
        "ARRAY_ZIP([1] AS x,[2],(x,y)->x)",
        "ARRAY_ZIP([1],[2],(x,y)->[x])",
        "ARRAY_ZIP([],[2],(x,y)->y)",
        "ARRAY_TRANSFORM([1],transformation=>x->x)",
        "SAFE.ARRAY_ZIP([CAST('bad' AS INT64)],[2])",
        "ARRAY_ZIP([1],[2],mode=>'PAD',(x,y)->x)",
    ] {
        assert!(value(sql).await.is_err(), "{sql}");
    }
    let a = value("ARRAY_ZIP([1] AS id,['a'] AS ID)").await.unwrap();
    let field = a.as_list::<i32>().values().as_struct();
    assert_eq!(field.column_names(), ["id", "ID"]);
    assert!(field.fields().iter().all(|f| f.is_nullable()));
}

#[tokio::test]
async fn grouping_array_elements() {
    check(&[
        ("ARRAY_DISTINCT([3,NULL,1,3,NULL])", "[3, NULL, 1]"),
        ("ARRAY_DISTINCT([])", "[]"),
        ("ARRAY_DISTINCT(NULL)", "NULL"),
        ("ARRAY_IS_DISTINCT(NULL)", "NULL"),
        ("ARRAY_IS_DISTINCT([])", "TRUE"),
        ("ARRAY_IS_DISTINCT([NULL])", "TRUE"),
        ("SAFE.ARRAY_IS_DISTINCT([NULL,NULL])", "FALSE"),
        ("ARRAY_IS_DISTINCT(['a','A'])", "TRUE"),
        (
            "ARRAY_IS_DISTINCT([STRUCT(CAST('NaN' AS FLOAT64)),STRUCT(CAST('NaN' AS FLOAT64))])",
            "FALSE",
        ),
        ("ARRAY_IS_DISTINCT([STRUCT(-0.0),STRUCT(0.0)])", "FALSE"),
        (
            "ARRAY_LENGTH(ARRAY_DISTINCT([STRUCT([1,NULL] AS x),STRUCT([1,NULL]),STRUCT([NULL,1])]))",
            "2",
        ),
        ("ARRAY_IS_DISTINCT([NULL,STRUCT(NULL AS a)])", "TRUE"),
        ("ARRAY_IS_DISTINCT([STRUCT(NULL AS a),STRUCT(NULL AS a)])", "FALSE"),
        ("ARRAY_IS_DISTINCT([INTERVAL 1 YEAR,INTERVAL 12 MONTH])", "FALSE"),
        ("ARRAY_IS_DISTINCT(GENERATE_ARRAY(1,20000))", "TRUE"),
        (
            "ARRAY_LENGTH(ARRAY_DISTINCT(ARRAY_TRANSFORM(GENERATE_ARRAY(1,20000), x -> 1)))",
            "1",
        ),
    ])
    .await;
    for f in ["ARRAY_DISTINCT", "ARRAY_IS_DISTINCT"] {
        for input in [
            "1",
            "[1],x->x",
            "[INTERVAL 1 MONTH, INTERVAL 1 DAY]",
            "[STRUCT(INTERVAL 0 MONTH),STRUCT(INTERVAL 0 DAY)]",
            "[CAST('bad' AS INT64)]",
        ] {
            let sql = format!("SAFE.{f}({input})");
            assert!(value(&sql).await.is_err(), "{sql}");
        }
    }
    let rows = pass::run(
        "FROM t
         |> EXTEND [x,NULL,x,1,NULL] AS xs
         |> EXTEND ARRAY_DISTINCT(xs) AS ys
         |> SELECT ARRAY_IS_DISTINCT(ys)
               AND ARRAY_LENGTH(ys)=IF(x=1,2,3)
               AND ARRAY_LENGTH(ARRAY_DISTINCT(ys))=ARRAY_LENGTH(ys) AS ok",
    )
    .await
    .unwrap();
    for batch in rows {
        assert!(batch.column(0).as_boolean().iter().all(|v| v == Some(true)));
    }
}

#[tokio::test]
async fn concatenation_counts_arrays_before_flattening() {
    const SOURCE:&str="FROM UNNEST([0,1,2,3,4]) AS i |> EXTEND CASE i WHEN 0 THEN CAST(NULL AS ARRAY<INT64>) WHEN 1 THEN [] WHEN 4 THEN [2,NULL] ELSE [i,NULL] END AS a";
    for (expr, expected) in [
        ("a ORDER BY i", "[2, NULL, 3, NULL, 2, NULL]"),
        ("a ORDER BY i LIMIT 0", "NULL"),
        ("a ORDER BY i LIMIT 1", "[]"),
        ("a ORDER BY i LIMIT 2", "[2, NULL]"),
        ("a ORDER BY i DESC LIMIT 2", "[2, NULL, 3, NULL]"),
        ("a WHERE i>=2 ORDER BY i DESC LIMIT 1", "[2, NULL]"),
        ("a WHERE FALSE", "NULL"),
        ("a HAVING MIN i", "NULL"),
        (
            "a HAVING MAX IF(i>1,1,0) ORDER BY i LIMIT 2",
            "[2, NULL, 3, NULL]",
        ),
        ("a WHERE i>0 HAVING MIN i", "[]"),
        ("CAST(NULL AS ARRAY<INT64>)", "NULL"),
        ("[]", "[]"),
        ("[NULL] LIMIT 2", "[NULL, NULL]"),
        ("DISTINCT [1,1] LIMIT 2", "[1, 1]"),
        ("DISTINCT a ORDER BY a DESC", "[3, NULL, 2, NULL]"),
    ] {
        let sql = format!("{SOURCE} |> AGGREGATE ARRAY_CONCAT_AGG({expr}) AS v");
        let b = pass::run(&sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        assert_eq!(literal(b[0].column(0), 0), expected, "{sql}");
    }
    for (arg, over, expected) in [
        ("NULL", "", "array"),
        ("i", "", "ARRAY_CONCAT_AGG"),
        ("a IGNORE NULLS", "", "NULLS"),
        ("a RESPECT NULLS", "", "NULLS"),
        ("DISTINCT a ORDER BY i", "", "order"),
        ("a LIMIT -1", "", "non-negative"),
        ("a LIMIT NULL", "", "LIMIT"),
        ("a HAVING MAX i", "OVER ()", "HAVING"),
        ("a LIMIT 1", "OVER ()", "LIMIT"),
        ("a ORDER BY i", "OVER ()", "ORDER BY"),
        ("DISTINCT a", "OVER (ORDER BY i)", "ORDER BY"),
        (
            "DISTINCT a",
            "OVER (ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)",
            "framing",
        ),
        (
            "DISTINCT [IF(i=0,INTERVAL 1 MONTH,INTERVAL 30 DAY)]",
            "",
            "calendar months",
        ),
        (
            "IF(i=1,CAST(ERROR('bad') AS ARRAY<INT64>),a) ORDER BY i DESC LIMIT 1",
            "",
            "bad",
        ),
    ] {
        let op = if over.is_empty() {
            "AGGREGATE"
        } else {
            "SELECT"
        };
        let sql = format!("{SOURCE} |> {op} ARRAY_CONCAT_AGG({arg}) {over} AS v");
        let errors = pass::run(&sql).await.unwrap_err();
        assert!(
            errors.iter().any(|e| e.contains(expected)),
            "{sql} {errors:?}"
        );
    }
    for (sql, want) in [
        (
            "FROM UNNEST(ARRAY<INT64>[]) AS i
             |> AGGREGATE ARRAY_CONCAT_AGG([i]) AS v",
            "NULL",
        ),
        (
            "FROM UNNEST([3,1,2,3]) AS i
             |> EXTEND [i] AS a
             |> AGGREGATE ARRAY_CONCAT_AGG(DISTINCT a ORDER BY a DESC LIMIT 2) AS v",
            "[3, 2]",
        ),
        (
            "FROM UNNEST([3,1,2]) AS i
             |> MATCH_RECOGNIZE(ORDER BY i
                MEASURES ARRAY_CONCAT_AGG([i]) AS v
                PATTERN (a+) DEFINE a AS TRUE)",
            "[1, 2, 3]",
        ),
        (
            "FROM UNNEST([1]) AS i
             |> AGGREGATE ARRAY_LENGTH(ARRAY_CONCAT_AGG([INTERVAL 1 MONTH, INTERVAL 1 DAY])) AS v",
            "2",
        ),
        (
            "FROM UNNEST([1,2,3]) AS i
             |> AGGREGATE ARRAY_LENGTH(ARRAY_CONCAT_AGG(DISTINCT [IF(i=1,-0.0,0.0)])) AS v",
            "1",
        ),
    ] {
        let result = pass::run(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql} {e:?}"));
        assert_eq!(literal(result[0].column(0), 0), want, "{sql}");
    }
}

#[test]
fn distinct_concat_rejects_inherited_frames() {
    for sql in [
        "FROM t |> EXTEND ARRAY_CONCAT_AGG(DISTINCT [x]) OVER w AS a
         WINDOW w AS (ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)",
        "CREATE FUNCTION f(x INT64) OVER w AS (
            ARRAY_CONCAT_AGG(DISTINCT [x]) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)
         );
         FROM t |> SELECT f(x) OVER () AS vals",
    ] {
        let errors = pass::errors(sql);
        assert!(
            errors.iter().any(|(e, _)| e.contains("framing")),
            "{errors:?}"
        );
    }
}

#[tokio::test]
async fn concatenation_orders_array_keys_and_pivots() {
    let sql = "FROM UNNEST([1,2,3]) AS i
        |> SELECT i, MOD(i,2) AS g
        |> PIVOT(ARRAY_CONCAT_AGG([i] ORDER BY i) FOR g IN (0 AS evens,1 AS odds,2 AS absent))";
    let result = pass::run(sql).await.unwrap();
    for (index, want) in ["[2]", "[1, 3]", "NULL"].into_iter().enumerate() {
        assert_eq!(literal(result[0].column(index), 0), want);
    }
    let sql = "FROM UNNEST([1,2,3]) AS i
        |> EXTEND [IF(i=1,NULL,i)] AS a,
            [IF(i=2,CAST('NaN' AS FLOAT64), CAST(i AS FLOAT64))] AS b,
            [IF(i=1,0.0,-0.0),CAST(i AS FLOAT64)] AS c
        |> AGGREGATE ARRAY_CONCAT_AGG(DISTINCT a ORDER BY a) AS sorted,
            ARRAY_CONCAT_AGG(b ORDER BY b) AS floats,
            ARRAY_CONCAT_AGG(c ORDER BY c) AS ties";
    let result = pass::run(sql).await.unwrap();
    let batch = &result[0];
    assert_eq!(literal(batch.column(0), 0), "[NULL, 2, 3]");
    let numbers = batch.column(1).as_list::<i32>().value(0);
    assert!(numbers.as_primitive::<Float64Type>().value(0).is_nan());
    let pairs = batch.column(2).as_list::<i32>().value(0);
    assert_eq!(
        pairs.as_primitive::<Float64Type>().values().as_ref(),
        &[0., 1., 0., 2., 0., 3.]
    );
}

#[tokio::test]
async fn reduce_initial_state_and_original_offsets() {
    check(&[
        ("ARRAY_REDUCE([2,3,4],(s,x)->s*10+x)", "234"),
        ("ARRAY_REDUCE([2,3,4],1,(s,x,i)->10*s+x+i,s->CAST(s AS STRING))","'1246'"),
        ("ARRAY_REDUCE([NULL,4,NULL,8],(a,x,i)->100*a+10*x+i,ignore_nulls=>TRUE)","483"),
        ("ARRAY_REDUCE([NULL,4,NULL,8],0,(a,x,i)->10*a+i,ignore_nulls=>TRUE)","13"),
        ("ARRAY_REDUCE([NULL,3],(a,x)->IFNULL(a,10)+x)","13"),
        ("ARRAY_REDUCE([NULL,NULL],0,(s,x)->s+1)","2"),
        ("ARRAY_REDUCE([1,2,3],0,(s,x)->IF(x=2,NULL,IFNULL(s,10)+x),ignore_nulls=>TRUE)","13"),
        ("ARRAY_REDUCE([1],CAST(NULL AS INT64),(s,x)->IFNULL(s,10)+x,ignore_nulls=>TRUE)","11"),
        ("ARRAY_REDUCE(ARRAY<INT64>[NULL],(s,x)->ERROR('skip'),s->IFNULL(s,99))","99"),
        ("ARRAY_REDUCE(ARRAY<INT64>[NULL],(s,x)->s+x,s->99,ignore_nulls=>TRUE)","NULL"),
        ("ARRAY_REDUCE(ARRAY<INT64>[NULL],1,(s,x)->s+x,s->99,IgNoRe_NuLlS=>TRUE)","99"),
        ("ARRAY_REDUCE(ARRAY<INT64>[],CAST(NULL AS INT64),(s,x)->s+x,s->IFNULL(s,99))","99"),
        ("ARRAY_REDUCE(ARRAY<INT64>[],5,(s,x)->DIV(1,0),s->s*10)","50"),
        ("ARRAY_REDUCE(ARRAY<INT64>[],(s,x)->DIV(1,0),s->CAST('bad' AS INT64))","NULL"),
        ("ARRAY_REDUCE([5],(s,x)->CAST('bad' AS INT64),s->s*10)","50"),
        ("ARRAY_REDUCE(CAST(NULL AS ARRAY<INT64>),5,(s,x)->DIV(1,0),s->DIV(1,0))","NULL"),
        ("ARRAY_REDUCE([1],0,(s,x)->DIV(1,0),s->DIV(1,0),ignore_nulls=>NULL)","NULL"),
        ("ARRAY_REDUCE([1,2],0,(s,x)->ARRAY_REDUCE([3,4],s,(b,y)->b+x*y))","21"),
        ("ARRAY_REDUCE(ARRAY<INT64>[],1,(s,x)->ARRAY_REDUCE([x],CAST('bad' AS INT64),(a,y)->a+y))","1"),
        ("ARRAY_REDUCE([TRUE,FALSE],TRUE,(s,x)->s AND x)","FALSE"),
        ("ARRAY_REDUCE(['a','b','c'],(s,x)->CONCAT(x,s))","'cba'"),
        ("ARRAY_REDUCE([b'a',b'b'],(s,x)->CONCAT(x,s))=b'ba'","TRUE"),
        ("ARRAY_REDUCE([1],DATE '2020-01-01',(s,x)->'2020-01-02')=DATE '2020-01-02'","TRUE"),
        ("ARRAY_REDUCE([1,2],NUMERIC '0',(s,x)->s+x)=NUMERIC '3'","TRUE"),
    ]).await;
}

#[tokio::test]
async fn reduce_state_and_finisher_types() {
    use arrow::datatypes::DataType;
    for (expr, ty) in [
        ("ARRAY_REDUCE([1,2],0.0,(s,x)->x)", DataType::Float64),
        ("ARRAY_REDUCE([1.0,2.0],(s,x)->1)", DataType::Float64),
        ("ARRAY_REDUCE([1,2],(s,x)->x,s->NULL)", DataType::Int64),
    ] {
        assert_eq!(value(expr).await.unwrap().data_type(), &ty);
    }
    check(&[
        ("ARRAY_REDUCE([2,3],ARRAY<INT64>[],(s,x)->ARRAY_CONCAT(s,[x,x*10]))","[2, 20, 3, 30]"),
        ("ARRAY_REDUCE([1],ARRAY<STRING>[],(s,x)->[])","[]"),
        ("ARRAY_REDUCE([1,2],(s,x)->s+x,s->[s,s+1])","[3, 4]"),
        ("ARRAY_REDUCE([1,2],(s,x)->s+x,s->[])","[]"),
        ("ARRAY_REDUCE([1,2],STRUCT(0 AS n),(s,x)->STRUCT(s.n+x AS m),s->s.n)","3"),
        ("ARRAY_REDUCE([1,2],STRUCT(0.0 AS n),(s,x)->STRUCT(x AS n),s->s.n=2.0)","TRUE"),
        ("ARRAY_REDUCE([1],[STRUCT(0 AS n)],(s,x)->[STRUCT(x AS m)],s->s[OFFSET(0)].n)","1"),
        ("ARRAY_REDUCE([1],STRUCT(DATE '2001-01-01' AS n),(s,x)->STRUCT('2020-01-01' AS m),s->s.n=DATE '2020-01-01')","TRUE"),
        ("ARRAY_REDUCE([1],ARRAY<STRUCT<d INTERVAL>>[],(s,x)->[STRUCT(INTERVAL 1 DAY AS d)],s->ARRAY_LENGTH(s))","1"),
        ("ARRAY_REDUCE([1],BIGNUMERIC '0',(s,x)->0.1)=BIGNUMERIC '0.1'","TRUE"),
        ("ARRAY_REDUCE([1],TIME '10:00:00',(s,x)->'11:00:00')=TIME '11:00:00'","TRUE"),
        ("ARRAY_REDUCE([1],DATETIME '2020-01-01 10:00:00',(s,x)->'2020-01-02 10:00:00')=DATETIME '2020-01-02 10:00:00'","TRUE"),
        ("ARRAY_REDUCE([1],TIMESTAMP '2020-01-01 10:00:00',(s,x)->'2020-01-02 10:00:00')=TIMESTAMP '2020-01-02 10:00:00'","TRUE"),
        ("ARRAY_REDUCE([1],STRUCT(1 AS n),(s,x)->NULL) IS NULL","TRUE"),
        ("ARRAY_REDUCE([1],STRUCT(1 AS n),(s,x)->STRUCT(CAST(NULL AS INT64) AS n),s->s.n IS NULL)","TRUE"),
        ("ARRAY_REDUCE([STRUCT(1 AS n),STRUCT(2 AS n)],(s,x)->REPLACE_FIELDS(s,s.n+x.n AS n),s->s.n)","3"),
    ]).await;
    for sql in [
        "CREATE FUNCTION ARRAY_REDUCE(v INT64) AS (v+1); FROM t |> SELECT ARRAY_REDUCE(x) AS folded",
        "CREATE FUNCTION step(s INT64,x INT64) AS (s+x); FROM t |> SELECT ARRAY_REDUCE([1,2],0,(s,v)->step(s,v),s->step(s,x)) AS folded",
        "CREATE FUNCTION total(a ARRAY<INT64>) AS (ARRAY_REDUCE(a,0,(s,v)->s+v)); FROM t |> SELECT total([x,2]) AS folded",
        "FROM t |> AGGREGATE ARRAY_REDUCE(ARRAY_AGG(x ORDER BY x),0,(s,v)->10*s+v) AS folded"
    ] { pass::run(sql).await.unwrap(); }
}

#[tokio::test]
async fn reduce_safe_stops_only_the_failing_parent() {
    check(&[
        (
            "SAFE.ARRAY_REDUCE([1],-9223372036854775808,(s,x)->-s)",
            "NULL",
        ),
        (
            "SAFE.ARRAY_REDUCE([1],9223372036854775807,(s,x)->s+x)",
            "NULL",
        ),
        (
            "SAFE.ARRAY_REDUCE([1],(s,x)->x,s->9223372036854775807+s)",
            "NULL",
        ),
        (
            "SAFE.ARRAY_REDUCE([0],0,(s,x)->s+ARRAY_REDUCE([x],1,(a,y)->DIV(a,y)),s->IFNULL(s,99))",
            "NULL",
        ),
        (
            "SAFE.ARRAY_REDUCE([1],0,(s,x)->SAFE.DIV(10,x-1),s->IFNULL(s,99))",
            "99",
        ),
        (
            "SAFE.ARRAY_REDUCE([1],0,(s,x)->CAST('bad' AS INT64))",
            "NULL",
        ),
        (
            "SAFE.ARRAY_REDUCE([1],(s,x)->x,s->CAST('bad' AS INT64))",
            "NULL",
        ),
        (
            "ARRAY_REDUCE([2,0],0,(s,x)->s+IFNULL(SAFE.ARRAY_REDUCE([x],4,(a,y)->DIV(a,y)),0))",
            "2",
        ),
    ])
    .await;
    for expr in [
        "ARRAY_REDUCE([1,-1],9223372036854775807,(s,x)->s+x)",
        "ARRAY_REDUCE([1,0,2],10,(s,x)->DIV(s,x))",
        "ARRAY_REDUCE([1],(s,x)->x,s->DIV(s,0))",
        "SAFE.ARRAY_REDUCE([1,DIV(1,0)],0,(s,x)->s+x)",
        "SAFE.ARRAY_REDUCE(CAST(NULL AS ARRAY<INT64>),DIV(1,0),(s,x)->s+x)",
        "SAFE.ARRAY_REDUCE([1],0,(s,x)->s+x,ignore_nulls=>DIV(1,0)>0)",
    ] {
        assert!(value(expr).await.is_err(), "{expr}");
    }
    let batches=pass::run("FROM t |> ORDER BY x |> SELECT
      SAFE.ARRAY_REDUCE([1,2],0,(s,v)->IF(x=v,ERROR('bad'),s+v),s->IFNULL(s,99)) AS a,
      SAFE.ARRAY_REDUCE([1,2],(s,v)->s+v,s->DIV(10,s-x)) AS b,
      ARRAY_REDUCE([1,NULL,2],x,(s,v)->s+v+x,s->s*x,ignore_nulls=>CASE x WHEN 1 THEN TRUE WHEN 2 THEN NULL ELSE FALSE END) AS c,
      ARRAY_REDUCE([2,3],x,(x,y)->x+y,s->s+x) AS d").await.unwrap();
    let mut rows = vec![];
    for b in batches {
        for i in 0..b.num_rows() {
            rows.push(
                b.columns()
                    .iter()
                    .map(|a| literal(a, i))
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
    }
    assert_eq!(rows, ["NULL/5/6/7", "NULL/10/NULL/9", "3/NULL/NULL/11"]);
}

#[test]
fn reduce_errors_point_to_the_argument() {
    for (expr, reason, span) in [
        (
            "ARRAY_REDUCE([INTERVAL 1 DAY],INTERVAL 1 MONTH,(s,x)->s+x)",
            "calendar months",
            "s+x",
        ),
        (
            "ARRAY_REDUCE([1],STRUCT(ARRAY<STRING>[] AS xs),(s,x)->STRUCT([] AS xs))",
            "state type",
            "STRUCT([] AS xs)",
        ),
        (
            "SAFE.ARRAY_REDUCE(ARRAY<INT64>[],DATE '2020-01-01',(a,x)->'bad')",
            "Invalid DATE literal",
            "'bad'",
        ),
        (
            "ARRAY_REDUCE([1],0,(s,x)->SUM(x))",
            "not allowed in an array lambda",
            "SUM(x)",
        ),
        (
            "ARRAY_REDUCE([1],(s,x)->s,s->ROW_NUMBER() OVER ())",
            "not allowed in an array lambda",
            "ROW_NUMBER() OVER ()",
        ),
        (
            "ARRAY_REDUCE([1.5],0,(s,v)->s+v)",
            "initial value sets the state type to INT64",
            "s+v",
        ),
        (
            "ARRAY_REDUCE([1],(s,v)->'a')",
            "array element sets the state type",
            "'a'",
        ),
        (
            "ARRAY_REDUCE([1],NULL,(s,v)->v)",
            "typed initial value",
            "NULL",
        ),
        ("ARRAY_REDUCE([1],[],(s,v)->v)", "typed initial value", "[]"),
        ("ARRAY_REDUCE([],0,(s,v)->v)", "element type", "[]"),
        ("ARRAY_REDUCE([1],0,v->v)", "(state, element", "v"),
        (
            "ARRAY_REDUCE([1],0,(s,v)->s+v,(a,b)->a)",
            "finisher",
            "(a,b)",
        ),
        (
            "ARRAY_REDUCE([1],(s,v)->v,s->s+v)",
            "Unrecognized name",
            "v",
        ),
        ("ARRAY_REDUCE([1],(s,S)->s)", "Duplicate", "S"),
        (
            "ARRAY_REDUCE([1],0,(s,v)->s+v,TRUE)",
            "ignore_nulls",
            "TRUE",
        ),
        (
            "ARRAY_REDUCE([1],(s,v)->v,ignore_nulls=>1)",
            "BOOL",
            "ignore_nulls=>1",
        ),
        (
            "ARRAY_REDUCE([1],(s,v)->v,ignore_nulls=>TRUE,ignore_nulls=>FALSE)",
            "Duplicate",
            "ignore_nulls",
        ),
        (
            "ARRAY_REDUCE([1],reducer=>(s,v)->v)",
            "positionally",
            "reducer",
        ),
        (
            "ARRAY_REDUCE([1],(s,v)->v,finisher=>s->s)",
            "positionally",
            "finisher",
        ),
        (
            "ARRAY_REDUCE([1],[STRUCT(0.1 AS a)],(s,v)->[STRUCT(v AS a)])",
            "state type",
            "[STRUCT(v AS a)]",
        ),
        (
            "ARRAY_REDUCE([1],ARRAY<FLOAT64>[],(s,v)->[v])",
            "state type",
            "[v]",
        ),
        (
            "ARRAY_REDUCE([1],(s,v)->(FROM t |> SELECT x))",
            "Subqueries",
            "(FROM t |> SELECT x)",
        ),
        (
            "ARRAY_REDUCE([1],(s,v)->v,s->(FROM t |> SELECT x))",
            "Subqueries",
            "(FROM t |> SELECT x)",
        ),
    ] {
        let errors = pass::errors(&format!("FROM t |> SELECT {expr} AS v1"));
        assert!(
            errors.iter().any(|(m, r)| m.contains(reason) && r == span),
            "{expr}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn reduce_reassembles_variable_width_results_in_input_order() {
    let batches = pass::run("FROM UNNEST([1,2,3]) AS x |> ORDER BY x
        |> SELECT SAFE.ARRAY_REDUCE([x],0,(s,v)->DIV(1,v-2),s->IF(s<0,'a long string from row one','a different long string')) AS label,
        SAFE.ARRAY_REDUCE([x],0,(s,v)->DIV(1,v-2),s->[s,x]) AS values_out,
        SAFE.ARRAY_REDUCE([x],0,(s,v)->DIV(1,v-2),s->STRUCT(s AS n,b'data' AS payload)) AS record_out").await.unwrap();
    let batch = &batches[0];
    assert_eq!(batch.num_rows(), 3);
    assert_eq!(literal(batch.column(0), 0), "'a long string from row one'");
    assert_eq!(literal(batch.column(0), 2), "'a different long string'");
    assert_eq!(literal(batch.column(1), 0), "[-1, 1]");
    assert_eq!(literal(batch.column(1), 2), "[1, 3]");
    for col in batch.columns() {
        assert_eq!(col.null_count(), 1);
        assert!(col.is_null(1));
    }
}

#[tokio::test]
async fn chained_calls() {
    check(&[
        ("' ab '.TRIM().UPPER()", "'AB'"),
        (
            "[1,2,3].ARRAY_FILTER(x -> x > 1).ARRAY_TRANSFORM(x -> x*10).ARRAY_SUM()",
            "50",
        ),
        (
            "[1,2].ARRAY_ZIP([3,4], (x,y) -> x+y, mode=>'STRICT')",
            "[4, 6]",
        ),
        ("[1,2].ARRAY_REDUCE(0,(s,x) -> s+x,ignore_nulls=>TRUE)", "3"),
        ("(0).(SAFE.DIV)(0)", "NULL"),
        ("STRUCT(-4 AS x).x.ABS()", "4"),
        ("(TRUE).IF(5,DIV(1,0))", "5"),
        ("STRUCT(-2 AS safe).safe.ABS()", "2"),
    ])
    .await;
    for (clause, expected) in [
        ("AGGREGATE (n).ARRAY_AGG(ORDER BY n DESC LIMIT 2)", "[3, 2]"),
        ("AGGREGATE (n).ANY_VALUE(HAVING MAX n)", "3"),
        ("AGGREGATE (n).COUNT(DISTINCT)", "3"),
        ("AGGREGATE (n).SUM(WHERE n > 1).ABS()", "5"),
        ("SELECT (n).SUM() OVER ().ABS()", "6"),
        ("SELECT n.(ABS)()", "1"),
    ] {
        let b = pass::run(&format!("FROM UNNEST([1,2,3]) AS n |> {clause} AS v"))
            .await
            .unwrap();
        assert_eq!(literal(b[0].column(0), 0), expected, "{clause}");
    }
    let b = pass::run(
        "CREATE FUNCTION f(v INT64, k INT64) AS (v+k); FROM one_row |> SELECT (2).f(4).ABS() AS v",
    )
    .await
    .unwrap();
    assert_eq!(literal(b[0].column(0), 0), "6");
    let d = pass::analysis("FROM t |> SELECT (x).bad_inner().bad_outer() AS v").diagnostics;
    assert!(d[0].message.contains("bad_inner"), "{d:?}");
    for (expr, hint) in [
        ("x.ABS()", "(x).ABS"),
        ("(x).SAFE.SQRT()", ".(SAFE.SQRT)"),
        ("(STRUCT(x AS a)).REPLACE_FIELDS(1 AS a)", "ordinary"),
    ] {
        let a = pass::analysis(&format!("FROM t |> SELECT {expr} AS v"));
        assert!(
            a.diagnostics
                .iter()
                .any(|d| d.help.as_deref().is_some_and(|h| h.contains(hint))),
            "{:?}",
            a.diagnostics
        );
    }
}

#[tokio::test]
async fn apply_lambda() {
    check(&[
        ("(3).APPLY(x -> x*x).APPLY(y -> y+1)", "10"),
        ("APPLY(CAST(NULL AS INT64), x->IFNULL(x,7))", "7"),
        ("APPLY(ARRAY<INT64>[], x->ARRAY_LENGTH(x))", "0"),
        ("APPLY(1, x -> NULL)", "NULL"),
        ("APPLY(1, x -> [])", "[]"),
        ("APPLY([1,2], x -> ARRAY_CONCAT(x,x))", "[1, 2, 1, 2]"),
        ("APPLY(STRUCT(2 AS a), x->STRUCT(x.a AS b)).b", "2"),
        ("APPLY(1, x -> APPLY(2,x->x+1)+x)", "4"),
        ("APPLY(2, x -> [1,2].ARRAY_TRANSFORM(y->x+y))", "[3, 4]"),
        ("[1,2].ARRAY_TRANSFORM(y->(y).APPLY(x->x+y))", "[2, 4]"),
        ("APPLY(RAND(), x -> x=x)", "TRUE"),
        ("SAFE.APPLY(2, x->CAST('bad' AS INT64))", "NULL"),
        ("SAFE.APPLY(9223372036854775807, x -> x+1)", "NULL"),
        ("APPLY(2, x->IF(x>0,x,DIV(1,0)))", "2"),
        ("[1,2,3].ARRAY_FILTER(x->x>1).ARRAY_TRANSFORM(x->x*10).ARRAY_SUM().APPLY(total->total*total+total)", "2550"),
    ]).await;
    for expr in [
        "APPLY(DIV(1,0),x->7)",
        "SAFE.APPLY(DIV(1,0),x->7)",
        "APPLY(0,x->DIV(1,x))",
    ] {
        assert!(value(expr).await.is_err(), "{expr}");
    }
    let b=pass::run("FROM UNNEST([0,1,2]) AS n |> SELECT (n).(SAFE.APPLY)(x->DIV(10,x)) AS v, APPLY(1,x->x+n) AS captured |> ORDER BY captured").await.unwrap();
    let results = b
        .iter()
        .flat_map(|b| (0..b.num_rows()).map(|i| (literal(b.column(0), i), literal(b.column(1), i))))
        .collect::<Vec<_>>();
    assert_eq!(
        results,
        [
            ("NULL".into(), "1".into()),
            ("10".into(), "2".into()),
            ("5".into(), "3".into())
        ]
    );
}

#[test]
fn apply_lambda_diagnostics() {
    for (args, message) in [
        ("NULL,x->7", "Cannot infer"),
        ("[],x->1", "Cannot infer"),
        ("1,(x,y)->x", "one parameter"),
        ("1,2", "positional"),
        ("1,transform=>x->x", "positional"),
        ("value=>1, transform=>x->x", "positional"),
        ("1,x->SUM(x)", "not allowed"),
        ("1,x->ROW_NUMBER() OVER ()", "not allowed"),
        (
            "1,x->(FROM one_row |> SELECT x)",
            "Subqueries inside lambda",
        ),
        ("1,x->unknown_name", "unknown_name"),
    ] {
        let d =
            pass::analysis(&format!("FROM one_row |> SELECT SAFE.APPLY({args}) AS v")).diagnostics;
        assert!(
            d.iter().any(|e| e.message.contains(message)),
            "{args}: {d:?}"
        );
    }
}

#[tokio::test]
async fn array_sort_values_and_flags() {
    check(&[
        ("ARRAY_SORT(NULL)", "NULL"),
        ("ARRAY_SORT([])", "[]"),
        ("ARRAY_SORT([3,NULL,1,3])", "[NULL, 1, 3, 3]"),
        ("ARRAY_SORT([3,NULL,1,3],'ASC')", "[NULL, 1, 3, 3]"),
        ("ARRAY_SORT([3,NULL,1,3],'NULLS_FIRST')", "[NULL, 1, 3, 3]"),
        ("ARRAY_SORT([3,NULL,1,3],'NULLS_LAST')", "[1, 3, 3, NULL]"),
        ("([3,NULL,1,3]).ARRAY_SORT('DESC')", "[3, 3, 1, NULL]"),
        (
            "ARRAY_SORT([3,NULL,1,3],'DESC','NULLS_FIRST')",
            "[NULL, 3, 3, 1]",
        ),
        ("ARRAY_SORT([1],NULL,'NULLS_FIRST')", "NULL"),
        ("ARRAY_SORT([1],'DESC',NULL)", "NULL"),
        ("ARRAY_SORT([1],NULL,NULL)", "NULL"),
        ("ARRAY_SORT(NULL AS x ORDER BY x)", "NULL"),
        ("ARRAY_SORT([] AS x ORDER BY x)", "[]"),
        (
            "ARRAY_SORT([3,1] AS x ORDER BY IF(TRUE,NULL,NULL))",
            "[3, 1]",
        ),
        (
            "ARRAY_SORT([3,NULL,1,3] AS x ORDER BY x DESC NULLS FIRST)",
            "[NULL, 3, 3, 1]",
        ),
        (
            "ARRAY_SORT([1,2,NULL] AS _ ORDER BY IFNULL(_,3) DESC)",
            "[NULL, 2, 1]",
        ),
        (
            "ARRAY_SORT([3,2] ORDER BY CAST(NULL AS INT64),CAST(1 AS INT64),DATE '2024-01-01')",
            "[3, 2]",
        ),
        (
            "ARRAY_SORT([INTERVAL 2 YEAR,INTERVAL 3 MONTH])[OFFSET(0)]=INTERVAL 3 MONTH",
            "TRUE",
        ),
        (
            "ARRAY_SORT([INTERVAL 1 MONTH, INTERVAL 1 DAY] AS x ORDER BY CAST(1 AS INT64)) IS NULL",
            "FALSE",
        ),
    ])
    .await;
    let values = "[CAST('inf' AS FLOAT64),0.0,CAST('NaN' AS FLOAT64),-1.5,CAST('-0' AS FLOAT64),CAST('-inf' AS FLOAT64),NULL]";
    let floats = value(&format!("ARRAY_SORT({values})")).await.unwrap();
    let child = floats.as_list::<i32>().value(0);
    let numbers = child.as_primitive::<Float64Type>();
    assert!(numbers.iter().next().unwrap().is_none());
    assert!(numbers.value(1).is_nan());
    assert_eq!(
        &numbers.values()[2..],
        &[f64::NEG_INFINITY, -1.5, 0.0, -0.0, f64::INFINITY]
    );
    assert!(!numbers.value(4).is_sign_negative() && numbers.value(5).is_sign_negative());
    for (flags, start) in [("'DESC'", 0), ("'DESC','NULLS_FIRST'", 1)] {
        let sorted = value(&format!("ARRAY_SORT({values},{flags})"))
            .await
            .unwrap();
        let child = sorted.as_list::<i32>().value(0);
        let numbers = child.as_primitive::<Float64Type>();
        assert!(numbers
            .iter()
            .nth(if start == 0 { 6 } else { 0 })
            .unwrap()
            .is_none());
        assert_eq!(
            &numbers.values()[start..start + 5],
            &[f64::INFINITY, 0.0, -0.0, -1.5, f64::NEG_INFINITY]
        );
        assert!(
            !numbers.value(start + 1).is_sign_negative()
                && numbers.value(start + 2).is_sign_negative()
        );
        assert!(numbers.value(start + 5).is_nan());
    }
}

#[tokio::test]
async fn array_sort_element_scope() {
    check(&[
        ("ARRAY_TRANSFORM(ARRAY_SORT([STRUCT(2 AS score,9 AS id),(2,1),(NULL,3)] AS p ORDER BY p.score DESC),p->p.id)","[9, 1, 3]"),
        ("([STRUCT(2 AS score,9 AS id),(2,1),(NULL,3)]).ARRAY_SORT(ORDER BY score DESC,id).ARRAY_TRANSFORM(p->p.id)","[1, 9, 3]"),
        ("ARRAY_SORT([STRUCT([2] AS x),STRUCT([1] AS x)] AS x ORDER BY x.x[OFFSET(0)])[OFFSET(0)].x","[1]"),
        ("WITH(items AS [1,3,2],(items).ARRAY_SORT(ORDER BY items DESC))","[3, 2, 1]"),
        ("WITH(items AS [1,3,2],ARRAY_SORT(items AS x ORDER BY ARRAY_LENGTH(items)-x))","[3, 2, 1]"),
        ("WITH(x AS 2, ARRAY_SORT([2,3] AS x ORDER BY -x)[OFFSET(0)]+x)","5"),
        ("ARRAY_SORT([1,3,2] AS x ORDER BY ARRAY_SORT([x,0] AS y ORDER BY -y)[OFFSET(0)])","[1, 2, 3]"),
        ("ARRAY_TRANSFORM([1,2,3],target->ARRAY_SORT([2,3,1] AS x ORDER BY ABS(x-target))[OFFSET(0)])","[1, 2, 3]"),
    ]).await;
    let rows=pass::run("FROM t |> SELECT ARRAY_SORT([3,1,2] AS y ORDER BY ABS(y-x), y DESC) AS a |> ORDER BY a[OFFSET(0)]").await.unwrap();
    let lists = rows
        .iter()
        .flat_map(|b| (0..b.num_rows()).map(|i| literal(b.column(0), i)))
        .collect::<Vec<_>>();
    assert_eq!(lists, ["[1, 2, 3]", "[2, 3, 1]", "[3, 2, 1]"]);
}

#[tokio::test]
async fn array_sort_safe_keys() {
    check(&[
        ("SAFE.ARRAY_SORT([1] AS x ORDER BY ERROR('bad'))","NULL"),
        ("SAFE.ARRAY_SORT([1] AS x ORDER BY x+9223372036854775807)","NULL"),
        ("ARRAY_SORT(ARRAY<STRING>[] AS x ORDER BY CAST('bad' AS INT64))","[]"),
        ("SAFE.ARRAY_TRANSFORM([1], x->ARRAY_SORT([x] AS y ORDER BY CAST('oops' AS INT64))[OFFSET(0)])","NULL"),
    ]).await;
    for expr in [
        "SAFE.ARRAY_SORT(CAST(ERROR('input') AS ARRAY<INT64>))",
        "SAFE.ARRAY_SORT(CAST(ERROR('input') AS ARRAY<INT64>), NULL, 'NULLS_FIRST')",
        "ARRAY_SORT([1] AS x ORDER BY CAST('bad' AS INT64))",
    ] {
        assert!(value(expr).await.is_err(), "{expr}");
    }
    let batches=pass::run("FROM t |> SELECT SAFE.ARRAY_SORT([x] AS y ORDER BY CAST(IF(y=2,'bad','1') AS INT64)) AS a,x |> ORDER BY x").await.unwrap();
    let actual = batches
        .iter()
        .flat_map(|b| (0..b.num_rows()).map(|i| literal(b.column(0), i)))
        .collect::<Vec<_>>();
    assert_eq!(actual, ["[1]", "NULL", "[3]"]);
}

#[test]
fn array_sort_diagnostics() {
    for (args, at, message) in [
        ("[1], 'desc'", "'desc'", "'DESC'"),
        ("[1], 'NULLS_FIRST','ASC'", "'NULLS_FIRST'", "'ASC'"),
        ("[1], NULL", "NULL", "ambiguous"),
        ("[1], 1", "1", "'ASC'"),
        ("[1], +'DESC'", "+'DESC'", "'ASC'"),
        ("[1], +NULL, 'NULLS_LAST'", "+NULL", "'ASC'"),
        ("[STRUCT(1 AS a,2 AS a)] ORDER BY a", "a", "ambiguous"),
        ("[STRUCT(1 AS x)] AS x ORDER BY x", "x", "scalar"),
        (
            "[1] AS e ORDER BY (FROM one |> SELECT e)",
            "(FROM one |> SELECT e)",
            "ARRAY_SORT ordering keys",
        ),
        ("[1], x", "x", "'ASC'"),
        ("[1],sort_order=>'ASC'", "sort_order=>'ASC'", "positional"),
        ("[1] AS e ORDER BY missing", "missing", "missing"),
        ("[1] AS e ORDER BY -1", "-1", "ordinal"),
        ("[1] AS e ORDER BY TRUE", "TRUE", "untyped"),
        ("[1] AS e ORDER BY NULL", "NULL", "untyped"),
        ("[1] AS e ORDER BY 'x'", "'x'", "untyped"),
        ("[1] AS e ORDER BY [e]", "[e]", "scalar"),
        ("[1],e -> -e", "e -> -e", "AS x ORDER BY"),
        (
            "[INTERVAL 1 MONTH,INTERVAL 1 DAY] AS e ORDER BY e",
            "e",
            "calendar months",
        ),
    ] {
        let errors = pass::errors(&format!("FROM t |> SELECT ARRAY_SORT({args})"));
        assert!(
            errors.iter().any(|(m, r)| r == at && m.contains(message)),
            "{args} {errors:?}"
        );
    }
    for expr in [
        "ARRAY_SORT([1] AS x)",
        "ARRAY_SORT([1],'ASC' ORDER BY x)",
        "ARRAY_SORT([STRUCT(1 AS x)])",
        "ARRAY_SORT([1] AS v ORDER BY SUM(v))",
        "ARRAY_SORT([1] AS v ORDER BY ROW_NUMBER() OVER ())",
        "ARRAY_SORT([1] AS v ORDER BY (FROM one |> SELECT v))",
        "ARRAY_SORT(DISTINCT [1])",
        "ARRAY_SORT([1] LIMIT 1)",
        "ARRAY_SORT([1]) OVER ()",
    ] {
        assert!(
            !pass::errors(&format!("FROM t |> SELECT {expr}")).is_empty(),
            "{expr}"
        );
    }
    let errors = pass::errors("FROM t |> SELECT ARRAY_SORT([1] AS p ORDER BY bad), p");
    assert!(errors.iter().any(|(_, r)| r == "p"), "{errors:?}");
}
