//! Pairwise statistics and frame navigation.
use crate::pass;
use datafusion::{
    arrow::{array::AsArray, datatypes::Float64Type},
    prelude::SessionConfig,
};

async fn floats(sql: &str) -> Vec<Option<f64>> {
    let rows = pass::run(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    rows.iter()
        .flat_map(|b| b.column(0).as_primitive::<Float64Type>().iter())
        .collect()
}

#[tokio::test]
async fn complete_pairs_and_sample_counts() {
    let tiny=floats("FROM UNNEST([BIGNUMERIC '1e-38',BIGNUMERIC '2e-38',BIGNUMERIC '3e-38']) AS n |> AGGREGATE COVAR_SAMP(n,n) AS v").await;
    assert!((tiny[0].unwrap() / 1e-76 - 1.).abs() < 1e-12);
    for (expr, expected) in [
        ("CORR(n,n*n)", Some(0.989743318610787)),
        ("COVAR_POP(n,n*n)", Some(8. / 3.)),
        ("COVAR_SAMP(n,n*n)", Some(4.)),
        ("CORR(n,(n-2)*(n-2))", Some(0.)),
        ("COVAR_POP(IF(n=1,1e308,-1e308),5)", Some(0.)),
        ("CORR(n,1)", Some(f64::NAN)),
        ("COVAR_SAMP(NULLIF(n,1),NULLIF(n,2))", None),
        ("COVAR_POP(NULLIF(n,1),NULLIF(n,2))", Some(0.)),
        (
            "CORR(IF(n=1,CAST('inf' AS FLOAT64),n),NULLIF(n,1))",
            Some(1.),
        ),
        ("COVAR_POP(CAST('NaN' AS FLOAT64),NULL)", None),
        ("CORR(CAST('NaN' AS FLOAT64),n HAVING MAX n)", None),
        (
            "COVAR_POP(CAST('inf' AS FLOAT64),n HAVING MAX n)",
            Some(f64::NAN),
        ),
        (
            "CORR(BIGNUMERIC '10000000000000000000000000'+n,n)",
            Some(1.),
        ),
        ("SAFE.CORR(n*1e200,n*1e200)", None),
    ] {
        let sql = format!("FROM UNNEST([1,2,3]) AS n |> AGGREGATE {expr} AS v");
        let actual = floats(&sql).await[0];
        match (actual, expected) {
            (Some(x), Some(y)) if y.is_nan() => assert!(x.is_nan(), "{expr}"),
            (Some(x), Some(y)) => assert!((x - y).abs() <= y.abs() * 1e-12, "{expr}: {x}"),
            _ => assert_eq!(actual, expected, "{expr}"),
        }
    }
}

#[tokio::test]
async fn moving_frames_recover() {
    for x in ["CAST('inf' AS FLOAT64)", "0.1", "1e200"] {
        let query=format!("FROM UNNEST([1,2,3,4]) AS n |> EXTEND SAFE.CORR(IF(n=1,{x},0.3),n) OVER (ORDER BY n ROWS 1 PRECEDING) AS v |> ORDER BY n |> SELECT v");
        let r = floats(&query).await;
        assert!(
            r[0].is_none() && r[2].unwrap().is_nan() && r[3].unwrap().is_nan(),
            "{r:?}"
        );
    }
    for x in ["IF(n=1,CAST('inf' AS FLOAT64),n)", "NUMERIC '1.5'+n"] {
        let query=format!("FROM UNNEST([1,2,3,4]) AS n |> EXTEND COVAR_SAMP({x},n) OVER (ORDER BY n RANGE 1 PRECEDING) AS v |> ORDER BY n |> SELECT v");
        assert_eq!(floats(&query).await[2..], [Some(0.5), Some(0.5)]);
    }
}

#[tokio::test]
async fn groups_merge_both_representations() {
    let ctx = pass::session_with(
        SessionConfig::new()
            .with_target_partitions(4)
            .with_batch_size(2),
    );
    let sql="FROM UNNEST([1,2,3,4,5,6,7,8]) AS n |> AGGREGATE COVAR_POP(n,n) AS a, COVAR_SAMP(NUMERIC '10000000000000000000000000'+n,n) AS b, CORR(n,-n) AS r GROUP BY MOD(n,2) AS g";
    let batches = pass::run_in(&ctx, &pass::catalog(), sql).await.unwrap();
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
    for b in batches {
        for (name, want) in [("a", 5.), ("b", 20. / 3.), ("r", -1.)] {
            for v in b
                .column_by_name(name)
                .unwrap()
                .as_primitive::<Float64Type>()
            {
                assert!((v.unwrap() - want).abs() < 1e-12)
            }
        }
    }
}

#[tokio::test]
async fn position_and_frames() {
    for (expr, expected) in [
        (
            "NTH_VALUE(n,CAST(NUMERIC '1.5' AS INT64)) OVER (ORDER BY n)",
            vec!["NULL", "2", "2", "2"],
        ),
        (
            "NTH_VALUE(n,CAST(BIGNUMERIC '1.499999999999999999999' AS INT64)) OVER (ORDER BY n)",
            vec!["1"; 4],
        ),
        (
            "NTH_VALUE(n,CAST(1.6 AS INT64)) OVER (ORDER BY n)",
            vec!["NULL", "2", "2", "2"],
        ),
        (
            "(n).NTH_VALUE(2) OVER (ORDER BY n ROWS BETWEEN 1 FOLLOWING AND 2 FOLLOWING)",
            vec!["3", "4", "NULL", "NULL"],
        ),
        (
            "NTH_VALUE(NULLIF(n,2),2 IGNORE NULLS) OVER (ORDER BY n ROWS 1 PRECEDING)",
            vec!["NULL", "NULL", "NULL", "4"],
        ),
        (
            "NTH_VALUE(DIV(n-1,2),2) OVER (ORDER BY DIV(n-1,2))",
            vec!["0"; 4],
        ),
        (
            "NTH_VALUE([n],2) OVER (PARTITION BY MOD(n,2) ORDER BY n)",
            vec!["NULL", "NULL", "[3]", "[4]"],
        ),
    ] {
        let sql =
            format!("FROM UNNEST([1,2,3,4]) AS n |> EXTEND {expr} AS v |> ORDER BY n |> SELECT v");
        let batches = pass::run(&sql).await.unwrap();
        let got: Vec<_> = batches
            .iter()
            .flat_map(|b| (0..b.num_rows()).map(|i| pass::values::literal(b.column(0), i)))
            .collect();
        assert_eq!(got, expected, "{expr}");
    }
    for n in [
        "NULL",
        "CAST(NULL AS INT64)",
        "0",
        "-1",
        "n",
        "1+1",
        "CAST(ROUND(1.0) AS INT64)",
        "2.0",
    ] {
        let sql =
            format!("FROM UNNEST([1]) AS n |> SELECT SAFE.NTH_VALUE(n,{n}) OVER (ORDER BY n) AS v");
        assert!(!pass::errors(&sql).is_empty(), "{n}");
    }
    for expr in [
        "CORR(DISTINCT n,n)",
        "CORR(n,n IGNORE NULLS)",
        "COVAR_POP(x=>n,y=>n)",
    ] {
        assert!(
            !pass::errors(&format!("FROM UNNEST([1]) AS n |> AGGREGATE {expr} AS v")).is_empty()
        );
    }
}

#[tokio::test]
async fn a_cast_can_round_a_bound_position() {
    let rows=pass::run("DECLARE p FLOAT64 DEFAULT 1.6; FROM UNNEST([1,2,3]) AS n |> EXTEND NTH_VALUE(n,CAST(p AS INT64)) OVER (ORDER BY n) AS v |> WHERE n=3").await.unwrap();
    assert_eq!(
        pass::values::literal(rows[0].column_by_name("v").unwrap(), 0),
        "2"
    );
    for value in ["1e-39", "1e", "e1", "1.2.3e1", "1x2e0", "1e39"] {
        let q = format!("FROM one |> SELECT BIGNUMERIC '{value}' AS v");
        assert!(!pass::errors(&q).is_empty(), "{q}");
    }
}

#[tokio::test]
async fn safe_and_ordinary_statistics_can_share_their_inputs() {
    for clause in [
        "AGGREGATE CORR(n,n) AS a,SAFE.CORR(n,n) AS b",
        "SELECT SAFE.COVAR_SAMP(n,n) OVER () AS a,COVAR_SAMP(n,n) OVER () AS b",
    ] {
        let sql = format!("FROM UNNEST([1,2,3]) AS n |> {clause}");
        let result = pass::run(&sql).await.unwrap();
        for b in result {
            assert_eq!(b.column(0), b.column(1));
        }
    }
}
