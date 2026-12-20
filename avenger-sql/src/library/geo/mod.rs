//! The geometry functions, with the names and the results of PostGIS. A geometry is planar: it
//! has no coordinate reference system.

use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::{
        array::AsArray,
        datatypes::{DataType, FieldRef},
    },
    common::{Result, ScalarValue},
    logical_expr::{
        cast, ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};

use super::{error::value_err, form::geometry_field, Function};

mod access;
pub(super) mod aggregate;
mod build;
mod check;
mod declarations;
mod derive;
mod dump;
mod edit;
mod intersection;
mod kernel;
mod lines;
mod nearest;
mod relate;
mod relations;
mod shape;
mod split;
mod text;
mod wkb;

pub(super) use kernel::kernels;

/// `$geometry_of_wkb(bytes)`: `bytes` as a geometry, with an error for bytes that are not
/// well-known binary.
#[derive(Debug, PartialEq, Eq, Hash)]
struct GeometryOfWkb {
    signature: Signature,
}

pub(super) static GEOMETRY_OF_WKB: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(GeometryOfWkb {
        signature: Signature::exact(vec![DataType::BinaryView], Volatility::Immutable),
    }))
});

/// Refuses bytes that the reader of the geometry functions does not know, including trailing
/// bytes and collections nested more deeply than the reader allows.
fn checked(bytes: &[u8]) -> Result<()> {
    match wkb::sequences(bytes, 0, &mut |_| {}) {
        Some(end) if end == bytes.len() => Ok(()),
        _ => value_err!("ST_GeomFromWKB takes well-known binary"),
    }
}

impl ScalarUDFImpl for GeometryOfWkb {
    fn name(&self) -> &str {
        "$geometry_of_wkb"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }

    fn return_field_from_args(&self, _: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(geometry_field(self.name())))
    }

    fn invoke_with_args(&self, mut args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let value = args.args.remove(0);
        match &value {
            ColumnarValue::Scalar(ScalarValue::BinaryView(Some(bytes))) => checked(bytes)?,
            ColumnarValue::Scalar(_) => {}
            ColumnarValue::Array(array) => {
                for bytes in array.as_binary_view().iter().flatten() {
                    checked(bytes)?;
                }
            }
        }
        Ok(value)
    }
}

const POINT: &str = "FROM_HEX('0101000000000000000000f03f0000000000000040')";

const TEXT: &[DataType] = &[DataType::Utf8View];
const G: &[DataType] = &[DataType::BinaryView];
const GG: &[DataType] = &[DataType::BinaryView, DataType::BinaryView];
const GF: &[DataType] = &[DataType::BinaryView, DataType::Float64];
const GGG: &[DataType] = &[
    DataType::BinaryView,
    DataType::BinaryView,
    DataType::BinaryView,
];
const GFG: &[DataType] = &[
    DataType::BinaryView,
    DataType::Float64,
    DataType::BinaryView,
];
const GGF: &[DataType] = &[
    DataType::BinaryView,
    DataType::BinaryView,
    DataType::Float64,
];
const GFF: &[DataType] = &[DataType::BinaryView, DataType::Float64, DataType::Float64];
const GFFF: &[DataType] = &[
    DataType::BinaryView,
    DataType::Float64,
    DataType::Float64,
    DataType::Float64,
];
const FF: &[DataType] = &[DataType::Float64, DataType::Float64];
const GI: &[DataType] = &[DataType::BinaryView, DataType::Int64];

pub(super) fn functions() -> Vec<Function> {
    use kernel::call;
    const SQUARE: &str = "ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')";
    [
        Function::scalar(
            "ST_GeomFromWKB",
            "Returns the geometry that well-known binary describes.",
        )
        .description(
            "Reads ISO and extended well-known binary; any SRID in extended well-known binary is \
             ignored. Bytes that are not well-known binary are an error.",
        )
        .param("wkb", "The well-known binary.")
        .form("(wkb: BYTES) -> GEOMETRY", |call| {
            Ok(GEOMETRY_OF_WKB.call(vec![cast(call.arg(0), DataType::BinaryView)]))
        })
        .example(
            &format!("TO_HEX(ST_AsBinary(ST_GeomFromWKB({POINT})))"),
            "'0101000000000000000000f03f0000000000000040'",
        ),
        Function::scalar(
            "ST_AsBinary",
            "Returns the well-known binary of a geometry.",
        )
        .param("geometry", "The geometry.")
        .form("(geometry: GEOMETRY) -> BYTES", |call| {
            Ok(cast(call.arg(0), DataType::Binary))
        })
        .example(
            &format!("ST_AsBinary(ST_GeomFromWKB({POINT})) = {POINT}"),
            "TRUE",
        ),
        Function::scalar(
            "ST_GeomFromText",
            "Returns the geometry that well-known text describes.",
        )
        .description(
            "The text can give a Z and an M for each point. Text that is not well-known text is \
             an error, and so are a line of one point, a ring that is not closed, a ring of \
             fewer than four points, more than 32 multi geometries and collections inside each \
             other, and text that starts with `SRID=`: a geometry has no SRID.",
        )
        .param("wkt", "The well-known text.")
        .form("(wkt: STRING) -> GEOMETRY", call("$st_geomfromtext", TEXT))
        .example("ST_AsText(ST_GeomFromText('point (1 2)'))", "'POINT(1 2)'"),
        Function::scalar("ST_AsText", "Returns the well-known text of a geometry.")
            .description(
                "A number has at most fifteen digits after its point. A geometry without points \
                 is written as `EMPTY`, such as `POINT EMPTY`.",
            )
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> STRING", call("$st_astext", G))
            .example("ST_AsText(ST_Point(0.5, 1e20))", "'POINT(0.5 1e+20)'"),
        Function::scalar("ST_Point", "Returns the point at an x and a y.")
            .param("x", "The x of the point.")
            .param("y", "The y of the point.")
            .form("(x: FLOAT64, y: FLOAT64) -> GEOMETRY", call("$st_point", FF))
            .example("ST_AsText(ST_Point(1, 2))", "'POINT(1 2)'"),
        Function::scalar(
            "ST_MakeLine",
            "Returns the line through the points of two geometries.",
        )
        .description(
            "Each geometry is a point or a line, and another geometry is an error. A line \
             leaves out its first point where the line so far ends at that point, and an empty \
             geometry adds no point. The line has a Z or an M when either geometry has it: a \
             point without it takes 0, and a line without it is an error. `ST_MakeLine_Agg` gives the line of the geometries of a group.",
        )
        .param("start", "The point or the line that the result starts with.")
        .param("end", "The point or the line that the result ends with.")
        .form(
            "(start: GEOMETRY, end: GEOMETRY) -> GEOMETRY",
            call("$st_makeline", GG),
        )
        .example(
            "ST_AsText(ST_MakeLine(ST_Point(0, 0), ST_Point(3, 4)))",
            "'LINESTRING(0 0,3 4)'",
        ),
        Function::scalar("ST_Translate", "Returns a geometry moved by an offset.")
            .description("The Z and the M of the geometry stay as they are.")
            .param("geometry", "The geometry.")
            .param("delta_x", "The number added to each x.")
            .param("delta_y", "The number added to each y.")
            .form(
                "(geometry: GEOMETRY, delta_x: FLOAT64, delta_y: FLOAT64) -> GEOMETRY",
                call("$st_translate", GFF),
            )
            .example(
                "ST_AsText(ST_Translate(ST_Point(1, 2), 10, 20))",
                "'POINT(11 22)'",
            ),
        Function::scalar(
            "ST_Rotate",
            "Returns a geometry turned counter-clockwise by an angle.",
        )
        .description(
            "The geometry turns about the origin, which is the point (0, 0) unless the call \
             gives it as an x and a y or as a point. An origin that is a geometry other than a \
             point is an error, and an origin without coordinates gives `NULL`. The Z and the M \
             of the geometry stay as they are.",
        )
        .param("geometry", "The geometry.")
        .param("angle", "The angle in radians.")
        .param("origin_x", "The x of the origin.")
        .param("origin_y", "The y of the origin.")
        .param("origin", "The origin, a point.")
        .form(
            "(geometry: GEOMETRY, angle: FLOAT64) -> GEOMETRY",
            call("$st_rotate", GF),
        )
        .form(
            "(geometry: GEOMETRY, angle: FLOAT64, origin_x: FLOAT64, origin_y: FLOAT64) -> GEOMETRY",
            call("$st_rotate", GFFF),
        )
        .form(
            "(geometry: GEOMETRY, angle: FLOAT64, origin: GEOMETRY) -> GEOMETRY",
            call("$st_rotate", GFG),
        )
        .example(
            "ST_AsText(ST_Rotate(ST_Point(2, 1), PI(), 1, 1))",
            "'POINT(0 1)'",
        ),
        Function::scalar("ST_Scale", "Returns a geometry with its coordinates multiplied.")
            .description(
                "The factors are two numbers, of x and of y, or a point whose x, y, Z and M are \
                 the factors of the coordinates of those names. With an origin, a point, the \
                 geometry grows from the origin and not from the point (0, 0), and its Z from \
                 the Z of an origin that has one. A factor or an origin that is a geometry \
                 other than a point is an error, and an empty factor or origin point gives `NULL`.",
            )
            .param("geometry", "The geometry.")
            .param("x_factor", "The factor of each x.")
            .param("y_factor", "The factor of each y.")
            .param("factor", "The point of the factors.")
            .param("origin", "The origin, a point.")
            .form(
                "(geometry: GEOMETRY, x_factor: FLOAT64, y_factor: FLOAT64) -> GEOMETRY",
                call("$st_scale", GFF),
            )
            .form(
                "(geometry: GEOMETRY, factor: GEOMETRY) -> GEOMETRY",
                call("$st_scale", GG),
            )
            .form(
                "(geometry: GEOMETRY, factor: GEOMETRY, origin: GEOMETRY) -> GEOMETRY",
                call("$st_scale", GGG),
            )
            .example(
                "ST_AsText(ST_Scale(ST_Point(2, 3), ST_Point(2, 2), ST_Point(1, 1)))",
                "'POINT(3 5)'",
            ),
        Function::scalar("ST_Centroid", "Returns the center of a geometry.")
            .description(
                "The center is that of the parts of the greatest dimension: of the polygons by \
                 their areas, or else of the lines by their lengths, or else of the points. The \
                 result is a point with an x and a y, and the empty point for a geometry \
                 without points.",
            )
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_centroid", G))
            .example(&format!("ST_AsText(ST_Centroid({SQUARE}))"), "'POINT(1 1)'"),
        Function::scalar("ST_X", "Returns the x of a point.")
            .description("A geometry that is not a point is an error. An empty point gives `NULL`.")
            .param("point", "The point.")
            .form("(point: GEOMETRY) -> FLOAT64", call("$st_x", G))
            .example("ST_X(ST_Point(1, 2))", "1.0"),
        Function::scalar("ST_Y", "Returns the y of a point.")
            .description("A geometry that is not a point is an error. An empty point gives `NULL`.")
            .param("point", "The point.")
            .form("(point: GEOMETRY) -> FLOAT64", call("$st_y", G))
            .example("ST_Y(ST_Point(1, 2))", "2.0"),
        Function::scalar("ST_Area", "Returns the area of a geometry.")
            .description("The area is that of the polygons, less their holes: points and lines have none.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> FLOAT64", call("$st_area", G))
            .example(&format!("ST_Area({SQUARE})"), "4.0"),
        Function::scalar(
            "ST_Intersects",
            "Returns whether two geometries share a point.",
        )
        .description("A geometry without points shares none.")
        .param("a", "A geometry.")
        .param("b", "The other geometry.")
        .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_intersects", GG))
        .example(&format!("ST_Intersects({SQUARE}, ST_Point(2, 1))"), "TRUE"),
        Function::scalar(
            "ST_DWithin",
            "Returns whether two geometries are within a distance of each other.",
        )
        .description(
            "A geometry without points is within no distance. A distance below 0 is an error.",
        )
        .param("a", "A geometry.")
        .param("b", "The other geometry.")
        .param("distance", "The greatest distance between the geometries.")
        .form(
            "(a: GEOMETRY, b: GEOMETRY, distance: FLOAT64) -> BOOL",
            call("$st_dwithin", GGF),
        )
        .example("ST_DWithin(ST_Point(0, 0), ST_Point(3, 4), 5)", "TRUE"),
        Function::scalar(
            "ST_Intersection",
            "Returns the part that two geometries share.",
        )
        .description(
            "The result has each shared piece in its own dimension: the areas that polygons \
             share, the lines along which the geometries meet, and the points where they only \
             touch, without a piece that a piece of a greater dimension covers. One piece is \
             that geometry, pieces of one dimension are a multi geometry, and pieces of several \
             are a collection. Geometries that share nothing give an empty geometry. The result \
             has an x and a y only.",
        )
        .param("a", "A geometry.")
        .param("b", "The other geometry.")
        .form(
            "(a: GEOMETRY, b: GEOMETRY) -> GEOMETRY",
            call("$st_intersection", GG),
        )
        .example(
            &format!("ST_AsText(ST_Intersection({SQUARE}, ST_GeomFromText('LINESTRING(-1 1,5 1)')))"),
            "'LINESTRING(0 1,2 1)'",
        ),
        Function::scalar("ST_Boundary", "Returns the boundary of a geometry.")
            .description(
                "The boundary of a polygon is its rings: a line for one ring, and lines for \
                 more. The boundary of lines is the ends that an odd count of the lines have, \
                 so a closed line has none. Points have none. The result keeps Z and M. A \
                 geometry collection is an error.",
            )
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_boundary", G))
            .example(
                &format!("ST_AsText(ST_Boundary({SQUARE}))"),
                "'LINESTRING(0 0,2 0,2 2,0 2,0 0)'",
            ),
        Function::scalar("ST_ExteriorRing", "Returns the outer ring of a polygon.")
            .description(
                "The result is a line, with the Z and M of the polygon. A geometry that is not \
                 a polygon gives `NULL`.",
            )
            .param("polygon", "The polygon.")
            .form("(polygon: GEOMETRY) -> GEOMETRY", call("$st_exteriorring", G))
            .example(
                &format!("ST_AsText(ST_ExteriorRing({SQUARE}))"),
                "'LINESTRING(0 0,2 0,2 2,0 2,0 0)'",
            ),
        Function::scalar("ST_NumGeometries", "Returns the count of the parts of a geometry.")
            .description(
                "The parts are those of a multi geometry or a collection. Another geometry is \
                 one part, and an empty geometry has none.",
            )
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> INT64", call("$st_numgeometries", G))
            .example(
                "ST_NumGeometries(ST_GeomFromText('MULTIPOINT((1 1),(2 2))'))",
                "2",
            ),
        Function::scalar("ST_GeometryN", "Returns a part of a geometry by its place.")
            .description(
                "The parts are those of a multi geometry or a collection, from 1. Another \
                 geometry is its own part 1. A place without a part gives `NULL`.",
            )
            .param("geometry", "The geometry.")
            .param("n", "The place of the part, from 1.")
            .form(
                "(geometry: GEOMETRY, n: INT64) -> GEOMETRY",
                call("$st_geometryn", GI),
            )
            .example(
                "ST_AsText(ST_GeometryN(ST_GeomFromText('MULTIPOINT((1 1),(2 2))'), 2))",
                "'POINT(2 2)'",
            ),
        Function::scalar("ST_NPoints", "Returns the count of the points of a geometry.")
            .description("A ring counts its last point, which repeats its first.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> INT64", call("$st_npoints", G))
            .example(&format!("ST_NPoints({SQUARE})"), "5"),
        Function::scalar("ST_PointN", "Returns a point of a line by its place.")
            .description(
                "The places start at 1, and a negative place counts from the end. The point \
                 keeps Z and M. A place without a point, or a geometry that is not a line, \
                 gives `NULL`.",
            )
            .param("line", "The line.")
            .param("n", "The place of the point.")
            .form("(line: GEOMETRY, n: INT64) -> GEOMETRY", call("$st_pointn", GI))
            .example(
                "ST_AsText(ST_PointN(ST_GeomFromText('LINESTRING(0 0,1 1,2 0)'), -1))",
                "'POINT(2 0)'",
            ),
    ]
    .into_iter()
    .chain(declarations::functions())
    .chain(relations::functions())
    .chain(aggregates())
    .collect()
}

/// The declarations of the aggregates of geometries.
fn aggregates() -> Vec<Function> {
    use aggregate::{udaf, Kind};
    use datafusion::arrow::datatypes::DataType::BinaryView;

    use super::Planned;
    let of = |kind: Kind| {
        move |call: &super::Call| {
            Ok(Planned::Aggregate {
                func: udaf(kind),
                args: vec![cast(call.arg(0), BinaryView)],
                having: None,
                filter: None,
                result: None,
            })
        }
    };
    const POINTS: &str = "FROM UNNEST([STRUCT(2 AS t, ST_Point(3, 4) AS p), (1, ST_Point(0, 0))])";
    const SQUARES: &str = "FROM UNNEST([ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), \
                           ST_GeomFromText('POLYGON((2 0,4 0,4 2,2 2,2 0))')]) AS g";
    vec![
        Function::aggregate(
            "ST_Union_Agg",
            "Returns the area of the polygons of the group together.",
        )
        .description(
            "The geometries are polygons, multipolygons, polygon-only collections, or geometries \
             without points. Another geometry is an error. The result is a polygon or a \
             multipolygon with an x and a y only, and a group of one polygon gives that polygon. \
             Returns `NULL` when the group has no geometry that isn't `NULL`. `ST_Union` gives \
             the area of two polygons.",
        )
        .param(
            "geometry",
            "The geometry of each row. A `NULL` geometry is left out.",
        )
        .form("(geometry: GEOMETRY) -> GEOMETRY", of(Kind::Union))
        .example(
            &format!("{SQUARES} |> AGGREGATE ST_AsText(ST_Union_Agg(g)) AS area"),
            "area\n'POLYGON((0 2,0 0,4 0,4 2,0 2))'",
        ),
        Function::aggregate(
            "ST_Collect_Agg",
            "Returns the geometries of the group as one geometry.",
        )
        .description(
            "Points, lines or polygons give a multi geometry, and other geometries give a \
             collection. `ORDER BY` orders the parts. Geometries of which only some have a Z, or \
             an M, are an error. Returns `NULL` when the group has no geometry that isn't \
             `NULL`. `ST_Collect` gives two geometries as one.",
        )
        .param(
            "geometry",
            "The geometry of each row. A `NULL` geometry is left out.",
        )
        .form("(geometry: GEOMETRY) -> GEOMETRY", of(Kind::Collect))
        .order_by()
        .example(
            &format!("{POINTS} |> AGGREGATE ST_AsText(ST_Collect_Agg(p ORDER BY t)) AS points"),
            "points\n'MULTIPOINT((0 0),(3 4))'",
        ),
        Function::aggregate(
            "ST_MakeLine_Agg",
            "Returns the line through the points of the geometries of the group.",
        )
        .description(
            "Points, multipoints and lines give their points, and `ORDER BY` orders them. Other \
             geometries give none, and a group of them alone gives `NULL`. A line leaves out its \
             first point where the line so far ends at that point. The line has a Z or an M \
             when a geometry has it: a point without it takes 0, and a line without it is an \
             error. Returns `NULL` when the group has no geometry that isn't `NULL`. \
             `ST_MakeLine` gives the line of two geometries.",
        )
        .param(
            "geometry",
            "The geometry of each row. A `NULL` geometry is left out.",
        )
        .form("(geometry: GEOMETRY) -> GEOMETRY", of(Kind::MakeLine))
        .order_by()
        .example(
            &format!("{POINTS} |> AGGREGATE ST_AsText(ST_MakeLine_Agg(p ORDER BY t)) AS path"),
            "path\n'LINESTRING(0 0,3 4)'",
        ),
        Function::aggregate(
            "ST_Extent",
            "Returns the bounding box of the geometries of the group.",
        )
        .description(
            "The box is a polygon with an x and a y only, from its corner of the least x and y. \
             A box without a width or a height is a line, and without both it is a point. \
             Returns `NULL` when the group has no geometry with a point. `ST_Envelope` gives \
             the box of one geometry.",
        )
        .param(
            "geometry",
            "The geometry of each row. A `NULL` geometry is left out.",
        )
        .form("(geometry: GEOMETRY) -> GEOMETRY", of(Kind::Extent))
        .example(
            &format!("{POINTS} |> AGGREGATE ST_AsText(ST_Extent(p)) AS box"),
            "box\n'POLYGON((0 0,0 4,3 4,3 0,0 0))'",
        ),
    ]
}
