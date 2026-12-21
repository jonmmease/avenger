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
        "MODULE util; CREATE PUBLIC TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) RETURNS TABLE<Amount FLOAT64> AS (FROM src |> SELECT v AS amount);");
    let batches = pass::run_in(
        &pass::session(),
        &catalog,
        "IMPORT MODULE util; FROM util.f(TABLE u, x) |> UNION ALL (FROM t |> CALL util.f(x))",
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
    let decl="CREATE TABLE FUNCTION f(k COLUMN<FLOAT64> OF src, src ANY TABLE, omit COLUMNS OF src DEFAULT []) RETURNS TABLE<src.* EXCEPT (omit)> AS (FROM src |> SELECT * EXCEPT(COLUMNS(omit)));";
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
        "CREATE TABLE FUNCTION pairs(src ANY TABLE, draw COLUMN OF src) AS (
        FROM (FROM src |> SELECT draw AS first_value)
        |> CROSS JOIN (FROM src |> SELECT draw AS second_value)
    ); FROM one |> SELECT RAND() AS r |> CALL pairs(r)",
    )
    .await
    .unwrap();
    assert!(!rows.is_empty());
    for batch in rows {
        assert_eq!(batch.column(0).as_ref(), batch.column(1).as_ref());
    }
}

#[test]
fn passthrough_does_not_grant_name_lookup() {
    for body in [
        "FROM src |> WHERE enabled",
        "FROM src |> WHERE src.enabled",
        "FROM src AS t |> SELECT t.enabled",
        "FROM src |> SELECT src AS row_value",
        "FROM src |> SELECT * EXCEPT(enabled)",
        "FROM src |> SELECT * |> WHERE enabled",
        "FROM src |> CALL active(enabled)",
        "FROM src |> DROP enabled",
        "FROM src |> ORDER BY 1",
        "FROM src |> SELECT AS STRUCT *",
        "FROM one |> SELECT (FROM src) AS leaked",
        "FROM one |> SELECT 0 AS n |> FULL UNION ALL BY NAME (FROM src) |> WHERE enabled",
        "FROM src |> EXTEND 1 AS a, 2 AS b |> UNPIVOT (v FOR g IN (a,b)) |> WHERE enabled",
        "FROM src |> RECURSIVE UNION ALL (|> WHERE FALSE) |> WHERE enabled",
    ] {
        let sql = format!(
            "CREATE TABLE FUNCTION active(t ANY TABLE, flag COLUMN OF t) AS (FROM t |> WHERE flag);
            CREATE TABLE FUNCTION f(src ANY TABLE) AS ({body});
            FROM one |> SELECT TRUE AS enabled |> CALL f()"
        );
        assert!(!pass::errors(&sql).is_empty(), "{body}");
    }
    let sql = "CREATE TABLE FUNCTION widen(t ANY TABLE) RETURNS TABLE<n FLOAT64> AS (FROM t);
        CREATE TABLE FUNCTION f(src ANY TABLE) AS (FROM src |> CALL widen() |> WHERE n > 0);
        FROM one |> SELECT 1 AS n |> CALL f()";
    assert!(
        !pass::errors(sql).is_empty(),
        "return casts must preserve input identity"
    );
    let sql = "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src)
        AS (FROM src |> SELECT k AS local_value |> SELECT k |> WHERE enabled);
        FROM one |> SELECT TRUE AS enabled |> CALL f(enabled)";
    assert!(
        !pass::errors(sql).is_empty(),
        "a local alias cannot expose a caller name"
    );
    let sql = "CREATE TABLE FUNCTION f(src ANY TABLE) AS (FROM src |> WHERE src.enabled);
        FROM UNNEST([STRUCT(TRUE AS enabled)]) AS input |> CALL f()";
    assert!(
        !pass::errors(sql).is_empty(),
        "value table fields need a selector"
    );
    let sql = "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src)
        AS (FROM src |> WHERE COLUMN(v).enabled);
        FROM UNNEST([STRUCT(TRUE AS enabled)]) AS input |> CALL f(input)";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
}

#[tokio::test]
async fn caller_names_do_not_capture_selectors_or_local_columns() {
    let positive = "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src)
        AS (FROM src |> EXTEND 0 AS v |> SET v = k |> WHERE v = 1
            |> SELECT (k) AS local_value |> WHERE local_value = 1);
        FROM one |> SELECT 1 AS n |> CALL f(n)";
    assert!(
        pass::errors(positive).is_empty(),
        "{:?}",
        pass::errors(positive)
    );
    let sql = "CREATE TABLE FUNCTION active(src ANY TABLE, enabled COLUMN<BOOL> OF src)
        AS (FROM src |> WHERE enabled);
        CREATE TABLE FUNCTION keep(src ANY TABLE, flag COLUMN OF src)
        AS (FROM src |> CALL active(flag) |> EXTEND 7 AS local_value
            |> SELECT local_value AS amount, COLUMN(flag) AS selected
            |> WHERE selected AND amount = 7);
        FROM one |> SELECT TRUE AS ok, FALSE AS enabled, FALSE AS flag, 0 AS local_value
        |> CALL keep(ok)";
    let rows = pass::run(sql).await.unwrap();
    assert_eq!(rows.iter().map(|batch| batch.num_rows()).sum::<usize>(), 1);
}

#[tokio::test]
async fn set_column_selector_preserves_order_origin_and_type() {
    let sql = "CREATE TABLE FUNCTION step(
            src ANY TABLE,
            y COLUMN<FLOAT64> OF src,
            vy COLUMN<FLOAT64> OF src,
            g FLOAT64
        ) AS (
            FROM src
            |> SET COLUMN(vy) = vy + g, COLUMN(y) = y + vy
            |> WHERE vy > 0
        );
        FROM one |> SELECT 1 AS id, 0.0 AS y, 1.0 AS vy, 'ok' AS tag
        |> CALL step(y, vy, 2.0)
        |> CALL step(y, vy, 2.0)";
    let batches = pass::run(sql).await.unwrap();
    let schema = batches[0].schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["id", "y", "vy", "tag"]);
    let text = pass::table_text(sql).await;
    // Step 1: vy = 1 + 2 = 3, y = 0 + 1 = 1 (reads pre-operator vy).
    // Step 2: vy = 3 + 2 = 5, y = 1 + 3 = 4.
    assert!(text.contains("| 1  | 4.0 | 5.0 | ok  |"), "{text}");

    // Typed selector coerces INT64 to FLOAT64; untyped selector accepts changing type.
    let coerce_ok = "CREATE TABLE FUNCTION f(
            src ANY TABLE,
            a COLUMN<FLOAT64> OF src,
            b COLUMN OF src
        ) AS (
            FROM src |> SET COLUMN(a) = 5, COLUMN(b) = 'text'
        );
        FROM one |> SELECT 1.0 AS x, 2 AS y |> CALL f(x, y)";
    let batches = pass::run(coerce_ok).await.unwrap();
    assert_eq!(
        batches[0].schema().field(0).data_type(),
        &datafusion::arrow::datatypes::DataType::Float64
    );
    assert_eq!(
        batches[0].schema().field(1).data_type(),
        &datafusion::arrow::datatypes::DataType::Utf8View
    );

    // SET COLUMN(k) inside PIPE CASE preserves origin compatibility with an ELSE () branch.
    let case_sql = "CREATE TABLE FUNCTION clamp_zero(
            src ANY TABLE,
            v COLUMN<FLOAT64> OF src
        ) AS (
            FROM src
            |> CASE WHEN v < 0 THEN (|> SET COLUMN(v) = 0.0) ELSE () END
            |> WHERE v >= 0
        );
        FROM UNNEST([-2.0, 3.0]) AS n |> SELECT n |> CALL clamp_zero(n)";
    let text = pass::table_text(case_sql).await;
    assert!(
        text.contains("| 0.0 |") && text.contains("| 3.0 |"),
        "{text}"
    );

    // Error cases: typed mismatch, untyped SET breaking aliased typed selector, COLUMNS
    // cardinality, non-selector / COLUMN NAME / outside body, unavailable, ambiguous, duplicate
    // assignment, and bare selector name.
    for (query, expected) in [
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN<FLOAT64> OF src) AS (
                FROM src |> SET COLUMN(v) = 'bad'
            ); FROM one |> SELECT 1.0 AS x |> CALL f(x)",
            "Expected type FLOAT64; found STRING",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, u COLUMN OF src, t COLUMN<FLOAT64> OF src) AS (
                FROM src |> SET COLUMN(u) = 'bad' |> SELECT t
            ); FROM one |> SELECT 1.0 AS x |> CALL f(x, x)",
            "Expected type FLOAT64; found STRING",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, u COLUMN OF src, t COLUMN<FLOAT64> OF src) AS (
                FROM src |> SET COLUMN(u) = 'bad' |> UNPIVOT (v FOR k IN (COLUMN(t)))
            ); FROM one |> SELECT 1.0 AS x |> CALL f(x, x)",
            "Expected type FLOAT64; found STRING",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, ks COLUMNS OF src) AS (
                FROM src |> SET COLUMNS(ks) = 1
            ); FROM one |> SELECT 1 AS x, 2 AS y |> CALL f([x, y])",
            "COLUMN and COLUMNS must match the declared selector cardinality",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, out COLUMN NAME) AS (
                FROM src |> SET COLUMN(out) = 1
            ); FROM one |> SELECT 1 AS x |> CALL f(z)",
            "Expected a column selector",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE) AS (
                FROM src |> SET COLUMN(missing) = 1
            ); FROM one |> SELECT 1 AS x |> CALL f()",
            "Expected a column selector",
        ),
        (
            "FROM one |> SELECT 1 AS x |> SET COLUMN(x) = 2",
            "Expected a column selector",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> DROP COLUMN(v) |> SET COLUMN(v) = 1
            ); FROM one |> SELECT 1 AS x, 2 AS y |> CALL f(x)",
            "no longer available",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src AS a |> CROSS JOIN src AS b |> SET COLUMN(v) = 1
            ); FROM one |> SELECT 1 AS x |> CALL f(x)",
            "ambiguous",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SELECT v AS local_v |> SET local_v = 1, COLUMN(v) = 2
            ); FROM one |> SELECT 1 AS x |> CALL f(x)",
            "assigned more than once",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SET v = 1
            ); FROM one |> SELECT 1 AS x |> CALL f(x)",
            "does not exist",
        ),
    ] {
        let errors = pass::errors(query);
        assert!(
            errors.iter().any(|e| e.0.contains(expected)),
            "expected `{expected}` in {errors:?} for:\n{query}"
        );
    }
}

#[tokio::test]
async fn drop_rename_and_replace_column_selectors() {
    // DROP COLUMN(k) and DROP COLUMNS(ks)
    let drop_sql = "CREATE TABLE FUNCTION drop_selected(
            src ANY TABLE,
            one_col COLUMN OF src,
            many_cols COLUMNS OF src
        ) AS (
            FROM src |> DROP COLUMN(one_col), COLUMNS(many_cols)
        );
        FROM one |> SELECT 1 AS a, 2 AS b, 3 AS c, 4 AS d
        |> CALL drop_selected(b, [a, d])";
    let batches = pass::run(drop_sql).await.unwrap();
    let schema = batches[0].schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["c"]);

    // DROP COLUMNS(ks) when ks is empty (DEFAULT []) keeps all columns.
    let drop_empty = "CREATE TABLE FUNCTION maybe_drop(
            src ANY TABLE,
            ks COLUMNS OF src DEFAULT []
        ) AS (
            FROM src |> DROP COLUMNS(ks)
        );
        FROM one |> SELECT 1 AS a, 2 AS b |> CALL maybe_drop()";
    let batches = pass::run(drop_empty).await.unwrap();
    let schema = batches[0].schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["a", "b"]);

    // RENAME COLUMN(k) AS w (and without AS) keeps selector origin AND exposes local name w.
    let rename_local = "CREATE TABLE FUNCTION rename_local(src ANY TABLE, k COLUMN OF src) AS (
            FROM src |> RENAME COLUMN(k) total |> WHERE total > 0 |> WHERE k > 0
        );
        FROM one |> SELECT 1 AS a, 2 AS b |> CALL rename_local(a)";
    let batches = pass::run(rename_local).await.unwrap();
    let schema = batches[0].schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["total", "b"]);

    // RENAME COLUMN(k) AS COLUMN(out) (and without AS) keeps selector origin without leaking out,
    // and RENAME local AS COLUMN(out) renames a body-introduced column.
    let rename_out = "CREATE TABLE FUNCTION rename_out(
            src ANY TABLE,
            k COLUMN OF src,
            out COLUMN NAME,
            out2 COLUMN NAME
        ) AS (
            FROM src
            |> EXTEND 9 AS local_v
            |> RENAME COLUMN(k) COLUMN(out), local_v AS COLUMN(out2)
            |> WHERE k > 0
        );
        FROM one |> SELECT 1 AS a, 2 AS b |> CALL rename_out(a, renamed_a, renamed_local)";
    let batches = pass::run(rename_out).await.unwrap();
    let schema = batches[0].schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["renamed_a", "b", "renamed_local"]);

    // SELECT * REPLACE combining selector + local column of the same name updates each target
    // independently without corrupting the caller's column or losing selector origin.
    let replace_collision = "CREATE TABLE FUNCTION bump_both(
            src ANY TABLE,
            v COLUMN<FLOAT64> OF src
        ) AS (
            FROM src
            |> EXTEND 10 AS x
            |> SELECT * REPLACE (v + 1 AS COLUMN(v), 99 AS x)
            |> WHERE v = 3.0 AND x = 99
        );
        FROM one |> SELECT 2 AS x |> CALL bump_both(x)";
    let batches = pass::run(replace_collision).await.unwrap();
    assert_eq!(batches[0].num_rows(), 1);

    // SELECT * REPLACE (... AS COLUMN(k)) preserves column position, selector origin, and coercion
    let replace_sql = "CREATE TABLE FUNCTION bump(src ANY TABLE, v COLUMN<FLOAT64> OF src) AS (
            FROM src
            |> SELECT * REPLACE (v + 1 AS COLUMN(v))
            |> WHERE v > 2
        );
        FROM one |> SELECT 'first' AS tag, 2 AS x, 'last' AS tail |> CALL bump(x)";
    let batches = pass::run(replace_sql).await.unwrap();
    let schema = batches[0].schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["tag", "x", "tail"]);
    assert_eq!(
        schema.field(1).data_type(),
        &datafusion::arrow::datatypes::DataType::Float64
    );

    // Error cases for DROP, RENAME, REPLACE
    for (query, expected) in [
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
                FROM src |> DROP COLUMN(k) |> SELECT k
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f(a)",
            "no longer available",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
                FROM src |> DROP COLUMN(k), COLUMN(k)
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f(a)",
            "no longer available",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
                FROM src |> DROP k
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f(a)",
            "does not exist",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, ks COLUMNS OF src) AS (
                FROM src |> RENAME COLUMNS(ks) AS w
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f([a, b])",
            "COLUMN and COLUMNS must match the declared selector cardinality",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src, ks COLUMNS OF src) AS (
                FROM src |> RENAME COLUMN(k) AS COLUMNS(ks)
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f(a, [a, b])",
            "requires a bound output name or a single column",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src, out COLUMN NAME) AS (
                FROM src |> RENAME COLUMN(k) AS COLUMN(out) |> WHERE renamed_a > 0
            ); FROM one |> SELECT 1 AS a |> CALL f(a, renamed_a)",
            "Use a COLUMN or COLUMNS selector",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SELECT v AS local_v |> RENAME local_v AS x, COLUMN(v) AS y
            ); FROM one |> SELECT 1 AS a |> CALL f(a)",
            "renamed more than once",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, ks COLUMNS OF src) AS (
                FROM src |> SELECT * REPLACE (1 AS COLUMNS(ks))
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f([a, b])",
            "COLUMN and COLUMNS must match the declared selector cardinality",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN<FLOAT64> OF src) AS (
                FROM src |> SELECT * REPLACE ('bad' AS COLUMN(v))
            ); FROM one |> SELECT 1.0 AS a |> CALL f(a)",
            "Expected type FLOAT64; found STRING",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SELECT * REPLACE (v + 1 AS COLUMN(v), 99 AS a)
            ); FROM one |> SELECT 1 AS a |> CALL f(a)",
            "does not exist",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SELECT * EXCEPT (COLUMN(v)) REPLACE (1 AS COLUMN(v))
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f(a)",
            "no longer available",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SELECT * REPLACE (1 AS COLUMN(v), 2 AS COLUMN(v))
            ); FROM one |> SELECT 1 AS a |> CALL f(a)",
            "replaced more than once",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SELECT v AS local_v |> SELECT * REPLACE (1 AS local_v, 2 AS COLUMN(v))
            ); FROM one |> SELECT 1 AS a |> CALL f(a)",
            "replaced more than once",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, v COLUMN OF src) AS (
                FROM src |> SELECT v AS local_v |> SELECT * REPLACE (1 AS COLUMN(v), 2 AS local_v)
            ); FROM one |> SELECT 1 AS a |> CALL f(a)",
            "replaced more than once",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
                FROM src |> RENAME k AS w
            ); FROM one |> SELECT 1 AS a |> CALL f(a)",
            "does not exist",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
                FROM src |> SELECT * REPLACE (1 AS k)
            ); FROM one |> SELECT 1 AS a |> CALL f(a)",
            "does not exist",
        ),
    ] {
        let errors = pass::errors(query);
        assert!(
            errors.iter().any(|e| e.0.contains(expected)),
            "expected `{expected}` in {errors:?} for:\n{query}"
        );
    }
}

#[tokio::test]
async fn unpivot_column_selectors() {
    let plural = "CREATE TABLE FUNCTION melt(src ANY TABLE, ks COLUMNS OF src) AS (
            FROM src
            |> UNPIVOT (amount FOR measure IN (COLUMNS(ks)))
            |> ORDER BY measure
        );
        FROM one |> SELECT 1 AS id, 10 AS q1, 20 AS q2 |> CALL melt([q1, q2])";
    let text = pass::table_text(plural).await;
    assert!(text.contains("| 1  | 10     | q1      |"), "{text}");
    assert!(text.contains("| 1  | 20     | q2      |"), "{text}");

    let labeled = "CREATE TABLE FUNCTION melt_two(
            src ANY TABLE,
            a COLUMN<FLOAT64> OF src,
            b COLUMN<FLOAT64> OF src
        ) AS (
            FROM src
            |> UNPIVOT (amount FOR measure IN (COLUMN(a), COLUMN(b) AS 'second'))
            |> ORDER BY measure
        );
        FROM one |> SELECT 1 AS id, 10 AS first, 20.5 AS other
        |> CALL melt_two(first, other)";
    let text = pass::table_text(labeled).await;
    assert!(text.contains("| 1  | 10.0   | first   |"), "{text}");
    assert!(text.contains("| 1  | 20.5   | second  |"), "{text}");

    // Empty COLUMNS(ks) alongside another column works, and non-unpivoted columns keep selector
    // origins in `others`.
    let mixed_empty = "CREATE TABLE FUNCTION melt_mixed(
            src ANY TABLE,
            id_col COLUMN OF src,
            a COLUMN OF src,
            extra COLUMNS OF src DEFAULT []
        ) AS (
            FROM src
            |> UNPIVOT (amount FOR measure IN (COLUMNS(extra), COLUMN(a)))
            |> WHERE id_col = 1
        );
        FROM one |> SELECT 1 AS id, 10 AS q1 |> CALL melt_mixed(id, q1)";
    let text = pass::table_text(mixed_empty).await;
    assert!(text.contains("| 1  | 10     | q1      |"), "{text}");

    for (query, expected) in [
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, ks COLUMNS OF src) AS (
                FROM src |> UNPIVOT (amount FOR measure IN (COLUMNS(ks) AS 'bad'))
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f([a, b])",
            "cannot take a label",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, ks COLUMNS OF src DEFAULT []) AS (
                FROM src |> UNPIVOT (amount FOR measure IN (COLUMNS(ks)))
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f()",
            "at least one column",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, ks COLUMNS OF src) AS (
                FROM src |> UNPIVOT ((v1, v2) FOR measure IN (COLUMNS(ks)))
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f([a, b])",
            "number of output value columns does not match",
        ),
        (
            "CREATE TABLE FUNCTION f(src ANY TABLE, k COLUMN OF src) AS (
                FROM src |> UNPIVOT (amount FOR measure IN (k))
            ); FROM one |> SELECT 1 AS a, 2 AS b |> CALL f(a)",
            "Unrecognized name",
        ),
    ] {
        let errors = pass::errors(query);
        assert!(
            errors.iter().any(|e| e.0.contains(expected)),
            "expected `{expected}` in {errors:?} for:\n{query}"
        );
    }
}
