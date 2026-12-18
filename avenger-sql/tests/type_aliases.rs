mod pass;

const GEOMETRY: &str = include_str!("../../examples/sql-generics/modules/geometry.av.sql");

#[tokio::test]
async fn geometry_uses_both_specializations() {
    let catalog = pass::catalog().with_module(&["geometry"], GEOMETRY);
    let result = pass::run_in(
        &pass::session(),
        &catalog,
        include_str!("../../examples/sql-generics/charts/distances.av.sql"),
    )
    .await
    .unwrap();
    let values: Vec<_> = result
        .iter()
        .flat_map(|b| {
            b.column(0)
                .as_any()
                .downcast_ref::<arrow::array::Float64Array>()
                .unwrap()
                .values()
                .iter()
                .copied()
        })
        .collect();
    assert_eq!(values, [9., 25.]);
}

#[tokio::test]
async fn nested_construction_and_imports() {
    let catalog = pass::catalog().with_module(&["geometry"], GEOMETRY)
        .with_module(&["shapes"], "MODULE shapes; IMPORT PUBLIC MODULE geometry.Vec2 AS Point; CREATE PUBLIC TYPE Body AS STRUCT<pos Point, history ARRAY<Point>>;");
    let sql = "IMPORT MODULE shapes.*; CREATE TYPE P AS Point;
    FROM one_row |> SELECT NEW Body {history: ARRAY<P>[{x:1,y:2}], pos:{Y:3,x:4}} AS b,
    CAST(({x:1,y:NULL}) AS P) AS c,
    STRUCT<a INT64, b STRING> {a:1, b:'test'} AS d, STRUCT {n:5} AS e
    |> SELECT b.pos.x + b.history[OFFSET(0)].y AS v,c.y IS NULL AS valid, d.b,e.n";
    let result = pass::run_in(&pass::session(), &catalog, sql).await.unwrap();
    let text = arrow::util::pretty::pretty_format_batches(&result)
        .unwrap()
        .to_string();
    assert!(
        text.contains("6.0") && text.contains("true") && text.contains("test"),
        "{text}"
    );
}

#[tokio::test]
async fn structural_membership_and_errors() {
    let header = "CREATE TYPE Point AS STRUCT<x FLOAT64, y FLOAT64>; CREATE FUNCTION id<T: Point>(v T) RETURNS T AS (v);";
    let rows = pass::run(&format!(
        "{header} FROM one_row |> SELECT id(STRUCT(1 AS x,2 AS y)).x AS coord"
    ))
    .await
    .unwrap();
    let x = rows[0]
        .column(0)
        .as_any()
        .downcast_ref::<arrow::array::Float64Array>()
        .unwrap();
    assert_eq!(x.value(0), 1.0);
    for (expr, error) in [
        ("id(STRUCT(2.0 AS y,1.0 AS x))", "Inferred T"),
        ("NEW Point {x:1}", "Missing field"),
        ("NEW Point {x:1,X:2}", "Duplicate field"),
        ("NEW Point {x:1,z:2}", "Unknown field"),
        ("id({x:1,y:2})", "infer a type"),
        ("NEW Point {x:'s',y:1}", "expects"),
    ] {
        let errors = pass::errors(&format!("{header} FROM one_row |> SELECT {expr}"));
        assert!(
            errors.iter().any(|e| e.0.contains(error)),
            "{expr}: {errors:?}"
        );
    }
    let sql =
        format!("{header} CREATE TYPE P AS Point; CREATE FUNCTION g<T: Point | P>(v T) AS (v);");
    let analysis = pass::analysis(&sql);
    let duplicate = analysis
        .diagnostics
        .iter()
        .find(|d| d.message.contains("Duplicate bound"))
        .unwrap();
    assert_eq!(&sql[std::ops::Range::<usize>::from(duplicate.range)], "P");
    assert!(duplicate.help.as_deref().unwrap().contains("Point"));
    for (script, error) in [
        ("CREATE TYPE A AS B; CREATE TYPE B AS INT64;", "not a type"),
        (
            "CREATE TYPE A AS ARRAY<INT64>; CREATE TYPE B AS ARRAY<A>;",
            "array",
        ),
        ("CREATE TYPE STRING AS INT64;", "reserved"),
    ] {
        let errors = pass::errors(&format!("{header} {script}"));
        assert!(
            errors.iter().any(|e| e.0.contains(error)),
            "{script}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn type_scope_is_lexical_and_independent_of_calls() {
    let library = "MODULE lib;
        CREATE PUBLIC FUNCTION first_coord(v Point) RETURNS Number AS (v.x);
        CREATE PUBLIC FUNCTION point(v Number) RETURNS Point AS (NEW Point{x:v});
        CREATE PUBLIC TYPE Point AS STRUCT<x Number>;
        CREATE PRIVATE TYPE Number AS FLOAT64;";
    let catalog = pass::catalog()
        .with_module(&["lib"], library)
        .with_module(&["other"], "MODULE other; IMPORT PUBLIC MODULE lib.*;");
    let script = "IMPORT MODULE other.Point; IMPORT MODULE lib.first_coord;
        CREATE TYPE Number AS BOOL;
        FROM one_row |> SELECT first_coord(NEW Point{x:1}) + first_coord(point(2)) AS result";
    let result = pass::run_in(&pass::session(), &catalog, script)
        .await
        .unwrap();
    assert_eq!(
        result[0].column(0).data_type(),
        &arrow::datatypes::DataType::Float64
    );
    for query in [
        "IMPORT MODULE lib.Number;",
        "IMPORT MODULE lib.Point AS INT64;",
        "CREATE FUNCTION late<T>(v T) AS (CAST(v AS Later)); CREATE TYPE Later AS INT64; FROM one_row |> SELECT late(1);",
    ] {
        assert!(!pass::analysis_in(&catalog, query).diagnostics.is_empty(), "{query}");
    }
    let cyclic = catalog.with_module(
        &["bad"],
        "MODULE bad; CREATE PUBLIC TYPE A AS B; CREATE PRIVATE TYPE B AS STRUCT<a A>;",
    );
    assert!(pass::analysis_in(&cyclic, "IMPORT MODULE bad;")
        .diagnostics
        .iter()
        .any(|e| e.message.contains("Circular type")));
}

#[test]
fn discovery_expands_imported_aliases_before_keying_files() {
    use avenger_sql::{data::file_reads_with_modules, types::googlesql_name};
    let read = |ty: &str, expansion: &str| {
        let sql = format!("MODULE sources; IMPORT MODULE schema AS s; CREATE PUBLIC EXTERNAL TABLE events (n {ty}) OPTIONS(format='CSV',uris=['events.csv']);");
        let tree = avenger_sql_syntax::parse_module(&sql);
        assert!(tree.ok(), "{:?}", tree.diagnostics());
        file_reads_with_modules(&tree.syntax(), |path| {
            (path == ["schema"])
                .then(|| format!("MODULE schema; CREATE PUBLIC TYPE Amount<T = {expansion}> AS T;"))
        })
        .pop()
        .unwrap()
        .files
    };
    let key = read("s.Amount", "INT64");
    assert_eq!(key, read("INT64", "INT64"));
    assert_eq!(key, read("s.Amount<INT64>", "FLOAT64"));
    assert_ne!(key, read("s.Amount", "FLOAT64"));
    assert_eq!(googlesql_name(key.columns.unwrap()[0].data_type()), "INT64");
}

#[test]
fn earlier_reader_uses_the_scheduled_tables_declaration_scope() {
    let sql = "CREATE VIEW previous AS FROM avenger.previous.positions |> SELECT p.x AS x;
          CREATE TYPE Position AS STRUCT<x FLOAT64, y FLOAT64>;
          CREATE TABLE positions (p Position) OPTIONS (every='frame') AS (
              FROM one_row |> SELECT NEW Position {x:1,y:2} AS p
          );
          FROM previous";
    let errors = pass::errors(sql);
    assert!(errors.is_empty(), "{errors:?}");
}

#[tokio::test]
async fn array_evidence_and_bounds_share_structural_equality() {
    let text = "CREATE TYPE Point AS STRUCT<x FLOAT64, y FLOAT64>;
        CREATE FUNCTION pick<T: ARRAY<Point>>(a T, b T) RETURNS T AS (a);
        FROM one_row |> SELECT pick([STRUCT(1.0 AS X,2.0 AS Y)], [NEW Point{x:3, y:4}]) AS points";
    let rows = pass::run(text).await.unwrap();
    assert_eq!(rows[0].num_rows(), 1);
    let incompatible = text.replace("1.0 AS X", "1.0 AS other");
    assert!(!pass::errors(&incompatible).is_empty());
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

    let large = format!(
        "CREATE TYPE Pair<T> AS STRUCT<x T,y T>; CREATE TYPE Huge AS {}INT64{};",
        "Pair<".repeat(16),
        ">".repeat(16)
    );
    assert!(pass::errors(&large)
        .iter()
        .any(|e| e.0.contains("too large")));

    let mut wrappers =
        String::from("CREATE TYPE Unused<A,B> AS INT64; CREATE TYPE W0<T> AS Unused<T,T>;");
    for i in 1..20 {
        wrappers.push_str(&format!(
            "CREATE TYPE W{i}<T> AS Unused<W{0}<T>, W{0}<T>>;",
            i - 1
        ));
    }
    assert!(pass::errors(&wrappers).is_empty());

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
fn wildcard_paths_share_a_definition_but_cannot_hide_a_cycle() {
    let catalog = pass::catalog()
        .with_module(
            &["geo"],
            "MODULE geo; CREATE PUBLIC TYPE Point AS STRUCT<x FLOAT64>;",
        )
        .with_module(&["a"], "MODULE a; IMPORT PUBLIC MODULE Geo.Point;")
        .with_module(&["b"], "MODULE b; IMPORT PUBLIC MODULE geo.Point;");
    let imports = "IMPORT MODULE a.*; IMPORT MODULE b.*;";
    let analysis = pass::analysis_in(&catalog, &format!("{imports} DECLARE p Point;"));
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let cycle = pass::analysis_in(
        &catalog,
        &format!("{imports} CREATE TYPE Point AS STRUCT<origin Point>;"),
    );
    assert!(
        cycle
            .diagnostics
            .iter()
            .any(|d| d.message.contains("Point -> Point")),
        "{:?}",
        cycle.diagnostics
    );
}

#[tokio::test]
async fn a_struct_of_literals_is_one_value_for_an_aggregate() {
    let sql = "CREATE TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>;
        CREATE AGGREGATE FUNCTION shift_sum(v Vec2, delta Vec2 NOT AGGREGATE) AS (
            NEW Vec2 { x: SUM(v.x) + delta.x, y: SUM(v.y) + delta.y }
        );
        FROM UNNEST(ARRAY<Vec2>[{ x: 1, y: 2 }]) AS p
        |> AGGREGATE shift_sum(p, NEW Vec2 { x: 3, y: 4 }) AS total
        |> SELECT total.x + total.y AS value";
    let rows = pass::run(sql).await.unwrap();
    assert_eq!(
        rows[0]
            .column(0)
            .as_any()
            .downcast_ref::<arrow::array::Float64Array>()
            .unwrap()
            .value(0),
        10.
    );
    let per_row = sql.replace("x: 3", "x: p.x");
    assert!(pass::errors(&per_row)
        .iter()
        .any(|e| e.0.contains("one value")));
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

#[tokio::test]
async fn generic_destinations_shadow_unqualified_aliases() {
    let catalog = pass::catalog().with_module(&["m"], "MODULE m; CREATE PUBLIC TYPE T AS FLOAT64;");
    let sql = "IMPORT MODULE m; CREATE TYPE T AS STRING;
        CREATE FUNCTION g<T>(v T) AS (STRUCT(CAST('23' AS T) AS x, CAST('23' AS m.T) AS y));
        FROM one_row |> SELECT g(1).x AS x, g(1).y AS y";
    let result = pass::run_in(&pass::session(), &catalog, sql).await.unwrap();
    let schema = result[0].schema();
    assert_eq!(
        schema.field(0).data_type(),
        &arrow::datatypes::DataType::Int64
    );
    assert_eq!(
        schema.field(1).data_type(),
        &arrow::datatypes::DataType::Float64
    );
    assert!(!pass::errors("CREATE TYPE T AS STRUCT<x INT64>; CREATE FUNCTION g<T>(v T) AS (NEW T{x:1}); FROM one_row |> SELECT g(STRUCT(1 AS x))").is_empty());
}

#[tokio::test]
async fn typed_braces_match_by_name_and_emit_in_declaration_order() {
    let sql = "CREATE FUNCTION bounds<T>(v T) AS (STRUCT<lo T, hi T> {hi:NULL, lo:v});
        CREATE FUNCTION pair<T>(v T) AS (STRUCT<lo T, hi T>(v, NULL));
        FROM one_row |> SELECT bounds(7) AS a, pair(7) AS b,
            STRUCT<lo INT64, hi INT64> {hi: NULL, lo: 7} AS c";
    let rows = pass::run(sql).await.unwrap();
    let batch = &rows[0];
    assert_eq!(batch.column(0), batch.column(1));
    assert_eq!(batch.column(0), batch.column(2));
    let arrow::datatypes::DataType::Struct(fields) = batch.column(0).data_type() else {
        panic!()
    };
    assert_eq!(fields[0].name(), "lo");
    assert_eq!(fields[1].data_type(), &arrow::datatypes::DataType::Int64);
}

#[tokio::test]
async fn aliases_expand_in_their_defining_scope_and_substitute_once() {
    use arrow::datatypes::DataType;
    let catalog = pass::catalog()
        .with_module(
            &["g"],
            "MODULE g;
            CREATE PUBLIC TYPE Reversed<X,Y> AS Pair<Y,X>;
            CREATE PUBLIC TYPE Pair<X = Number, Y = DATE> AS STRUCT<a X,b Y>;
            CREATE PRIVATE TYPE Number AS FLOAT64;",
        )
        .with_module(&["lib"], "MODULE lib; IMPORT PUBLIC MODULE g.Pair AS P;");
    let sql = "IMPORT MODULE lib.*; IMPORT MODULE g AS geo; CREATE TYPE Number AS BOOL;
        CREATE TYPE Id<A> AS A; CREATE TYPE Qualified<Geo> AS geo.Pair<Geo>;
        FROM one_row |> SELECT NEW P{a:1,b:NULL} AS p,
        NEW geo.Reversed<INT64, STRING>{b:3,a:'x'} AS r,
        NEW Qualified<Id<Id<INT64>>>{a:2,b:NULL} AS q
        |> SELECT p.a, r.a AS s, r.b AS i, q.a AS n, q.b AS d";
    let rows = pass::run_in(&pass::session(), &catalog, sql).await.unwrap();
    let schema = rows[0].schema();
    let fields = schema
        .fields()
        .iter()
        .map(|f| f.data_type().clone())
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            DataType::Float64,
            DataType::Utf8View,
            DataType::Int64,
            DataType::Int64,
            DataType::Date32
        ]
    );
}

#[test]
fn validate_parameters_defaults_and_all_written_arguments() {
    for (sql, message, span) in [
        ("CREATE TYPE A<T,t> AS INT64;", "Duplicate", "t"),
        ("CREATE TYPE A<T=INT64,U> AS T;", "precede", "U"),
        (
            "CREATE TYPE T AS DATE; CREATE TYPE A<T=T> AS T;",
            "concrete",
            "T",
        ),
        ("CREATE TYPE A<T=U,U=DATE> AS T;", "concrete", "U"),
        ("CREATE TYPE A<T=Missing> AS T;", "not a type", "Missing"),
        ("CREATE TYPE A<T=A<DATE>> AS T;", "Circular", "A<DATE>"),
        (
            "CREATE TYPE A<T> AS A<ARRAY<T>>;",
            "Circular",
            "A<ARRAY<T>>",
        ),
        ("CREATE TYPE A<T> AS T<INT64>;", "cannot take", "<INT64>"),
        (
            "CREATE TYPE A<T> AS T; CREATE TYPE B AS A;",
            "expects 1",
            "A",
        ),
        (
            "CREATE TYPE A AS DATE; CREATE TYPE B AS A<DATE>;",
            "expects 0",
            "<DATE>",
        ),
        (
            "CREATE TYPE A<T=ARRAY<INT64>> AS ARRAY<T>;",
            "array",
            "ARRAY<T>",
        ),
        (
            "CREATE TYPE A<T> AS INT64; CREATE TYPE B AS A<Missing>;",
            "not a type",
            "Missing",
        ),
        (
            "CREATE TYPE A<T> AS INT64; CREATE TYPE B AS A<B>;",
            "Circular",
            "B",
        ),
    ] {
        let errors = pass::errors(sql);
        assert!(
            errors.iter().any(|e| e.0.contains(message) && e.1 == span),
            "{sql} {errors:?}"
        );
    }
}

#[test]
fn erased_types_are_checked_as_sql_but_do_not_cross_the_external_boundary() {
    let sql = "CREATE TYPE FirstOf<A,B> AS A;
        CREATE FUNCTION f(a FirstOf<INT64,STRUCT<INT64>>) RETURNS INT64 LANGUAGE js AS 'return 1n;'";
    let errors = pass::errors(sql);
    assert!(
        !errors.iter().any(|e| e.0.contains("unique named fields")),
        "{errors:?}"
    );
    let bad = sql.replace("INT64,STRUCT<INT64>", "STRUCT<INT64>,INT64");
    assert!(pass::errors(&bad)
        .iter()
        .any(|e| e.0.contains("unique named fields")));
    assert!(pass::errors(&sql.replace("STRUCT<INT64>", "Missing"))
        .iter()
        .any(|e| e.0.contains("not a type")));
}
