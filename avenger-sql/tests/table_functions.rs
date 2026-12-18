//! Table declarations and their specialization at each call.
mod pass;

#[test]
fn check_the_visible_schema_even_for_empty_tables() {
    for (fields, message) in [
        ("wrong STRING, missing STRING", "expects wrong"),
        ("s STRING, x INT64", "expects s"),
        ("x INT64", "declares 1"),
        ("x BOOL, s STRING", "requires BOOL"),
        ("x INT64, X STRING", "Duplicate column"),
    ] {
        let sql = format!(
            "CREATE TABLE FUNCTION f(src ANY TABLE) RETURNS TABLE<{fields}> AS (FROM src |> WHERE FALSE); FROM f(TABLE u)"
        );
        let errors = pass::errors(&sql);
        assert!(errors.iter().any(|e| e.0.contains(message)), "{errors:?}");
    }
}

#[tokio::test]
async fn imported_result_uses_the_declared_type_and_spelling() {
    let catalog = pass::catalog().with_module(&["util"],
        "MODULE util; CREATE PUBLIC TABLE FUNCTION f(src ANY TABLE) RETURNS TABLE<Amount FLOAT64> AS (FROM src |> SELECT x AS amount);");
    let batches = pass::run_in(
        &pass::session(),
        &catalog,
        "IMPORT MODULE util; FROM util.f(TABLE u) |> UNION ALL (FROM t |> CALL util.f())",
    )
    .await
    .unwrap();
    let schema = batches[0].schema();
    assert_eq!(schema.field(0).name(), "Amount");
    assert_eq!(
        schema.field(0).data_type(),
        &datafusion::arrow::datatypes::DataType::Float64
    );
}

#[test]
fn check_typed_bodies_at_declaration() {
    let errors = pass::errors("CREATE TABLE FUNCTION f(n INT64) RETURNS TABLE<a INT64, b INT64> AS (FROM one |> SELECT n AS a); FROM one");
    assert!(
        errors.iter().any(|e| e.0.contains("declares 2")),
        "{errors:?}"
    );
    let errors = pass::errors("CREATE TABLE FUNCTION f(n INT64) RETURNS TABLE<s STRUCT<INT64>> AS (FROM one |> SELECT STRUCT(n AS a) AS s); FROM f(1)");
    assert!(errors.is_empty(), "{errors:?}");
}
#[tokio::test]
async fn specialize_columns_before_checking_the_body() {
    let decl="CREATE TABLE FUNCTION f(k COLUMN<FLOAT64> OF src, src ANY TABLE, omit COLUMNS OF src DEFAULT []) RETURNS TABLE<src.* EXCEPT (omit)> AS (FROM src |> SELECT x);";
    for q in [
        "FROM f(omit => [s], k => x, src => TABLE u)",
        "FROM u |> CALL f(x, s)",
        "FROM f(x, (FROM u |> SELECT x))",
    ] {
        let batches = pass::run(&format!("{decl} {q}")).await.unwrap();
        assert_eq!(
            batches[0].schema().field(0).data_type(),
            &datafusion::arrow::datatypes::DataType::Int64
        );
    }
    for (args, msg) in [
        ("x, TABLE u, [s, s]", "repeated"),
        ("s, TABLE u", "requires"),
        ("k => x, TABLE u", "positional"),
        ("x+1, TABLE u", "unqualified"),
        ("x, TABLE u, [x, s]", "at least one"),
    ] {
        let errors = pass::errors(&format!("{decl} FROM f({args})"));
        assert!(
            errors.iter().any(|e| e.0.contains(msg)),
            "{args} {errors:?}"
        );
    }
}

#[tokio::test]
async fn a_relation_parameter_shadows_the_callers_with_name() {
    let sql = "CREATE TABLE FUNCTION inner_fn(src ANY TABLE) RETURNS TABLE<src.*> AS (FROM src);
        CREATE TABLE FUNCTION outer_fn(w ANY TABLE) AS (FROM inner_fn(TABLE w));
        FROM one |> WITH w AS (FROM one |> SELECT 99 AS bad)
        |> JOIN outer_fn(TABLE u) AS f ON TRUE |> SELECT f.s";
    let batches = pass::run(sql).await.unwrap();
    assert_eq!(batches[0].num_rows(), 3);
}

#[tokio::test]
async fn name_presence_changes_the_declared_schema() {
    let decl = "CREATE TABLE FUNCTION f(src ANY TABLE, flag COLUMN NAME DEFAULT NULL)
        RETURNS TABLE<src.*, COLUMN(flag) BOOL>
        AS (FROM src |> IF flag IS NOT NULL THEN (|> EXTEND TRUE AS COLUMN(flag)));";
    for (args, width) in [
        ("", 2),
        ("NULL", 2),
        ("flag => active", 3),
        ("flag => 'active'", 3),
    ] {
        let batches = pass::run(&format!("{decl} FROM u |> CALL f({args})"))
            .await
            .unwrap();
        let schema = batches[0].schema();
        assert_eq!(schema.fields().len(), width);
        if width == 3 {
            assert_eq!(schema.field(2).name(), "active");
        }
    }
    let errors = pass::errors(&format!("{decl} FROM u |> CALL f(x)"));
    assert!(
        errors.iter().any(|e| e.0.contains("Duplicate column")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn selectors_bind_fields_through_aliases_and_grouping() {
    let decl="CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN<FLOAT64> OF src, keys COLUMNS OF src DEFAULT []) AS (
        FROM src |> SELECT v AS renamed, COLUMNS(keys)
        |> AGGREGATE SUM(COLUMN(v)) AS COLUMN(v) GROUP BY keys |> ORDER BY keys
    );";
    for (args, width) in [("x, [s]", 2), ("x", 1)] {
        let batches = pass::run(&format!("{decl} FROM u |> CALL f({args})"))
            .await
            .unwrap();
        let schema = batches[0].schema();
        assert_eq!(schema.fields().len(), width);
        assert_eq!(schema.field(width - 1).name(), "x");
    }
    let errors = pass::errors(
        "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
        FROM src |> SELECT 1 AS x |> SELECT k); FROM u |> CALL f(x)",
    );
    assert!(
        errors.iter().any(|e| e.0.contains("no longer available")),
        "{errors:?}"
    );
    let errors = pass::errors(
        "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
        FROM src AS a |> CROSS JOIN src AS b |> SELECT * EXCEPT(COLUMN(k)));
        FROM UNNEST([2,3]) AS x |> CALL f(x)",
    );
    assert!(
        errors.iter().any(|e| e.0.contains("ambiguous")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn sql_fill_matches_impute() {
    let decl = r#"CREATE TABLE FUNCTION fill_missing(
    src ANY TABLE,
    key COLUMN OF src,
    group_keys COLUMNS OF src,
    val COLUMN OF src,
    value ANY TYPE,
    flag COLUMN NAME DEFAULT NULL
) AS (
    FROM src
    |> IF flag IS NOT NULL THEN (
        |> EXTEND FALSE AS COLUMN(flag)
    )
    |> FULL UNION ALL BY NAME (
        FROM (FROM src |> WHERE key IS NOT NULL |> SELECT DISTINCT key) AS k
        |> CROSS JOIN (FROM src |> SELECT DISTINCT group_keys) AS g
        |> SELECT COLUMN(key), COLUMNS(group_keys)
        |> EXCEPT DISTINCT (FROM src |> SELECT key, group_keys)
        |> EXTEND value AS COLUMN(val)
        |> IF flag IS NOT NULL THEN (
            |> EXTEND TRUE AS COLUMN(flag)
        )
    )
);"#;
    let order = "|> ORDER BY sp, isl";
    for flag in ["", ", flag => NULL", ", flag => imputed"] {
        let native = if flag.ends_with("imputed") {
            ", flag => 'imputed'"
        } else {
            ""
        };
        let actual = pass::table_text(&format!(
            "{decl} FROM sales |> CALL fill_missing(isl,[sp],m,0{flag}) {order}"
        ))
        .await;
        let expected = pass::table_text(&format!(
            "FROM sales |> CALL impute(isl,[sp],m,value => 0{native}) {order}"
        ))
        .await;
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn repeated_reads_share_the_same_draw() {
    let rows = pass::run(
        "CREATE TABLE FUNCTION pairs(src ANY TABLE) AS (
        FROM src AS a |> CROSS JOIN src AS b |> SELECT a.r AS first_value, b.r AS second_value
    ); FROM one |> SELECT RAND() AS r |> CALL pairs()",
    )
    .await
    .unwrap();
    assert!(!rows.is_empty());
    for batch in rows {
        assert_eq!(batch.column(0).as_ref(), batch.column(1).as_ref());
    }
}
