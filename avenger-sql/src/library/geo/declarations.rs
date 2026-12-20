//! The declarations of the functions that read the properties of a geometry, make a geometry,
//! and give a geometry with other points.

use datafusion::arrow::datatypes::DataType;

use super::kernel::{call, call_of};
use crate::library::Function;

const B: DataType = DataType::BinaryView;
const F: DataType = DataType::Float64;
const I: DataType = DataType::Int64;
const TEXT: &[DataType] = &[DataType::Utf8View];
const G: &[DataType] = &[B];
const GG: &[DataType] = &[B, B];
const GGG: &[DataType] = &[B, B, B];
const GGGG: &[DataType] = &[B, B, B, B];
const GI: &[DataType] = &[B, I];
const GGI: &[DataType] = &[B, B, I];
const GIG: &[DataType] = &[B, I, B];
const GF: &[DataType] = &[B, F];
const GFF: &[DataType] = &[B, F, F];
const GFFFF: &[DataType] = &[B, F, F, F, F];
const GFFFFFF: &[DataType] = &[B, F, F, F, F, F, F];
const FF: &[DataType] = &[F, F];
const FFF: &[DataType] = &[F, F, F];
const FFFF: &[DataType] = &[F, F, F, F];

pub(super) fn functions() -> Vec<Function> {
    vec![
        Function::scalar("ST_GeometryType", "Returns the name of the type of a geometry.")
            .description("The name is `ST_Point`, `ST_LineString`, `ST_Polygon`, `ST_MultiPoint`, `ST_MultiLineString`, `ST_MultiPolygon` or `ST_GeometryCollection`.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> STRING", call("$st_geometrytype", G))
            .example("ST_GeometryType(ST_Point(1, 2))", "'ST_Point'"),
        Function::scalar("ST_Dimension", "Returns the dimension of the type of a geometry.")
            .description("Points give 0, lines give 1 and polygons give 2. A collection gives the greatest dimension of its parts, and 0 without parts.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> INT64", call("$st_dimension", G))
            .example("ST_Dimension(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'))", "2"),
        Function::scalar("ST_CoordDim", "Returns the count of the numbers of each point of a geometry.")
            .description("The count is 2, and 1 more for each of a Z and an M.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> INT64", call("$st_coorddim", G))
            .example("ST_CoordDim(ST_MakePoint(1, 2, 3))", "3"),
        Function::scalar(
            "ST_NDims",
            "Returns the count of the numbers of each point of a geometry.",
        )
        .description("The function is `ST_CoordDim` by another name.")
        .param("geometry", "The geometry.")
        .form("(geometry: GEOMETRY) -> INT64", call("$st_coorddim", G))
        .example("ST_NDims(ST_PointM(1, 2, 3))", "3"),
        Function::scalar("ST_IsEmpty", "Returns whether a geometry has no points.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> BOOL", call("$st_isempty", G))
            .example("ST_IsEmpty(ST_GeomFromText('POLYGON EMPTY'))", "TRUE"),
        Function::scalar("ST_IsClosed", "Returns whether a geometry is closed.")
            .description("A line is closed when it ends where it starts, in its Z too. A point and a polygon are closed, and a multi geometry or a collection is closed when all of its parts are. An empty geometry is not closed.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> BOOL", call("$st_isclosed", G))
            .example("ST_IsClosed(ST_GeomFromText('LINESTRING(0 0,1 1,0 0)'))", "TRUE"),
        Function::scalar("ST_IsCollection", "Returns whether a geometry is a multi geometry or a collection.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> BOOL", call("$st_iscollection", G))
            .example("ST_IsCollection(ST_GeomFromText('MULTIPOINT((1 1))'))", "TRUE"),
        Function::scalar("ST_HasZ", "Returns whether the points of a geometry have a Z.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> BOOL", call("$st_hasz", G))
            .example("ST_HasZ(ST_MakePoint(1, 2, 3))", "TRUE"),
        Function::scalar("ST_HasM", "Returns whether the points of a geometry have an M.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> BOOL", call("$st_hasm", G))
            .example("ST_HasM(ST_PointM(1, 2, 3))", "TRUE"),
        Function::scalar("ST_NumPoints", "Returns the count of the points of a line.")
            .description("A geometry that is not a line gives `NULL`.")
            .param("line", "The line.")
            .form("(line: GEOMETRY) -> INT64", call("$st_numpoints", G))
            .example("ST_NumPoints(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'))", "3"),
        Function::scalar("ST_NumInteriorRings", "Returns the count of the holes of a polygon.")
            .description("The holes are the rings after the first. A geometry that is not a polygon gives `NULL`.")
            .param("polygon", "The polygon.")
            .form("(polygon: GEOMETRY) -> INT64", call("$st_numinteriorrings", G))
            .example("ST_NumInteriorRings(ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0),(1 1,1 2,2 2,2 1,1 1))'))", "1"),
        Function::scalar("ST_NRings", "Returns the count of the rings of a geometry.")
            .description("The rings are those of the polygons of the geometry, outer rings and holes.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> INT64", call("$st_nrings", G))
            .example("ST_NRings(ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0),(1 1,1 2,2 2,2 1,1 1))'))", "2"),
        Function::scalar("ST_StartPoint", "Returns the first point of a geometry.")
            .description("The point has its Z and M. A geometry whose first part is empty gives `NULL`.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_startpoint", G))
            .example("ST_AsText(ST_StartPoint(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)')))", "'POINT(0 0)'"),
        Function::scalar("ST_EndPoint", "Returns the last point of a line.")
            .description("The point has its Z and M. An empty line, or a geometry that is not a line, gives `NULL`.")
            .param("line", "The line.")
            .form("(line: GEOMETRY) -> GEOMETRY", call("$st_endpoint", G))
            .example("ST_AsText(ST_EndPoint(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)')))", "'POINT(3 0)'"),
        Function::scalar("ST_InteriorRingN", "Returns a hole of a polygon by its place.")
            .description("The result is a line, with the Z and M of the polygon. A place without a hole, or a geometry that is not a polygon, gives `NULL`.")
            .param("polygon", "The polygon.")
            .param("n", "The place of the hole, from 1.")
            .form("(polygon: GEOMETRY, n: INT64) -> GEOMETRY", call("$st_interiorringn", GI))
            .example("ST_AsText(ST_InteriorRingN(ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0),(1 1,1 2,2 2,2 1,1 1))'), 1))", "'LINESTRING(1 1,1 2,2 2,2 1,1 1)'"),
        Function::scalar("ST_Z", "Returns the Z of a point.")
            .description("A geometry that is not a point is an error. A point without a Z, or an empty point, gives `NULL`.")
            .param("point", "The point.")
            .form("(point: GEOMETRY) -> FLOAT64", call("$st_z", G))
            .example("ST_Z(ST_MakePoint(1, 2, 3))", "3.0"),
        Function::scalar("ST_M", "Returns the M of a point.")
            .description("A geometry that is not a point is an error. A point without an M, or an empty point, gives `NULL`.")
            .param("point", "The point.")
            .form("(point: GEOMETRY) -> FLOAT64", call("$st_m", G))
            .example("ST_M(ST_PointM(1, 2, 3))", "3.0"),
        Function::scalar("ST_XMin", "Returns the least x of the points of a geometry.")
            .description("An empty geometry gives `NULL`.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> FLOAT64", call("$st_xmin", G))
            .example("ST_XMin(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'))", "0.0"),
        Function::scalar("ST_XMax", "Returns the greatest x of the points of a geometry.")
            .description("An empty geometry gives `NULL`.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> FLOAT64", call("$st_xmax", G))
            .example("ST_XMax(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'))", "3.0"),
        Function::scalar("ST_YMin", "Returns the least y of the points of a geometry.")
            .description("An empty geometry gives `NULL`.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> FLOAT64", call("$st_ymin", G))
            .example("ST_YMin(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'))", "0.0"),
        Function::scalar("ST_YMax", "Returns the greatest y of the points of a geometry.")
            .description("An empty geometry gives `NULL`.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> FLOAT64", call("$st_ymax", G))
            .example("ST_YMax(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'))", "4.0"),
        Function::scalar("ST_Envelope", "Returns the bounding box of a geometry.")
            .description("The box is a polygon with an x and a y only, from its corner of the least x and y. A box without a width or a height is a line, and without both it is a point. An empty geometry gives itself. `ST_Extent` gives the box of the geometries of a group.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_envelope", G))
            .example("ST_AsText(ST_Envelope(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)')))", "'POLYGON((0 0,0 4,3 4,3 0,0 0))'"),
        Function::scalar("ST_Points", "Returns the points of a geometry as a multipoint.")
            .description("The points are in their order in the geometry, with their Z and M and with the points that repeat, such as the last point of a ring.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_points", G))
            .example("ST_AsText(ST_Points(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)')))", "'MULTIPOINT((0 0),(3 4),(3 0))'"),
        Function::scalar("ST_Length", "Returns the length of the lines of a geometry.")
            .description("The length is in x and y. Points and polygons have none.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> FLOAT64", call("$st_length", G))
            .example("ST_Length(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'))", "9.0"),
        Function::scalar("ST_Perimeter", "Returns the length of the rings of a geometry.")
            .description("The length is in x and y, of the outer rings and the holes of the polygons. Points and lines have none.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> FLOAT64", call("$st_perimeter", G))
            .example("ST_Perimeter(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'))", "8.0"),
        Function::scalar("ST_Azimuth", "Returns the angle of the direction from one point to another.")
            .description("The angle is in radians, clockwise from the direction of y, from 0 to 2π. Points at one place give `NULL`. A geometry that is not a point, or an empty point, is an error.")
            .param("origin", "The point that the direction starts at.")
            .param("target", "The point that the direction leads to.")
            .form("(origin: GEOMETRY, target: GEOMETRY) -> FLOAT64", call("$st_azimuth", GG))
            .example("ST_Azimuth(ST_Point(0, 0), ST_Point(0, -2)) = ACOS(-1)", "TRUE"),
        Function::scalar("ST_Angle", "Returns the angle between two directions.")
            .description("The angle is in radians, clockwise from the first direction to the second, from 0 to 2π. Two lines give the directions from their starts to their ends, and a geometry that is not a line gives `NULL`. Three points give the directions from the second point to the first and to the third. Four points give the directions from the first to the second and from the third to the fourth. A direction between points at one place gives `NULL`. With three or four arguments, a geometry that is not a point, or an empty point, is an error.")
            .param("a", "The first line, or the first point.")
            .param("b", "The second line, or the second point.")
            .param("c", "The third point.")
            .param("d", "The fourth point.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> FLOAT64", call("$st_angle", GG))
            .form("(a: GEOMETRY, b: GEOMETRY, c: GEOMETRY) -> FLOAT64", call("$st_angle", GGG))
            .form("(a: GEOMETRY, b: GEOMETRY, c: GEOMETRY, d: GEOMETRY) -> FLOAT64", call("$st_angle", GGGG))
            .example("ST_Angle(ST_Point(0, 1), ST_Point(0, 0), ST_Point(1, 0)) = ACOS(0)", "TRUE"),
        Function::scalar("ST_MakePoint", "Returns the point at an x and a y, with a Z and an M.")
            .param("x", "The x of the point.")
            .param("y", "The y of the point.")
            .param("z", "The Z of the point.")
            .param("m", "The M of the point.")
            .form("(x: FLOAT64, y: FLOAT64) -> GEOMETRY", call("$st_makepoint", FF))
            .form("(x: FLOAT64, y: FLOAT64, z: FLOAT64) -> GEOMETRY", call("$st_makepoint", FFF))
            .form("(x: FLOAT64, y: FLOAT64, z: FLOAT64, m: FLOAT64) -> GEOMETRY", call("$st_makepoint", FFFF))
            .example("ST_AsText(ST_MakePoint(1, 2, 3))", "'POINT Z (1 2 3)'"),
        Function::scalar("ST_PointZ", "Returns the point at an x, a y and a Z.")
            .param("x", "The x of the point.")
            .param("y", "The y of the point.")
            .param("z", "The Z of the point.")
            .form("(x: FLOAT64, y: FLOAT64, z: FLOAT64) -> GEOMETRY", call("$st_makepoint", FFF))
            .example("ST_AsText(ST_PointZ(1, 2, 3))", "'POINT Z (1 2 3)'"),
        Function::scalar("ST_PointM", "Returns the point at an x and a y, with an M.")
            .param("x", "The x of the point.")
            .param("y", "The y of the point.")
            .param("m", "The M of the point.")
            .form("(x: FLOAT64, y: FLOAT64, m: FLOAT64) -> GEOMETRY", call("$st_pointm", FFF))
            .example("ST_AsText(ST_PointM(1, 2, 3))", "'POINT M (1 2 3)'"),
        Function::scalar("ST_PointZM", "Returns the point at an x, a y and a Z, with an M.")
            .param("x", "The x of the point.")
            .param("y", "The y of the point.")
            .param("z", "The Z of the point.")
            .param("m", "The M of the point.")
            .form("(x: FLOAT64, y: FLOAT64, z: FLOAT64, m: FLOAT64) -> GEOMETRY", call("$st_makepoint", FFFF))
            .example("ST_AsText(ST_PointZM(1, 2, 3, 4))", "'POINT ZM (1 2 3 4)'"),
        Function::scalar("ST_MakeEnvelope", "Returns the rectangle between two corners.")
            .description("The ring of the polygon starts at the first corner and goes to the y of the second corner first.")
            .param("x_min", "The x of the first corner.")
            .param("y_min", "The y of the first corner.")
            .param("x_max", "The x of the second corner.")
            .param("y_max", "The y of the second corner.")
            .form("(x_min: FLOAT64, y_min: FLOAT64, x_max: FLOAT64, y_max: FLOAT64) -> GEOMETRY", call("$st_makeenvelope", FFFF))
            .example("ST_AsText(ST_MakeEnvelope(1, 2, 5, 7))", "'POLYGON((1 2,1 7,5 7,5 2,1 2))'"),
        Function::scalar("ST_MakePolygon", "Returns the polygon whose ring is a line.")
            .description("The polygon has the Z and M of the line. A geometry that is not a line, a line of fewer than four points, and a line that does not end at the x and y of its start are errors.")
            .param("ring", "The line.")
            .form("(ring: GEOMETRY) -> GEOMETRY", call("$st_makepolygon", G))
            .example("ST_AsText(ST_MakePolygon(ST_GeomFromText('LINESTRING(0 0,4 0,4 3,0 0)')))", "'POLYGON((0 0,4 0,4 3,0 0))'"),
        Function::scalar("ST_Collect", "Returns two geometries as one geometry.")
            .description("Two points, two lines or two polygons give a multi geometry, and other geometries give a collection. A `NULL` gives the other geometry. Geometries of which only one has a Z, or an M, are an error. `ST_Collect_Agg` gives the geometries of a group as one.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> GEOMETRY", call("$st_collect", GG))
            .example("ST_AsText(ST_Collect(ST_Point(1, 2), ST_Point(3, 4)))", "'MULTIPOINT((1 2),(3 4))'"),
        Function::scalar("ST_Multi", "Returns a geometry as a multi geometry.")
            .description("A point, a line or a polygon gives the multi geometry of it, which has no parts for an empty geometry. A multi geometry or a collection gives itself.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_multi", G))
            .example("ST_AsText(ST_Multi(ST_Point(1, 2)))", "'MULTIPOINT((1 2))'"),
        Function::scalar("ST_GeometryFromText", "Returns the geometry that well-known text describes.")
            .description("The function is `ST_GeomFromText` by another name.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call("$st_geomfromtext", TEXT))
            .example("ST_AsText(ST_GeometryFromText('POINT(1 2)'))", "'POINT(1 2)'"),
        Function::scalar("ST_PointFromText", "Returns the point that well-known text describes.")
            .description("Text of a geometry that is not a point gives `NULL`. Text that `ST_GeomFromText` does not take is an error.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call_of("$st_geomfromtext_of", TEXT, 1))
            .example("ST_AsText(ST_PointFromText('POINT(1 2)'))", "'POINT(1 2)'"),
        Function::scalar("ST_LineFromText", "Returns the line that well-known text describes.")
            .description("Text of a geometry that is not a line gives `NULL`. Text that `ST_GeomFromText` does not take is an error.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call_of("$st_geomfromtext_of", TEXT, 2))
            .example("ST_AsText(ST_LineFromText('LINESTRING(0 0,1 1)'))", "'LINESTRING(0 0,1 1)'"),
        Function::scalar("ST_PolygonFromText", "Returns the polygon that well-known text describes.")
            .description("Text of a geometry that is not a polygon gives `NULL`. Text that `ST_GeomFromText` does not take is an error.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call_of("$st_geomfromtext_of", TEXT, 3))
            .example("ST_AsText(ST_PolygonFromText('POLYGON((0 0,1 0,1 1,0 0))'))", "'POLYGON((0 0,1 0,1 1,0 0))'"),
        Function::scalar("ST_MPointFromText", "Returns the multipoint that well-known text describes.")
            .description("Text of a geometry that is not a multipoint gives `NULL`. Text that `ST_GeomFromText` does not take is an error.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call_of("$st_geomfromtext_of", TEXT, 4))
            .example("ST_AsText(ST_MPointFromText('MULTIPOINT((1 2))'))", "'MULTIPOINT((1 2))'"),
        Function::scalar("ST_MLineFromText", "Returns the multiline that well-known text describes.")
            .description("Text of a geometry that is not a multiline gives `NULL`. Text that `ST_GeomFromText` does not take is an error.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call_of("$st_geomfromtext_of", TEXT, 5))
            .example("ST_AsText(ST_MLineFromText('MULTILINESTRING((0 0,1 1))'))", "'MULTILINESTRING((0 0,1 1))'"),
        Function::scalar("ST_MPolyFromText", "Returns the multipolygon that well-known text describes.")
            .description("Text of a geometry that is not a multipolygon gives `NULL`. Text that `ST_GeomFromText` does not take is an error.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call_of("$st_geomfromtext_of", TEXT, 6))
            .example("ST_AsText(ST_MPolyFromText('MULTIPOLYGON(((0 0,1 0,1 1,0 0)))'))", "'MULTIPOLYGON(((0 0,1 0,1 1,0 0)))'"),
        Function::scalar("ST_GeomCollFromText", "Returns the geometry collection that well-known text describes.")
            .description("Text of a geometry that is not a geometry collection gives `NULL`. Text that `ST_GeomFromText` does not take is an error.")
            .param("wkt", "The well-known text.")
            .form("(wkt: STRING) -> GEOMETRY", call_of("$st_geomfromtext_of", TEXT, 7))
            .example("ST_AsText(ST_GeomCollFromText('GEOMETRYCOLLECTION(POINT(1 2))'))", "'GEOMETRYCOLLECTION(POINT(1 2))'"),
        Function::scalar("ST_PointFromWKB", "Returns the point that well-known binary describes.")
            .description("Bytes of a geometry that is not a point give `NULL`. Bytes that are not well-known binary are an error.")
            .param("wkb", "The well-known binary.")
            .form("(wkb: BYTES) -> GEOMETRY", call_of("$st_geomfromwkb_of", G, 1))
            .example("ST_AsText(ST_PointFromWKB(ST_AsBinary(ST_GeomFromText('POINT(1 2)'))))", "'POINT(1 2)'"),
        Function::scalar("ST_LineFromWKB", "Returns the line that well-known binary describes.")
            .description("Bytes of a geometry that is not a line give `NULL`. Bytes that are not well-known binary are an error.")
            .param("wkb", "The well-known binary.")
            .form("(wkb: BYTES) -> GEOMETRY", call_of("$st_geomfromwkb_of", G, 2))
            .example("ST_AsText(ST_LineFromWKB(ST_AsBinary(ST_GeomFromText('LINESTRING(0 0,1 1)'))))", "'LINESTRING(0 0,1 1)'"),
        Function::scalar("ST_PolygonFromWKB", "Returns the polygon that well-known binary describes.")
            .description("Bytes of a geometry that is not a polygon give `NULL`. Bytes that are not well-known binary are an error.")
            .param("wkb", "The well-known binary.")
            .form("(wkb: BYTES) -> GEOMETRY", call_of("$st_geomfromwkb_of", G, 3))
            .example("ST_AsText(ST_PolygonFromWKB(ST_AsBinary(ST_GeomFromText('POLYGON((0 0,1 0,1 1,0 0))'))))", "'POLYGON((0 0,1 0,1 1,0 0))'"),
        Function::scalar("ST_MPointFromWKB", "Returns the multipoint that well-known binary describes.")
            .description("Bytes of a geometry that is not a multipoint give `NULL`. Bytes that are not well-known binary are an error.")
            .param("wkb", "The well-known binary.")
            .form("(wkb: BYTES) -> GEOMETRY", call_of("$st_geomfromwkb_of", G, 4))
            .example("ST_AsText(ST_MPointFromWKB(ST_AsBinary(ST_GeomFromText('MULTIPOINT((1 2))'))))", "'MULTIPOINT((1 2))'"),
        Function::scalar("ST_MLineFromWKB", "Returns the multiline that well-known binary describes.")
            .description("Bytes of a geometry that is not a multiline give `NULL`. Bytes that are not well-known binary are an error.")
            .param("wkb", "The well-known binary.")
            .form("(wkb: BYTES) -> GEOMETRY", call_of("$st_geomfromwkb_of", G, 5))
            .example("ST_AsText(ST_MLineFromWKB(ST_AsBinary(ST_GeomFromText('MULTILINESTRING((0 0,1 1))'))))", "'MULTILINESTRING((0 0,1 1))'"),
        Function::scalar("ST_MPolyFromWKB", "Returns the multipolygon that well-known binary describes.")
            .description("Bytes of a geometry that is not a multipolygon give `NULL`. Bytes that are not well-known binary are an error.")
            .param("wkb", "The well-known binary.")
            .form("(wkb: BYTES) -> GEOMETRY", call_of("$st_geomfromwkb_of", G, 6))
            .example("ST_AsText(ST_MPolyFromWKB(ST_AsBinary(ST_GeomFromText('MULTIPOLYGON(((0 0,1 0,1 1,0 0)))'))))", "'MULTIPOLYGON(((0 0,1 0,1 1,0 0)))'"),
        Function::scalar("ST_GeomCollFromWKB", "Returns the geometry collection that well-known binary describes.")
            .description("Bytes of a geometry that is not a geometry collection give `NULL`. Bytes that are not well-known binary are an error.")
            .param("wkb", "The well-known binary.")
            .form("(wkb: BYTES) -> GEOMETRY", call_of("$st_geomfromwkb_of", G, 7))
            .example("ST_AsText(ST_GeomCollFromWKB(ST_AsBinary(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(1 2))'))))", "'GEOMETRYCOLLECTION(POINT(1 2))'"),
        Function::scalar("ST_Affine", "Returns a geometry with each x and y changed by a matrix and an offset.")
            .description("A point at `(x, y)` moves to `(a * x + b * y + x_offset, d * x + e * y + y_offset)`. The Z and the M of the geometry stay as they are.")
            .param("geometry", "The geometry.")
            .param("a", "The factor of x in the new x.")
            .param("b", "The factor of y in the new x.")
            .param("d", "The factor of x in the new y.")
            .param("e", "The factor of y in the new y.")
            .param("x_offset", "The number added to the new x.")
            .param("y_offset", "The number added to the new y.")
            .form("(geometry: GEOMETRY, a: FLOAT64, b: FLOAT64, d: FLOAT64, e: FLOAT64, x_offset: FLOAT64, y_offset: FLOAT64) -> GEOMETRY", call("$st_affine", GFFFFFF))
            .example("ST_AsText(ST_Affine(ST_Point(1, 2), 2, 0, 0, 3, 10, 20))", "'POINT(12 26)'"),
        Function::scalar("ST_TransScale", "Returns a geometry moved by an offset and then scaled.")
            .description("A point at `(x, y)` moves to `((x + delta_x) * x_factor, (y + delta_y) * y_factor)`. The Z and the M of the geometry stay as they are.")
            .param("geometry", "The geometry.")
            .param("delta_x", "The number added to each x.")
            .param("delta_y", "The number added to each y.")
            .param("x_factor", "The factor of each x after the offset.")
            .param("y_factor", "The factor of each y after the offset.")
            .form("(geometry: GEOMETRY, delta_x: FLOAT64, delta_y: FLOAT64, x_factor: FLOAT64, y_factor: FLOAT64) -> GEOMETRY", call("$st_transscale", GFFFF))
            .example("ST_AsText(ST_TransScale(ST_Point(1, 2), 1, 2, 3, 4))", "'POINT(6 16)'"),
        Function::scalar("ST_Reverse", "Returns a geometry with the points of each line and each ring in the opposite order.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_reverse", G))
            .example("ST_AsText(ST_Reverse(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)')))", "'LINESTRING(3 0,3 4,0 0)'"),
        Function::scalar("ST_FlipCoordinates", "Returns a geometry with the x and the y of each point exchanged.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_flipcoordinates", G))
            .example("ST_AsText(ST_FlipCoordinates(ST_Point(1, 2)))", "'POINT(2 1)'"),
        Function::scalar("ST_Force2D", "Returns a geometry without the Z and the M of its points.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_force2d", G))
            .example("ST_AsText(ST_Force2D(ST_MakePoint(1, 2, 3)))", "'POINT(1 2)'"),
        Function::scalar("ST_Force3D", "Returns a geometry whose points have a Z and no M.")
            .description("A point without a Z takes the Z 0.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_force3d", G))
            .example("ST_AsText(ST_Force3D(ST_Point(1, 2)))", "'POINT Z (1 2 0)'"),
        Function::scalar("ST_AddPoint", "Returns a line with one more point.")
            .description("The point goes before the point at the place, or after the last point without a place or for the place -1. The point takes the Z and M of the line: it loses one that the line lacks, and takes 0 for one that it lacks. A geometry that is not a line, a point that is another geometry or is empty, and a place without a point that is not the count of the points are errors.")
            .param("line", "The line.")
            .param("point", "The point.")
            .param("place", "The place of the new point, from 0.")
            .form("(line: GEOMETRY, point: GEOMETRY) -> GEOMETRY", call("$st_addpoint", GG))
            .form("(line: GEOMETRY, point: GEOMETRY, place: INT64) -> GEOMETRY", call("$st_addpoint", GGI))
            .example("ST_AsText(ST_AddPoint(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'), ST_Point(1, 2), 0))", "'LINESTRING(1 2,0 0,3 4,3 0)'"),
        Function::scalar("ST_RemovePoint", "Returns a line without one of its points.")
            .description("A geometry that is not a line, a line of fewer than three points, and a place without a point are errors.")
            .param("line", "The line.")
            .param("place", "The place of the point, from 0.")
            .form("(line: GEOMETRY, place: INT64) -> GEOMETRY", call("$st_removepoint", GI))
            .example("ST_AsText(ST_RemovePoint(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'), 1))", "'LINESTRING(0 0,3 0)'"),
        Function::scalar("ST_SetPoint", "Returns a line with another point in the place of one of its points.")
            .description("The point takes the Z and M of the line, as in `ST_AddPoint`. A geometry that is not a line, a point that is another geometry or is empty, and a place without a point are errors.")
            .param("line", "The line.")
            .param("place", "The place of the point, from 0, or from the end for a negative place.")
            .param("point", "The new point.")
            .form("(line: GEOMETRY, place: INT64, point: GEOMETRY) -> GEOMETRY", call("$st_setpoint", GIG))
            .example("ST_AsText(ST_SetPoint(ST_GeomFromText('LINESTRING(0 0,3 4,3 0)'), -1, ST_Point(1, 2)))", "'LINESTRING(0 0,3 4,1 2)'"),
        Function::scalar("ST_SnapToGrid", "Returns a geometry with its points moved to a grid.")
            .description("Each x and each y moves to the nearest multiple of the size, and to the even multiple from halfway between two. A size of 0 leaves the number as it is, and the Z and the M stay as they are. A line and a ring keep one of the points that follow each other at one place. The result leaves out a line that keeps one point, a ring that keeps fewer than four, a polygon without its outer ring, and a part without points.")
            .param("geometry", "The geometry.")
            .param("size", "The size of a cell of the grid in x and in y.")
            .param("x_size", "The size of a cell in x.")
            .param("y_size", "The size of a cell in y.")
            .form("(geometry: GEOMETRY, size: FLOAT64) -> GEOMETRY", call("$st_snaptogrid", GF))
            .form("(geometry: GEOMETRY, x_size: FLOAT64, y_size: FLOAT64) -> GEOMETRY", call("$st_snaptogrid", GFF))
            .example("ST_AsText(ST_SnapToGrid(ST_Point(1.26, 2.74), 0.5))", "'POINT(1.5 2.5)'"),
        Function::scalar("ST_CollectionExtract", "Returns the parts of a geometry that have one kind.")
            .description("The kind is 1 for points, 2 for lines or 3 for polygons, and another kind is an error. A collection gives the multi geometry of its parts of the kind, those of the collections inside it too, without the empty ones. A geometry of the kind, single or multi, gives itself. Another geometry gives the empty geometry of the kind, which is a multi geometry for a multi geometry.")
            .param("geometry", "The geometry.")
            .param("kind", "The kind of the parts: 1, 2 or 3.")
            .form("(geometry: GEOMETRY, kind: INT64) -> GEOMETRY", call("$st_collectionextract", GI))
            .example("ST_AsText(ST_CollectionExtract(ST_Collect(ST_Point(1, 2), ST_GeomFromText('LINESTRING(0 0,3 4,3 0)')), 1))", "'MULTIPOINT((1 2))'"),
        Function::scalar("ST_ForcePolygonCW", "Returns a geometry whose polygons have clockwise outer rings.")
            .description("The holes of the polygons are counter-clockwise. Other geometries stay as they are.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_forcepolygoncw", G))
            .example("ST_AsText(ST_ForcePolygonCW(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')))", "'POLYGON((0 0,0 2,2 2,2 0,0 0))'"),
        Function::scalar("ST_ForcePolygonCCW", "Returns a geometry whose polygons have counter-clockwise outer rings.")
            .description("The holes of the polygons are clockwise. The result is that of `ST_ForcePolygonCW` in the opposite order, so the points of the lines of the geometry are in the opposite order too.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_forcepolygonccw", G))
            .example("ST_AsText(ST_ForcePolygonCCW(ST_GeomFromText('POLYGON((0 0,0 2,2 2,2 0,0 0))')))", "'POLYGON((0 0,2 0,2 2,0 2,0 0))'"),
        Function::scalar("ST_RemoveRepeatedPoints", "Returns a geometry without its points that repeat.")
            .description("A line and a ring lose each point that has all the numbers of the point before it, while the line keeps two points and the ring keeps four. A multipoint loses each point that is the same as an earlier one.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_removerepeatedpoints", G))
            .example("ST_AsText(ST_RemoveRepeatedPoints(ST_GeomFromText('LINESTRING(0 0,0 0,1 1,1 1,2 2)')))", "'LINESTRING(0 0,1 1,2 2)'"),
        Function::scalar("ST_Segmentize", "Returns a geometry with no segment longer than a length.")
            .description("Each longer segment of a line or of a ring takes new points that divide it in equal parts, in its Z and M too. The lengths are in x and y. A length that is not more than 0 is an error.")
            .param("geometry", "The geometry.")
            .param("max_length", "The greatest length of a segment.")
            .form("(geometry: GEOMETRY, max_length: FLOAT64) -> GEOMETRY", call("$st_segmentize", GF))
            .example("ST_AsText(ST_Segmentize(ST_GeomFromText('LINESTRING(0 0,10 0)'), 5))", "'LINESTRING(0 0,5 0,10 0)'"),
    ]
}
