//! Population counts, group masks, distinct merge and sliding frames.
use crate::pass;
use datafusion::{arrow::array::AsArray, prelude::SessionConfig};
use pass::values::literal;

async fn check(sql: &str, expected: &[&str]) {
    let rows = pass::run(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    let mut values = vec![];
    for b in &rows {
        for i in 0..b.num_rows() {
            for c in b.columns() {
                values.push(literal(c, i))
            }
        }
    }
    assert_eq!(values, expected, "{sql}");
}

#[tokio::test]
async fn count_signed_and_binary() {
    check(r"FROM one |> SELECT BIT_COUNT(-1) AS a,BIT_COUNT(-9223372036854775808) AS b,BIT_COUNT(b'\x00\xff\x80') AS c,BIT_COUNT(b'') AS d,BIT_COUNT(NULL) AS e,('a').BIT_COUNT() AS f",&["64","1","9","0","NULL","3"]).await;
    for expr in ["'é'", "2.0", "CAST('x' AS STRING)", "value => 1"] {
        assert!(!pass::errors(&format!("FROM one |> SELECT BIT_COUNT({expr}) AS n")).is_empty());
    }
}

#[tokio::test]
async fn integer_groups_and_windows() {
    check("FROM UNNEST([1,1,3,NULL]) AS n |> AGGREGATE BIT_AND(n) AS a, BIT_OR(n) AS o, BIT_XOR(n) AS x, BIT_XOR(DISTINCT n) AS d, BIT_AND(n HAVING MAX n) AS h",&["1","3","3","2","3"]).await;
    for relation in [
        "FROM UNNEST([1]) AS n |> WHERE FALSE",
        "FROM UNNEST([CAST(NULL AS INT64)]) AS n",
    ] {
        check(
            &format!(
                "{relation} |> AGGREGATE BIT_AND(n) AS a, BIT_OR(n) AS o, BIT_XOR(DISTINCT n) AS x"
            ),
            &["NULL"; 3],
        )
        .await;
    }
    for op in ["BIT_AND", "BIT_OR", "BIT_XOR"] {
        check(&format!("FROM UNNEST([1,2,3,4]) AS n |> EXTEND {op}(IF(n=1,1,NULL)) OVER (ORDER BY n ROWS 1 PRECEDING) AS v |> ORDER BY n |> SELECT v"),&["1","1","NULL","NULL"]).await;
        for over in ["ORDER BY n", "ROWS 1 PRECEDING"] {
            let errors = pass::errors(&format!(
                "FROM UNNEST([1]) AS n |> SELECT {op}(DISTINCT n) OVER ({over}) AS v"
            ));
            assert!(
                errors
                    .iter()
                    .any(|(message, _)| message.contains("if DISTINCT is specified")),
                "{errors:?}"
            );
        }
    }
    check(
        "FROM UNNEST([1,1,3]) AS n |> SELECT BIT_XOR(DISTINCT n) OVER () AS v",
        &["2"; 3],
    )
    .await;
}

#[tokio::test]
async fn distinct_masks_across_batches() {
    let ctx = pass::session_with(
        SessionConfig::new()
            .with_target_partitions(4)
            .with_batch_size(2),
    );
    let sql="FROM UNNEST([1,1,2,2,3,3,4,4]) AS n |> AGGREGATE BIT_XOR(DISTINCT n) AS a, BIT_XOR(DISTINCT MOD(n,2)) AS b GROUP BY MOD(n,2) AS g";
    let groups = pass::run_in(&ctx, &pass::catalog(), sql).await.unwrap();
    assert_eq!(groups.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
    for batch in groups {
        for i in 0..batch.num_rows() {
            let value = |name: &str| {
                batch
                    .column_by_name(name)
                    .unwrap()
                    .as_primitive::<datafusion::arrow::datatypes::Int64Type>()
                    .value(i)
            };
            assert_eq!(value("a"), if value("g") == 0 { 6 } else { 2 });
            assert_eq!(value("b"), value("g"));
        }
    }
}

#[tokio::test]
async fn padded_byte_masks() {
    let from = r"FROM UNNEST([b'\x01',b'\x10\x20',NULL]) AS b";
    check(&format!("{from} |> AGGREGATE BIT_OR(b, mode=>'PAD') AS o, BIT_AND(b,mode=>2) AS a, SAFE.BIT_XOR(b) AS x, BIT_OR(b WHERE BIT_COUNT(b)=1) AS f, BIT_AND(b HAVING MAX BIT_COUNT(b)) AS h"),
        &[r"b'\x11 '",r"b'\x00\x00'","NULL",r"b'\x01'",r"b'\x10 '"]).await;
    for mode in ["", ",mode=>'STRICT'", ",mode=>1", ",mode=>NULL"] {
        assert!(
            pass::run(&format!("{from} |> AGGREGATE BIT_OR(b{mode}) AS o"))
                .await
                .is_err()
        );
    }
    check("FROM one |> AGGREGATE BIT_OR(NULL,mode=>NULL) AS o, BIT_AND(b'') AS a, SAFE.BIT_XOR(b'',mode=>NULL) AS x",&["NULL","b''","NULL"]).await;
    check(r"FROM UNNEST([b'a',b'a',b'a\x00']) AS b |> AGGREGATE BIT_XOR(DISTINCT b,mode=>'PAD') AS x,BIT_XOR(DISTINCT IF(b=b'a',b'a',NULL)) AS y",&[r"b'\x00\x00'","b'a'"]).await;
    check(r"FROM UNNEST([b'a',b'a',b'a\x00']) AS b |> SELECT BIT_XOR(DISTINCT b,mode=>'PAD') OVER () AS v",&[r"b'\x00\x00'";3]).await;
    check(r"FROM UNNEST([b'a',b'ab',b'c']) AS b |> AGGREGATE SAFE.BIT_OR(b) AS v GROUP BY b=b'c' AS g |> ORDER BY g |> SELECT v",&["NULL","b'c'"]).await;
}
#[tokio::test]
async fn byte_frames_forget_mismatches_and_long_masks() {
    check("FROM UNNEST([1,2,3,4,5]) AS n |> EXTEND CASE n WHEN 1 THEN b'ab' WHEN 2 THEN b'a' WHEN 3 THEN b'c' WHEN 4 THEN b'' END AS b
     |> EXTEND SAFE.BIT_OR(b) OVER (ORDER BY n ROWS 1 PRECEDING) AS s,
               BIT_OR(b,mode=>'PAD') OVER (ORDER BY n ROWS 1 PRECEDING) AS p
     |> ORDER BY n |> SELECT s,p",
     &["b'ab'","b'ab'","NULL","b'ab'","b'c'","b'c'","NULL","b'c'","b''","b''"]).await;
}
#[tokio::test]
async fn mode_is_a_named_byte_option() {
    for arguments in [
        "b'a', 'PAD'",
        "1,mode=>2",
        "value=>b'a'",
        "b'a',mode=>0",
        "b'a',mode=>3",
        "b'a',mode=>'pad'",
        "b'a',mode=>CAST('PAD' AS STRING)",
        "b'a',mode=>CONCAT('P','AD')",
        "b'a',mode=>m",
    ] {
        let sql = format!("FROM UNNEST(['PAD']) AS m |> AGGREGATE SAFE.BIT_OR({arguments}) AS v");
        assert!(!pass::errors(&sql).is_empty(), "{sql}");
    }
}

#[tokio::test]
async fn a_shared_variable_can_supply_the_mode_and_the_position() {
    check(
        "DECLARE k INT64 DEFAULT 2;
        FROM UNNEST([1,2,3]) AS n
        |> EXTEND NTH_VALUE(n,k) OVER (ORDER BY n) AS item,
                  SAFE.BIT_OR(IF(n=1,b'a',b'ab'),mode=>k) OVER () AS mask
        |> ORDER BY n |> SELECT item,mask",
        &["NULL", "b'ab'", "2", "b'ab'", "2", "b'ab'"],
    )
    .await;
    for op in [
        "AGGREGATE SAFE.BIT_OR(b'a',mode=>k) AS v GROUP BY n",
        "SELECT BIT_AND(b'a',mode=>k) OVER () AS v",
    ] {
        check(
            &format!("DECLARE k INT64 DEFAULT 0; FROM UNNEST([1]) AS n |> WHERE FALSE |> {op}"),
            &[],
        )
        .await;
    }
}

#[tokio::test]
async fn sliced_binary_inputs_merge_distinct_masks_across_partitions() {
    use datafusion::{
        arrow::{
            array::{ArrayRef, BinaryArray},
            compute::cast,
            datatypes::DataType,
            record_batch::RecordBatch,
        },
        datasource::MemTable,
    };
    use std::sync::Arc;
    for ty in [
        DataType::Binary,
        DataType::BinaryView,
        DataType::LargeBinary,
    ] {
        let bytes: ArrayRef = Arc::new(BinaryArray::from(vec![
            Some(b"skip".as_slice()),
            Some(b"a"),
            None,
            Some(b"c"),
            Some(b"a"),
            Some(b"skip"),
        ]));
        let bytes = cast(&bytes, &ty).unwrap();
        let batch = |offset| {
            RecordBatch::try_from_iter_with_nullable([("b", bytes.slice(offset, 2), true)]).unwrap()
        };
        let schema = batch(1).schema();
        let table = MemTable::try_new(schema, vec![vec![batch(1)], vec![batch(3)]]).unwrap();
        let catalog = pass::catalog().with_table(&["masks"], Arc::new(table));
        let sql="FROM masks |> AGGREGATE BIT_XOR(DISTINCT b) AS x, BIT_OR(b) AS o, BIT_AND(b) AS a, SUM(BIT_COUNT(b)) AS n";
        let rows = pass::run_in(
            &pass::session_with(SessionConfig::new().with_target_partitions(2)),
            &catalog,
            sql,
        )
        .await
        .unwrap();
        let got: Vec<_> = rows[0].columns().iter().map(|v| literal(v, 0)).collect();
        assert_eq!(got, [r"b'\x02'", "b'c'", "b'a'", "10"], "{ty:?}");
    }
}

#[tokio::test]
async fn pivot_filters_byte_masks_before_finalizing_them() {
    for op in ["BIT_OR", "SAFE.BIT_OR"] {
        check(&format!("FROM UNNEST([1,2,3]) AS n |> SELECT IF(n=1,'x','y') AS k, IF(n=1,b'a',b'bb') AS b |> PIVOT({op}(b) FOR k IN ('x','y','z'))"),&["b'a'","b'bb'","NULL"]).await;
    }
}
