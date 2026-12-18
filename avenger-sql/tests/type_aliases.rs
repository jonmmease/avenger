mod pass;

#[test]
fn discovery_expands_imported_aliases_before_keying_files() {
    use avenger_sql::{data::file_reads_with_modules, types::googlesql_name};
    let read = |ty: &str, expansion: &str| {
        let sql = format!("MODULE sources; IMPORT MODULE schema AS s; CREATE PUBLIC EXTERNAL TABLE events (n {ty}) OPTIONS(format='CSV',uris=['events.csv']);");
        let tree = avenger_sql_syntax::parse_module(&sql);
        assert!(tree.ok(), "{:?}", tree.diagnostics());
        file_reads_with_modules(&tree.syntax(), |path| {
            (path == ["schema"])
                .then(|| format!("MODULE schema; CREATE PUBLIC TYPE Amount AS {expansion};"))
        })
        .pop()
        .unwrap()
        .files
    };
    let key = read("s.Amount", "INT64");
    assert_eq!(key, read("INT64", "INT64"));
    assert_ne!(key, read("s.Amount", "FLOAT64"));
    assert_eq!(googlesql_name(key.columns.unwrap()[0].data_type()), "INT64");
}

#[test]
fn earlier_reader_uses_the_scheduled_tables_declaration_scope() {
    let sql = "CREATE VIEW previous AS FROM avenger.previous.positions |> SELECT p.x AS x;
          CREATE TYPE Position AS STRUCT<x FLOAT64, y FLOAT64>;
          CREATE TABLE positions (p Position) OPTIONS (every='frame') AS (
              FROM one_row |> SELECT STRUCT(1.0 AS x, 2.0 AS y) AS p
          );
          FROM previous";
    let errors = pass::errors(sql);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn aliases_cannot_hide_unnamed_external_fields() {
    let sql = "CREATE TYPE Anonymous AS STRUCT<INT64>;
        CREATE FUNCTION f(a ARRAY<Anonymous>) RETURNS INT64 LANGUAGE js AS 'return 1n;'";
    let errors = pass::errors(sql);
    assert!(
        errors.iter().any(|e| e.0.contains("unique named fields")),
        "{errors:?}"
    );
}

#[test]
fn report_a_broken_definition_once_and_bound_repeated_expansion() {
    let errors = pass::errors(
        "CREATE TYPE X AS Missing; FROM one_row |> SELECT CAST(NULL AS X), CAST(NULL AS X)",
    );
    assert_eq!(
        errors.iter().filter(|e| e.1 == "Missing").count(),
        1,
        "{errors:?}"
    );

    // A small number of declarations can describe billions of fields.
    let mut sql = String::from("CREATE TYPE P0 AS INT64;");
    for i in 0..32 {
        sql.push_str(&format!(
            "CREATE TYPE P{} AS STRUCT<x P{i}, y P{i}>;",
            i + 1
        ));
    }
    let errors = pass::errors(&sql);
    assert!(
        errors.iter().any(|e| e.0.contains("too large")),
        "{errors:?}"
    );
}

#[test]
fn aliases_in_bounds_share_the_expanded_type() {
    let sql = "CREATE TYPE Point AS STRUCT<x FLOAT64, y FLOAT64>;
        CREATE FUNCTION identity_of<T: Point>(v T) RETURNS T AS (v);
        FROM one_row |> SELECT identity_of(NULL).x AS x";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    let dup = sql.replace("T: Point", "T: Point | STRUCT<X FLOAT64, y FLOAT64>");
    assert!(pass::errors(&dup)
        .iter()
        .any(|e| e.0.contains("Duplicate bound")));
}
