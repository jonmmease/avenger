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
