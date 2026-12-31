//! Function calls bind by public parameter, independently of implementation.
use crate::pass;

#[test]
fn labels_and_arity() {
    for name in ["CONCAT", "COALESCE", "LEAST", "GREATEST", "ARRAY_CONCAT"] {
        assert!(
            !pass::errors(&format!("FROM t |> SELECT {name}()")).is_empty(),
            "{name}"
        );
    }
    let header = "CREATE FUNCTION root_of(x FLOAT64) AS (SQRT(x));";
    for name in ["root_of", "SQRT"] {
        for args in ["x => 4", "4"] {
            let sql = format!("{header} FROM t |> SELECT {name}({args})");
            assert!(
                pass::errors(&sql).is_empty(),
                "{sql}: {:?}",
                pass::errors(&sql)
            );
        }
        for args in ["4, x => 4", "y => 4", "x => 4, 5", ""] {
            let sql = format!("{header} FROM t |> SELECT {name}({args})");
            assert!(!pass::errors(&sql).is_empty(), "{sql}");
        }
    }
    assert!(!pass::errors("CREATE FUNCTION bad(x INT64,X STRING) AS (1); FROM t").is_empty());
}

#[tokio::test]
async fn array_domain_checks_follow_the_bound_slot() {
    for args in [
        "point => 1.5, boundaries => [1,2]",
        "boundaries => [1,2], point => 1.5",
    ] {
        let sql = format!("FROM one_row |> SELECT RANGE_BUCKET({args}) AS n");
        let rows = pass::run(&sql).await.unwrap();
        let result = rows[0]
            .column(0)
            .as_any()
            .downcast_ref::<arrow::array::Int64Array>()
            .unwrap();
        assert_eq!(result.value(0), 1);
        assert!(!pass::errors(&sql.replace("[1,2]", "ARRAY<INT64>[1,2]")).is_empty());
    }
}

#[tokio::test]
async fn common_types_and_contextual_casts_agree() {
    use arrow::datatypes::DataType;
    let query = "CREATE FUNCTION pick<T>(a T,b T) RETURNS T AS (a);
    FROM one_row |> SELECT
      IFNULL(1.0,BIGNUMERIC '2') AS d, pick(BIGNUMERIC '2',1.0) AS e,
      CONCAT(NULL) AS c, ARRAY_CONCAT([1.0],ARRAY<NUMERIC>[NUMERIC '2']) AS a,
      IFNULL([1],[1.5]) AS b, IFNULL(STRUCT(1.0 AS x),STRUCT(NUMERIC '2' AS x)).x AS x";
    let batches = pass::run(query).await.unwrap();
    let schema = batches[0].schema();
    assert_eq!(schema.field(0).data_type(), schema.field(1).data_type());
    assert!(matches!(
        schema.field(0).data_type(),
        DataType::Decimal256(..)
    ));
    assert!(
        matches!(schema.field(3).data_type(),DataType::List(f) if matches!(f.data_type(),DataType::Decimal128(..)))
    );
    assert!(
        matches!(schema.field(4).data_type(),DataType::List(f) if f.data_type()==&DataType::Float64)
    );
    assert!(matches!(
        schema.field(5).data_type(),
        DataType::Decimal128(..)
    ));
    for bad in [
        "ARRAY_CONCAT(ARRAY<INT64>[1],[1.5])",
        "IFNULL([CAST(1 AS INT64)],[1.5])",
        "IFNULL(ARRAY<FLOAT64>[1],[NUMERIC '2'])",
    ] {
        assert!(
            !pass::errors(&format!("FROM one_row |> SELECT {bad}")).is_empty(),
            "{bad}"
        );
    }
}

#[test]
fn resolved_parameters_keep_their_source_and_target_types() {
    use avenger_sql::analysis::CallSignature;
    let sql = "CREATE FUNCTION f(x FLOAT64,y INT64 DEFAULT 1) AS (x);
        FROM t |> SELECT f(x => 1) AS v";
    let analysis = pass::analysis(sql);
    let call = analysis.model.calls.last().unwrap();
    let CallSignature::Bound {
        arguments, result, ..
    } = &call.form
    else {
        panic!("missing signature")
    };
    assert_eq!(arguments[0].ty, "FLOAT64");
    assert!(arguments[0].range.is_some());
    assert!(arguments[1].range.is_none());
    assert_eq!(result, "FLOAT64");
}
