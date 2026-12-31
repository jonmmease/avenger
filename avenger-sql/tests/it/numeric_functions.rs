//! Output types, exceptional values and checked arithmetic.
use crate::pass;

use datafusion::arrow::{
    array::{Array, AsArray},
    datatypes::{DataType, Float64Type},
};
use pass::values::literal;

#[tokio::test]
async fn exceptional_values_are_distinct_from_null() {
    for (expr, expected) in [
        ("IEEE_DIVIDE(1,-0.0)", f64::NEG_INFINITY),
        ("IEEE_DIVIDE(1.7e308,0.01)", f64::INFINITY),
        ("SAFE_MULTIPLY(1.0,-0.0)", -0.0),
        ("SAFE_NEGATE(0.0)", -0.0),
        ("CBRT(-0.0)", -0.0),
        ("CBRT(-8)", -2.0),
        ("SAFE_ADD(CAST('inf' AS FLOAT64),1)", f64::INFINITY),
        ("SAFE_MULTIPLY(1e-300,1e-100)", 0.),
    ] {
        let v = pass::value(expr).await.unwrap();
        assert!(!v.is_null(0), "{expr}");
        assert_eq!(
            v.as_primitive::<Float64Type>().value(0).to_bits(),
            expected.to_bits(),
            "{expr}"
        );
    }
    for expr in [
        "IEEE_DIVIDE(0,0)",
        "SAFE_SUBTRACT(CAST('inf' AS FLOAT64),CAST('inf' AS FLOAT64))",
        "SAFE_MULTIPLY(0,CAST('inf' AS FLOAT64))",
    ] {
        let v = pass::value(expr).await.unwrap();
        assert!(
            !v.is_null(0) && v.as_primitive::<Float64Type>().value(0).is_nan(),
            "{expr}"
        );
    }
    for expr in [
        "SAFE_ADD(1.7e308,1.7e308)",
        "SAFE_SUBTRACT(1.7e308,-1.7e308)",
        "SAFE_MULTIPLY(1.7e308,2)",
        "IS_INF(NULL)",
        "SAFE_MULTIPLY(-9223372036854775808,-1)",
        "SAFE_SUBTRACT(-9223372036854775808,1)",
    ] {
        assert!(pass::value(expr).await.unwrap().is_null(0), "{expr}");
    }
    assert_eq!(
        pass::value("SAFE_ADD(NULL,NULL)")
            .await
            .unwrap()
            .data_type(),
        &DataType::Int64
    );
    assert_eq!(
        pass::value("IS_INF(IEEE_DIVIDE(0,0))")
            .await
            .unwrap()
            .as_boolean()
            .iter()
            .next(),
        Some(Some(false))
    );
}

#[tokio::test]
async fn round_before_checking_precision() {
    for (expr, want) in [
        ("CBRT(NUMERIC '2')", "1.259921050"),
        (
            "CBRT(BIGNUMERIC '-2')",
            "-1.25992104989487316476721060727822835057",
        ),
        ("SAFE_MULTIPLY(NUMERIC '-0.000000001', 0.5)", "-0.000000001"),
        (
            "SAFE_MULTIPLY(BIGNUMERIC '0.00000000000000000000000000000000000001',0.5)",
            "0.00000000000000000000000000000000000001",
        ),
        (
            "SAFE_MULTIPLY(NUMERIC '99999999999999999999999999999.999999999',0.9)",
            "89999999999999999999999999999.999999999",
        ),
        ("SAFE_ADD(1.0000000005,NUMERIC '1')", "2.000000001"),
        (
            "(0.5).SAFE_ADD(BIGNUMERIC '1')",
            "1.50000000000000000000000000000000000000",
        ),
        (
            "SAFE_ADD(BIGNUMERIC '1',0.5)",
            "1.50000000000000000000000000000000000000",
        ),
        (
            "SAFE_NEGATE(BIGNUMERIC '-2')",
            "2.00000000000000000000000000000000000000",
        ),
    ] {
        let a = pass::value(expr).await.unwrap();
        assert_eq!(
            datafusion::arrow::util::display::array_value_to_string(&a, 0).unwrap(),
            want,
            "{expr}"
        );
    }
    let a = pass::value("SAFE_ADD(BIGNUMERIC '1',CAST(0.5 AS FLOAT64))")
        .await
        .unwrap();
    assert_eq!(a.data_type(), &DataType::Float64);
    for expr in [
        "SAFE_ADD(NUMERIC '99999999999999999999999999999.999999999',1)",
        "SAFE_MULTIPLY(BIGNUMERIC '99999999999999999999999999999999999999',2)",
    ] {
        assert!(pass::value(expr).await.unwrap().is_null(0));
    }
    assert!(
        pass::errors("FROM one |> SELECT SAFE_ADD(NUMERIC '1',1e30) AS v")
            .iter()
            .any(|(m, at)| m.contains("NUMERIC") && at == "1e30")
    );
}

#[tokio::test]
async fn safe_operations_isolate_the_row_but_evaluate_arguments() {
    let b=pass::run("CREATE FUNCTION double_score(x INT64) AS (SAFE_MULTIPLY(x,2));
    FROM UNNEST([1,9223372036854775807,3]) AS n |> SELECT double_score(n) AS v, SAFE_ADD(n,1) AS a, SAFE_SUBTRACT(n,-1) AS s").await.unwrap();
    for (col, last) in b[0].columns().iter().zip(["6", "4", "4"]) {
        assert_eq!(literal(col, 0), "2");
        assert_eq!(literal(col, 1), "NULL");
        assert_eq!(literal(col, 2), last);
    }
    let v = pass::value("ARRAY_TRANSFORM([1,-9223372036854775808,2],n->SAFE_NEGATE(n))")
        .await
        .unwrap();
    assert_eq!(literal(&v, 0), "[-1, NULL, -2]");
    assert!(pass::value("SAFE.SAFE_ADD(SQRT(-1),1)").await.is_err());
    let v = pass::value("IF(TRUE,2.0,SAFE_ADD(SQRT(-1),1))")
        .await
        .unwrap();
    assert_eq!(literal(&v, 0), "2.0");
}
