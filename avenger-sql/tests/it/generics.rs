//! Generic SQL declarations specialize independently at each call.
use crate::pass;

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
    let sql="CREATE AGGREGATE FUNCTION smallest<T>(v T) RETURNS T AS (MIN(CAST(v AS T)));
CREATE FUNCTION running_min<T>(x T) OVER w RETURNS T AS (MIN(CAST(x AS T)) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW));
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
    let cast = sql.replace(
        "RETURNS TABLE<COLUMN(c) T> AS (FROM src |> SELECT c AS COLUMN(c))",
        "AS (FROM src |> SELECT SAFE_CAST('x' AS T) AS result)",
    );
    let errors = pass::errors(&cast);
    assert!(
        errors
            .iter()
            .any(|e| e.0.contains("chart cannot be a cast target")),
        "{errors:?}"
    );
    let bad = sql.replace("OF src)", "OF src, d T DEFAULT b'x')");
    assert!(!pass::errors(&bad).is_empty());
}

#[tokio::test]
async fn typed_constructors_keep_chart_fields_distinct_from_binary_data() {
    let sql = |body: &str| {
        format!(
            "CREATE TABLE FUNCTION wrap<T>(src ANY TABLE, c COLUMN<T> OF src)
        {body}; FROM u |> AGGREGATE mark_bar(x => s, y => x) AS ch |> CALL wrap(ch)"
        )
    };
    for value in ["STRUCT<c T>(c)", "STRUCT<c T>{c: c}"] {
        let batches = pass::run(&sql(&format!(
            "RETURNS TABLE<s STRUCT<c T>> AS (FROM src |> SELECT {value} AS s)"
        )))
        .await
        .unwrap();
        let schema = batches[0].schema();
        let datafusion::arrow::datatypes::DataType::Struct(fields) = schema.field(0).data_type()
        else {
            panic!("{value}")
        };
        assert_eq!(
            fields[0].metadata(),
            avenger_chart::chart_field("c", true).metadata(),
            "{value}"
        );
    }
    for value in [
        "ARRAY<STRUCT<c T>>[STRUCT(b'bad' AS c)]",
        "STRUCT<v BYTES>(c)",
        "ARRAY<BYTES>[c]",
        "CAST(STRUCT<c T>(c) AS STRUCT<c BYTES>)",
    ] {
        let errors = pass::errors(&sql(&format!("AS (FROM src |> SELECT {value} AS s)")));
        assert!(!errors.is_empty(), "{value}");
    }
    let errors = pass::errors(&sql(
        "AS (FROM src |> IF SAFE_CAST('x' AS T) IS NULL THEN ())",
    ));
    assert!(
        errors
            .iter()
            .any(|e| e.0.contains("chart cannot be a cast target")),
        "{errors:?}"
    );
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
    let sql="DECLARE n INT64 DEFAULT 1 WITH STREAM;
DECLARE s STRING DEFAULT 'hi' WITH STREAM;
CREATE COMPONENT echo<T>(v T NOT AGGREGATE, OUT on_change STREAM (value T), step T NOT AGGREGATE) BEGIN
    INSERT INTO on_change VALUES (step);
    FROM UNNEST([CAST(v AS STRING)]) AS word |> AGGREGATE mark_text(x => word, text => word) AS chart;
END;
FROM one_row |> SELECT vconcat(echo(n, &n, 2, id => 'num'), echo(s, &s, 'b', id => 'str')) AS chart";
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

#[tokio::test]
async fn choose_pipeline_for_each_call() {
    let decl="CREATE TABLE FUNCTION normalize<T: DATE | TIMESTAMP>(src ANY TABLE, v COLUMN<T> OF src) AS (
    FROM src |> IF T IS TIMESTAMP THEN (|> SELECT DATE(v) AS day)
    ELSEIF T IS NOT TIMESTAMP THEN (|> SELECT v AS day)
    ELSE (|> SELECT missing)
);";
    let date =
        "FROM UNNEST([DATE '2026-01-02']) AS d |> SELECT d AS stamp |> CALL normalize(stamp)";
    let time="FROM UNNEST([TIMESTAMP '2026-01-01 10:00:00+00']) AS t |> SELECT t AS stamp |> CALL normalize(stamp)";
    for (a, b) in [(date, time), (time, date)] {
        let batches = pass::run(&format!("{decl} {a} |> UNION ALL ({b})"))
            .await
            .unwrap();
        assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
        assert_eq!(
            batches[0].schema().field(0).data_type(),
            &arrow::datatypes::DataType::Date32
        );
    }
}

#[test]
fn group_rows_check_uses_the_invocations_type() {
    let sql = "CREATE AGGREGATE FUNCTION tally<T>(v T) AS (
        (FROM one_row |> IF T IS INT64 THEN (|> WHERE EXISTS(FROM GROUP ROWS))
         |> AGGREGATE COUNT(*))
    );
    FROM t |> AGGREGATE tally(x) OVER () AS n";
    let errors = pass::errors(sql);
    assert!(
        errors.iter().any(|e| e.0.contains("reads GROUP ROWS")),
        "{errors:?}"
    );
    let other = pass::errors(&sql.replace("tally(x)", "tally(s)"));
    assert!(
        !other.iter().any(|e| e.0.contains("reads GROUP ROWS")),
        "{other:?}"
    );
}

#[tokio::test]
async fn type_tests_are_boolean_values_for_each_call() {
    let sql = "CREATE TYPE Point AS STRUCT<x FLOAT64>;
        CREATE FUNCTION is_point<T>(v T) AS (T IS Point);
        CREATE FUNCTION label<T>(v T) AS (
            IF(T IS NOT STRING, 'other', CASE WHEN v IS NULL THEN 'missing' ELSE 'text' END)
        );
        FROM t |> WHERE is_point(STRUCT(1.0 AS x)) AND NOT is_point(STRUCT(1 AS x))
        |> SELECT label(x) AS a, label(s) AS b";
    assert_eq!(
        pass::rows(sql).await,
        pass::rows("FROM t |> SELECT 'other' AS a, IF(s IS NULL, 'missing', 'text') AS b").await
    );
}

#[test]
fn runtime_type_tests_and_invalid_type_test_operands() {
    // Unknown identifier fails, non-generic zero-overlap fails, and invalid field access fails.
    for lhs in ["Unknown", "v + 1", "v.x"] {
        let sql = format!("CREATE FUNCTION f<T>(v T) AS ({lhs} IS DATE); FROM t |> SELECT f(x)");
        let errors = pass::errors(&sql);
        assert!(!errors.is_empty(), "{sql}: expected an error");
    }
    // Testing a generic value parameter `v: T` against a non-overlapping type is valid at runtime.
    let sql = "CREATE FUNCTION f<T>(v T) AS (v IS DATE); FROM t |> SELECT f(x)";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
}

#[test]
fn type_tests_preserve_the_branch_rules_of_the_enclosing_expression() {
    for body in [
        "IF(T IS INT64, v, 'text')",
        "CASE WHEN T IS INT64 THEN v ELSE 'text' END",
    ] {
        let sql = format!("CREATE FUNCTION f<T>(v T) AS ({body}); FROM t |> SELECT f(x)");
        let errors = pass::errors(&sql);
        assert!(
            errors
                .iter()
                .any(|(msg, _)| msg.contains("INT64") && msg.contains("STRING")),
            "{sql}: {errors:?}"
        );
    }
    let sql = "CREATE TABLE FUNCTION pick<T>(src ANY TABLE, v COLUMN<T> OF src) AS (
        FROM src |> CASE WHEN T IS INT64 AND v > 0 THEN () ELSE (|> WHERE FALSE) END
    ); FROM u |> CALL pick(x)";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    let dynamic = sql.replace("CASE WHEN", "IF").replace(" END", "");
    assert!(pass::errors(&dynamic)
        .iter()
        .any(|e| e.0.contains("constant condition")));
    let invalid = sql.replace("AND v > 0", "").replace("FALSE", "missing");
    assert!(pass::errors(&invalid)
        .iter()
        .any(|e| e.0.contains("missing")));
}

#[test]
fn only_selected_pipe_if_branches_resolve_type_tests() {
    let sql = "CREATE TABLE FUNCTION pick<T>(src ANY TABLE, v COLUMN<T> OF src) AS (
        FROM src |> IF T IS INT64 THEN () ELSE (|> WHERE T IS MissingType)
    ); FROM t |> CALL pick(x)";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    let errors = pass::errors(&format!("{sql}; FROM t |> CALL pick(s)"));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].0.contains("MissingType"), "{errors:?}");
}

#[tokio::test]
async fn static_if_uses_the_selected_bound() {
    let sql = "CREATE TABLE FUNCTION widened<T: FLOAT64 | NUMERIC>(src ANY TABLE, v T)
        AS (FROM src |> IF T IS FLOAT64 THEN (|> SELECT v AS value) ELSE (|> SELECT missing));
        FROM u |> CALL widened(1)";
    let rows = pass::run(sql).await.unwrap();
    assert_eq!(
        rows[0].schema().field(0).data_type(),
        &arrow::datatypes::DataType::Float64
    );
    let fixed = sql
        .replace("v T)", "v COLUMN<T> OF src)")
        .replace("widened(1)", "widened(x)");
    assert!(pass::errors(&fixed)
        .iter()
        .any(|e| e.0.contains("Inferred T")));
}

#[test]
fn private_state_cannot_wait_for_a_row_type() {
    let sql = "CREATE COMPONENT label<T>(v T) BEGIN
        DECLARE n INT64;
        SET n=(FROM one_row |> IF TRUE THEN (|> WHERE T IS INT64) |> AGGREGATE COUNT(*));
        FROM GROUP ROWS |> AGGREGATE mark_text(text=>CAST(n AS STRING)) AS chart;
    END;
    FROM t |> AGGREGATE label(x) AS chart";
    let inactive = sql.replace("IF TRUE", "IF FALSE");
    assert!(
        pass::errors(&inactive).is_empty(),
        "{:?}",
        pass::errors(&inactive)
    );
    let errors = pass::errors(sql);
    assert!(
        errors
            .iter()
            .any(|e| e.0.contains("only known in the view")),
        "{errors:?}"
    );
}

#[test]
fn conditional_recursion_only_fails_for_the_active_instance() {
    let decl = "CREATE COMPONENT label<T>(v T NOT AGGREGATE) BEGIN
        FROM one_row |> IF T IS STRING THEN (|> SELECT label(v) AS chart)
        ELSE (|> AGGREGATE mark_text(text=>CAST(v AS STRING)) AS chart);
    END;";
    let sql = format!("{decl} FROM one_row |> SELECT label(5) AS chart");
    assert!(pass::errors(&sql).is_empty(), "{:?}", pass::errors(&sql));
    let errors = pass::errors(&sql.replace("label(5)", "label('abc')"));
    assert!(
        errors.iter().any(|e| e.0.contains("calls itself")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn conditional_view_reads_only_its_instances_rows() {
    let module = "MODULE labels;
CREATE PUBLIC COMPONENT label<T>(v T COLUMN) BEGIN
  FROM one_row |> IF T IS INT64 THEN (
    |> SELECT (FROM GROUP ROWS |> AGGREGATE COUNT(*)) AS n
    |> AGGREGATE mark_text(text => CAST(n AS STRING)) AS chart
  ) ELSE (|> AGGREGATE mark_text(text => 'none') AS chart);
END;";
    let catalog = pass::catalog().with_module(&["labels"], module);
    let sql = "IMPORT MODULE labels; FROM t |> AGGREGATE labels.label(x) AS chart";
    for query in [sql.to_string(), sql.replace("label(x)", "label(s)")] {
        let output = pass::run_in(&pass::session(), &catalog, &query)
            .await
            .unwrap();
        assert_eq!(output[0].num_rows(), 1);
    }
}

#[test]
fn each_parent_discovers_its_own_child() {
    let declarations = "DECLARE n INT64 DEFAULT 1;
DECLARE s STRING DEFAULT 'hi';
CREATE COMPONENT numeric_child(v INT64 NOT AGGREGATE) BEGIN
    FROM UNNEST([CAST(v AS STRING)]) AS word |> AGGREGATE mark_text(x => word, text => word) AS chart;
END;
CREATE COMPONENT string_child(v STRING NOT AGGREGATE) BEGIN
    FROM UNNEST([v]) AS word |> AGGREGATE mark_text(x => word, text => word) AS chart;
END;
CREATE COMPONENT wrapper<T>(v T NOT AGGREGATE) BEGIN
    FROM one_row |> IF T IS INT64 THEN (|> SELECT numeric_child(v) AS chart)
        ELSE (|> SELECT string_child(v) AS chart);
END;";
    let num = "wrapper(n, id => 'num')";
    let text = "wrapper(s, id => 'str')";
    for (a, b) in [(text, num), (num, text)] {
        let errors = pass::errors(&format!(
            "{declarations} FROM one_row |> SELECT vconcat({a}, {b}) AS chart"
        ));
        assert!(errors.is_empty(), "{errors:?}");
    }
}

#[tokio::test]
async fn import_generic_module_from_the_daily_chart() {
    let catalog = pass::catalog().with_module(
        &["activity"],
        include_str!("../../../examples/sql-generics/modules/activity.av.sql"),
    );
    let chart = include_str!("../../../examples/sql-generics/charts/daily.av.sql");
    let (query, _) = chart.split_once("|> AGGREGATE").unwrap();
    let ctx = pass::session();
    let batches = pass::run_in(&ctx, &catalog, &format!("{query} |> ORDER BY day"))
        .await
        .unwrap();
    assert_eq!(
        batches[0].schema().field(0).data_type(),
        &arrow::datatypes::DataType::Date32
    );
    let counts = batches
        .iter()
        .flat_map(|b| {
            b.column(1)
                .as_any()
                .downcast_ref::<arrow::array::Int64Array>()
                .unwrap()
                .values()
                .iter()
                .copied()
        })
        .collect::<Vec<_>>();
    assert_eq!(counts, [2, 1]);
    pass::run_in(&ctx, &catalog, chart).await.unwrap();
    let control = "IMPORT MODULE activity.*;
        DECLARE team STRING DEFAULT 'blue' WITH STREAM;
        FROM one_row |> SELECT preset(team, &team, 'red') AS chart";
    let charts = pass::run_in(&ctx, &catalog, control).await.unwrap();
    assert_eq!(charts[0].num_rows(), 1);
    let mismatch = control.replace("'red'", "42");
    assert!(pass::run_in(&ctx, &catalog, &mismatch).await.is_err());
}

#[tokio::test]
async fn compare_each_calls_bound_types() {
    let sql = "CREATE TYPE Vec AS STRUCT<x FLOAT64, y FLOAT64>;
        CREATE FUNCTION same<T, U>(a T, b U) AS (T IS U);
        CREATE FUNCTION shape<T, U>(a T, b U) AS (T IS STRUCT<x U, y U>);
        CREATE FUNCTION differs<T, U>(a T, b U) AS (T IS NOT ARRAY<U>);
        FROM one_row |> SELECT same(1, CAST(1 AS FLOAT64)) AS a,
          same(CAST(1 AS DECIMAL), NUMERIC '2') AS b,
          shape(NEW Vec{x:1, y:2}, CAST(0 AS FLOAT64)) AS c,
          shape(STRUCT(1 AS y, 2 AS x), 1) AS d,
          differs([1], 2) AS e";
    assert_eq!(
        pass::rows(sql).await,
        pass::rows(
            "FROM one_row |> SELECT FALSE AS a, TRUE AS b, TRUE AS c, FALSE AS d, FALSE AS e"
        )
        .await
    );
    let bad = sql.replace("differs([1], 2)", "differs([1], [2])");
    let errors = pass::errors(&bad);
    assert!(
        errors.iter().any(|e| e.0.contains("cannot hold arrays")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn a_selector_can_be_compared_to_another_selector() {
    let decl = "CREATE TABLE FUNCTION stack_measures<T: INT64 | NUMERIC, U: INT64 | NUMERIC>(
       src ANY TABLE, a COLUMN<T> OF src, b COLUMN<U> OF src
    ) AS (FROM src |> IF T IS U THEN (|> SELECT a AS observed, b AS expected)
        ELSE (|> SELECT CAST(a AS NUMERIC) AS observed, CAST(b AS NUMERIC) AS expected)
        |> UNPIVOT (value FOR series IN (observed, expected)));";
    for second in ["2", "NUMERIC '2'"] {
        let sql = format!(
            "{decl} FROM one_row |> SELECT 1 AS x, {second} AS y |> CALL stack_measures(x, y)"
        );
        let rows = pass::run(&sql).await.unwrap();
        assert_eq!(rows.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
        let schema = rows[0].schema();
        assert_eq!(
            schema
                .field_with_name("value")
                .unwrap()
                .data_type()
                .is_decimal(),
            second != "2"
        );
    }
}

#[test]
fn independent_children_register_their_input_before_the_outer_view() {
    let text = "CREATE COMPONENT child(v INT64) BEGIN
        CREATE TABLE c AS (FROM GROUP ROWS |> AGGREGATE COUNT(*) AS n);
        FROM c |> AGGREGATE mark_text(text => CAST(n AS STRING)) AS chart;
    END;
    CREATE COMPONENT parent<T>(v T) BEGIN
        FROM GROUP ROWS |> AGGREGATE child(v) AS chart;
    END;
    CREATE COMPONENT outer_view(v INT64) BEGIN
        FROM GROUP ROWS |> AGGREGATE parent(v) AS chart;
    END;
    FROM t |> AGGREGATE outer_view(x) AS chart";
    assert_eq!(pass::errors(text), []);
}

#[test]
fn a_child_can_use_a_type_bound_by_its_parents_view() {
    let sql = "CREATE COMPONENT child(matches BOOL NOT AGGREGATE) BEGIN
        FROM one_row |> AGGREGATE mark_text(text=>IF(matches, 'same','different')) AS chart;
    END;
    CREATE COMPONENT parent<T,U>(v T, initial U NOT AGGREGATE) BEGIN
        FROM GROUP ROWS |> AGGREGATE COUNT(*) AS n
        |> SELECT child(T IS U) AS chart;
    END;
    FROM t |> AGGREGATE parent(x,1) AS chart";
    for state in [
        "",
        "CREATE TABLE counts AS (FROM GROUP ROWS |> AGGREGATE COUNT(*) AS n);",
    ] {
        let query = sql.replace(
            "BEGIN\n        FROM GROUP",
            &format!("BEGIN {state} FROM GROUP"),
        );
        assert!(
            pass::errors(&query).is_empty(),
            "{:?}",
            pass::errors(&query)
        );
    }
    let errors = pass::errors(&sql.replace(
        "BEGIN\n        FROM GROUP",
        "BEGIN DECLARE same BOOL DEFAULT U IS T; FROM GROUP",
    ));
    assert!(
        errors
            .iter()
            .any(|e| e.0.contains("only known in the view")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn casts_and_empty_arrays_read_the_specialization() {
    let sql = "CREATE FUNCTION parse_or<T>(s STRING, fallback T) RETURNS T AS (
        COALESCE(SAFE_CAST(s AS T), fallback));
    CREATE FUNCTION empty_for<T>(v T) AS (ARRAY<STRUCT<value T>>[]);
    CREATE FUNCTION blank<T>(v T) AS (CAST(NULL AS STRUCT<value T>));
    FROM one_row |> SELECT parse_or('23',0) AS a, parse_or('bad',CAST(2 AS FLOAT64)) AS b,
        empty_for(DATE '2025-01-01') AS c, blank('x') AS d";
    let concrete = "FROM one_row |> SELECT 23 AS a, CAST(2 AS FLOAT64) AS b,
        ARRAY<STRUCT<value DATE>>[] AS c, CAST(NULL AS STRUCT<value STRING>) AS d";
    assert_eq!(pass::rows(sql).await, pass::rows(concrete).await);
    assert!(pass::run(&sql.replace("SAFE_CAST", "CAST")).await.is_err());
    for cast in ["CAST", "SAFE_CAST"] {
        let sql = format!(
            "CREATE FUNCTION f<T>(v T) AS ({cast}('bad' AS T)); FROM one_row |> SELECT f([1])"
        );
        let errors = pass::errors(&sql);
        assert!(
            errors.iter().any(|e| e.0.contains("Invalid cast")),
            "{errors:?}"
        );
    }
}

#[test]
fn generic_casts_in_guards_keep_the_static_rules() {
    let sql = "CREATE TABLE FUNCTION choose<T>(src ANY TABLE, v COLUMN<T> OF src) AS (
        FROM src |> IF SAFE_CAST('bad' AS T) IS NULL THEN (|> SELECT v AS ok)
        ELSE (|> SELECT missing));
        FROM t |> CALL choose(x)";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    assert!(pass::errors(&sql.replace("choose(x)", "choose(s)"))
        .iter()
        .any(|e| e.0.contains("missing")));
    assert!(pass::errors(&sql.replace("'bad'", "v"))
        .iter()
        .any(|e| e.0.contains("constant condition")));
}
