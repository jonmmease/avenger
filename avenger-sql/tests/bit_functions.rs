//! Population counts, group masks, distinct merge and sliding frames.
mod pass;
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
            assert!(!pass::errors(&format!(
                "FROM UNNEST([1]) AS n |> SELECT {op}(DISTINCT n) OVER ({over}) AS v"
            ))
            .is_empty());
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
