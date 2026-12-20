//! The type `GEOMETRY`: the functions between a geometry and its well-known binary, and the
//! places of a script that write or keep the type.

mod pass;

use avenger_chart::{charts_from_arrow, proto::node, Chart, Decode, LayerRef};

use std::sync::Arc;

use arrow::{
    array::{BinaryArray, RecordBatch},
    datatypes::{DataType, Field, Schema},
};
use datafusion::datasource::MemTable;

/// The hex text of the little-endian well-known binary of the point at `x` and `y`.
fn wkb(x: f64, y: f64) -> String {
    let mut bytes = vec![1u8, 1, 0, 0, 0];
    bytes.extend(x.to_le_bytes());
    bytes.extend(y.to_le_bytes());
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The expression of the point at `x` and `y`.
fn point(x: f64, y: f64) -> String {
    format!("ST_GeomFromWKB(FROM_HEX('{}'))", wkb(x, y))
}

/// The literal of the hex text of a point, as a query gives it.
fn hex(x: f64, y: f64) -> String {
    format!("'{}'", wkb(x, y))
}

/// The hex text of the geometry `text`, as a literal, or `NULL`.
async fn read(text: &str) -> String {
    let array = pass::value(&format!("TO_HEX(ST_AsBinary({text}))"))
        .await
        .unwrap_or_else(|e| panic!("{text}: {e:?}"));
    pass::values::literal(&array, 0)
}

fn error(text: &str) -> String {
    let errors = pass::errors(&format!("FROM one |> SELECT {text} AS v"));
    assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    errors[0].0.clone()
}

/// The errors of the run of the expression `text`.
async fn run_error(text: &str) -> String {
    match pass::value(text).await {
        Ok(_) => panic!("{text}: no error"),
        Err(errors) => format!("{errors:?}"),
    }
}

/// The first row of the result of the script `text`, each value as a literal.
async fn first_row(text: &str) -> Vec<String> {
    let batches = pass::run(text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e:?}"));
    (batches[0].columns().iter())
        .map(|column| pass::values::literal(column, 0))
        .collect()
}

fn script_errors(text: &str) -> Vec<String> {
    (pass::errors(text).into_iter())
        .map(|(message, _)| message)
        .collect()
}

#[tokio::test]
async fn a_geometry_gives_the_bytes_that_it_read() {
    assert_eq!(read(&point(1.0, 2.0)).await, hex(1.0, 2.0));
    assert_eq!(read("ST_GeomFromWKB(NULL)").await, "NULL");
    // The bytes of each row of a column.
    let rows = pass::table_text(&format!(
        "FROM UNNEST(['{}', '{}']) AS h \
         |> SELECT TO_HEX(ST_AsBinary(ST_GeomFromWKB(FROM_HEX(h)))) = h AS same",
        wkb(1.0, 2.0),
        wkb(3.0, 4.0)
    ))
    .await;
    let rows: Vec<&str> = rows.lines().skip(3).take(2).collect();
    assert_eq!(rows, ["| true |", "| true |"]);
}

#[tokio::test]
async fn bytes_that_are_not_well_known_binary_are_an_error() {
    let errors = pass::value("ST_AsBinary(ST_GeomFromWKB(b'abc'))")
        .await
        .expect_err("the bytes are no geometry");
    assert!(
        errors[0].contains("ST_GeomFromWKB takes well-known binary"),
        "{errors:?}"
    );
}

#[test]
fn geometry_and_bytes_are_separate_types() {
    assert_eq!(
        error("ST_AsBinary(b'abc')"),
        "no form of ST_AsBinary takes (BYTES); its forms are ST_AsBinary(geometry: GEOMETRY) -> \
         BYTES"
    );
    assert_eq!(
        error(&format!("TO_HEX({})", point(1.0, 2.0))),
        "no form of TO_HEX takes (GEOMETRY); its forms are TO_HEX(bytes: BYTES) -> STRING"
    );
}

#[tokio::test]
async fn a_column_with_the_extension_is_a_geometry() {
    // One point as well-known binary, in a column whose field names `geoarrow.wkb`.
    let mut bytes = vec![1u8, 1, 0, 0, 0];
    bytes.extend(3.0f64.to_le_bytes());
    bytes.extend(4.0f64.to_le_bytes());
    let field = Field::new("geometry", DataType::Binary, true).with_metadata(
        [(
            "ARROW:extension:name".to_string(),
            "geoarrow.wkb".to_string(),
        )]
        .into(),
    );
    let schema = Arc::new(Schema::new(vec![field]));
    let column = Arc::new(BinaryArray::from_vec(vec![bytes.as_slice()]));
    let batch = RecordBatch::try_new(schema.clone(), vec![column]).unwrap();
    let table = Arc::new(MemTable::try_new(schema, vec![vec![batch]]).unwrap());
    let catalog = pass::catalog().with_table(&["shapes"], table);
    let run = |text: &'static str| {
        let catalog = &catalog;
        async move { pass::run_in(&pass::session(), catalog, text).await }
    };
    let batches = run("FROM shapes |> SELECT TO_HEX(ST_AsBinary(geometry)) AS v")
        .await
        .unwrap();
    assert_eq!(
        pass::values::literal(batches[0].column(0), 0),
        hex(3.0, 4.0)
    );
    // A function of BYTES does not take the column, and the column casts to no other type.
    for (text, message) in [
        (
            "FROM shapes |> SELECT TO_HEX(geometry) AS v",
            "no form of TO_HEX takes (GEOMETRY)",
        ),
        (
            "FROM shapes |> SELECT TO_HEX(COALESCE(geometry, NULL)) AS v",
            "no form of TO_HEX takes (GEOMETRY)",
        ),
        (
            "FROM shapes |> SELECT TO_HEX(STRUCT(geometry AS g).g) AS v",
            "no form of TO_HEX takes (GEOMETRY)",
        ),
        (
            "FROM shapes |> SELECT CAST(geometry AS BYTES) AS v",
            "Invalid cast from GEOMETRY to BYTES",
        ),
    ] {
        let errors = run(text).await.expect_err(text);
        assert!(errors[0].contains(message), "{text}: {errors:?}");
    }
}

#[tokio::test]
async fn a_function_of_a_script_returns_a_geometry() {
    let row = first_row(&format!(
        "CREATE FUNCTION made(h STRING) AS (ST_GeomFromWKB(FROM_HEX(h))); \
         FROM one |> SELECT TO_HEX(ST_AsBinary(made('{}'))) AS v",
        wkb(5.0, 6.0)
    ))
    .await;
    assert_eq!(row, [hex(5.0, 6.0)]);
}

#[tokio::test]
async fn a_script_writes_geometry_as_a_type() {
    // A variable, an alias, a field of a struct, a parameter and a result, each a GEOMETRY that
    // ST_AsBinary reads.
    let row = first_row(&format!(
        "DECLARE home GEOMETRY DEFAULT {home}; \
         DECLARE away GEOMETRY; \
         DECLARE inferred DEFAULT {inferred}; \
         CREATE TYPE shape AS GEOMETRY; \
         CREATE TYPE body AS STRUCT<outline shape, mass FLOAT64>; \
         CREATE FUNCTION pick(first BOOL, a GEOMETRY, b GEOMETRY) RETURNS GEOMETRY AS (\
           IF(first, a, b)); \
         CREATE FUNCTION outline_of(b body) RETURNS shape AS (b.outline); \
         CREATE FUNCTION kind<T>(v T) AS (IF(T IS GEOMETRY, 'geometry', 'other')); \
         FROM one \
         |> SELECT TO_HEX(ST_AsBinary(pick(TRUE, home, inferred))) AS a, \
              ST_AsBinary(away) IS NULL AS b, \
              TO_HEX(ST_AsBinary(pick(FALSE, home, inferred))) AS c, \
              TO_HEX(ST_AsBinary(outline_of(NEW body {{outline: {outline}, mass: 2.0}}))) AS d, \
              ST_AsBinary(pick(TRUE, NULL, home)) IS NULL AS e, kind(home) AS f, kind(1) AS g",
        home = point(20.0, 1.0),
        inferred = point(21.0, 1.0),
        outline = point(30.0, 1.0),
    ))
    .await;
    let expected = [
        hex(20.0, 1.0),
        "TRUE".to_string(),
        hex(21.0, 1.0),
        hex(30.0, 1.0),
        "TRUE".to_string(),
        "'geometry'".to_string(),
        "'other'".to_string(),
    ];
    assert_eq!(row, expected);
}

#[tokio::test]
async fn a_typed_table_keeps_its_geometry_columns() {
    let rows = pass::table_text(&format!(
        "CREATE TABLE spots (id INT64, at_point GEOMETRY, part STRUCT<edge GEOMETRY, n INT64>) \
         AS (FROM UNNEST([STRUCT(1 AS id, '{a}' AS h), STRUCT(2 AS id, '{b}' AS h)]) AS row \
             |> SELECT row.id, ST_GeomFromWKB(FROM_HEX(row.h)) AS at_point, \
                  STRUCT(ST_GeomFromWKB(FROM_HEX(row.h)) AS edge, row.id AS n) AS part); \
         FROM spots \
         |> SELECT id, TO_HEX(ST_AsBinary(at_point)) = TO_HEX(ST_AsBinary(part.edge)) AS same \
         |> ORDER BY id",
        a = wkb(1.0, 0.0),
        b = wkb(2.0, 0.0),
    ))
    .await;
    let rows: Vec<&str> = rows.lines().skip(3).take(2).collect();
    assert_eq!(rows, ["| 1  | true |", "| 2  | true |"]);
    // A geometry casts from no other type, so a column takes no bytes, and gives none.
    assert_eq!(
        script_errors("CREATE TABLE t (g GEOMETRY) AS (FROM one |> SELECT b'abc' AS g); FROM t"),
        ["The column `g` is GEOMETRY, and its query gives BYTES"]
    );
    assert_eq!(
        script_errors(&format!(
            "CREATE TABLE t (g BYTES) AS (FROM one |> SELECT {} AS g); FROM t",
            point(1.0, 1.0)
        )),
        ["The column `g` is BYTES, and its query gives GEOMETRY"]
    );
}

#[tokio::test]
async fn a_value_that_passes_through_an_expression_stays_a_geometry() {
    // Each expression gives a geometry that ST_AsBinary reads: a conditional, a field of a
    // struct, an element of an array, a scalar subquery, and an aggregate.
    let p = |x: f64| point(x, 0.0);
    let cases = [
        (format!("IF(TRUE, {}, NULL)", p(1.0)), 1.0),
        (format!("IF(FALSE, NULL, {})", p(2.0)), 2.0),
        (format!("IFNULL(CAST(NULL AS GEOMETRY), {})", p(3.0)), 3.0),
        (format!("COALESCE(NULL, {})", p(4.0)), 4.0),
        (
            format!("CASE WHEN FALSE THEN {} ELSE {} END", p(0.0), p(5.0)),
            5.0,
        ),
        (
            format!("CASE 2 WHEN 1 THEN {} WHEN 2 THEN {} END", p(0.0), p(6.0)),
            6.0,
        ),
        (format!("STRUCT({} AS p, 1 AS n).p", p(7.0)), 7.0),
        (format!("STRUCT<p GEOMETRY, n INT64>({}, 1).p", p(8.0)), 8.0),
        (format!("({}, 1)._field_1", p(9.0)), 9.0),
        (format!("[{}, {}][OFFSET(1)]", p(0.0), p(10.0)), 10.0),
        (format!("ARRAY<GEOMETRY>[{}][OFFSET(0)]", p(11.0)), 11.0),
        (format!("(FROM one |> SELECT {})", p(12.0)), 12.0),
        (format!("CAST({} AS GEOMETRY)", p(13.0)), 13.0),
        (
            format!("(FROM one |> AGGREGATE ANY_VALUE({}))", p(14.0)),
            14.0,
        ),
    ];
    for (text, x) in cases {
        assert_eq!(read(&text).await, hex(x, 0.0), "{text}");
    }
    assert_eq!(read("CAST(NULL AS GEOMETRY)").await, "NULL");
    // The rows of an array of geometries, and the fields of an array of structs.
    let rows = pass::table_text(&format!(
        "FROM UNNEST([{g}]) AS g \
         |> CROSS JOIN UNNEST([STRUCT({g} AS p, 0 AS i)]) AS s \
         |> SELECT ST_AsBinary(g) = ST_AsBinary(s.p) AS a, ST_AsBinary(p) = ST_AsBinary(g) AS b",
        g = p(1.0),
    ))
    .await;
    assert_eq!(rows.lines().nth(3), Some("| true | true |"), "{rows}");
    // An aggregate collects geometries into an array of them.
    let rows = pass::table_text(&format!(
        "FROM UNNEST(['{}', '{}']) AS h \
         |> AGGREGATE ARRAY_AGG(ST_GeomFromWKB(FROM_HEX(h)) ORDER BY h) AS points \
         |> SELECT TO_HEX(ST_AsBinary(points[OFFSET(1)])) AS v",
        wkb(0.0, 0.0),
        wkb(15.0, 0.0),
    ))
    .await;
    let expected = format!("| {} |", wkb(15.0, 0.0));
    assert_eq!(rows.lines().nth(3), Some(expected.as_str()), "{rows}");
}

#[test]
fn a_geometry_casts_to_no_other_type() {
    let g = point(1.0, 2.0);
    for (text, message) in [
        (
            "CAST('POINT (1 2)' AS GEOMETRY)".to_string(),
            "Invalid cast from STRING to GEOMETRY",
        ),
        (
            "CAST(b'abc' AS GEOMETRY)".to_string(),
            "Invalid cast from BYTES to GEOMETRY",
        ),
        (
            format!("CAST({g} AS STRING)"),
            "Invalid cast from GEOMETRY to STRING",
        ),
        (
            format!("CAST({g} AS BYTES)"),
            "Invalid cast from GEOMETRY to BYTES",
        ),
        (
            format!("IF(TRUE, {g}, b'abc')"),
            "no form of IF takes (BOOL, GEOMETRY, BYTES); its forms are IF(condition: BOOL, \
             true_result: T, else_result: T) -> T where T: ANY",
        ),
    ] {
        assert_eq!(error(&text), message, "{text}");
    }
    let errors = script_errors(
        "CREATE FUNCTION bytes_of(g GEOMETRY) AS (ST_AsBinary(g)); \
         FROM one |> SELECT bytes_of(b'abc') AS v",
    );
    assert_eq!(
        errors,
        [
            "No matching signature for function bytes_of: unable to coerce type BYTES to \
             expected type GEOMETRY"
        ]
    );
}

#[tokio::test]
async fn a_result_of_a_script_names_its_geometry() {
    // The column of a query's result has the extension, through a function and a conditional.
    let batches = pass::run(&format!(
        "CREATE FUNCTION pick(flag BOOL, g GEOMETRY) RETURNS GEOMETRY AS (IF(flag, g, NULL)); \
         FROM one |> SELECT pick(TRUE, {}) AS g",
        point(1.0, 2.0)
    ))
    .await
    .unwrap();
    let schema = batches[0].schema();
    assert_eq!(
        schema.field(0).metadata()["ARROW:extension:name"],
        "geoarrow.wkb"
    );
}

/// The chart of the one row of the script `text`.
async fn chart(text: &str) -> Chart {
    let batches = pass::run(text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e:?}"));
    let column = batches[0].column_by_name("chart").expect("a chart column");
    (charts_from_arrow(column, Decode::Auto).unwrap().remove(0)).expect("a chart")
}

#[tokio::test]
async fn a_canvas_shape_takes_the_geometry_of_a_function() {
    let chart = chart(&format!(
        "FROM UNNEST(['{}', '{}']) AS h \
         |> AGGREGATE mark_canvas_shape(\
              geometry => ST_GeomFromWKB(FROM_HEX(h)), \
              coord => canvas(view_box => [240, 120])) AS chart",
        wkb(10.0, 20.0),
        wkb(50.0, 20.0),
    ))
    .await;
    let Some(node::Node::Plot(plot)) = &chart.root().node else {
        panic!("the root is a plot")
    };
    let layer = LayerRef::of(plot).remove(0);
    assert_eq!(layer.mark().unwrap().name(), "shape");
    let table = chart.table(layer.table().expect("the layer has a table"));
    assert_eq!(table.num_rows(), 2);
    let schema = table.schema();
    let extension = &schema.field(0).metadata()["ARROW:extension:name"];
    assert_eq!(extension, "geoarrow.wkb");
}

#[tokio::test]
async fn a_canvas_shape_takes_a_constant_geometry() {
    // A constant is a column of the mark's table, one geometry for each row of the query.
    let chart = chart(&format!(
        "DECLARE outline GEOMETRY DEFAULT {g}; \
         FROM UNNEST([1, 2, 3]) AS n \
         |> AGGREGATE layer(\
              mark_canvas_shape(geometry => {g}, coord => canvas(view_box => [240, 120])), \
              mark_canvas_shape(geometry => outline, coord => canvas(view_box => [240, 120]))) \
            AS chart",
        g = point(3.0, 4.0),
    ))
    .await;
    let Some(node::Node::Plot(plot)) = &chart.root().node else {
        panic!("the root is a plot")
    };
    for layer in LayerRef::of(plot) {
        let table = chart.table(layer.table().expect("the layer has a table"));
        assert_eq!(table.num_rows(), 3);
        let schema = table.schema();
        let geometry = (schema.fields().iter())
            .find(|field| field.metadata().contains_key("ARROW:extension:name"))
            .expect("a geometry column");
        assert_eq!(geometry.metadata()["ARROW:extension:name"], "geoarrow.wkb");
    }
}

/// The pieces of the geometry of well-known text, in an order that does not depend on how the
/// text orders them: each point, line and ring as its coordinates, a line from its lesser end
/// and a ring from its least point in one direction, with the dimension of the piece.
fn pieces(text: &str) -> Vec<(u8, Vec<Vec<[f64; 2]>>)> {
    use geo_types::{Geometry, LineString};
    use std::str::FromStr;

    fn order(a: &[f64; 2], b: &[f64; 2]) -> std::cmp::Ordering {
        a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1]))
    }
    fn orders(a: &[[f64; 2]], b: &[[f64; 2]]) -> std::cmp::Ordering {
        (a.iter().zip(b).map(|(a, b)| order(a, b)))
            .find(|order| order.is_ne())
            .unwrap_or(a.len().cmp(&b.len()))
    }
    fn line(line: &LineString) -> Vec<[f64; 2]> {
        let mut coords: Vec<[f64; 2]> = line.0.iter().map(|c| [c.x, c.y]).collect();
        if order(&coords[0], &coords[coords.len() - 1]).is_gt() {
            coords.reverse();
        }
        coords
    }
    fn ring(ring: &LineString) -> Vec<[f64; 2]> {
        let mut coords: Vec<[f64; 2]> = ring.0.iter().map(|c| [c.x, c.y]).collect();
        coords.pop();
        let twice: f64 = (0..coords.len())
            .map(|i| {
                let (a, b) = (coords[i], coords[(i + 1) % coords.len()]);
                a[0] * b[1] - b[0] * a[1]
            })
            .sum();
        if twice < 0.0 {
            coords.reverse();
        }
        let least = (0..coords.len())
            .min_by(|a, b| order(&coords[*a], &coords[*b]))
            .unwrap();
        coords.rotate_left(least);
        coords
    }
    fn add(geometry: &Geometry, pieces: &mut Vec<(u8, Vec<Vec<[f64; 2]>>)>) {
        match geometry {
            Geometry::Point(point) => pieces.push((0, vec![vec![[point.x(), point.y()]]])),
            Geometry::LineString(l) => pieces.push((1, vec![line(l)])),
            Geometry::Polygon(polygon) => {
                let mut holes: Vec<_> = polygon.interiors().iter().map(ring).collect();
                holes.sort_by(|a, b| orders(a, b));
                let mut rings = vec![ring(polygon.exterior())];
                rings.extend(holes);
                pieces.push((2, rings));
            }
            Geometry::MultiPoint(points) => {
                (points.iter()).for_each(|point| add(&Geometry::Point(*point), pieces))
            }
            Geometry::MultiLineString(lines) => {
                (lines.iter()).for_each(|line| add(&Geometry::LineString(line.clone()), pieces))
            }
            Geometry::MultiPolygon(polygons) => (polygons.iter())
                .for_each(|polygon| add(&Geometry::Polygon(polygon.clone()), pieces)),
            Geometry::GeometryCollection(parts) => parts.iter().for_each(|part| add(part, pieces)),
            other => panic!("{other:?}"),
        }
    }
    let geometry = wkt::Wkt::<f64>::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"));
    let geometry = Geometry::try_from(geometry).unwrap_or_else(|e| panic!("{text}: {e}"));
    let mut pieces = Vec::new();
    add(&geometry, &mut pieces);
    pieces.sort_by(|a, b| {
        (a.0.cmp(&b.0)).then_with(|| {
            (a.1.iter().zip(&b.1).map(|(a, b)| orders(a, b)))
                .find(|order| order.is_ne())
                .unwrap_or(a.1.len().cmp(&b.1.len()))
        })
    });
    pieces
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

/// Whether two well-known texts are the same geometry: the same type and the same pieces, in
/// any order and from any start, with numbers that differ by rounding.
fn same_shape(a: &str, b: &str) -> bool {
    if [a, b]
        .iter()
        .any(|text| text.contains("EMPTY") || *text == "NULL")
    {
        return a == b;
    }
    let name = |text: &str| text.split('(').next().unwrap().trim().to_string();
    let (pieces_a, pieces_b) = (pieces(a), pieces(b));
    name(a) == name(b)
        && pieces_a.len() == pieces_b.len()
        && pieces_a.iter().zip(&pieces_b).all(|(a, b)| {
            a.0 == b.0
                && a.1.len() == b.1.len()
                && a.1.iter().zip(&b.1).all(|(a, b)| {
                    a.len() == b.len()
                        && (a.iter().zip(b)).all(|(a, b)| close(a[0], b[0]) && close(a[1], b[1]))
                })
        })
}

/// Whether two well-known texts are geometries of the same type with the same pieces, in any
/// order.
fn same_parts(a: &str, b: &str) -> bool {
    let name = |text: &str| text.split('(').next().unwrap().trim().to_string();
    name(a) == name(b) && same_pieces(a, b)
}

/// Whether two well-known texts of collections have the same pieces: the same lines, and
/// polygons of the same regions, where the points of a ring can differ.
fn same_pieces(a: &str, b: &str) -> bool {
    use geo::{Area, BooleanOps};
    use geo_types::{Geometry, GeometryCollection, Polygon};
    use std::str::FromStr;
    use wkt::ToWkt;

    if [a, b].iter().any(|text| text.contains("EMPTY")) {
        return a == b;
    }
    let split = |text: &str| -> (Vec<Polygon>, String) {
        let geometry = wkt::Wkt::<f64>::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        let parts = match Geometry::try_from(geometry) {
            Ok(Geometry::GeometryCollection(parts)) => parts,
            Ok(Geometry::MultiPolygon(polygons)) => {
                GeometryCollection(polygons.into_iter().map(Geometry::Polygon).collect())
            }
            Ok(other) => GeometryCollection(vec![other]),
            Err(_) => panic!("{text}"),
        };
        let (mut polygons, mut others) = (Vec::new(), Vec::new());
        for part in parts {
            match part {
                Geometry::Polygon(polygon) => polygons.push(polygon),
                other => others.push(other),
            }
        }
        let others = Geometry::GeometryCollection(GeometryCollection(others));
        (polygons, others.wkt_string())
    };
    let ((polygons_a, others_a), (mut polygons_b, others_b)) = (split(a), split(b));
    if polygons_a.len() != polygons_b.len() || !same_shape(&others_a, &others_b) {
        return false;
    }
    polygons_a.iter().all(|polygon| {
        let same =
            |other: &Polygon| polygon.xor(other).unsigned_area() <= 1e-6 * polygon.unsigned_area();
        match polygons_b.iter().position(same) {
            Some(i) => {
                polygons_b.swap_remove(i);
                true
            }
            None => false,
        }
    })
}

#[tokio::test]
async fn the_functions_give_the_values_of_postgis() {
    // The intersection of two geometries with a Z has an x and a y only, where PostGIS gives a Z
    // from the Z of the geometries.
    let differences = [(
        "ST_AsText(ST_Intersection(ST_GeomFromText('LINESTRING Z (0 0 0,2 2 4)'), \
         ST_GeomFromText('LINESTRING(0 2,2 0)')))",
        "POINT(1 1)",
    ),
    // A line that another line cuts keeps its M, where PostGIS gives pieces without it.
    (
        "ST_AsText(ST_Split(ST_GeomFromText('LINESTRING ZM(0 0 0 10,4 0 8 20)'), \
         ST_GeomFromText('LINESTRING(2 -1,2 1)')))",
        "GEOMETRYCOLLECTION ZM (LINESTRING ZM (0 0 0 10,2 0 4 15),LINESTRING ZM (2 0 4 15,4 0 8 20))",
    ),
    // A point at the end of a line does not cut it, also when the line repeats the end, where
    // PostGIS gives a second line of one point.
    (
        "ST_AsText(ST_Split(ST_GeomFromText('LINESTRING(0 0,2 0,2 0)'), \
         ST_GeomFromText('POINT(2 0)')))",
        "GEOMETRYCOLLECTION(LINESTRING(0 0,2 0,2 0))",
    ),
    // A result has an x and a y only, where PostGIS gives a Z from the Z of the geometries.
    (
        "ST_AsText(ST_Union(ST_GeomFromText('LINESTRING Z(-1 1 5,3 1 9)'), ST_GeomFromText('POLYGON Z((0 0 1,2 0 1,2 2 1,0 2 1,0 0 1))')))",
        "GEOMETRYCOLLECTION(POLYGON((0 0,2 0,2 2,0 2,0 0)),LINESTRING(-1 1,0 1),LINESTRING(2 1,3 1))",
    ),
    (
        "ST_AsText(ST_Difference(ST_GeomFromText('LINESTRING Z(-1 1 5,3 1 9)'), ST_GeomFromText('POLYGON Z((0 0 1,2 0 1,2 2 1,0 2 1,0 0 1))')))",
        "MULTILINESTRING((-1 1,0 1),(2 1,3 1))",
    ),
    (
        "ST_AsText(ST_Union(ST_GeomFromText('LINESTRING Z(0 0 1,2 2 3)'), ST_GeomFromText('LINESTRING Z(0 2 10,2 0 20)')))",
        "MULTILINESTRING((0 0,1 1),(0 2,1 1),(1 1,2 0),(1 1,2 2))",
    ),
    (
        "ST_AsText(ST_Difference(ST_GeomFromText('LINESTRING Z(0 0 1,2 2 3)'), ST_GeomFromText('LINESTRING Z(0 2 10,2 0 20)')))",
        "MULTILINESTRING((0 0,1 1),(1 1,2 2))",
    ),
    (
        "ST_AsText(ST_Union(ST_GeomFromText('POINT Z(5 5 7)'), ST_GeomFromText('POINT Z(1 1 9)')))",
        "MULTIPOINT((1 1),(5 5))",
    ),
    (
        "ST_AsText(ST_Difference(ST_GeomFromText('POINT Z(5 5 7)'), ST_GeomFromText('POINT Z(1 1 9)')))",
        "POINT(5 5)",
    ),
    // A line that turns back along itself, or that repeats a point, is cut and loses the
    // repeated point also where the other geometry does not meet it, where PostGIS leaves it.
    (
        "ST_AsText(ST_Union(ST_GeomFromText('LINESTRING(0 0,2 0,1 0)'), ST_GeomFromText('LINESTRING(0 5,1 5)')))",
        "MULTILINESTRING((0 0,1 0),(0 5,1 5),(1 0,2 0))",
    ),
    (
        "ST_AsText(ST_SymDifference(ST_GeomFromText('LINESTRING(0 0,2 0,1 0)'), ST_GeomFromText('LINESTRING(0 5,1 5)')))",
        "MULTILINESTRING((0 0,1 0),(0 5,1 5),(1 0,2 0))",
    ),
    (
        "ST_AsText(ST_Union(ST_GeomFromText('LINESTRING(0 0,1 0,1 0,2 0)'), ST_GeomFromText('LINESTRING(0 5,1 5)')))",
        "MULTILINESTRING((0 0,1 0,2 0),(0 5,1 5))",
    ),
    (
        "ST_AsText(ST_SymDifference(ST_GeomFromText('LINESTRING(0 0,1 0,1 0,2 0)'), ST_GeomFromText('LINESTRING(0 5,1 5)')))",
        "MULTILINESTRING((0 0,1 0,2 0),(0 5,1 5))",
    ),
    // A line inside a polygon has no part outside it, where PostGIS gives the line.
    (
        "ST_AsText(ST_Difference(ST_GeomFromText('LINESTRING(0.5 1,1.5 1)'), ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')))",
        "LINESTRING EMPTY",
    ),
    // A line of one point that nothing covers stays, where PostGIS leaves it out of a
    // difference only.
    (
        "ST_AsText(ST_Difference(ST_GeomFromText('LINESTRING(1 1,1 1)'), ST_GeomFromText('POINT(5 5)')))",
        "LINESTRING(1 1,1 1)",
    ),
    ];
    let mut failures = Vec::new();
    let lines = include_str!("data/postgis_geometry.tsv").lines();
    for line in lines.filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [kind, expression, postgis] = fields[..] else {
            panic!("{line}");
        };
        let want = match differences.iter().find(|(e, _)| *e == expression) {
            Some((_, ours)) => ours,
            None => postgis,
        };
        // The area that is in one of the two geometries only is small beside the area of one.
        let region = format!(
            "ST_Area(ST_SymDifference({expression}, ST_GeomFromText('{want}'))) \
             <= 1e-6 * ST_Area(ST_GeomFromText('{want}'))"
        );
        let (expression, want) = match kind {
            "region" => (region.as_str(), "TRUE"),
            _ => (expression, want),
        };
        let found = pass::value(expression).await;
        let found = match (kind, found) {
            ("error", Err(_)) => continue,
            (_, Ok(array)) => pass::values::literal(&array, 0),
            (_, Err(errors)) => {
                failures.push(format!(
                    "{expression}: PostGIS {want}, avenger-sql {errors:?}"
                ));
                continue;
            }
        };
        let text = found.trim_matches('\'');
        let same = match kind {
            "text" | "bool" | "region" => text == want,
            "number" => match (text.parse::<f64>(), want.parse::<f64>()) {
                (Ok(a), Ok(b)) => close(a, b),
                _ => text == want,
            },
            "shape" => same_shape(text, want),
            "pieces" => same_pieces(text, want),
            "parts" => same_parts(text, want),
            _ => false,
        };
        if !same {
            failures.push(format!("{expression}: PostGIS {want}, avenger-sql {found}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn a_null_argument_gives_a_null() {
    let row = first_row(
        "FROM one |> SELECT ST_AsText(ST_GeomFromText(CAST(NULL AS STRING))) IS NULL,
         ST_Area(ST_GeomFromWKB(CAST(NULL AS BYTES))) IS NULL,
         ST_Point(1, CAST(NULL AS FLOAT64)) IS NULL,
         ST_Intersection(ST_Point(1, 1), ST_GeomFromText(CAST(NULL AS STRING))) IS NULL,
         ST_Intersects(ST_GeomFromText(CAST(NULL AS STRING)), ST_Point(1, 1)) IS NULL,
         ST_Translate(ST_Point(1, 1), CAST(NULL AS FLOAT64), 0) IS NULL",
    )
    .await;
    assert!(row.iter().all(|v| v == "TRUE"), "{row:?}");
}

#[tokio::test]
async fn text_with_a_reference_system_is_an_error() {
    let found = pass::value("ST_AsText(ST_GeomFromText('SRID=4326;POINT(1 2)'))").await;
    let text = format!("{:?}", found.unwrap_err());
    assert!(text.contains("SRID"), "{text}");
}

#[tokio::test]
async fn an_origin_that_is_not_a_point_is_an_error() {
    for call in [
        "ST_Scale(ST_Point(2, 3), ST_Point(2, 2), ",
        "ST_Rotate(ST_Point(2, 3), 1, ",
    ] {
        let found = pass::value(&format!(
            "ST_AsText({call}ST_GeomFromText('LINESTRING(0 0,1 1)')))"
        ))
        .await;
        let text = format!("{:?}", found.unwrap_err());
        assert!(text.contains("point"), "{text}");
    }
}

#[tokio::test]
async fn the_boundary_of_a_collection_is_an_error() {
    let found =
        pass::value("ST_AsText(ST_Boundary(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 1))')))")
            .await;
    let text = format!("{:?}", found.unwrap_err());
    assert!(text.contains("collection"), "{text}");
}

#[tokio::test]
async fn the_functions_of_a_line_take_no_other_geometry() {
    for (call, word) in [
        ("ST_AddPoint(ST_Point(1, 1), ST_Point(2, 2))", "line"),
        (
            "ST_AddPoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), ST_GeomFromText('POINT EMPTY'))",
            "empty",
        ),
        (
            "ST_AddPoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), ST_Point(2, 2), 3)",
            "place",
        ),
        (
            "ST_SetPoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), 2, ST_Point(2, 2))",
            "place",
        ),
        (
            "ST_RemovePoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), 0)",
            "three",
        ),
        (
            "ST_MakePolygon(ST_GeomFromText('LINESTRING(0 0,1 0,1 1,0 1)'))",
            "ends",
        ),
        ("ST_CollectionExtract(ST_Point(1, 1), 4)", "kind"),
        (
            "ST_Segmentize(ST_GeomFromText('LINESTRING(0 0,1 1)'), 0)",
            "more than 0",
        ),
        (
            "ST_Collect(ST_Point(1, 1), ST_MakePoint(1, 1, 1))",
            "dimensions",
        ),
    ] {
        let found = pass::value(&format!("ST_AsText({call})")).await;
        let text = format!("{:?}", found.unwrap_err());
        assert!(text.contains(word), "{call}: {text}");
    }
    // An empty point has no direction, where PostGIS reads numbers that the point lacks.
    let found = pass::value("ST_Azimuth(ST_GeomFromText('POINT EMPTY'), ST_Point(1, 1))").await;
    let text = format!("{:?}", found.unwrap_err());
    assert!(text.contains("empty"), "{text}");
}

#[tokio::test]
async fn a_null_argument_of_a_function_of_points_gives_a_null() {
    let row = first_row(
        "FROM one |> SELECT ST_MakePoint(1, 2, CAST(NULL AS FLOAT64)) IS NULL,
         ST_AddPoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), ST_Point(2, 2), CAST(NULL AS INT64)) IS NULL,
         ST_SnapToGrid(ST_Point(1, 1), CAST(NULL AS FLOAT64)) IS NULL,
         ST_PointFromText(CAST(NULL AS STRING)) IS NULL,
         ST_Collect(ST_GeomFromText(CAST(NULL AS STRING)), ST_GeomFromText(CAST(NULL AS STRING))) IS NULL,
         ST_Angle(ST_Point(0, 0), ST_Point(1, 1), ST_GeomFromText(CAST(NULL AS STRING))) IS NULL,
         ST_IsEmpty(ST_GeomFromText(CAST(NULL AS STRING))) IS NULL",
    )
    .await;
    assert!(row.iter().all(|v| v == "TRUE"), "{row:?}");
}

/// The hex text of a collection inside `depth` collections.
fn nested(depth: usize) -> String {
    format!("{}010700000000000000", "010700000001000000".repeat(depth))
}

#[tokio::test]
async fn bytes_with_many_collections_inside_each_other_are_not_read() {
    for call in [
        "ST_IsEmpty",
        "ST_Dimension",
        "ST_IsClosed",
        "ST_AsText",
        "ST_Area",
    ] {
        let deep = format!("{call}(ST_GeomFromWKB(FROM_HEX('{}')))", nested(20_000));
        let text = format!("{:?}", pass::value(&deep).await.unwrap_err());
        assert!(text.contains("well-known binary"), "{call}: {text}");
    }
    let shallow = format!("ST_IsEmpty(ST_GeomFromWKB(FROM_HEX('{}')))", nested(8));
    let array = pass::value(&shallow).await.unwrap();
    assert_eq!(pass::values::literal(&array, 0), "TRUE");
}

#[tokio::test]
async fn a_collection_gives_the_z_of_its_parts() {
    // A collection whose own header names no Z, as most writers of well-known binary give it.
    let iso = "ST_GeomFromWKB(FROM_HEX('01070000000100000001e9030000000000000000f03f\
               00000000000000400000000000000840'))";
    for (call, want) in [
        (format!("CAST(ST_HasZ({iso}) AS STRING)"), "'true'"),
        (format!("CAST(ST_CoordDim({iso}) AS STRING)"), "'3'"),
        (format!("ST_AsText(ST_Points({iso}))"), "'MULTIPOINT Z ((1 2 3))'"),
        (format!("ST_AsText(ST_StartPoint({iso}))"), "'POINT Z (1 2 3)'"),
        (
            "ST_AsText(ST_Points(ST_Collect(ST_Collect(ST_MakePoint(1, 2, 3), ST_MakePoint(4, 5, 6)), \
             ST_Force3D(ST_Point(7, 8)))))"
                .to_string(),
            "'MULTIPOINT Z ((1 2 3),(4 5 6),(7 8 0))'",
        ),
    ] {
        let array = pass::value(&call).await.unwrap_or_else(|e| panic!("{call}: {e:?}"));
        assert_eq!(pass::values::literal(&array, 0), want, "{call}");
    }
}

#[tokio::test]
async fn a_segmentized_geometry_has_a_bounded_count_of_points() {
    let found =
        pass::value("ST_NPoints(ST_Segmentize(ST_GeomFromText('LINESTRING(0 0,1 0)'), 1e-9))")
            .await;
    let text = format!("{:?}", found.unwrap_err());
    assert!(text.contains("points"), "{text}");
}

#[tokio::test]
async fn a_small_ring_far_from_the_origin_keeps_its_direction() {
    let ring = "ST_GeomFromText('POLYGON((100000000 100000000,100000001 100000000,\
                100000001 100000001,100000000 100000001,100000000 100000000))')";
    let array = pass::value(&format!("ST_AsText(ST_ForcePolygonCW({ring}))"))
        .await
        .unwrap();
    assert_eq!(
        pass::values::literal(&array, 0),
        "'POLYGON((100000000 100000000,100000000 100000001,100000001 100000001,\
         100000001 100000000,100000000 100000000))'"
    );
}

#[tokio::test]
async fn a_null_argument_gives_a_null_before_an_error_of_another() {
    let row = first_row(
        "FROM one |> SELECT ST_AddPoint(ST_Point(1, 2), ST_Point(3, 4), CAST(NULL AS INT64)) IS NULL,
         ST_RemovePoint(ST_Point(1, 2), CAST(NULL AS INT64)) IS NULL,
         ST_SetPoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), CAST(NULL AS INT64),
           ST_GeomFromText('POINT EMPTY')) IS NULL,
         ST_Azimuth(ST_GeomFromText('LINESTRING(0 0,1 1)'), ST_GeomFromText(CAST(NULL AS STRING))) IS NULL,
         ST_Angle(ST_GeomFromText('LINESTRING(0 0,1 1)'), ST_Point(0, 0),
           ST_GeomFromText(CAST(NULL AS STRING))) IS NULL",
    )
    .await;
    assert!(row.iter().all(|v| v == "TRUE"), "{row:?}");
}

#[tokio::test]
async fn a_geometry_without_points_gives_the_other_geometry_of_an_overlay() {
    let square = "ST_GeomFromText('POLYGON Z((0 0 1,2 0 1,2 2 1,0 2 1,0 0 1))')";
    for function in ["ST_Union", "ST_Difference", "ST_SymDifference"] {
        // The geometry is the result as it is, with its Z.
        let row = first_row(&format!(
            "FROM one |> SELECT ST_AsText({function}({square}, ST_GeomFromText('POINT EMPTY'))),
               {function}({square}, CAST(NULL AS GEOMETRY)) IS NULL"
        ))
        .await;
        assert_eq!(
            row,
            ["'POLYGON Z ((0 0 1,2 0 1,2 2 1,0 2 1,0 0 1))'", "TRUE"]
        );
        let inf = "ST_Point(1, CAST('inf' AS FLOAT64))";
        let message = run_error(&format!(
            "ST_AsText({function}(ST_GeomFromText('POINT EMPTY'), {inf}))"
        ))
        .await;
        assert!(message.contains("NaN or infinite"), "{message}");
    }
}

#[tokio::test]
async fn the_overlays_of_lines_and_points_keep_exact_places() {
    let text = |call: String| async move {
        let row = first_row(&format!("FROM one |> SELECT {call}")).await;
        row[0].trim_matches('\'').to_string()
    };
    let g = |wkt: &str| format!("ST_GeomFromText('{wkt}')");
    // A point very near a line and not on it stays, at large and at small coordinates.
    for (line, point) in [
        (
            "LINESTRING(10000000 10000000,10000002 10000000)",
            "POINT(10000001 10000000.001)",
        ),
        (
            "LINESTRING(0 0,0.0000000002 0)",
            "POINT(0.0000000001 0.00000000001)",
        ),
    ] {
        let (point, line) = (g(point), g(line));
        let found = text(format!(
            "ST_Equals(ST_Difference({point}, {line}), {point})"
        ))
        .await;
        assert_eq!(found, "TRUE");
        let found = text(format!("ST_NumGeometries(ST_Union({point}, {line}))")).await;
        assert_eq!(found, "2");
    }
    // Three lines through one point that is not a binary fraction give six pieces.
    let lines = "MULTILINESTRING((0 0,1 1),(0 1,1 0))";
    let third = "LINESTRING(0 0.5,1 0.5)";
    let found = text(format!(
        "ST_NumGeometries(ST_Union({}, {}))",
        g(lines),
        g(third)
    ))
    .await;
    assert_eq!(found, "6");
    // A polygon with a clockwise outer ring covers a line as another polygon does.
    let clockwise = "POLYGON((0 0,0 2,2 2,2 0,0 0))";
    let across = "LINESTRING(-1 1,3 1)";
    let found = text(format!(
        "ST_AsText(ST_Difference({}, {}))",
        g(across),
        g(clockwise)
    ))
    .await;
    assert_eq!(found, "MULTILINESTRING((-1 1,0 1),(2 1,3 1))");
    // A short line along the end of a very long line is cut out of it.
    let long = "LINESTRING(-10000000000000000 0,1 0)";
    let short = "LINESTRING(0.5 0,0.8 0)";
    let found = text(format!(
        "ST_AsText(ST_Difference({}, {}))",
        g(long),
        g(short)
    ))
    .await;
    assert_eq!(found, "MULTILINESTRING((-1e+16 0,0.5 0),(0.8 0,1 0))");
    // A line of one point is not in a geometry without a point or a line at its place.
    let dot = "LINESTRING(1 1,1 1)";
    let found = text(format!(
        "ST_AsText(ST_Difference({}, {}))",
        g(dot),
        g("POINT(1 1)")
    ))
    .await;
    assert_eq!(found, "LINESTRING EMPTY");
    let found = text(format!(
        "ST_AsText(ST_Union({}, {}))",
        g(dot),
        g("POINT(1 1)")
    ))
    .await;
    assert_eq!(found, "LINESTRING(1 1,1 1)");
    // A zero with a minus sign is the place of a zero.
    let found = text(format!(
        "ST_AsText(ST_Union({}, {}))",
        g("POINT(-0.0 1)"),
        g("POINT(0 1)")
    ))
    .await;
    assert_eq!(found, "POINT(0 1)");
}

#[tokio::test]
async fn the_overlays_follow_the_rules_of_sets() {
    let shapes = [
        "POLYGON((0 0,2 0,2 2,0 2,0 0))",
        "LINESTRING(-1 1,3 1)",
        "LINESTRING(0 0,2 2,2 0,0 2)",
        "LINESTRING(1 1,1 1)",
        "MULTIPOINT(1 1,5 5)",
        "GEOMETRYCOLLECTION(POINT(5 5),LINESTRING(1 -1,1 3),POLYGON((3 0,4 0,4 1,3 0)))",
    ];
    let g = |wkt: &str| format!("ST_GeomFromText('{wkt}')");
    for a in shapes {
        // A geometry without itself has no points.
        let row = first_row(&format!(
            "FROM one |> SELECT ST_IsEmpty(ST_Difference({a}, {a})), \
             ST_IsEmpty(ST_SymDifference({a}, {a}))",
            a = g(a)
        ))
        .await;
        assert_eq!(row, ["TRUE", "TRUE"], "{a}");
        for b in shapes {
            let (a, b) = (g(a), g(b));
            // The order of the two geometries does not change a union or what is in one only.
            // No line of a result is in an area of the result.
            let row = first_row(&format!(
                "FROM one |> SELECT ST_AsText(ST_Union({a}, {b})) = ST_AsText(ST_Union({b}, {a})), \
                 ST_AsText(ST_SymDifference({a}, {b})) = ST_AsText(ST_SymDifference({b}, {a})), \
                 ST_Length(ST_Intersection(\
                   ST_CollectionExtract(ST_Union({a}, {b}), 2), \
                   ST_CollectionExtract(ST_Union({a}, {b}), 3))) = 0"
            ))
            .await;
            assert_eq!(row, ["TRUE", "TRUE", "TRUE"], "{a} {b}");
        }
    }
}

#[tokio::test]
async fn a_pattern_or_a_style_of_other_words_is_an_error() {
    let square = "ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')";
    for (call, word) in [
        (format!("ST_Relate({square}, {square}, 'T*F')"), "nine"),
        (
            format!("ST_Relate({square}, {square}, 'T*F**F**X')"),
            "nine",
        ),
        (format!("ST_Buffer({square}, 1, 'corner=round')"), "styles"),
        (format!("ST_Buffer({square}, 1, 'join=sharp')"), "join"),
        (
            format!("ST_Buffer({square}, 1, 'quad_segs=0')"),
            "quad_segs",
        ),
        (format!("ST_Simplify({square}, -1)"), "tolerance"),
        (format!("ST_ChaikinSmoothing({square}, 6)"), "passes"),
        ("ST_IsRing(ST_Point(1, 1))".to_string(), "line"),
        (
            "ST_LineInterpolatePoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), 1.5)".to_string(),
            "fraction",
        ),
        (
            format!("ST_LineLocatePoint(ST_GeomFromText('LINESTRING(0 0,1 1)'), {square})"),
            "point",
        ),
    ] {
        let message = run_error(&call).await;
        assert!(message.contains(word), "{call}: {message}");
    }
}

#[tokio::test]
async fn the_first_of_the_points_of_equal_triangles_goes_first() {
    let row = first_row(
        "FROM one |> SELECT
           ST_AsText(ST_SimplifyVW(ST_GeomFromText('LINESTRING(0 0,1 1,2 0,3 1,4 0)'), 1.5)),
           ST_AsText(ST_SimplifyVW(ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,-1 2,0 0))'), 100)),
           ST_AsText(ST_SimplifyVW(ST_GeomFromText('LINESTRING(0 0,1 1,2 0)'), -1))",
    )
    .await;
    assert_eq!(
        row,
        [
            "'LINESTRING(0 0,3 1,4 0)'",
            "'POLYGON((0 0,4 4,0 4,0 0))'",
            "'LINESTRING(0 0,1 1,2 0)'"
        ]
    );
}

#[tokio::test]
async fn the_rectangle_of_the_least_area_can_have_each_direction() {
    let row = first_row(
        "FROM one |> SELECT
           ST_Area(ST_OrientedEnvelope(ST_GeomFromText('LINESTRING(0 0,1 3,2 1,5 5,6 0)'))),
           ST_AsText(ST_OrientedEnvelope(ST_GeomFromText('MULTIPOINT((0 0),(2 2))'))),
           ST_LineLocatePoint(ST_GeomFromText('LINESTRING(0 0,0 0)'), ST_Point(1, 1))",
    )
    .await;
    assert_eq!(row, ["30.0", "'LINESTRING(0 0,2 2)'", "0.0"]);
}

#[tokio::test]
async fn a_null_argument_of_a_function_of_two_geometries_gives_a_null() {
    let square = "ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')";
    let null = "CAST(NULL AS GEOMETRY)";
    let row = first_row(&format!(
        "FROM one |> SELECT ST_Relate({square}, {null}) IS NULL,
           ST_Relate({square}, {square}, CAST(NULL AS STRING)) IS NULL,
           ST_Contains({null}, {square}) IS NULL, ST_Distance({square}, {null}) IS NULL,
           ST_Distance({square}, ST_GeomFromText('POINT EMPTY')) IS NULL,
           ST_Buffer({square}, CAST(NULL AS FLOAT64)) IS NULL,
           ST_Buffer({square}, 1, CAST(NULL AS STRING)) IS NULL,
           ST_Simplify({square}, CAST(NULL AS FLOAT64)) IS NULL,
           ST_ChaikinSmoothing({square}, CAST(NULL AS INT64)) IS NULL,
           ST_LineInterpolatePoint({null}, 0.5) IS NULL, ST_IsValid({null}) IS NULL"
    ))
    .await;
    assert_eq!(row, vec!["TRUE"; 11]);
}

#[tokio::test]
async fn a_buffer_has_a_bounded_count_of_segments() {
    for (style, word) in [
        ("1000000000", "quad_segs"),
        ("'quad_segs=inf'", "quad_segs"),
        ("'quad_segs=2.5'", "quad_segs"),
        ("'mitre_limit=inf'", "mitre_limit"),
    ] {
        let message = run_error(&format!("ST_Buffer(ST_Point(0, 0), 1, {style})")).await;
        assert!(message.contains(word), "{style}: {message}");
    }
    let message = run_error("ST_Buffer(ST_Point(0, 0), CAST('NaN' AS FLOAT64))").await;
    assert!(message.contains("distance"), "{message}");
}

#[tokio::test]
async fn a_coordinate_that_is_not_a_number_is_an_error_or_not_valid() {
    let line = "ST_MakeLine(ST_Point(0, 0), ST_Point(CAST('NaN' AS FLOAT64), 1))";
    for call in [
        format!("ST_Contains({line}, ST_Point(0, 0))"),
        format!("ST_AsText(ST_ConvexHull({line}))"),
        format!("ST_HausdorffDistance({line}, ST_Point(0, 0))"),
        format!("ST_AsText(ST_Buffer({line}, 1))"),
    ] {
        let message = run_error(&call).await;
        assert!(message.contains("NaN or infinite"), "{call}: {message}");
    }
    let row = first_row(&format!(
        "FROM one |> SELECT ST_IsValid({line}),
           ST_AsText(ST_SimplifyVW(ST_GeomFromText('LINESTRING(0 0,1 9,2 0)'), CAST('NaN' AS FLOAT64))),
           ST_IsSimple(ST_Collect(ST_Point(0, 0), ST_Point(-0.0, 0)))"
    ))
    .await;
    assert_eq!(row, ["FALSE", "'LINESTRING(0 0,1 9,2 0)'", "FALSE"]);
}

#[tokio::test]
async fn a_null_argument_gives_a_null_before_an_error_of_the_other_geometry() {
    let null = "CAST(NULL AS GEOMETRY)";
    let row = first_row(&format!(
        "FROM one |> SELECT ST_Union(ST_Point(1, 1), {null}) IS NULL,
           ST_Difference({null}, ST_Point(1, 1)) IS NULL,
           ST_LineInterpolatePoint(ST_Point(1, 1), CAST(NULL AS FLOAT64)) IS NULL,
           ST_Buffer(ST_GeomFromText('POINT EMPTY'), CAST(NULL AS FLOAT64)) IS NULL,
           ST_Buffer(ST_GeomFromText('POINT EMPTY'), 1, CAST(NULL AS STRING)) IS NULL,
           ST_AsText(ST_Buffer(ST_GeomFromText('POINT EMPTY'), 1))"
    ))
    .await;
    assert_eq!(
        row,
        ["TRUE", "TRUE", "TRUE", "TRUE", "TRUE", "'POLYGON EMPTY'"]
    );
}

/// The rows of the result of the script `text`, each value as a literal.
async fn all_rows(text: &str) -> Vec<Vec<String>> {
    let batches = pass::run(text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e:?}"));
    let rows = batches.iter().flat_map(|batch| {
        (0..batch.num_rows()).map(|row| {
            (batch.columns().iter())
                .map(|column| pass::values::literal(column, row))
                .collect()
        })
    });
    rows.collect()
}

#[tokio::test]
async fn a_cut_takes_a_line_or_a_polygon_and_what_can_cut_it() {
    let square = "ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))')";
    let line = "ST_GeomFromText('LINESTRING(0 0,4 0)')";
    for (call, words) in [
        (format!("ST_Split(ST_Point(1, 1), {line})"), "not a point"),
        (
            format!("ST_Split({square}, ST_Point(1, 1))"),
            "a line to cut a polygon",
        ),
        (
            format!("ST_Split({square}, {square})"),
            "a line to cut a polygon",
        ),
        (
            format!("ST_Split({line}, ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 0))'))"),
            "no collection",
        ),
        (
            format!("ST_Split({line}, ST_GeomFromText('LINESTRING(1 0,2 0)'))"),
            "shares no length",
        ),
        (
            format!("ST_Split(ST_MakeLine(ST_Point(0, 0), ST_Point(CAST('inf' AS FLOAT64), 0)), {line})"),
            "NaN or infinite",
        ),
    ] {
        let message = run_error(&format!("ST_AsText({call})")).await;
        assert!(message.contains(words), "{call}: {message}");
    }
}

#[tokio::test]
async fn a_long_or_a_far_line_cuts_a_small_polygon_at_its_points() {
    let square = "ST_GeomFromText('POLYGON((0.1 0.1,1.1 0.1,1.1 1.1,0.1 1.1,0.1 0.1))')";
    let halves = "GEOMETRYCOLLECTION(POLYGON((0.1 0.1,1.1 0.1,1.1 0.6,0.1 0.6,0.1 0.1)),\
                  POLYGON((0.1 0.6,1.1 0.6,1.1 1.1,0.1 1.1,0.1 0.6)))";
    for blade in [
        "LINESTRING(-1e9 0.6,1e9 0.6)",
        "LINESTRING(-1e17 0.6,1e17 0.6)",
        "MULTILINESTRING((-7 0.6,9 0.6),(1e9 1e9,2e9 2e9))",
    ] {
        let row = first_row(&format!(
            "FROM one |> SELECT ST_AsText(ST_Split({square}, ST_GeomFromText('{blade}')))"
        ))
        .await;
        let found = row[0].trim_matches('\'');
        assert!(same_pieces(found, halves), "{blade}: {found}");
        // Each point of a piece is a point of the polygon or a point where the line meets it.
        let numbers = found.split(|c: char| !(c.is_ascii_digit() || c == '.'));
        let numbers: Vec<&str> = numbers.filter(|number| !number.is_empty()).collect();
        assert!(
            numbers.iter().all(|n| ["0.1", "0.6", "1.1"].contains(n)),
            "{found}"
        );
    }
}

#[tokio::test]
async fn the_nearest_point_of_geometries_that_meet_is_in_both() {
    for (a, b) in [
        (
            "POLYGON((0 0,4 0,4 4,0 4,0 0))",
            "POLYGON((2 2,6 2,6 6,2 6,2 2))",
        ),
        ("LINESTRING(0.1 0.3,4.7 3.9)", "LINESTRING(0.2 4.1,3.3 0.7)"),
        (
            "POLYGON((0 0,10 0,10 10,0 10,0 0))",
            "POLYGON((4 4,6 4,6 6,4 6,4 4))",
        ),
        (
            "POLYGON((0 4,10 4,10 6,0 6,0 4))",
            "POLYGON((4 0,6 0,6 10,4 10,4 0))",
        ),
        (
            "MULTIPOINT((50 50),(1 1))",
            "POLYGON((0 0,4 0,4 4,0 4,0 0))",
        ),
    ] {
        let (a, b) = (
            format!("ST_GeomFromText('{a}')"),
            format!("ST_GeomFromText('{b}')"),
        );
        let row = first_row(&format!(
            "FROM one |> SELECT ST_Distance(ST_ClosestPoint({a}, {b}), {a}) <= 1e-12,
               ST_Distance(ST_ClosestPoint({a}, {b}), {b}) <= 1e-12,
               ST_Length(ST_ShortestLine({a}, {b})) = 0,
               ST_Length(ST_ShortestLine({b}, {a})) = 0"
        ))
        .await;
        assert!(row.iter().all(|v| v == "TRUE"), "{a} {b}: {row:?}");
    }
}

#[tokio::test]
async fn the_parts_of_a_geometry_are_rows_with_geometries() {
    let table = "FROM UNNEST([ST_GeomFromText('MULTIPOINT((1 2),(3 4))'), \
                 ST_GeomFromText('POINT EMPTY'), CAST(NULL AS GEOMETRY)]) AS g WITH OFFSET AS i";
    let rows = all_rows(&format!(
        "{table} |> CROSS JOIN UNNEST(ST_Dump(g)) AS part
         |> SELECT i, ST_AsText(part.geom) AS point |> ORDER BY i, point"
    ))
    .await;
    assert_eq!(rows, [["0", "'POINT(1 2)'"], ["0", "'POINT(3 4)'"]]);
    // A row without parts stays in a left join, and the geometry of a part stays a geometry.
    let rows = all_rows(&format!(
        "{table} |> LEFT JOIN UNNEST(ST_Dump(g)) AS part
         |> SELECT i, ST_AsText(part.geom) AS point |> ORDER BY i, point"
    ))
    .await;
    assert_eq!(
        rows,
        [
            ["0", "'POINT(1 2)'"],
            ["0", "'POINT(3 4)'"],
            ["1", "NULL"],
            ["2", "NULL"]
        ]
    );
    let rows = all_rows(&format!(
        "{table} |> CROSS JOIN UNNEST(ST_Dump(g)) AS part |> SELECT part.*
         |> SELECT ST_AsText(geom) AS point |> ORDER BY point"
    ))
    .await;
    assert_eq!(rows, [["'POINT(1 2)'"], ["'POINT(3 4)'"]]);
    let row = first_row(
        "FROM one |> SELECT ST_Dump(CAST(NULL AS GEOMETRY)) IS NULL,
           ARRAY_LENGTH(ST_Dump(ST_GeomFromText('GEOMETRYCOLLECTION EMPTY')))",
    )
    .await;
    assert_eq!(row, ["TRUE", "0"]);
}

#[tokio::test]
async fn the_pieces_of_a_cut_are_rows() {
    let rows = all_rows(
        "FROM UNNEST(ST_Dump(ST_Split(ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))'),
           ST_GeomFromText('LINESTRING(2 -1,2 5)')))) AS piece
         |> SELECT ST_Area(piece.geom) AS area, ST_X(ST_Centroid(piece.geom)) AS x
         |> ORDER BY x",
    )
    .await;
    assert_eq!(rows, [["8.0", "1.0"], ["8.0", "3.0"]]);
}

#[tokio::test]
async fn a_null_argument_of_a_cut_or_of_a_nearest_point_gives_a_null() {
    let null = "CAST(NULL AS GEOMETRY)";
    let row = first_row(&format!(
        "FROM one |> SELECT ST_Split(ST_Point(1, 1), {null}) IS NULL,
           ST_Split({null}, ST_Point(1, 1)) IS NULL,
           ST_ShortestLine({null}, ST_Point(1, 1)) IS NULL,
           ST_ClosestPoint(ST_Point(1, 1), {null}) IS NULL,
           ST_Project(ST_GeomFromText('LINESTRING(0 0,1 1)'), CAST(NULL AS FLOAT64), 0) IS NULL,
           ST_Project(ST_GeomFromText('LINESTRING(0 0,1 1)'), {null}, 1) IS NULL,
           ST_Project(ST_Point(1, 1), 1, CAST(NULL AS FLOAT64)) IS NULL"
    ))
    .await;
    assert!(row.iter().all(|v| v == "TRUE"), "{row:?}");
}

#[tokio::test]
async fn a_projected_point_takes_numbers_and_points_of_the_same_dimensions() {
    for (call, words) in [
        (
            "ST_Project(ST_Point(1, 1), CAST('NaN' AS FLOAT64), 0)",
            "numbers",
        ),
        (
            "ST_Project(ST_Point(1, 1), 1, CAST('inf' AS FLOAT64))",
            "numbers",
        ),
        (
            "ST_Project(ST_Point(1, 1), ST_Point(2, 2), CAST('inf' AS FLOAT64))",
            "a number",
        ),
        (
            "ST_Project(ST_GeomFromText('POINT Z(0 0 1)'), ST_GeomFromText('POINT M(3 4 9)'), 5)",
            "same dimensions",
        ),
        (
            "ST_ShortestLine(ST_MakeLine(ST_Point(0, 0), ST_Point(CAST('inf' AS FLOAT64), 0)), ST_Point(1, 1))",
            "NaN or infinite",
        ),
    ] {
        let message = run_error(&format!("ST_AsText({call})")).await;
        assert!(message.contains(words), "{call}: {message}");
    }
}

#[tokio::test]
async fn very_large_and_very_small_coordinates_give_numbers() {
    for (call, want) in [
        (
            "ST_ShortestLine(ST_Point(1e155, 0), ST_GeomFromText('LINESTRING(0 0,1e155 0)'))",
            "LINESTRING(1e+155 0,1e+155 0)",
        ),
        (
            "ST_ClosestPoint(ST_GeomFromText('MULTIPOINT((1e155 10),(0 1))'), \
             ST_GeomFromText('LINESTRING(0 0,1e155 0)'))",
            "POINT(0 1)",
        ),
        (
            "ST_ClosestPoint(ST_GeomFromText('LINESTRING(0 0,1e155 0)'), ST_Point(1e100, 1))",
            "POINT(1e+100 0)",
        ),
        (
            "ST_ClosestPoint(ST_GeomFromText('MULTIPOINT((1e-170 0),(0 0))'), ST_Point(0, 0))",
            "POINT(0 0)",
        ),
        (
            "ST_ClosestPoint(ST_GeomFromText('MULTIPOINT((2e155 0),(1e155 0))'), ST_Point(0, 0))",
            "POINT(1e+155 0)",
        ),
        (
            "ST_Project(ST_Point(0, 0), ST_Point(1e-110, 0), 1e200)",
            "POINT(1e+200 0)",
        ),
        (
            "ST_Project(ST_Point(-1e308, 0), ST_Point(1e308, 0), 0)",
            "POINT(1e+308 0)",
        ),
    ] {
        let row = first_row(&format!("FROM one |> SELECT ST_AsText({call})")).await;
        assert_eq!(row[0].trim_matches('\''), want, "{call}");
    }
    // A segment between the largest numbers has no length that is a number.
    let message = run_error(
        "ST_AsText(ST_Split(ST_GeomFromText('LINESTRING(-1e308 0,1e308 0)'), \
         ST_GeomFromText('LINESTRING(0 -1,0 1)')))",
    )
    .await;
    assert!(message.contains("have a length"), "{message}");
}

#[tokio::test]
async fn a_projected_point_takes_points_of_numbers() {
    let nan = "ST_Point(CAST('NaN' AS FLOAT64), 1)";
    for call in [
        format!("ST_Project({nan}, ST_Point(2, 3), 1)"),
        format!("ST_Project({nan}, 1, 0)"),
        "ST_Project(ST_Point(CAST('inf' AS FLOAT64), 0), ST_Point(1, 0), 1)".to_string(),
    ] {
        let message = run_error(&format!("ST_AsText({call})")).await;
        assert!(message.contains("NaN or infinite"), "{call}: {message}");
    }
}

#[tokio::test]
async fn a_line_that_does_not_reach_a_polygon_does_not_cut_it() {
    // The polygon has a narrow neck, and it keeps its Z.
    let polygon = "POLYGON Z((0 0 1,4 0 1,4 1 1,2.0000001 1 1,2.0000001 2 1,4 2 1,4 3 1,\
                   0 3 1,0 2 1,2 2 1,2 1 1,0 1 1,0 0 1))";
    let row = first_row(&format!(
        "FROM one |> SELECT ST_AsText(ST_Split(ST_GeomFromText('{polygon}'), \
         ST_GeomFromText('LINESTRING(1.9 1.5,1.95 1.5)')))"
    ))
    .await;
    let found = row[0].trim_matches('\'');
    assert!(
        found.starts_with("GEOMETRYCOLLECTION Z (POLYGON Z ("),
        "{found}"
    );
    assert_eq!(found.matches("POLYGON").count(), 1, "{found}");
}

/// The column `v` of each row of the script `text`, in a session of four partitions.
async fn column_of_partitions(text: String) -> Vec<String> {
    let text = text.as_str();
    let config = datafusion::prelude::SessionConfig::new()
        .with_target_partitions(4)
        .with_batch_size(2);
    let batches = pass::run_in(&pass::session_with(config), &pass::catalog(), text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e:?}"));
    (batches.iter())
        .flat_map(|batch| {
            let column = batch.column(0);
            (0..column.len()).map(|i| pass::values::literal(column, i).to_string())
        })
        .collect()
}

/// Rows of a key `k`, an order `t` and a geometry `g`, from three inputs: one of points and
/// `NULL`s, one of `NULL`s only, and one of empty points only.
const KEYED: &str = "FROM UNNEST(GENERATE_ARRAY(1, 20)) AS i
     |> SELECT MOD(i, 2) AS k, i AS t, IF(MOD(i, 3) = 0, NULL, ST_Point(i, i * i)) AS g
     |> UNION ALL
        (FROM UNNEST(GENERATE_ARRAY(21, 30)) AS i
         |> SELECT MOD(i, 2) AS k, i AS t, CAST(NULL AS GEOMETRY) AS g),
        (FROM UNNEST(GENERATE_ARRAY(31, 34)) AS i
         |> SELECT 2 AS k, i AS t, ST_GeomFromText('POINT EMPTY') AS g),
        (FROM UNNEST(GENERATE_ARRAY(35, 38)) AS i
         |> SELECT 3 AS k, i AS t, CAST(NULL AS GEOMETRY) AS g)";

#[tokio::test]
async fn the_aggregates_of_geometries_follow_the_order_of_their_arguments() {
    let row = first_row(
        "FROM UNNEST([STRUCT(3 AS t, ST_Point(3, 0) AS p), (1, ST_Point(0, 0)), (2, ST_Point(3, 4))])
         |> AGGREGATE ST_AsText(ST_MakeLine_Agg(p ORDER BY t)),
            ST_AsText(ST_MakeLine_Agg(p ORDER BY t DESC)),
            ST_AsText(ST_Collect_Agg(p ORDER BY t DESC))",
    )
    .await;
    assert_eq!(
        row,
        [
            "'LINESTRING(0 0,3 4,3 0)'",
            "'LINESTRING(3 0,3 4,0 0)'",
            "'MULTIPOINT((3 0),(3 4),(0 0))'",
        ]
    );
}

#[tokio::test]
async fn the_aggregates_of_geometries_merge_the_groups_of_partitions() {
    let odd = "1 1,5 25,7 49,11 121,13 169,17 289,19 361";
    let even = "2 4,4 16,8 64,10 100,14 196,16 256,20 400";
    let multi = |points: &str| format!("({})", points.replace(',', "),("));
    let rows = |aggregate: &str| {
        column_of_partitions(format!(
            "{KEYED} |> AGGREGATE ST_AsText({aggregate}) AS v GROUP BY k |> ORDER BY k |> SELECT v"
        ))
    };
    assert_eq!(
        rows("ST_MakeLine_Agg(g ORDER BY t)").await,
        [
            format!("'LINESTRING({even})'"),
            format!("'LINESTRING({odd})'"),
            "'LINESTRING EMPTY'".to_string(),
            "NULL".to_string(),
        ]
    );
    assert_eq!(
        rows("ST_Collect_Agg(g ORDER BY t)").await,
        [
            format!("'MULTIPOINT({})'", multi(even)),
            format!("'MULTIPOINT({})'", multi(odd)),
            "'MULTIPOINT(EMPTY,EMPTY,EMPTY,EMPTY)'".to_string(),
            "NULL".to_string(),
        ]
    );
    assert_eq!(
        rows("ST_Extent(g)").await,
        [
            "'POLYGON((2 4,2 400,20 400,20 4,2 4))'",
            "'POLYGON((1 1,1 361,19 361,19 1,1 1))'",
            "NULL",
            "NULL",
        ]
    );
    assert_eq!(
        rows("ST_Envelope(ST_Union_Agg(ST_Buffer(g, 1, 'endcap=square')))").await,
        [
            "'POLYGON((1 3,1 401,21 401,21 3,1 3))'",
            "'POLYGON((0 0,0 362,20 362,20 0,0 0))'",
            "'POLYGON EMPTY'",
            "NULL",
        ]
    );
}

#[tokio::test]
async fn the_aggregates_of_geometries_follow_a_window_frame() {
    let rows = |aggregate: &str| {
        column_of_partitions(format!(
            "FROM UNNEST(GENERATE_ARRAY(1, 6)) AS i
             |> EXTEND IF(i = 3, NULL, ST_Point(i, 0)) AS p
             |> EXTEND {} AS g
             |> EXTEND ST_AsText({}) AS v
             |> ORDER BY i |> SELECT v",
            if aggregate.contains("Union") {
                "ST_Buffer(p, 1, 'endcap=square')"
            } else {
                "p"
            },
            aggregate.replace(
                "(g)",
                "(g) OVER (ORDER BY i ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)"
            )
        ))
    };
    assert_eq!(
        rows("ST_MakeLine_Agg(g)").await,
        [
            "'LINESTRING(1 0)'",
            "'LINESTRING(1 0,2 0)'",
            "'LINESTRING(2 0)'",
            "'LINESTRING(4 0)'",
            "'LINESTRING(4 0,5 0)'",
            "'LINESTRING(5 0,6 0)'",
        ]
    );
    assert_eq!(
        rows("ST_Collect_Agg(g)").await,
        [
            "'MULTIPOINT((1 0))'",
            "'MULTIPOINT((1 0),(2 0))'",
            "'MULTIPOINT((2 0))'",
            "'MULTIPOINT((4 0))'",
            "'MULTIPOINT((4 0),(5 0))'",
            "'MULTIPOINT((5 0),(6 0))'",
        ]
    );
    assert_eq!(
        rows("ST_Extent(g)").await,
        [
            "'POINT(1 0)'",
            "'LINESTRING(1 0,2 0)'",
            "'POINT(2 0)'",
            "'POINT(4 0)'",
            "'LINESTRING(4 0,5 0)'",
            "'LINESTRING(5 0,6 0)'",
        ]
    );
    assert_eq!(
        rows("ST_Envelope(ST_Union_Agg(g))").await,
        [
            "'POLYGON((0 -1,0 1,2 1,2 -1,0 -1))'",
            "'POLYGON((0 -1,0 1,3 1,3 -1,0 -1))'",
            "'POLYGON((1 -1,1 1,3 1,3 -1,1 -1))'",
            "'POLYGON((3 -1,3 1,5 1,5 -1,3 -1))'",
            "'POLYGON((3 -1,3 1,6 1,6 -1,3 -1))'",
            "'POLYGON((4 -1,4 1,7 1,7 -1,4 -1))'",
        ]
    );
}

#[tokio::test]
async fn the_union_of_a_group_takes_each_kind_of_geometry() {
    // Rows of a square, a line across it, a point in it and a point outside it, over several
    // partitions, with rows of `NULL` and of geometries without points.
    let rows = "FROM UNNEST(GENERATE_ARRAY(1, 24)) AS i
         |> SELECT i, CASE MOD(i, 6)
              WHEN 0 THEN ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')
              WHEN 1 THEN ST_GeomFromText('LINESTRING(-1 1,3 1)')
              WHEN 2 THEN ST_Point(1, 1)
              WHEN 3 THEN ST_Point(5, 5)
              WHEN 4 THEN ST_GeomFromText('LINESTRING EMPTY')
              ELSE NULL END AS g";
    let together = column_of_partitions(format!(
        "{rows} |> AGGREGATE ST_AsText(ST_Union_Agg(g)) AS v"
    ))
    .await;
    assert_eq!(
        together,
        [
            "'GEOMETRYCOLLECTION(POLYGON((0 2,0 0,2 0,2 2,0 2)),LINESTRING(-1 1,0 1),\
          LINESTRING(2 1,3 1),POINT(5 5))'"
        ]
    );
    // A frame of the row and the row before it.
    let frames = column_of_partitions(format!(
        "{rows} |> WHERE i <= 5
         |> EXTEND ST_AsText(ST_Union_Agg(g) OVER (ORDER BY i ROWS BETWEEN 1 PRECEDING AND \
            CURRENT ROW)) AS v
         |> ORDER BY i |> SELECT v"
    ))
    .await;
    assert_eq!(
        frames,
        [
            "'LINESTRING(-1 1,3 1)'",
            "'LINESTRING(-1 1,3 1)'",
            "'MULTIPOINT((1 1),(5 5))'",
            "'POINT(5 5)'",
            "'LINESTRING EMPTY'",
        ]
    );
}

#[tokio::test]
async fn the_aggregates_of_geometries_refuse_what_they_cannot_read() {
    let of = |aggregate: &str, a: &str, b: &str| {
        format!(
            "(FROM UNNEST([ST_GeomFromText('{a}'), ST_GeomFromText('{b}')]) AS g \
             |> AGGREGATE ST_AsText({aggregate}(g)))"
        )
    };
    let square = "POLYGON((0 0,2 0,2 2,0 2,0 0))";
    let error = run_error(&format!(
        "(FROM UNNEST([ST_GeomFromText('{square}'), ST_Point(1, CAST('inf' AS FLOAT64))]) AS g \
         |> AGGREGATE ST_AsText(ST_Union_Agg(g)))"
    ))
    .await;
    assert!(error.contains("NaN or infinite"), "{error}");
    let error = run_error(&of("ST_Collect_Agg", "POINT Z(1 1 1)", "POINT(1 1)")).await;
    assert!(
        error.contains("geometries of the same dimensions"),
        "{error}"
    );
    let error = run_error(&of(
        "ST_MakeLine_Agg",
        "POINT Z(1 1 1)",
        "LINESTRING(1 1,2 2)",
    ))
    .await;
    assert!(error.contains("lines of the same dimensions"), "{error}");
    let error = run_error(
        "(FROM UNNEST([ST_Point(1, 1), ST_Point(1, CAST('inf' AS FLOAT64))]) AS g \
         |> AGGREGATE ST_AsText(ST_Extent(g)))",
    )
    .await;
    assert!(error.contains("NaN or infinite"), "{error}");
    let error = run_error(
        "(FROM UNNEST([ST_Point(1, 1), ST_Point(CAST('nan' AS FLOAT64), 1)]) AS g \
         |> AGGREGATE ST_AsText(ST_MakeLine_Agg(g)))",
    )
    .await;
    assert!(error.contains("NaN or infinite"), "{error}");
    // An aggregate has its own name, and the name of two geometries takes two.
    let errors = script_errors("FROM one |> AGGREGATE ST_Union(ST_Point(1, 1))");
    assert!(errors[0].contains("ST_Union"), "{errors:?}");
}

#[tokio::test]
async fn the_aggregates_of_geometries_give_geometries() {
    let batches = pass::run(
        "FROM UNNEST([1, 2]) AS i
         |> EXTEND ST_Point(i, i) AS p
         |> EXTEND ST_Extent(p) OVER (ORDER BY i) AS running
         |> AGGREGATE ST_Union_Agg(ST_Envelope(ST_Buffer(p, 1))) AS area, ST_Collect_Agg(p) AS parts,
            ST_MakeLine_Agg(p ORDER BY i) AS line, ST_Extent(p) AS box, ANY_VALUE(running) AS running",
    )
    .await
    .unwrap();
    let schema = batches[0].schema();
    for field in schema.fields() {
        assert_eq!(
            field
                .metadata()
                .get("ARROW:extension:name")
                .map(String::as_str),
            Some("geoarrow.wkb"),
            "{}",
            field.name()
        );
    }
}

#[tokio::test]
async fn the_aggregates_of_geometries_follow_each_frame() {
    let rows = |aggregate: &str, over: &str| {
        column_of_partitions(format!(
            "FROM UNNEST(GENERATE_ARRAY(1, 4)) AS i
             |> EXTEND IF(i = 2, NULL, ST_Point(i, 0)) AS p
             |> EXTEND {} AS g
             |> EXTEND ST_AsText({aggregate}(g) OVER ({over})) AS v
             |> ORDER BY i |> SELECT v",
            if aggregate.contains("Union") {
                "ST_Envelope(ST_Buffer(p, 1))"
            } else {
                "p"
            },
        ))
    };
    // The rows up to the row, which the default frame of an order gives.
    let running = "ORDER BY i";
    assert_eq!(
        rows("ST_MakeLine_Agg", running).await,
        [
            "'LINESTRING(1 0)'",
            "'LINESTRING(1 0)'",
            "'LINESTRING(1 0,3 0)'",
            "'LINESTRING(1 0,3 0,4 0)'"
        ]
    );
    assert_eq!(
        rows("ST_Extent", running).await,
        [
            "'POINT(1 0)'",
            "'POINT(1 0)'",
            "'LINESTRING(1 0,3 0)'",
            "'LINESTRING(1 0,4 0)'"
        ]
    );
    assert_eq!(
        rows("ST_Union_Agg", running).await[2],
        "'POLYGON((0 1,0 -1,4 -1,4 1,0 1))'"
    );
    // Each row of the partition.
    assert_eq!(
        rows("ST_Collect_Agg", "").await,
        ["'MULTIPOINT((1 0),(3 0),(4 0))'"; 4]
    );
    assert_eq!(rows("ST_Extent", "").await, ["'LINESTRING(1 0,4 0)'"; 4]);
    // The two rows before the row, which are no rows for the first row.
    let before = "ORDER BY i ROWS BETWEEN 2 PRECEDING AND 1 PRECEDING";
    assert_eq!(
        rows("ST_MakeLine_Agg", before).await,
        [
            "NULL",
            "'LINESTRING(1 0)'",
            "'LINESTRING(1 0)'",
            "'LINESTRING(3 0)'"
        ]
    );
    assert_eq!(
        rows("ST_Collect_Agg", before).await,
        [
            "NULL",
            "'MULTIPOINT((1 0))'",
            "'MULTIPOINT((1 0))'",
            "'MULTIPOINT((3 0))'"
        ]
    );
    assert_eq!(
        rows("ST_Extent", before).await,
        ["NULL", "'POINT(1 0)'", "'POINT(1 0)'", "'POINT(3 0)'"]
    );
    assert_eq!(
        rows("ST_Union_Agg", before).await,
        [
            "NULL",
            "'POLYGON((0 -1,0 1,2 1,2 -1,0 -1))'",
            "'POLYGON((0 -1,0 1,2 1,2 -1,0 -1))'",
            "'POLYGON((2 -1,2 1,4 1,4 -1,2 -1))'"
        ]
    );
}
