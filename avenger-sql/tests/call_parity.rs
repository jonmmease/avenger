//! Function calls bind by public parameter, independently of implementation.
mod pass;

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
