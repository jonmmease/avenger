//! Generic SQL declarations specialize independently at each call.
mod pass;

#[test]
fn defaults_and_nested_literals_use_the_resolved_signature() {
    let sql = "CREATE FUNCTION fallback<T>(x T, y T DEFAULT -1.5) RETURNS T AS (y);
FROM t |> SELECT fallback(NUMERIC '1')";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    let errors = pass::errors(
        "CREATE FUNCTION element<T>(s STRUCT<a ARRAY<T>>) AS (s.a);
FROM t |> SELECT element(STRUCT([] AS a))",
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn the_caller_does_not_grant_a_scalar_body_aggregate_scope() {
    let sql = "CREATE FUNCTION f<T>(x T) AS (MIN(x)); FROM u |> AGGREGATE f(x) AS m";
    assert!(!pass::errors(sql).is_empty());
    let sql = "CREATE FUNCTION f<T>(a ARRAY<T>, b T) AS (a);
        CREATE FUNCTION g<T>(a ARRAY<T>, b ARRAY<T> DEFAULT [1]) AS (b);
        FROM u |> SELECT f([1.0], NUMERIC '2') AS d, g([1.5]) AS f";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
}

#[tokio::test]
async fn scalar_types_follow_each_call() {
    let sql="CREATE FUNCTION pair<T>(lo T, hi T DEFAULT NULL) RETURNS STRUCT<low T, high T> AS (STRUCT(lo AS low, hi AS high));
CREATE FUNCTION first<T>(a ARRAY<T>) RETURNS T AS (a[SAFE_OFFSET(0)]);
FROM UNNEST([1]) AS n |> SELECT pair(n,2.5).low AS widened, pair('a').low AS text, first(ARRAY<INT64>[]) AS missing, pair(NULL,2).high AS other";
    let rows = pass::run(sql).await.unwrap();
    let schema = rows[0].schema();
    use arrow::datatypes::DataType;
    assert_eq!(schema.field(0).data_type(), &DataType::Float64);
    assert_eq!(schema.field(2).data_type(), &DataType::Int64);
    assert_eq!(schema.field(3).data_type(), &DataType::Int64);
}

#[tokio::test]
async fn aggregate_and_window_calls_use_the_concrete_type() {
    let sql="CREATE AGGREGATE FUNCTION smallest<T>(v T) RETURNS T AS (MIN(v));
CREATE FUNCTION running_min<T>(x T) OVER w RETURNS T AS (MIN(x) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW));
FROM UNNEST([2,1]) AS n |> SELECT running_min(n) OVER (ORDER BY n) AS m |> AGGREGATE smallest(m) AS result";
    let rows = pass::run(sql).await.unwrap();
    assert_eq!(rows[0].num_rows(), 1);
}

#[test]
fn reject_unbound_types_and_conflicting_arguments() {
    for (sql, message) in [
        (
            "CREATE FUNCTION f<T>(x T DEFAULT NULL) AS (x); FROM t |> SELECT f()",
            "Cannot infer",
        ),
        (
            "CREATE FUNCTION f<T>(x T,y T) AS (x); FROM t |> SELECT f(1,'x')",
            "Cannot infer",
        ),
        (
            "CREATE FUNCTION f<T,t>(x T) AS (x); FROM t",
            "Duplicate type",
        ),
        (
            "CREATE FUNCTION f<T>(x INT64) RETURNS T AS (x); FROM t",
            "must occur",
        ),
    ] {
        let errors = pass::errors(sql);
        assert!(
            errors.iter().any(|e| e.0.contains(message)),
            "{sql}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn literal_inference_is_independent_of_argument_order() {
    use arrow::datatypes::DataType;
    let decl = "CREATE FUNCTION choose<T>(a T, b T) RETURNS T AS (a);";
    let rows=pass::run(&format!("{decl} FROM t |> SELECT choose(1.0,BIGNUMERIC '2') AS a, choose(BIGNUMERIC '2',1.0) AS b, choose(NULL,NULL) AS n, choose([1],[1.5]) AS arr, choose(CAST(1 AS FLOAT64),BIGNUMERIC '2') AS f")).await.unwrap();
    let schema = rows[0].schema();
    for i in [0, 1] {
        assert!(matches!(
            schema.field(i).data_type(),
            DataType::Decimal256(..)
        ))
    }
    assert_eq!(schema.field(2).data_type(), &DataType::Int64);
    assert!(
        matches!(schema.field(3).data_type(),DataType::List(f) if f.data_type()==&DataType::Float64)
    );
    assert_eq!(schema.field(4).data_type(), &DataType::Float64);
    assert!(!pass::errors(&format!(
        "{decl} FROM t |> SELECT choose(ARRAY<INT64>[1],[1.5])"
    ))
    .is_empty());
}

#[tokio::test]
async fn selector_fixes_key_and_result_type() {
    let decl = "CREATE TABLE FUNCTION for_keys<K>(src ANY TABLE, k COLUMN<K> OF src, keys ARRAY<K>) RETURNS TABLE<COLUMN(k) K> AS (FROM src |> WHERE k IN UNNEST(keys) |> SELECT k AS COLUMN(k));";
    let rows = pass::run(&format!(
        "{decl} FROM u |> CALL for_keys(keys => [1,2], k => x)"
    ))
    .await
    .unwrap();
    assert_eq!(rows[0].schema().field(0).name(), "x");
    let float =
        format!("{decl} FROM u |> SELECT CAST(x AS FLOAT64) AS x |> CALL for_keys(x,[1,2])");
    assert!(
        pass::errors(&float).is_empty(),
        "{:?}",
        pass::errors(&float)
    );
    assert!(!pass::errors(&float.replace("[1,2]", "ARRAY<INT64>[1,2]")).is_empty());
    let errors = pass::errors(&format!("{decl} FROM u |> CALL for_keys(x,[1.5])"));
    assert!(!errors.is_empty());
}

#[test]
fn selected_charts_are_distinct_from_bytes() {
    let sql = "CREATE TABLE FUNCTION keep<T>(src ANY TABLE, c COLUMN<T> OF src)
RETURNS TABLE<COLUMN(c) T> AS (FROM src |> SELECT c AS COLUMN(c));
FROM u |> AGGREGATE mark_bar(x => s, y => x) AS ch |> CALL keep(ch)";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    let bad = sql.replace("OF src)", "OF src, d T DEFAULT b'x')");
    assert!(!pass::errors(&bad).is_empty());
}

#[test]
fn plural_selectors_require_one_type() {
    let decl =
        "CREATE TABLE FUNCTION same<T>(src ANY TABLE, cols COLUMNS<T> OF src) AS (FROM src);";
    let errors = pass::errors(&format!("{decl} FROM u |> CALL same([x,s])"));
    assert!(
        errors.iter().any(|e| e.0.contains("Cannot infer")),
        "{errors:?}"
    );
}

#[test]
fn state_fixes_the_type_of_component_arguments() {
    let sql="DECLARE n INT64 DEFAULT 1;
DECLARE s STRING DEFAULT 'hi';
CREATE COMPONENT echo<T>(INOUT v T, step T NOT AGGREGATE) BEGIN
    SET v = step;
    FROM UNNEST([CAST(v AS STRING)]) AS word |> AGGREGATE mark_text(x => word, text => word) AS chart;
END;
FROM one_row |> SELECT vconcat(echo(&n, 2, id => 'num'), echo(&s, 'b', id => 'str')) AS chart";
    let errors = pass::errors(sql);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(!pass::errors(&sql.replace("&n, 2", "&n, 2.5")).is_empty());
}

#[test]
fn row_evidence_precedes_null_fallback() {
    let sql="CREATE COMPONENT caption<T>(step T NOT AGGREGATE, x T) BEGIN
    FROM GROUP ROWS |> AGGREGATE mark_text(text => CAST(step AS STRING), x => CAST(x AS STRING)) AS chart;
END;
FROM u |> AGGREGATE caption(NULL, s) AS label";
    let errors = pass::errors(sql);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn bounds_check_results_of_inference_in_either_order() {
    for bound in ["INT64 | FLOAT64", "FLOAT64 | INT64"] {
        let decl = format!("CREATE FUNCTION ident<T: {bound}>(x T) RETURNS T AS (x);");
        assert!(pass::errors(&format!("{decl} FROM t |> SELECT ident(1)")).is_empty());
        let errors = pass::errors(&format!("{decl} FROM t |> SELECT ident('s')"));
        assert!(
            errors.iter().any(|e| e.0.contains("Inferred T = STRING")),
            "{errors:?}"
        );
    }
    for (bound, msg) in [
        ("NUMERIC | DECIMAL", "Duplicate bound"),
        ("STRING | BYTES", "Inferred T = INT64"),
    ] {
        let errors = pass::errors(&format!(
            "CREATE FUNCTION ident<T: {bound}>(x T) AS (x); FROM t |> SELECT ident(1)"
        ));
        assert!(errors.iter().any(|e| e.0.contains(msg)), "{errors:?}");
    }
}

#[tokio::test]
async fn bounds_widen_from_the_common_type() {
    use arrow::datatypes::DataType;
    for bound in ["NUMERIC | FLOAT64", "FLOAT64 | NUMERIC"] {
        let sql=format!("CREATE FUNCTION half<T: {bound}>(x T) RETURNS T AS (x/2);
        CREATE FUNCTION wide<T: FLOAT64 | BIGNUMERIC>(a T,b T) RETURNS T AS (a);
        CREATE FUNCTION text_only<T: STRING>(x T) AS (x);
        FROM u |> SELECT half(1) AS f,half(NULL) AS n,wide(1,NUMERIC '2') AS d,text_only(NULL) AS s");
        let rows = pass::run(&sql).await.unwrap();
        let schema = rows[0].schema();
        for i in [0, 1] {
            assert_eq!(schema.field(i).data_type(), &DataType::Float64);
        }
        assert!(matches!(
            schema.field(2).data_type(),
            DataType::Decimal256(..)
        ));
    }
    assert!(!pass::errors(
        "CREATE FUNCTION f<T: STRING | BYTES>(a T) AS (a); FROM t |> SELECT f(NULL)"
    )
    .is_empty());
}
