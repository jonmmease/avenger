use crate::pass;

const GEOMETRY: &str = include_str!("../../../examples/sql-generics/modules/geometry.av.sql");

#[tokio::test]
async fn geometry_uses_both_specializations() {
    let catalog = pass::catalog().with_module(&["geometry"], GEOMETRY);
    let result = pass::run_in(
        &pass::session(),
        &catalog,
        include_str!("../../../examples/sql-generics/charts/distances.av.sql"),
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

#[tokio::test]
async fn alias_signatures_supply_structural_evidence_and_body_uses_read_it() {
    let catalog = pass::catalog().with_module(
        &["geo"],
        "MODULE geo;
        CREATE PUBLIC TYPE Vec<X = FLOAT64> AS STRUCT<x X, y X>;",
    );
    let sql = "IMPORT MODULE geo;
        CREATE TYPE Id<X> AS X;
        CREATE FUNCTION copy_x<T>(v T) AS (NEW Id<T>{x:v.x});
        CREATE FUNCTION flip<T>(v geo.Vec<T>) RETURNS geo.Vec<T> AS (
            NEW geo.Vec<T> {y:v.x, x:v.y});
        CREATE FUNCTION is_vec<T,U>(v T, n U) AS (T IS geo.Vec<U>);
        CREATE TABLE FUNCTION xs<T>(src ANY TABLE, p COLUMN<geo.Vec<T>> OF src)
            RETURNS TABLE<val T> AS (FROM src
            |> IF T IS INT64 THEN (|> SELECT COLUMN(p).x AS val)
            ELSE (|> SELECT NEW geo.Vec<T,T>{x:NULL} AS val));
        FROM one_row |> SELECT flip(NEW geo.Vec<INT64>{x:2,y:4}) AS a,
          flip(STRUCT(1 AS x, 2.5 AS y)) AS b, NEW geo.Vec{x:1,y:2} AS c
        |> SELECT a, b, is_vec(a,1) AS yes, is_vec(c,1) AS nope, copy_x(STRUCT(3 AS x)) AS d";
    let rows = pass::run_in(&pass::session(), &catalog, sql).await.unwrap();
    let text = arrow::util::pretty::pretty_format_batches(&rows)
        .unwrap()
        .to_string();
    assert!(
        text.contains("x: 4")
            && text.contains("2.5")
            && text.contains("true")
            && text.contains("false"),
        "{text}"
    );
    let query = format!(
        "{} |> CALL xs(a)",
        sql.split("|> SELECT a,").next().unwrap()
    );
    let rows = pass::run_in(&pass::session(), &catalog, &query)
        .await
        .unwrap();
    assert_eq!(
        rows[0].column(0).data_type(),
        &arrow::datatypes::DataType::Int64
    );
}

#[test]
fn discarded_applications_are_checked_without_contributing_evidence() {
    let header = "CREATE TYPE Unused<A> AS INT64;
        CREATE TYPE Items<B> AS ARRAY<B>;
        CREATE TYPE Erased<X> AS Unused<Items<X>>;";
    for (body, expected) in [
        (
            "CREATE FUNCTION f<T>(x Unused<T>) AS (x);",
            "must occur in an input",
        ),
        (
            "CREATE FUNCTION f<T>(v T, n Unused<Items<T>>) AS (v); FROM one_row |> SELECT f([1],2)",
            "cannot hold arrays",
        ),
        (
            "CREATE FUNCTION f<T>(v T, n Erased<T>) AS (v); FROM one_row |> SELECT f([1],2)",
            "cannot hold arrays",
        ),
        (
            "CREATE FUNCTION f<T>(v T) RETURNS Items<T> AS ([v]); FROM one_row |> SELECT f([1])",
            "cannot hold arrays",
        ),
        (
            "CREATE FUNCTION f<T>(v T) AS (NEW Items<T>{x:v});",
            "NEW requires",
        ),
        (
            "CREATE FUNCTION f<T>(v T) AS (ARRAY<Items<T>>[]);",
            "cannot hold arrays",
        ),
        ("CREATE FUNCTION f<T>(v T) AS (NEW T{x:v});", "NEW requires"),
        (
            "CREATE FUNCTION f<T>(v T) AS (NEW Items<T,T>{x:v});",
            "expects 1",
        ),
    ] {
        let errors = pass::errors(&format!("{header} {body}"));
        assert!(
            errors.iter().any(|e| e.0.contains(expected)),
            "{body} {errors:?}"
        );
    }
    let sql = format!(
        "{header}
        CREATE TABLE FUNCTION tf<T>(src ANY TABLE, p COLUMN<T> OF src,
            u Erased<T> DEFAULT 1) AS (FROM src);
        FROM one_row |> SELECT [1] AS xs, 1 AS n |> CALL tf(n)"
    );
    let a = pass::analysis(&sql);
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    let (_, fields) = a.model.selector_scopes.last().unwrap();
    assert_eq!(
        fields
            .iter()
            .map(|(col, _)| col.name.as_str())
            .collect::<Vec<_>>(),
        ["n"]
    );
}

#[test]
fn private_alias_arguments_must_be_available_before_the_view() {
    let sql = "CREATE TYPE Cell<X> AS STRUCT<v X>;
        CREATE COMPONENT label<T>(v T NOT AGGREGATE) BEGIN
          DECLARE p Cell<T> DEFAULT NEW Cell<T>{v:v};
          FROM one_row |> AGGREGATE mark_text(text=>CAST(p.v AS STRING)) AS chart;
        END;
        FROM one_row |> SELECT label(1) AS chart";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    let late = sql
        .replace("v T NOT AGGREGATE", "v T")
        .replace(
            "FROM one_row |> AGGREGATE mark_text",
            "FROM GROUP ROWS |> AGGREGATE mark_text",
        )
        .replace(
            "FROM one_row |> SELECT label(1)",
            "FROM t |> AGGREGATE label(x)",
        );
    let errors = pass::errors(&late);
    assert!(
        errors
            .iter()
            .any(|e| e.0.contains("only known in the view")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn geometry_defaults_and_explicit_arguments() {
    use arrow::{
        array::{BooleanArray, Int64Array},
        datatypes::DataType,
    };
    let catalog = pass::catalog().with_module(&["geometry"], GEOMETRY);
    let rows = pass::run_in(
        &pass::session(),
        &catalog,
        include_str!("../../../examples/sql-generics/charts/coordinates.av.sql"),
    )
    .await
    .unwrap();
    let batch = &rows[0];
    assert_eq!(batch.column(0).data_type(), &DataType::Float64);
    for (i, expected) in [(1, 7), (2, 3)] {
        assert_eq!(
            batch
                .column(i)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            expected
        );
    }
    assert!(batch
        .column(3)
        .as_any()
        .downcast_ref::<BooleanArray>()
        .unwrap()
        .value(0));
}

#[tokio::test]
async fn struct_type_expand_except_and_field_projection() {
    let query = "
        CREATE TYPE Vec2<T = FLOAT64> AS STRUCT<x T, y T>;
        CREATE TYPE Body AS STRUCT<Vec2.*, r FLOAT64>;
        CREATE TYPE RockBody AS STRUCT<Body.*, angle FLOAT64>;
        CREATE TYPE Point3D AS STRUCT<Body.* EXCEPT (r), z FLOAT64>;
        CREATE TYPE JustPos AS STRUCT<Body.x, Body.y, z FLOAT64>;
        CREATE TYPE Renamed AS STRUCT<px Body.x, py Vec2<INT64>.y>;
        CREATE TYPE Ship AS STRUCT<pos Body, tag STRING>;
        CREATE TYPE ShipX AS STRUCT<Ship.pos.x, Ship.tag>;
        CREATE TYPE Circle<T = FLOAT64> AS STRUCT<Vec2<T>.*, r T>;

        DECLARE dx Body.x DEFAULT 2.5;
        DECLARE xs ARRAY<Body.x> DEFAULT [CAST(1 AS Body.x), dx];

        CREATE FUNCTION get_x(p STRUCT<Body.* EXCEPT (r), ...>) RETURNS Body.x AS (p.x);
        CREATE FUNCTION only_x(p STRUCT<Body.x, ...>) RETURNS FLOAT64 AS (p.x);

        CREATE TABLE FUNCTION step_pos(
            src ANY TABLE,
            step FLOAT64,
            pos COLUMN<STRUCT<Vec2.*, ...>> OF src DEFAULT pos
        ) AS (
            FROM src
            |> SET COLUMN(pos).x = pos.x + step
        );

        FROM one_row
        |> SELECT
            NEW RockBody { x: 1.0, y: 2.0, r: 5.0, angle: 0.25 } AS rock,
            NEW Point3D { x: 3.0, y: 4.0, z: 5.0 } AS p3,
            NEW JustPos { x: 6.0, y: 7.0, z: 8.0 } AS jp,
            NEW Renamed { px: dx, py: 9 } AS ren,
            NEW ShipX { x: 10.0, tag: 'ok' } AS sx,
            NEW Circle<INT64> { x: 2, y: 3, r: 4 } AS ci,
            STRUCT<Body.* EXCEPT (r), z FLOAT64>(11.0, 12.0, 13.0) AS ctor,
            STRUCT<Body.x, z FLOAT64> { z: 15.0, x: 14.0 } AS braced
        |> CALL step_pos(dx, pos => rock)
        |> SELECT
            get_x(rock) AS rx,
            only_x(p3) AS px3,
            rock.angle AS angle,
            jp.z AS jz,
            ren.py AS rpy,
            sx.tag AS stag,
            ci.r AS cir,
            xs[OFFSET(0)] AS x0,
            ctor.z AS cz,
            braced.x AS bx
    ";
    let text = pass::table_text(query).await;
    assert!(
        text.contains("| 3.5 | 3.0 | 0.25  | 8.0 | 9   | ok   | 4   | 1.0 | 13.0 | 14.0 |"),
        "{text}"
    );

    // Module-qualified struct expansion and field projection (alongside unchanged module.Type).
    let catalog = pass::catalog().with_module(&["geometry"], GEOMETRY);
    let mod_sql = "
        IMPORT MODULE geometry;
        CREATE TYPE Circle AS STRUCT<geometry.Vec2.*, r FLOAT64>;
        CREATE TYPE OnlyX AS STRUCT<geometry.Vec2.x, label STRING>;
        CREATE TYPE Wrapped AS STRUCT<geometry.Vec2>;
        FROM one_row
        |> SELECT
            NEW Circle { x: 1.0, y: 2.0, r: 3.0 } AS c,
            NEW OnlyX { x: 4.0, label: 'hi' } AS ox,
            STRUCT<geometry.Vec2>(NEW geometry.Vec2 { x: 5.0, y: 6.0 }) AS w
        |> SELECT c.r AS r, ox.x AS ox, ox.label AS label
    ";
    let batches = pass::run_in(&pass::session(), &catalog, mod_sql)
        .await
        .unwrap();
    assert_eq!(batches[0].num_columns(), 3);
}

#[test]
fn struct_type_expand_and_projection_errors() {
    for (query, expected) in [
        (
            "CREATE TYPE Scalar AS FLOAT64; CREATE TYPE Bad AS STRUCT<Scalar.*, z FLOAT64>;",
            "Cannot expand fields of a non-STRUCT type",
        ),
        (
            "CREATE TYPE Wrap<T> AS STRUCT<T.*, id INT64>;",
            "Cannot expand fields of a type parameter",
        ),
        (
            "CREATE TYPE Bad<T> AS STRUCT<T.x, id INT64>;",
            "Cannot access field on type parameter T",
        ),
        (
            "CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64>;
             CREATE TYPE Bad AS STRUCT<Body.* EXCEPT (missing)>;",
            "Struct has no field named missing",
        ),
        (
            "CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64>;
             CREATE TYPE Bad AS STRUCT<Body.* EXCEPT (y, y)>;",
            "Duplicate field y in EXCEPT",
        ),
        (
            "CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64>;
             CREATE TYPE Bad AS STRUCT<Body.*, x INT64>;",
            "Duplicate field x in STRUCT",
        ),
        (
            "CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64>;
             CREATE TYPE Bad AS STRUCT<Body.x, Body.x>;",
            "Duplicate field x in STRUCT",
        ),
        (
            "CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64>;
             CREATE TYPE Bad AS STRUCT<Body.missing>;",
            "Struct has no field named missing",
        ),
        (
            "CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64>;
             CREATE FUNCTION f(p STRUCT<Body.*, x INT64, ...>) AS (p.x);",
            "Duplicate field x in open STRUCT bound",
        ),
        (
            "CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64>;
             FROM one_row |> SELECT STRUCT<Body.*, ...>(1.0, 2.0);",
            "Open STRUCT<..., ...> bounds are only valid in SQL input parameters",
        ),
    ] {
        let errors = pass::errors(query);
        assert!(
            errors.iter().any(|e| e.0.contains(expected)),
            "expected `{expected}` in {errors:?} for:\n{query}"
        );
    }

    // Ambiguity between `module.Type` and local `Type.field`.
    let catalog = pass::catalog().with_module(&["geometry"], GEOMETRY);
    let ambig = "
        IMPORT MODULE geometry;
        CREATE TYPE geometry AS STRUCT<Vec2 FLOAT64>;
        CREATE TYPE Bad AS STRUCT<geometry.Vec2>;
    ";
    let errors = pass::analysis_in(&catalog, ambig).diagnostics;
    assert!(
        errors.iter().any(|e| e
            .message
            .contains("Ambiguous type or struct field reference geometry.Vec2")),
        "expected ambiguity error in {errors:?}"
    );
}
