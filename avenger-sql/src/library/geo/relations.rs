//! The declarations of the functions that compare two geometries, give a new geometry from
//! an algorithm, and test the form of a geometry.

use datafusion::arrow::datatypes::DataType;

use super::kernel::call;
use crate::library::Function;

const B: DataType = DataType::BinaryView;
const F: DataType = DataType::Float64;
const I: DataType = DataType::Int64;
const T: DataType = DataType::Utf8View;
const G: &[DataType] = &[B];
const GG: &[DataType] = &[B, B];
const GGT: &[DataType] = &[B, B, T];
const GF: &[DataType] = &[B, F];
const GFI: &[DataType] = &[B, F, I];
const GFT: &[DataType] = &[B, F, T];
const GFF: &[DataType] = &[B, F, F];
const GGF: &[DataType] = &[B, B, F];
const GFB: &[DataType] = &[B, F, DataType::Boolean];

pub(super) fn functions() -> Vec<Function> {
    vec![
        Function::scalar("ST_Relate", "Returns the matrix of what two geometries share, or whether the matrix matches a pattern.")
            .description("The matrix has nine characters: one for each pair of the inside, the boundary and the outside of the first geometry with those of the second. A character is `F` where the pair shares nothing, or the dimension of what the pair shares: `0`, `1` or `2`. In a pattern, `T` matches a dimension, `*` matches each character, and another character matches itself. A pattern of other characters or of another length is an error. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .param("pattern", "The pattern of nine characters.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> STRING", call("$st_relate", GG))
            .form("(a: GEOMETRY, b: GEOMETRY, pattern: STRING) -> BOOL", call("$st_relate_match", GGT))
            .example("ST_Relate(ST_Point(1, 1), ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'))", "'0FFFFF212'"),
        Function::scalar("ST_Contains", "Returns whether a geometry contains another.")
            .description("No point of the other geometry is outside the geometry, and the insides of the two share a point. A polygon does not contain a line on its boundary. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_contains", GG))
            .example("ST_Contains(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_Point(1, 1))", "TRUE"),
        Function::scalar("ST_Within", "Returns whether a geometry is within another.")
            .description("`ST_Within(a, b)` is `ST_Contains(b, a)`. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_within", GG))
            .example("ST_Within(ST_Point(1, 1), ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'))", "TRUE"),
        Function::scalar("ST_Covers", "Returns whether no point of a geometry is outside another.")
            .description("No point of the other geometry is outside the geometry, so a polygon covers a line on its boundary. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_covers", GG))
            .example("ST_Covers(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_Point(0, 1))", "TRUE"),
        Function::scalar("ST_CoveredBy", "Returns whether no point of a geometry is outside another.")
            .description("`ST_CoveredBy(a, b)` is `ST_Covers(b, a)`. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_coveredby", GG))
            .example("ST_CoveredBy(ST_Point(0, 1), ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'))", "TRUE"),
        Function::scalar("ST_Touches", "Returns whether two geometries share points of their boundaries only.")
            .description("The geometries share a point, and their insides share none. Two points do not touch. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_touches", GG))
            .example("ST_Touches(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_Point(0, 1))", "TRUE"),
        Function::scalar("ST_Crosses", "Returns whether two geometries cross.")
            .description("The geometries share some points of their insides and not all, and what they share has a lower dimension than the geometry of the greater dimension. Two lines cross where they share points only, not a length. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_crosses", GG))
            .example("ST_Crosses(ST_GeomFromText('LINESTRING(-1 1,3 1)'), ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'))", "TRUE"),
        Function::scalar("ST_Overlaps", "Returns whether two geometries of one dimension share a part of each.")
            .description("The geometries have the same dimension, what their insides share has that dimension too, and each has a point outside the other. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_overlaps", GG))
            .example("ST_Overlaps(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_GeomFromText('POLYGON((1 1,3 1,3 3,1 3,1 1))'))", "TRUE"),
        Function::scalar("ST_Disjoint", "Returns whether two geometries share no point.")
            .description("`ST_Disjoint(a, b)` is `NOT ST_Intersects(a, b)`. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_disjoint", GG))
            .example("ST_Disjoint(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_Point(5, 5))", "TRUE"),
        Function::scalar("ST_Equals", "Returns whether two geometries have the same points.")
            .description("The order and the count of the points that define the geometries do not matter. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_equals", GG))
            .example("ST_Equals(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_GeomFromText('POLYGON((2 2,0 2,0 0,2 0,2 2))'))", "TRUE"),
        Function::scalar("ST_ContainsProperly", "Returns whether each point of a geometry is inside another.")
            .description("No point of the other geometry is on the boundary of the geometry or outside it. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> BOOL", call("$st_containsproperly", GG))
            .example("ST_ContainsProperly(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_Point(0, 1))", "FALSE"),
        Function::scalar("ST_Distance", "Returns the least distance between two geometries.")
            .description("The distance is 0 for geometries that share a point, and `NULL` where a geometry has no points. The function reads the x and the y of the points.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> FLOAT64", call("$st_distance", GG))
            .example("ST_Distance(ST_Point(0, 0), ST_Point(3, 4))", "5.0"),
        Function::scalar("ST_ConvexHull", "Returns the smallest convex geometry that contains a geometry.")
            .description("The result is a polygon, a line where the points are on one line, and a point for one point. A geometry without points gives itself. The result has an x and a y only.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_convexhull", G))
            .example("ST_AsText(ST_ConvexHull(ST_GeomFromText('MULTIPOINT((0 0),(2 0),(1 1),(2 2),(0 2))')))", "'POLYGON((2 0,2 2,0 2,0 0,2 0))'"),
        Function::scalar("ST_OrientedEnvelope", "Returns the rectangle of the least area that contains a geometry.")
            .description("The sides of the rectangle can have each direction. The result is a line where the points are on one line, a point for one point, and a polygon without rings for no points. The result has an x and a y only.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_orientedenvelope", G))
            .example("ST_Area(ST_OrientedEnvelope(ST_GeomFromText('MULTIPOINT((0 0),(4 0),(4 2),(0 2),(1 1))')))", "8.0"),
        Function::scalar("ST_PointOnSurface", "Returns a point that is on a geometry.")
            .description("The point is guaranteed to lie in the interior of a polygon, on a line, or at one of the points of a multipoint. A geometry without points gives an empty point. The result has an x and a y only.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_pointonsurface", G))
            .example("ST_AsText(ST_PointOnSurface(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')))", "'POINT(1 1)'"),
        Function::scalar("ST_Simplify", "Returns a geometry with fewer points, by the distance of a point from the line between the points that stay.")
            .description("The function is the algorithm of Douglas and Peucker on each line and each ring, with distances in x and y. A line keeps its ends. The result leaves out a line that goes down to two points at one place, a hole that keeps fewer than four points, and a polygon whose outer ring keeps fewer. The result is `NULL` where nothing of a geometry with points stays. The points that stay keep their Z and their M. The result of a valid polygon can be not valid by `ST_IsValid`, because two sides of a thin part can cross when a point of one of them goes. A negative tolerance is an error.")
            .param("geometry", "The geometry.")
            .param("tolerance", "The greatest distance of a point that the result leaves out.")
            .form("(geometry: GEOMETRY, tolerance: FLOAT64) -> GEOMETRY", call("$st_simplify", GF))
            .example("ST_AsText(ST_Simplify(ST_GeomFromText('LINESTRING(0 0,1 0.1,2 0,3 2)'), 0.5))", "'LINESTRING(0 0,2 0,3 2)'"),
        Function::scalar("ST_Buffer", "Returns the area within a distance of a geometry.")
            .description("A negative distance gives a polygon without its part within the distance of its boundary, and nothing for points and lines. Arcs of 8 segments in a quarter circle round the corners and the ends of lines, or of the count of `segments`, a whole number from 1 to 1024. A style has words with a space between them: `quad_segs=8`, `endcap=round`, `flat` or `square`, `join=round`, `mitre` or `bevel`, and `mitre_limit=5`. Another word and a distance that is NaN or infinite are errors. The result is a polygon or a multipolygon with an x and a y only, and a polygon without rings for no area.")
            .param("geometry", "The geometry.")
            .param("distance", "The distance.")
            .param("segments", "The count of the segments of the arc of a quarter circle.")
            .param("style", "The words of the style.")
            .form("(geometry: GEOMETRY, distance: FLOAT64) -> GEOMETRY", call("$st_buffer", GF))
            .form("(geometry: GEOMETRY, distance: FLOAT64, segments: INT64) -> GEOMETRY", call("$st_buffer", GFI))
            .form("(geometry: GEOMETRY, distance: FLOAT64, style: STRING) -> GEOMETRY", call("$st_buffer", GFT))
            .example("ST_Area(ST_Buffer(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), 1, 'join=mitre'))", "16.0"),
        Function::scalar("ST_DelaunayTriangles", "Returns the Delaunay triangles of the points of a geometry.")
            .description("The result is a collection of triangles between the points. The circle through the corners of a triangle has no other point inside. The result has an x and a y only.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_delaunaytriangles", G))
            .example("ST_NumGeometries(ST_DelaunayTriangles(ST_GeomFromText('MULTIPOINT((0 0),(4 0),(4 4),(0 3))')))", "2"),
        Function::scalar("ST_Union", "Returns the area of two polygons together.")
            .description("The arguments are polygons, multipolygons, polygon-only collections, or geometries without points. Another geometry is an error. The result is a polygon or a multipolygon with an x and a y only. `ST_Union_Agg` gives the area of the polygons of a group.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> GEOMETRY", call("$st_union", GG))
            .example("ST_AsText(ST_Union(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_GeomFromText('POLYGON((2 0,4 0,4 2,2 2,2 0))')))", "'POLYGON((0 2,0 0,4 0,4 2,0 2))'"),
        Function::scalar("ST_Difference", "Returns the area of a polygon that is not in another.")
            .description("The arguments are polygons, multipolygons, polygon-only collections, or geometries without points. Another geometry is an error. The result is a polygon or a multipolygon with an x and a y only.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> GEOMETRY", call("$st_difference", GG))
            .example("ST_Area(ST_Difference(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_GeomFromText('POLYGON((1 0,3 0,3 2,1 2,1 0))')))", "2.0"),
        Function::scalar("ST_SymDifference", "Returns the area that is in one of two polygons only.")
            .description("The arguments are polygons, multipolygons, polygon-only collections, or geometries without points. Another geometry is an error. The result is a polygon or a multipolygon with an x and a y only.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> GEOMETRY", call("$st_symdifference", GG))
            .example("ST_Area(ST_SymDifference(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_GeomFromText('POLYGON((1 0,3 0,3 2,1 2,1 0))')))", "4.0"),
        Function::scalar("ST_IsValid", "Returns whether a geometry is well formed.")
            .description("A valid polygon has closed rings of four points or more that do not meet themselves or cross each other, holes inside the outer ring, and an inside in one piece. A valid line has two different points or more. A geometry with a coordinate that is NaN or infinite is not valid.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> BOOL", call("$st_isvalid", G))
            .example("ST_IsValid(ST_GeomFromText('POLYGON((0 0,2 2,2 0,0 2,0 0))'))", "FALSE"),
        Function::scalar("ST_IsSimple", "Returns whether a geometry does not meet itself.")
            .description("A simple line passes through no point twice, but its two ends can be one point. The lines of a simple multiline meet at their ends only. A simple multipoint has no two points at one place.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> BOOL", call("$st_issimple", G))
            .example("ST_IsSimple(ST_GeomFromText('LINESTRING(0 0,2 2,2 0,0 2)'))", "FALSE"),
        Function::scalar("ST_IsRing", "Returns whether a line is closed and simple.")
            .description("A geometry without points gives `FALSE`. Another geometry that is not a line is an error.")
            .param("line", "The line.")
            .form("(line: GEOMETRY) -> BOOL", call("$st_isring", G))
            .example("ST_IsRing(ST_GeomFromText('LINESTRING(0 0,2 0,2 2,0 0)'))", "TRUE"),
        Function::scalar("ST_LineInterpolatePoint", "Returns the point at a fraction of the length of a line.")
            .description("The length is in x and y. The Z and the M of the point are between those of the ends of its segment. A geometry that is not a line and a fraction that is not from 0 to 1 are errors.")
            .param("line", "The line.")
            .param("fraction", "The fraction of the length, from 0 to 1.")
            .form("(line: GEOMETRY, fraction: FLOAT64) -> GEOMETRY", call("$st_lineinterpolatepoint", GF))
            .example("ST_AsText(ST_LineInterpolatePoint(ST_GeomFromText('LINESTRING(0 0,4 0,4 4)'), 0.75))", "'POINT(4 2)'"),
        Function::scalar("ST_LineSubstring", "Returns the part of a line between two fractions of its length.")
            .description("The length is in x and y. The ends of the part are the points that `ST_LineInterpolatePoint` gives for the two fractions, and the points of the line between them stay. A point that equals the point before it in each number is not repeated. Equal fractions give a point. Returns `NULL` for a line without points. A geometry that is not a line, a fraction that is not from 0 to 1, and a start after the end are errors.")
            .param("line", "The line.")
            .param("start", "The fraction of the length at which the part starts, from 0 to 1.")
            .param("end", "The fraction of the length at which the part ends, from the start to 1.")
            .form("(line: GEOMETRY, start: FLOAT64, end: FLOAT64) -> GEOMETRY", call("$st_linesubstring", GFF))
            .example("ST_AsText(ST_LineSubstring(ST_GeomFromText('LINESTRING(0 0,4 0,4 4)'), 0.25, 0.75))", "'LINESTRING(2 0,4 0,4 2)'"),
        Function::scalar("ST_LineInterpolatePoints", "Returns the points at each multiple of a fraction of the length of a line.")
            .description("Each point is the point that `ST_LineInterpolatePoint` gives. The count of the points is `1 / fraction` without its fraction part, so a fraction of 0.3 gives the points at 0.3, 0.6 and 0.9. One point is a point, and more points are a multipoint. With a `repeat` of `FALSE`, or with a fraction of 0, the result is the one point at the fraction. A line without points gives a point without coordinates. A geometry that is not a line, a fraction that is not from 0 to 1, and a fraction that gives more than 1,048,576 points are errors.")
            .param("line", "The line.")
            .param("fraction", "The fraction of the length between the points, from 0 to 1.")
            .param("repeat", "Whether the result has a point at each multiple of the fraction. The default is `TRUE`.")
            .form("(line: GEOMETRY, fraction: FLOAT64) -> GEOMETRY", call("$st_lineinterpolatepoints", GF))
            .form("(line: GEOMETRY, fraction: FLOAT64, repeat: BOOL) -> GEOMETRY", call("$st_lineinterpolatepoints", GFB))
            .example("ST_AsText(ST_LineInterpolatePoints(ST_GeomFromText('LINESTRING(0 0,4 0,4 4)'), 0.25))", "'MULTIPOINT((2 0),(4 0),(4 2),(4 4))'"),
        Function::scalar("ST_LineMerge", "Returns the lines of a geometry, joined where their ends meet.")
            .description("Two lines join at a place where exactly two ends of lines meet. Lines that meet where more ends meet, and lines that cross, stay apart. A closed line has its two ends at one place. A joined line has the direction of most of its parts. With as many parts each way, it starts at its end with the lower x, then the lower y. The lines lose their repeated points, and a line at one place is left out. The result is a line, or a multiline of lines in the order of their points, with the Z of the lines and without an M. Of the points of a line at one place, the result keeps the point nearer the end of the line with the lower x, then the lower y, with its Z. The points and the polygons of the geometry are left out, and a geometry without lines gives an empty collection. A geometry without points gives itself. Lines of which only some have a Z are an error.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_linemerge", G))
            .example("ST_AsText(ST_LineMerge(ST_GeomFromText('MULTILINESTRING((1 0,2 0),(0 0,1 0),(5 5,6 6))')))", "'MULTILINESTRING((0 0,1 0,2 0),(5 5,6 6))'"),
        Function::scalar("ST_UnaryUnion", "Returns the area of the polygons of a geometry together.")
            .description("The result is that of `ST_Union_Agg` for a group of the one geometry: the polygons of a multipolygon or polygon-only collection that overlap are joined. The argument is a polygon, a multipolygon, a polygon-only collection, or a geometry without points, and another geometry is an error. The result has an x and a y only. A geometry that is one polygon is the result as it is.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> GEOMETRY", call("$st_unaryunion", G))
            .example("ST_Area(ST_UnaryUnion(ST_GeomFromText('MULTIPOLYGON(((0 0,2 0,2 2,0 2,0 0)),((1 0,3 0,3 2,1 2,1 0)))')))", "6.0"),
        Function::scalar("ST_LineLocatePoint", "Returns the fraction of the length of a line at its point that is nearest to a point.")
            .description("The first of the nearest points counts. A line without a length gives 0, and an empty point gives `NULL`. A first argument that is not a line and a second that is not a point are errors.")
            .param("line", "The line.")
            .param("point", "The point.")
            .form("(line: GEOMETRY, point: GEOMETRY) -> FLOAT64", call("$st_linelocatepoint", GG))
            .example("ST_LineLocatePoint(ST_GeomFromText('LINESTRING(0 0,4 0,4 4)'), ST_Point(5, 2))", "0.75"),
        Function::scalar("ST_ShortestLine", "Returns the shortest line between two geometries.")
            .description("The line goes from the point of the first geometry that is nearest to the second, to the point of the second that is nearest to the first. Geometries that meet give a line of no length at a point that both have. When several pairs of points are equally near, the line is one of them. Returns `NULL` when a geometry has no points. The function reads the x and the y of the points, and the line has an x and a y only.")
            .param("a", "A geometry.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> GEOMETRY", call("$st_shortestline", GG))
            .example("ST_AsText(ST_ShortestLine(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_Point(5, 1)))", "'LINESTRING(2 1,5 1)'"),
        Function::scalar("ST_ClosestPoint", "Returns the point of a geometry that is nearest to another geometry.")
            .description("The point is the first point of `ST_ShortestLine(a, b)`. Returns `NULL` when a geometry has no points. The point has an x and a y only.")
            .param("a", "The geometry of the point.")
            .param("b", "The other geometry.")
            .form("(a: GEOMETRY, b: GEOMETRY) -> GEOMETRY", call("$st_closestpoint", GG))
            .example("ST_AsText(ST_ClosestPoint(ST_GeomFromText('LINESTRING(0 0,4 0)'), ST_Point(1, 3)))", "'POINT(1 0)'"),
        Function::scalar("ST_Project", "Returns the point at a distance from a point, in a direction.")
            .description("The direction is an azimuth, or the direction from the point to a second point. With a second point, the distance starts at the second point, and a Z and an M go on at their rate between the two points. Two equal points give that point. A negative distance goes the other way. The result keeps the Z and the M of its start. Returns `NULL` for a point without coordinates. A geometry that is not a point is an error, and so are two points of different dimensions.")
            .param("point", "The start point.")
            .param("distance", "The distance from the start.")
            .param("azimuth", "The direction in radians, clockwise from the positive y direction, as `ST_Azimuth` gives it.")
            .param("towards", "The point that gives the direction, and from which the distance starts.")
            .form("(point: GEOMETRY, distance: FLOAT64, azimuth: FLOAT64) -> GEOMETRY", call("$st_project", GFF))
            .form("(point: GEOMETRY, towards: GEOMETRY, distance: FLOAT64) -> GEOMETRY", call("$st_project", GGF))
            .example("ST_AsText(ST_Project(ST_Point(1, 1), 2, 0))", "'POINT(1 3)'"),
        Function::scalar("ST_Split", "Returns the pieces of a line or of a polygon that another geometry cuts.")
            .description("The result is a collection of the pieces, or of the geometry alone when nothing cuts it. A point, a line or the rings of a polygon cut a line, at each point where they meet it. A line cuts a polygon where it goes from one side of the polygon to another. Each part of a multi geometry or of a collection is cut. A piece of a line keeps the Z and the M of the line. The pieces of a polygon that is cut have an x and a y only, and then so has each piece of the result. A point to cut is an error, and so are a collection that cuts, a point or a polygon that cuts a polygon, and a line that cuts a line and shares a length with it.")
            .param("geometry", "The line or the polygon to cut.")
            .param("blade", "The geometry that cuts.")
            .form("(geometry: GEOMETRY, blade: GEOMETRY) -> GEOMETRY", call("$st_split", GG))
            .example("ST_AsText(ST_Split(ST_GeomFromText('LINESTRING(0 0,4 0)'), ST_Point(1, 0)))", "'GEOMETRYCOLLECTION(LINESTRING(0 0,1 0),LINESTRING(1 0,4 0))'"),
        Function::scalar("ST_Dump", "Returns the points, the lines and the polygons of a geometry, each with its place.")
            .description("The result is an array with a `path` and a `geom` for each part. To read the parts as rows, write `CROSS JOIN UNNEST(ST_Dump(g)) AS part`. The path of a part is its place in each multi geometry and collection that holds it, from 1 and from the outside in. A geometry that is one point, line or polygon gives itself with an empty path. A geometry without points gives an empty array.")
            .param("geometry", "The geometry.")
            .form("(geometry: GEOMETRY) -> ARRAY<STRUCT<path ARRAY<INT64>, geom GEOMETRY>>", call("$st_dump", G))
            .example("FROM UNNEST([ST_GeomFromText('MULTIPOINT((1 2),(3 4))')]) AS g |> CROSS JOIN UNNEST(ST_Dump(g)) AS part |> SELECT part.path[OFFSET(0)] AS place, ST_AsText(part.geom) AS point", "place | point\n1 | 'POINT(1 2)'\n2 | 'POINT(3 4)'"),
    ]
}
