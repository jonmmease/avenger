//! The type `GEOMETRY`: the functions between a geometry and its well-known binary, and the
//! places of a script that write or keep the type.

use crate::pass;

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

/// Splits a two-argument call `ST_AsText(<func>(<a>, <b>))` into `(a, b)`, respecting
/// parentheses and single-quoted string literals.
fn split_binary_call<'a>(expression: &'a str, func: &str) -> Option<(&'a str, &'a str)> {
    let inner = expression
        .strip_prefix("ST_AsText(")?
        .strip_prefix(func)?
        .strip_prefix('(')?
        .strip_suffix("))")?;
    let mut depth = 0usize;
    let mut in_quote = false;
    for (idx, byte) in inner.bytes().enumerate() {
        match byte {
            b'\'' => in_quote = !in_quote,
            b'(' if !in_quote => depth += 1,
            b')' if !in_quote => depth = depth.saturating_sub(1),
            b',' if !in_quote && depth == 0 => {
                return Some((inner[..idx].trim(), inner[idx + 1..].trim()));
            }
            _ => {}
        }
    }
    None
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
        let Ok(Geometry::GeometryCollection(parts)) = Geometry::try_from(geometry) else {
            panic!("{text}");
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
    // Intentional differences from PostGIS 3.5:
    // - ST_Intersection returns 2D (x, y) only.
    // - ST_ForcePolygonCCW reorients polygon rings only and leaves lines untouched (PostGIS
    //   reverses lines as a side effect of implementing it via ST_Reverse(ST_ForcePolygonCW)).
    // - ST_SnapToGrid rejects negative grid sizes as an error (PostGIS leaves coordinates unchanged).
    // - ST_Split preserves M on lines cut by lines, and does not emit a 1-point piece when a point
    //   blade sits at a repeated endpoint of a line.
    // - ST_LineSubstring / ST_LineInterpolatePoints agree with ST_LineInterpolatePoint at
    //   zero-length segments.
    // - ST_LineMerge orders unjoined lines by coordinates and merges multilines inside collections.
    // - ST_UnaryUnion returns 2D on multi-polygon unions and preserves single polygons as-is.
    let differences = [
        (
            "ST_AsText(ST_Intersection(ST_GeomFromText('LINESTRING Z (0 0 0,2 2 4)'), \
             ST_GeomFromText('LINESTRING(0 2,2 0)')))",
            "POINT(1 1)",
        ),
        (
            "ST_AsText(ST_ForcePolygonCCW(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)')))",
            "LINESTRING(0 0,3 4,3 0)",
        ),
        (
            "ST_AsText(ST_ForcePolygonCCW(ST_GeomFromText('MULTILINESTRING((0 0,1 1),(2 2,2 5,6 5))')))",
            "MULTILINESTRING((0 0,1 1),(2 2,2 5,6 5))",
        ),
        (
            "ST_AsText(ST_ForcePolygonCCW(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 1),LINESTRING(0 0,3 4),POLYGON((0 0,4 0,4 3,0 0)))')))",
            "GEOMETRYCOLLECTION(POINT(1 1),LINESTRING(0 0,3 4),POLYGON((0 0,4 0,4 3,0 0)))",
        ),
        (
            "ST_AsText(ST_SnapToGrid(ST_GeomFromText('POINT(1.26 2.74)'), -0.5))",
            "ERROR",
        ),
        (
            "ST_AsText(ST_Split(ST_GeomFromText('LINESTRING ZM(0 0 0 10,4 0 8 20)'), \
             ST_GeomFromText('LINESTRING(2 -1,2 1)')))",
            "GEOMETRYCOLLECTION ZM (LINESTRING ZM (0 0 0 10,2 0 4 15),LINESTRING ZM (2 0 4 15,4 0 8 20))",
        ),
        (
            "ST_AsText(ST_Split(ST_GeomFromText('LINESTRING(0 0,2 0,2 0)'), \
             ST_GeomFromText('POINT(2 0)')))",
            "GEOMETRYCOLLECTION(LINESTRING(0 0,2 0,2 0))",
        ),
        (
            "ST_AsText(ST_LineSubstring(ST_GeomFromText('LINESTRING Z(0 0 0,10 0 10,10 0 20)'), 0.5, 1))",
            "LINESTRING Z (5 0 5,10 0 10,10 0 20)",
        ),
        (
            "ST_AsText(ST_LineSubstring(ST_GeomFromText('LINESTRING Z(0 0 0,10 0 10,10 0 20)'), 1, 1))",
            "POINT Z (10 0 20)",
        ),
        (
            "ST_AsText(ST_LineSubstring(ST_GeomFromText('LINESTRING Z(0 0 0,0 0 10,10 0 20)'), 0, 0))",
            "POINT Z (0 0 0)",
        ),
        (
            "ST_AsText(ST_LineSubstring(ST_GeomFromText('LINESTRING Z(0 0 0,0 0 10,10 0 20)'), 0, 0.5))",
            "LINESTRING Z (0 0 0,0 0 10,5 0 15)",
        ),
        (
            "ST_AsText(ST_LineInterpolatePoints(ST_GeomFromText('LINESTRING Z(0 0 0,5 0 1,5 0 7,10 0 8)'), 0.5))",
            "MULTIPOINT Z ((5 0 1),(10 0 8))",
        ),
        (
            "ST_AsText(ST_LineInterpolatePoints(ST_GeomFromText('LINESTRING Z(0 0 0,5 0 1,5 0 7,10 0 8)'), 0.25))",
            "MULTIPOINT Z ((2.5 0 0.5),(5 0 1),(7.5 0 7.5),(10 0 8))",
        ),
        (
            "ST_AsText(ST_LineMerge(ST_GeomFromText('MULTILINESTRING((0 0,1 0),(1 0,2 0),(1 0,1 1))')))",
            "MULTILINESTRING((0 0,1 0),(1 0,1 1),(1 0,2 0))",
        ),
        (
            "ST_AsText(ST_LineMerge(ST_GeomFromText('MULTILINESTRING((0 0,1 0),(1 0,2 0),(1 0,1 1),(1 0,1 -1))')))",
            "MULTILINESTRING((0 0,1 0),(1 0,1 -1),(1 0,1 1),(1 0,2 0))",
        ),
        (
            "ST_AsText(ST_LineMerge(ST_GeomFromText('GEOMETRYCOLLECTION(LINESTRING(0 0,1 0),POLYGON((1 0,2 0,2 1,1 0)),MULTILINESTRING((1 0,2 0),(7 7,8 8)))')))",
            "MULTILINESTRING((0 0,1 0,2 0),(7 7,8 8))",
        ),
        (
            "ST_AsText(ST_UnaryUnion(ST_GeomFromText('POLYGON M((0 0 1,1 0 2,1 1 3,0 0 1))')))",
            "POLYGON M ((0 0 1,1 0 2,1 1 3,0 0 1))",
        ),
        (
            "ST_AsText(ST_UnaryUnion(ST_GeomFromText('MULTIPOLYGON Z(((0 0 1,1 0 2,1 1 3,0 0 1)))')))",
            "POLYGON((1 1,0 0,1 0,1 1))",
        ),
        (
            "ST_AsText(ST_UnaryUnion(ST_GeomFromText('POINT Z EMPTY')))",
            "POINT EMPTY",
        ),
    ];
    let mut failures = Vec::new();
    let lines = include_str!("../data/postgis_geometry.tsv").lines();
    for line in lines.filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [kind, expression, postgis] = fields[..] else {
            panic!("{line}");
        };
        let (kind, want) = match differences.iter().find(|(e, _)| *e == expression) {
            Some((_, "ERROR")) => ("error", "ERROR"),
            Some((_, ours)) => (kind, *ours),
            None => (kind, postgis),
        };
        if kind == "error" {
            // Confirm the expression parses and type-checks cleanly so typos cannot pass as
            // expected runtime errors.
            let analysis_errors = pass::errors(&format!("FROM one |> SELECT {expression} AS v"));
            if !analysis_errors.is_empty() {
                failures.push(format!(
                    "{expression}: expected runtime error, got analysis error {analysis_errors:?}"
                ));
                continue;
            }
        }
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
            _ => false,
        };
        if !same {
            failures.push(format!("{expression}: PostGIS {want}, avenger-sql {found}"));
        }
        // Check commutativity programmatically for non-empty ST_Intersection(a, b) calls,
        // and reverse-order symmetry for non-empty ST_ShortestLine(a, b) calls.
        if kind == "shape" && !expression.contains("EMPTY") {
            if let Some((a, b)) = split_binary_call(expression, "ST_Intersection") {
                if a != b {
                    let swapped = format!("ST_AsText(ST_Intersection({b}, {a}))");
                    match pass::value(&swapped).await {
                        Ok(array) => {
                            let swapped_found = pass::values::literal(&array, 0);
                            if !same_shape(swapped_found.trim_matches('\''), want) {
                                failures.push(format!(
                                    "{swapped}: PostGIS {want}, avenger-sql {swapped_found}"
                                ));
                            }
                        }
                        Err(errors) => {
                            failures
                                .push(format!("{swapped}: PostGIS {want}, avenger-sql {errors:?}"));
                        }
                    }
                }
            } else if let Some((a, b)) = split_binary_call(expression, "ST_ShortestLine") {
                if a != b && want != "NULL" {
                    let swapped = format!("ST_AsText(ST_ShortestLine({b}, {a}))");
                    match pass::value(&swapped).await {
                        Ok(array) => {
                            let swapped_found = pass::values::literal(&array, 0);
                            let reversed = swapped_found.trim_matches('\'');
                            let parse_line = |wkt: &str| -> Option<[[f64; 2]; 2]> {
                                let g = wkt::Wkt::<f64>::from_str(wkt).ok()?;
                                let geo_types::Geometry::LineString(l) =
                                    geo_types::Geometry::try_from(g).ok()?
                                else {
                                    return None;
                                };
                                (l.0.len() == 2)
                                    .then(|| [[l.0[0].x, l.0[0].y], [l.0[1].x, l.0[1].y]])
                            };
                            use std::str::FromStr;
                            let ok = match (parse_line(want), parse_line(reversed)) {
                                (Some([w0, w1]), Some([r0, r1])) => {
                                    close(w0[0], r1[0])
                                        && close(w0[1], r1[1])
                                        && close(w1[0], r0[0])
                                        && close(w1[1], r0[1])
                                }
                                _ => false,
                            };
                            if !ok {
                                failures.push(format!(
                                    "{swapped}: expected reverse of {want}, got {swapped_found}"
                                ));
                            }
                        }
                        Err(errors) => {
                            failures.push(format!(
                                "{swapped}: expected reverse of {want}, got {errors:?}"
                            ));
                        }
                    }
                }
            }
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
async fn lines_of_many_segments_share_the_points_where_they_cross() {
    // Two lines of 4,000 segments each, which cross once between each pair of their points.
    let count = 4_000;
    let line = |first: usize| {
        let points: Vec<String> = (0..=count)
            .map(|i| format!("{i} {}", (i + first) % 2))
            .collect();
        format!("ST_GeomFromText('LINESTRING({})')", points.join(","))
    };
    let row = first_row(&format!(
        "FROM one |> SELECT ST_Intersection({}, {}) AS shared
         |> SELECT ARRAY_LENGTH(SPLIT(ST_AsText(shared), ',')), ST_AsText(ST_Centroid(shared))",
        line(0),
        line(1)
    ))
    .await;
    assert_eq!(row, ["4000", "'POINT(2000 0.5)'"]);
}

#[tokio::test]
async fn bytes_of_a_count_that_they_do_not_hold_are_an_error() {
    // A line, a polygon, a multi line and a collection, each of 4,294,967,295 parts, and
    // 20,000 collections that are each inside the one before.
    let mut calls: Vec<String> = ["02", "03", "05", "07"]
        .iter()
        .map(|kind| format!("ST_GeomFromWKB(FROM_HEX('01{kind}000000ffffffff'))"))
        .collect();
    calls.push(
        "ST_GeomFromWKB(FROM_HEX(CONCAT(REPEAT('010700000001000000', 20000), \
         '010700000000000000')))"
            .to_string(),
    );
    for call in calls {
        let found = pass::value(&format!("ST_AsText({call})")).await;
        let text = format!("{:?}", found.unwrap_err());
        assert!(
            text.contains("ST_GeomFromWKB takes well-known binary"),
            "{call}: {text}"
        );
    }
}

#[tokio::test]
async fn bytes_of_a_multi_geometry_with_a_part_of_another_kind_are_an_error() {
    let point = wkb(0.0, 0.0);
    let line = format!("010200000002000000{}{}", &point[10..], &wkb(1.0, 1.0)[10..]);
    for (multi, part) in [("04", &line), ("05", &point), ("06", &point), ("06", &line)] {
        let call = format!("ST_AsText(ST_GeomFromWKB(FROM_HEX('01{multi}00000001000000{part}')))");
        let text = format!("{:?}", pass::value(&call).await.unwrap_err());
        assert!(
            text.contains("ST_GeomFromWKB takes well-known binary"),
            "{call}: {text}"
        );
    }
    let collection = format!("ST_GeomFromWKB(FROM_HEX('010700000002000000{point}{line}'))");
    let array = pass::value(&format!("ST_AsText({collection})")).await;
    assert_eq!(
        pass::values::literal(&array.unwrap(), 0),
        "'GEOMETRYCOLLECTION(POINT(0 0),LINESTRING(0 0,1 1))'"
    );
}

#[tokio::test]
async fn text_of_many_geometries_inside_each_other_is_an_error() {
    let nested = |count: usize| {
        format!(
            "ST_AsText(ST_GeomFromText(CONCAT(REPEAT('GEOMETRYCOLLECTION(', {count}), \
             'POINT(1 2)', REPEAT(')', {count}))))"
        )
    };
    for count in [50_000, 33] {
        let text = format!("{:?}", pass::value(&nested(count)).await.unwrap_err());
        assert!(text.contains("inside each other"), "{count}: {text}");
    }
    let array = pass::value(&nested(32)).await.unwrap();
    let text = pass::values::literal(&array, 0);
    assert!(
        text.ends_with("(POINT(1 2)))))))))))))))))))))))))))))))))'"),
        "{text}"
    );
}

#[tokio::test]
async fn a_geometry_without_points_is_within_no_distance() {
    let infinite = "CAST('inf' AS FLOAT64)";
    for (a, want) in [
        ("POINT EMPTY", "FALSE"),
        ("POLYGON EMPTY", "FALSE"),
        ("GEOMETRYCOLLECTION EMPTY", "FALSE"),
        ("POINT(1 0)", "TRUE"),
    ] {
        let call = format!("ST_DWithin(ST_GeomFromText('{a}'), ST_Point(0, 0), {infinite})");
        let array = pass::value(&call).await.unwrap();
        assert_eq!(pass::values::literal(&array, 0), want, "{a}");
    }
    // A NULL geometry gives NULL before the error of a distance below 0.
    let call = "ST_DWithin(CAST(NULL AS GEOMETRY), ST_Point(0, 0), -1)";
    let array = pass::value(call).await.unwrap();
    assert_eq!(pass::values::literal(&array, 0), "NULL");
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
async fn intersection_keeps_nearby_pieces_when_a_collection_has_a_distant_point() {
    // A distant point at 1e12 must not inflate the covering slack around a polygon near the origin.
    let g = "ST_GeomFromText('GEOMETRYCOLLECTION(POLYGON((0 0,10 0,10 10,0 10,0 0)),POINT(10.5 5),POINT(1000000000000 0))')";
    let array = pass::value(&format!("ST_AsText(ST_Intersection({g}, {g}))"))
        .await
        .unwrap();
    let text = pass::values::literal(&array, 0);
    assert!(
        same_shape(
            text.trim_matches('\''),
            "GEOMETRYCOLLECTION(POLYGON((0 0,0 10,10 10,10 0,0 0)),POINT(10.5 5),POINT(1000000000000 0))"
        ),
        "{text}"
    );
}

#[tokio::test]
async fn intersection_exact_snapping_does_not_collapse_small_polygons_or_use_line_extent() {
    // A small polygon near (0, 0) inside a collection with distant crossing lines must keep its area.
    let a = "ST_GeomFromText('GEOMETRYCOLLECTION(POLYGON((0 0,0.01 0,0.01 0.01,0 0.01,0 0)),LINESTRING(1000000 0,1000010 10))')";
    let b = "ST_GeomFromText('GEOMETRYCOLLECTION(POLYGON((0.002 0.002,0.008 0.002,0.008 0.008,0.002 0.008,0.002 0.002)),LINESTRING(1000000 10,1000010 0))')";
    let array = pass::value(&format!("ST_Area(ST_Intersection({a}, {b}))"))
        .await
        .unwrap();
    let area: f64 = pass::values::literal(&array, 0).parse().unwrap();
    assert!(close(area, 0.000036), "area={area}");
}

#[tokio::test]
async fn scale_with_an_empty_factor_or_origin_gives_null() {
    let row = first_row(
        "FROM one |> SELECT
         ST_Scale(ST_GeomFromText('LINESTRING(0 0,1 1)'), ST_GeomFromText('POINT EMPTY')) IS NULL,
         ST_Scale(ST_GeomFromText('LINESTRING(0 0,1 1)'), ST_Point(2, 2), ST_GeomFromText('POINT EMPTY')) IS NULL",
    )
    .await;
    assert_eq!(row, ["TRUE", "TRUE"]);
}

#[tokio::test]
async fn non_finite_coordinates_error_consistently_in_geo_operations() {
    let inf_pt = "ST_Point(CAST('inf' AS FLOAT64), 0)";
    let nan_pt = "ST_Point(CAST('NaN' AS FLOAT64), 1)";
    for expr in [
        format!("ST_Intersects({inf_pt}, ST_Point(0, 0))"),
        format!("ST_Intersects({inf_pt}, {inf_pt})"),
        format!("ST_Intersects({nan_pt}, ST_Point(0, 0))"),
        format!("ST_DWithin({inf_pt}, ST_Point(0, 0), 1)"),
        format!("ST_AsText(ST_Intersection({inf_pt}, ST_Point(0, 0)))"),
        format!("ST_AsText(ST_Centroid({inf_pt}))"),
    ] {
        let err = format!("{:?}", pass::value(&expr).await.unwrap_err());
        assert!(err.contains("NaN or infinite"), "{expr}: {err}");
    }
    // NULL still wins before non-finite errors.
    let row = first_row(&format!(
        "FROM one |> SELECT ST_DWithin({inf_pt}, ST_Point(0, 0), CAST(NULL AS FLOAT64)) IS NULL"
    ))
    .await;
    assert_eq!(row, ["TRUE"]);
}

#[tokio::test]
async fn wkb_rejects_trailing_bytes_and_hybrid_headers_and_ignores_ewkb_srid() {
    let trailing = format!("{}00", wkb(1.0, 2.0));
    let err = format!(
        "{:?}",
        pass::value(&format!(
            "ST_AsText(ST_GeomFromWKB(FROM_HEX('{trailing}')))"
        ))
        .await
        .unwrap_err()
    );
    assert!(
        err.contains("ST_GeomFromWKB takes well-known binary"),
        "{err}"
    );

    // Hybrid EWKB Z flag (0x80000000) + ISO Z code (1001 = 0x03e9) -> 0x800003e9 (LE: e9 03 00 80).
    let hybrid = format!(
        "01e9030080{}{}{}",
        &wkb(1.0, 2.0)[10..],
        "0000000000000840",
        ""
    );
    let err = format!(
        "{:?}",
        pass::value(&format!("ST_AsText(ST_GeomFromWKB(FROM_HEX('{hybrid}')))"))
            .await
            .unwrap_err()
    );
    assert!(
        err.contains("ST_GeomFromWKB takes well-known binary"),
        "{err}"
    );

    // EWKB POINT(1 2) with SRID=4326 (0x20000001 LE: 01 00 00 20, SRID 4326 LE: e6 10 00 00).
    let ewkb = format!("0101000020e6100000{}", &wkb(1.0, 2.0)[10..]);
    let array = pass::value(&format!("ST_AsText(ST_GeomFromWKB(FROM_HEX('{ewkb}')))"))
        .await
        .unwrap();
    assert_eq!(pass::values::literal(&array, 0), "'POINT(1 2)'");
}

#[tokio::test]
async fn boundary_and_wkt_edge_cases() {
    // ST_Boundary normalizes -0.0 and 0.0 when canceling line endpoints.
    let array =
        pass::value("ST_AsText(ST_Boundary(ST_GeomFromText('LINESTRING(-0.0 0,1 1,0.0 0)')))")
            .await
            .unwrap();
    assert_eq!(pass::values::literal(&array, 0), "'MULTIPOINT EMPTY'");

    // Leading EMPTY in an implicit-3D multilinestring still infers Z, without leaking across a collection.
    let array = pass::value("ST_AsText(ST_GeomFromText('MULTILINESTRING(EMPTY,(0 0 1,1 1 2))'))")
        .await
        .unwrap();
    assert_eq!(
        pass::values::literal(&array, 0),
        "'MULTILINESTRING Z (EMPTY,(0 0 1,1 1 2))'"
    );
    let array = pass::value(
        "ST_AsText(ST_GeomFromText('GEOMETRYCOLLECTION(MULTILINESTRING(EMPTY),POINT(1 2 3))'))",
    )
    .await
    .unwrap();
    assert_eq!(
        pass::values::literal(&array, 0),
        "'GEOMETRYCOLLECTION Z (MULTILINESTRING(EMPTY),POINT Z (1 2 3))'"
    );

    // 3D ring with mismatched start/end Z is rejected as not closed.
    let err = format!(
        "{:?}",
        pass::value("ST_AsText(ST_GeomFromText('POLYGON Z ((0 0 1,1 0 1,1 1 1,0 0 2))'))")
            .await
            .unwrap_err()
    );
    assert!(err.contains("not closed"), "{err}");

    // ST_AsText rounds halfway to even (2^-16 = 0.0000152587890625, 3*2^-16 = 0.0000457763671875).
    let array = pass::value("ST_AsText(ST_Point(1.0 / 65536, 3.0 / 65536))")
        .await
        .unwrap();
    assert_eq!(
        pass::values::literal(&array, 0),
        "'POINT(0.000015258789062 0.000045776367188)'"
    );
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
         ST_MakeEnvelope(1, 2, 3, CAST(NULL AS FLOAT64)) IS NULL,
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
        (
            format!("ST_AsText(ST_Collect({iso}, ST_MakePoint(4, 5, 6)))"),
            "'GEOMETRYCOLLECTION Z (GEOMETRYCOLLECTION(POINT Z (1 2 3)),POINT Z (4 5 6))'",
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
async fn snap_segmentize_azimuth_and_dedup_edge_cases() {
    // ST_SnapToGrid rejects negative, NaN, and infinite grid sizes.
    for size in ["-1", "CAST('NaN' AS FLOAT64)", "CAST('inf' AS FLOAT64)"] {
        let call = format!("ST_AsText(ST_SnapToGrid(ST_Point(1, 2), {size}))");
        let err = format!("{:?}", pass::value(&call).await.unwrap_err());
        assert!(err.contains("finite and not negative"), "{call}: {err}");
    }

    // ST_Segmentize rejects non-finite coordinates and caps at 2^20 points.
    let err = format!(
        "{:?}",
        pass::value(
            "ST_AsText(ST_Segmentize(ST_MakeLine(ST_Point(CAST('NaN' AS FLOAT64), 0), ST_Point(1, 0)), 1))"
        )
        .await
        .unwrap_err()
    );
    assert!(err.contains("NaN or infinite"), "{err}");
    let err = format!(
        "{:?}",
        pass::value("ST_NPoints(ST_Segmentize(ST_GeomFromText('LINESTRING(0 0,2000000 0)'), 1))")
            .await
            .unwrap_err()
    );
    assert!(err.contains("1048576"), "{err}");

    // ST_Azimuth stays accurate for tiny angles east of North (no pi/2 cancellation).
    let array = pass::value("ST_Azimuth(ST_Point(0, 0), ST_Point(1e-12, 1))")
        .await
        .unwrap();
    let angle: f64 = pass::values::literal(&array, 0).parse().unwrap();
    assert!((angle - 1e-12).abs() < 1e-24, "angle={angle}");

    // ST_RemoveRepeatedPoints strips empty members and normalizes -0.0/0.0 in MULTIPOINT.
    let array = pass::value(
        "ST_AsText(ST_RemoveRepeatedPoints(ST_GeomFromText('MULTILINESTRING(EMPTY,(0 0,1 1))')))",
    )
    .await
    .unwrap();
    assert_eq!(
        pass::values::literal(&array, 0),
        "'MULTILINESTRING((0 0,1 1))'"
    );
    let array = pass::value(
        "ST_AsText(ST_RemoveRepeatedPoints(ST_GeomFromText('MULTIPOINT((-0.0 0),(0 0),(1 1))')))",
    )
    .await
    .unwrap();
    assert_eq!(
        pass::values::literal(&array, 0),
        "'MULTIPOINT((0 0),(1 1))'"
    );
}

#[tokio::test]
async fn the_functions_of_two_polygons_take_no_other_geometry() {
    let square = "ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')";
    for function in ["ST_Union", "ST_Difference", "ST_SymDifference"] {
        let message = run_error(&format!("ST_AsText({function}({square}, ST_Point(1, 1)))")).await;
        assert!(message.contains("takes polygons"), "{message}");
        let message = run_error(&format!(
            "ST_AsText({function}({square}, ST_GeomFromText('GEOMETRYCOLLECTION(POLYGON((0 0,1 0,1 1,0 0)),POINT(5 5))')))"
        ))
        .await;
        assert!(message.contains("takes polygons"), "{message}");
        let row = first_row(&format!(
            "FROM one |> SELECT ST_Area({function}({square}, ST_GeomFromText('POINT EMPTY'))),
               {function}({square}, CAST(NULL AS GEOMETRY)) IS NULL"
        ))
        .await;
        assert_eq!(row, ["4.0", "TRUE"]);
    }
    // Polygon-only geometry collections (including nested, overlapping, and empty members) work.
    let col = "ST_GeomFromText('GEOMETRYCOLLECTION(POINT EMPTY,POLYGON((0 0,2 0,2 2,0 2,0 0)),GEOMETRYCOLLECTION(POLYGON((1 0,3 0,3 2,1 2,1 0))))')";
    let other = "ST_GeomFromText('POLYGON((2 0,4 0,4 2,2 2,2 0))')";
    let row = first_row(&format!(
        "FROM one |> SELECT ST_Area(ST_Union({col}, {other})),
           ST_Area(ST_Difference({col}, {other})),
           ST_Area(ST_SymDifference({col}, {other}))"
    ))
    .await;
    assert_eq!(row, ["8.0", "4.0", "6.0"]);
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
async fn point_on_surface_lies_on_the_geometry() {
    // Polygons (convex, concave/U-shaped, with hole, multipolygon): point is strictly interior.
    for wkt in [
        "POLYGON((0 0,4 0,4 4,0 4,0 0))",
        "POLYGON((0 0,4 0,4 4,2 1,0 4,0 0))",
        "POLYGON((0 0,6 0,6 2,2 2,2 6,0 6,0 0))",
        "POLYGON((0 0,10 0,10 10,0 10,0 0),(2 2,2 8,8 8,8 2,2 2))",
        "MULTIPOLYGON(((0 0,1 0,1 1,0 0)),((5 5,7 5,7 7,5 5)))",
    ] {
        let array = pass::value(&format!(
            "ST_Contains(ST_GeomFromText('{wkt}'), ST_PointOnSurface(ST_GeomFromText('{wkt}')))"
        ))
        .await
        .unwrap();
        assert_eq!(pass::values::literal(&array, 0), "TRUE", "{wkt}");
    }
    // Points, lines, multipoints, and collections: point is covered by the geometry.
    for wkt in [
        "POINT(1 1)",
        "MULTIPOINT((0 0),(4 0),(2 2))",
        "LINESTRING(0 0,5 0)",
        "LINESTRING(0 0,1 3,2 1,5 5,6 0)",
        "GEOMETRYCOLLECTION(POINT(9 9),LINESTRING(0 0,3 4))",
        "GEOMETRYCOLLECTION(POINT(9 9),POLYGON((0 0,4 0,4 4,0 4,0 0)))",
    ] {
        let array = pass::value(&format!(
            "ST_Covers(ST_GeomFromText('{wkt}'), ST_PointOnSurface(ST_GeomFromText('{wkt}')))"
        ))
        .await
        .unwrap();
        assert_eq!(pass::values::literal(&array, 0), "TRUE", "{wkt}");
    }
    // Empty geometries give POINT EMPTY; NULL gives NULL.
    let row = first_row(
        "FROM one |> SELECT
           ST_AsText(ST_PointOnSurface(ST_GeomFromText('POLYGON EMPTY'))),
           ST_AsText(ST_PointOnSurface(ST_GeomFromText('POINT EMPTY'))),
           ST_PointOnSurface(CAST(NULL AS GEOMETRY)) IS NULL",
    )
    .await;
    assert_eq!(row, ["'POINT EMPTY'", "'POINT EMPTY'", "TRUE"]);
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
           ST_LineInterpolatePoint({null}, 0.5) IS NULL, ST_IsValid({null}) IS NULL"
    ))
    .await;
    assert_eq!(row, vec!["TRUE"; 10]);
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
    let inf_pt = "ST_Point(CAST('inf' AS FLOAT64), 0)";
    for call in [
        format!("ST_Contains({line}, ST_Point(0, 0))"),
        format!("ST_AsText(ST_ConvexHull({line}))"),
        format!("ST_Distance({line}, ST_Point(0, 0))"),
        format!("ST_AsText(ST_Buffer({line}, 1))"),
        format!("ST_AsText(ST_Simplify({line}, 1))"),
        format!("ST_AsText(ST_LineInterpolatePoint({line}, 0.5))"),
        format!("ST_LineLocatePoint({line}, ST_Point(0, 0))"),
        format!("ST_LineLocatePoint(ST_GeomFromText('LINESTRING(0 0,10 0)'), {inf_pt})"),
    ] {
        let message = run_error(&call).await;
        assert!(message.contains("NaN or infinite"), "{call}: {message}");
    }
    let row = first_row(&format!(
        "FROM one |> SELECT ST_IsValid({line}),
           ST_LineLocatePoint(ST_GeomFromText('LINESTRING(0 0,10 0)'), ST_GeomFromText('POINT EMPTY')) IS NULL,
           ST_IsSimple(ST_Collect(ST_Point(0, 0), ST_Point(-0.0, 0)))"
    ))
    .await;
    assert_eq!(row, ["FALSE", "TRUE", "FALSE"]);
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
           ST_AsText(ST_Buffer(ST_GeomFromText('POINT EMPTY'), 1)),
           ST_Buffer(ST_Point(CAST('NaN' AS FLOAT64), 1), CAST(NULL AS FLOAT64)) IS NULL,
           ST_Buffer(ST_Point(0, 0), CAST('NaN' AS FLOAT64), CAST(NULL AS STRING)) IS NULL,
           ST_Buffer(ST_Point(0, 0), CAST('inf' AS FLOAT64), CAST(NULL AS INT64)) IS NULL"
    ))
    .await;
    let mut want = vec!["TRUE"; 5];
    want.extend(["'POLYGON EMPTY'", "TRUE", "TRUE", "TRUE"]);
    assert_eq!(row, want);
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

    // Verify Arrow GEOMETRY extension metadata survives both CROSS JOIN and LEFT JOIN UNNEST.
    for join in ["CROSS JOIN", "LEFT JOIN"] {
        let batches = pass::run(&format!(
            "{table} |> {join} UNNEST(ST_Dump(g)) AS part |> SELECT part.geom AS geom"
        ))
        .await
        .unwrap();
        assert_eq!(
            batches[0].schema().field(0).metadata()["ARROW:extension:name"],
            "geoarrow.wkb",
            "{join}"
        );
    }

    // Verify full (path, geom) tuples across nested collections, empty members, and Z/M dimensions.
    for (wkt, expected) in [
        ("POINT(0 0)", vec![("[]", "'POINT(0 0)'")]),
        ("LINESTRING M(0 0 1,1 1 2)", vec![("[]", "'LINESTRING M (0 0 1,1 1 2)'")]),
        (
            "MULTIPOLYGON(((0 0,1 0,1 1,0 0)),((5 5,6 5,6 6,5 5)))",
            vec![
                ("[1]", "'POLYGON((0 0,1 0,1 1,0 0))'"),
                ("[2]", "'POLYGON((5 5,6 5,6 6,5 5))'"),
            ],
        ),
        (
            "GEOMETRYCOLLECTION(POINT(0 0),MULTIPOINT(1 1,2 2),GEOMETRYCOLLECTION(LINESTRING(0 0,1 1)))",
            vec![
                ("[1]", "'POINT(0 0)'"),
                ("[2, 1]", "'POINT(1 1)'"),
                ("[2, 2]", "'POINT(2 2)'"),
                ("[3, 1]", "'LINESTRING(0 0,1 1)'"),
            ],
        ),
        (
            "GEOMETRYCOLLECTION(POINT(1 1),POINT EMPTY,MULTIPOINT EMPTY)",
            vec![("[1]", "'POINT(1 1)'"), ("[2]", "'POINT EMPTY'")],
        ),
        (
            "GEOMETRYCOLLECTION(GEOMETRYCOLLECTION(MULTILINESTRING Z((0 0 1,1 1 2),(2 2 3,3 3 4))))",
            vec![
                ("[1, 1, 1]", "'LINESTRING Z (0 0 1,1 1 2)'"),
                ("[1, 1, 2]", "'LINESTRING Z (2 2 3,3 3 4)'"),
            ],
        ),
    ] {
        let rows = all_rows(&format!(
            "FROM UNNEST(ST_Dump(ST_GeomFromText('{wkt}'))) AS part
             |> SELECT part.path, ST_AsText(part.geom)"
        ))
        .await;
        let want: Vec<Vec<String>> = expected
            .into_iter()
            .map(|(p, g)| vec![p.to_string(), g.to_string()])
            .collect();
        assert_eq!(rows, want, "{wkt}");
    }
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

#[tokio::test]
async fn large_coordinates_and_thin_features_do_not_overflow_or_collapse() {
    // ST_ShortestLine / ST_ClosestPoint on a segment spanning -1e308..1e308 never produces NaN.
    let row = first_row(
        "FROM one |> SELECT
           ST_AsText(ST_ClosestPoint(ST_MakeLine(ST_Point(-1e308, 0), ST_Point(1e308, 0)), ST_Point(0, 5))),
           ST_AsText(ST_Project(ST_Point(-1e308, 0), ST_Point(1e308, 0), -1e307))",
    )
    .await;
    assert_eq!(row[0], "'POINT(0 0)'");
    assert_eq!(row[1], "'POINT(9e+307 0)'");

    // ST_Project errors when the projected coordinate overflows to infinity.
    for call in [
        "ST_AsText(ST_Project(ST_Point(1e308, 0), 1e308, PI() / 2))",
        "ST_AsText(ST_Project(ST_Point(-1e308, 0), ST_Point(1e308, 0), 1e308))",
    ] {
        let message = run_error(call).await;
        assert!(message.contains("NaN or infinite"), "{call}: {message}");
    }

    // ST_Split handles large (~1e160) line-by-point and polygon-by-line cuts without norm overflow.
    let row = first_row(
        "FROM one |> SELECT
           ST_NumGeometries(ST_Split(ST_MakeLine(ST_Point(0, 0), ST_Point(2e160, 0)), ST_Point(1e160, 0))),
           ST_NumGeometries(ST_Split(
             ST_GeomFromText('POLYGON((0 0,2e160 0,2e160 2e160,0 2e160,0 0))'),
             ST_GeomFromText('LINESTRING(-1e160 -1e160,3e160 3e160)')))",
    )
    .await;
    assert_eq!(row, ["2", "2"]);

    // Thin polygon neck (width 5e-8 on extent 4) stays connected during ST_Split snapping:
    // cutting at x = 1 splits off the two left bars while the right side stays 1 connected piece (3 total).
    let thin = "POLYGON((0 0,4 0,4 1,2.00000005 1,2.00000005 2,4 2,4 3,\
                0 3,0 2,2 2,2 1,0 1,0 0))";
    let row = first_row(&format!(
        "FROM one |> SELECT
           ST_NumGeometries(ST_Split(ST_GeomFromText('{thin}'), ST_GeomFromText('LINESTRING(1 -1,1 4)'))),
           ROUND(ST_Area(ST_Split(ST_GeomFromText('{thin}'), ST_GeomFromText('LINESTRING(1 -1,1 4)'))), 6)"
    ))
    .await;
    assert_eq!(row, ["3", "8.0"]);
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
async fn the_aggregates_of_geometries_refuse_what_they_cannot_read() {
    let of = |aggregate: &str, a: &str, b: &str| {
        format!(
            "(FROM UNNEST([ST_GeomFromText('{a}'), ST_GeomFromText('{b}')]) AS g \
             |> AGGREGATE ST_AsText({aggregate}(g)))"
        )
    };
    let square = "POLYGON((0 0,2 0,2 2,0 2,0 0))";
    let error = run_error(&of("ST_Union_Agg", square, "POINT(1 1)")).await;
    assert!(error.contains("ST_Union_Agg takes polygons"), "{error}");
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

#[tokio::test]
async fn union_agg_accepts_polygon_collections_and_collect_agg_respects_iso_z() {
    // ST_Union_Agg and ST_UnaryUnion accept polygon-only GEOMETRYCOLLECTIONs (such as ST_Split output).
    let row = first_row(
        "FROM UNNEST([
           ST_Split(ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))'), ST_GeomFromText('LINESTRING(2 -1,2 5)')),
           ST_GeomFromText('POLYGON((3 0,5 0,5 4,3 4,3 0))')
         ]) AS g
         |> AGGREGATE ROUND(ST_Area(ST_Union_Agg(g)), 6)",
    )
    .await;
    assert_eq!(row, ["20.0"]);
    let row = first_row(
        "FROM one |> SELECT ROUND(ST_Area(ST_UnaryUnion(ST_Split(
           ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))'),
           ST_GeomFromText('LINESTRING(2 -1,2 5)')))), 6)",
    )
    .await;
    assert_eq!(row, ["16.0"]);

    // Mixed-kind collections still error in ST_Union_Agg and ST_UnaryUnion.
    let err = run_error(
        "(FROM UNNEST([ST_GeomFromText('GEOMETRYCOLLECTION(POLYGON((0 0,1 0,1 1,0 0)),POINT(5 5))')]) AS g \
          |> AGGREGATE ST_AsText(ST_Union_Agg(g)))",
    )
    .await;
    assert!(err.contains("ST_Union_Agg takes polygons"), "{err}");
    let err = run_error(
        "ST_AsText(ST_UnaryUnion(ST_GeomFromText('GEOMETRYCOLLECTION(POLYGON((0 0,1 0,1 1,0 0)),POINT(5 5))')))",
    )
    .await;
    assert!(err.contains("ST_UnaryUnion takes polygons"), "{err}");

    // ST_Collect_Agg checks effective Z/M across ISO collections whose outer header omits Z.
    let iso = "ST_GeomFromWKB(FROM_HEX('01070000000100000001e9030000000000000000f03f\
               00000000000000400000000000000840'))";
    let row = first_row(&format!(
        "FROM UNNEST([{iso}, ST_MakePoint(4, 5, 6)]) AS g WITH OFFSET AS i
         |> AGGREGATE ST_AsText(ST_Collect_Agg(g ORDER BY i))"
    ))
    .await;
    assert_eq!(
        row,
        ["'GEOMETRYCOLLECTION Z (GEOMETRYCOLLECTION(POINT Z (1 2 3)),POINT Z (4 5 6))'"]
    );
}

#[tokio::test]
async fn a_part_of_a_line_has_the_ends_of_its_points_along_the_line() {
    let lines = [
        "LINESTRING(0 0,5 0,5 5)",
        "LINESTRING Z(0 0 0,5 0 1,5 0 7,10 0 8)",
        "LINESTRING Z(0 0 0,0 0 10,10 0 20,10 0 30)",
        "LINESTRING ZM(5 5 1 2,5 5 9 8)",
    ];
    for line in lines {
        let line = format!("ST_GeomFromText('{line}')");
        for fraction in ["0", "0.25", "0.5", "0.75", "1"] {
            let row = first_row(&format!(
                "FROM one |> SELECT ST_AsText(ST_LineSubstring({line}, {fraction}, {fraction})),
                   ST_AsText(ST_LineInterpolatePoint({line}, {fraction})),
                   ST_Length(ST_LineSubstring({line}, 0, {fraction}))
                     + ST_Length(ST_LineSubstring({line}, {fraction}, 1)) = ST_Length({line})"
            ))
            .await;
            assert_eq!(row[0], row[1], "{line} {fraction}");
            assert_eq!(row[2], "TRUE", "{line} {fraction}");
        }
        for (start, end) in [("0", "0.5"), ("0.25", "0.75"), ("0.5", "1"), ("0", "1")] {
            let row = first_row(&format!(
                "FROM one |> SELECT ST_AsText(ST_StartPoint(ST_LineSubstring({line}, {start}, {end}))),
                   ST_AsText(ST_LineInterpolatePoint({line}, {start})),
                   ST_AsText(ST_EndPoint(ST_LineSubstring({line}, {start}, {end}))),
                   ST_AsText(ST_LineInterpolatePoint({line}, {end}))"
            ))
            .await;
            if row[1] != row[3] {
                assert_eq!(row[0], row[1], "{line} {start} {end}");
                assert_eq!(row[2], row[3], "{line} {start} {end}");
            }
        }
    }
}

#[tokio::test]
async fn the_points_along_a_line_without_a_length_are_its_point() {
    let row = first_row(
        "FROM one |> SELECT
           ST_AsText(ST_LineInterpolatePoints(ST_GeomFromText('LINESTRING(5 5,5 5)'), 0.25)),
           ST_AsText(ST_LineInterpolatePoints(ST_GeomFromText('LINESTRING Z(5 5 1,5 5 9)'), 0.5))",
    )
    .await;
    assert_eq!(
        row,
        [
            "'MULTIPOINT((5 5),(5 5),(5 5),(5 5))'",
            "'MULTIPOINT Z ((5 5 9),(5 5 9))'"
        ]
    );
}

#[tokio::test]
async fn the_functions_of_the_places_along_a_line_refuse_what_they_cannot_read() {
    let line = "ST_GeomFromText('LINESTRING(0 0,10 0)')";
    let nan = "CAST('NaN' AS FLOAT64)";
    for (call, words) in [
        (
            format!("ST_LineSubstring({line}, {nan}, 1)"),
            "fractions from 0 to 1",
        ),
        (
            format!("ST_LineSubstring({line}, 0, {nan})"),
            "fractions from 0 to 1",
        ),
        (
            format!("ST_LineInterpolatePoints({line}, {nan})"),
            "a fraction from 0 to 1",
        ),
        (
            format!("ST_LineInterpolatePoints({line}, 1e-9)"),
            "no more than 1048576 points",
        ),
        (
            "ST_LineSubstring(ST_GeomFromText('LINESTRING(0 0,1e308 0,0 0,1e308 0)'), 0, 1)".into(),
            "length",
        ),
        (
            "ST_LineMerge(ST_GeomFromText(
               'GEOMETRYCOLLECTION(LINESTRING Z(0 0 1,1 0 2),LINESTRING(1 0,2 0))'))"
                .into(),
            "the same dimensions",
        ),
        (
            "ST_UnaryUnion(ST_GeomFromText('LINESTRING(0 0,1 1)'))".into(),
            "ST_UnaryUnion takes polygons",
        ),
    ] {
        let text = run_error(&format!("ST_AsText({call})")).await;
        assert!(text.contains(words), "{call}: {text}");
    }
    // A fraction that gives the most points is not an error.
    let row = first_row(&format!(
        "FROM one |> SELECT ST_NPoints(ST_LineInterpolatePoints({line}, 1 / 1048576))"
    ))
    .await;
    assert_eq!(row, ["1048576"]);
}

#[tokio::test]
async fn a_null_argument_of_a_function_of_lines_gives_a_null_before_an_error() {
    let (null, number) = ("CAST(NULL AS GEOMETRY)", "CAST(NULL AS FLOAT64)");
    let row = first_row(&format!(
        "FROM one |> SELECT ST_LineSubstring(ST_Point(0, 0), {number}, 0.5) IS NULL,
           ST_LineSubstring(ST_Point(0, 0), 2, {number}) IS NULL,
           ST_LineSubstring({null}, 2, 1) IS NULL,
           ST_LineInterpolatePoints(ST_Point(0, 0), {number}) IS NULL,
           ST_LineInterpolatePoints(ST_Point(0, 0), 2, CAST(NULL AS BOOL)) IS NULL,
           ST_LineInterpolatePoints({null}, 2) IS NULL,
           ST_LineMerge({null}) IS NULL,
           ST_UnaryUnion({null}) IS NULL"
    ))
    .await;
    assert!(row.iter().all(|v| v == "TRUE"), "{row:?}");
}

#[tokio::test]
async fn a_closed_line_of_as_many_parts_each_way_follows_its_first_part() {
    let row = first_row(
        "FROM one |> SELECT
           ST_AsText(ST_LineMerge(ST_GeomFromText('MULTILINESTRING((1 0,0 0,0 1),(1 0,1 1,0 1))'))),
           ST_AsText(ST_LineMerge(ST_GeomFromText('MULTILINESTRING((1 0,1 1,0 1),(1 0,0 0,0 1))'))),
           ST_AsText(ST_LineMerge(ST_GeomFromText(
             'MULTILINESTRING Z((0 0 1,1 0 2),(1 0 3,1 1 4),(1 1 5,0 0 6))')))",
    )
    .await;
    assert_eq!(
        row,
        [
            "'LINESTRING(0 1,1 1,1 0,0 0,0 1)'",
            "'LINESTRING(0 1,0 0,1 0,1 1,0 1)'",
            "'LINESTRING Z (0 0 1,1 0 2,1 1 4,0 0 6)'"
        ]
    );
}

#[tokio::test]
async fn many_lines_in_any_order_join_into_one_line() {
    // The parts of a line of 5,000 segments, in an order that is not that of the line.
    let count = 5_000;
    let part = |i: usize| format!("({} 0,{} 0)", i, i + 1);
    let parts: Vec<String> = (0..count).map(|i| part(i * 1009 % count)).collect();
    let row = first_row(&format!(
        "FROM one |> SELECT ST_LineMerge(ST_GeomFromText('MULTILINESTRING({})')) AS merged
         |> SELECT ST_NPoints(merged), ST_Length(merged), ST_GeometryType(merged),
              ST_AsText(ST_StartPoint(merged))",
        parts.join(",")
    ))
    .await;
    assert_eq!(row, ["5001", "5000.0", "'ST_LineString'", "'POINT(0 0)'"]);
}
