//! The functions that give a new geometry from the algorithms of the `geo` crate: hulls, a
//! point on a geometry, buffers, triangles, and the overlays of polygons. The results have an x
//! and a y only.

use std::sync::Arc;

use datafusion::{
    arrow::array::{Array, ArrayRef, AsArray, BinaryViewBuilder},
    common::Result,
};
use geo::{
    algorithm::bool_ops::unary_union,
    algorithm::buffer::{BufferStyle, LineCap, LineJoin},
    coords_iter::CoordsIter,
    Area, BooleanOps, Buffer, ConvexHull, HasDimensions, InteriorPoint, MinimumRotatedRect,
    TriangulateDelaunayUnconstrained,
};
use geo_types::{
    Coord, Geometry, GeometryCollection, LineString, MultiPoint, MultiPolygon, Point, Polygon,
};

use super::{
    kernel::{at, bytes, integer, number, text, value},
    wkb,
};
use crate::library::error::value_err;

/// What a function gives of a geometry without points.
#[derive(Clone, Copy)]
enum Empty {
    /// What the function gives of each geometry.
    Derived,
    /// The geometry.
    Itself,
    /// A polygon without rings.
    Polygon,
    /// A point without numbers.
    Point,
}

/// The geometries that `f` gives of the row and the geometry of the first argument of each
/// row, or `NULL` where the geometry is `NULL` or `f` gives none.
fn derived(
    arrays: &[ArrayRef],
    rows: usize,
    empty: Empty,
    f: impl Fn(usize, Geometry) -> Result<Option<Geometry>>,
) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        let Some(bytes) = bytes(&arrays[0], i) else {
            out.append_null();
            continue;
        };
        // A NULL in another argument gives NULL before an error of the geometry.
        let null = |array: &ArrayRef| array.is_null(at(array, i));
        if arrays[1..].iter().any(null) {
            out.append_null();
            continue;
        }
        result.clear();
        let geometry = value(bytes)?;
        match (geometry.is_empty(), empty) {
            (true, Empty::Itself) => result.extend(bytes),
            (true, Empty::Polygon) => wkb::put_value(&mut result, &areas(MultiPolygon(Vec::new()))),
            (true, Empty::Point) => wkb::put_point(&mut result, f64::NAN, f64::NAN),
            _ => match f(i, geometry)? {
                Some(geometry) => wkb::put_value(&mut result, &geometry),
                None => {
                    out.append_null();
                    continue;
                }
            },
        }
        out.append_value(&result);
    }
    Ok(Arc::new(out.finish()))
}

fn empty() -> Geometry {
    Geometry::GeometryCollection(GeometryCollection::default())
}

/// A convex polygon as the geometry of its corners: a point for one corner, a line for corners
/// on one line, and nothing for none.
fn convex(polygon: Polygon) -> Geometry {
    let mut corners = polygon.exterior().0.clone();
    corners.dedup();
    if corners.len() > 1 && corners.first() == corners.last() {
        corners.pop();
    }
    match corners.len() {
        0 => empty(),
        1 => Geometry::Point(Point(corners[0])),
        _ if corners.len() == 2 || polygon.unsigned_area() == 0.0 => {
            let order = |a: &Coord, b: &Coord| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y));
            let first = corners.iter().copied().min_by(order).expect("a corner");
            let last = corners.iter().copied().max_by(order).expect("a corner");
            Geometry::LineString(LineString(vec![first, last]))
        }
        _ => Geometry::Polygon(polygon),
    }
}

pub(super) fn st_convexhull(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    derived(arrays, rows, Empty::Itself, |_, geometry| {
        Ok(Some(convex(geometry.convex_hull())))
    })
}

/// The rectangle of the least area around a geometry, at any angle.
pub(super) fn st_orientedenvelope(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    derived(arrays, rows, Empty::Polygon, |_, geometry| {
        Ok(Some(match geometry.minimum_rotated_rect() {
            Some(rectangle) => convex(rectangle),
            None => convex(geometry.convex_hull()),
        }))
    })
}

/// A point that is on a geometry: in a polygon, on a line, or one of its points.
pub(super) fn st_pointonsurface(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    derived(arrays, rows, Empty::Point, |_, geometry| {
        Ok(Some(Geometry::Point(
            geometry
                .interior_point()
                .unwrap_or(Point::new(f64::NAN, f64::NAN)),
        )))
    })
}

/// Polygons as one geometry: an empty polygon, a polygon, or a multipolygon.
pub(super) fn areas(polygons: MultiPolygon) -> Geometry {
    let mut polygons = polygons.0;
    match polygons.len() {
        0 => Geometry::Polygon(Polygon::new(LineString(Vec::new()), Vec::new())),
        1 => Geometry::Polygon(polygons.remove(0)),
        _ => Geometry::MultiPolygon(MultiPolygon(polygons)),
    }
}

/// The most segments of the arc of a quarter circle of a buffer.
const MOST_SEGMENTS: u32 = 1024;

/// The style of a buffer from the words of PostGIS, as `quad_segs=8 endcap=round join=round`.
fn styles(distance: f64, words: &str) -> Result<[BufferStyle<f64>; 2]> {
    let mut segments = 8.0;
    let (mut cap, mut join, mut limit) = ("round", "round", 5.0);
    for word in words.split_whitespace() {
        let (key, value) = word.split_once('=').unwrap_or((word, ""));
        match key.to_ascii_lowercase().as_str() {
            "quad_segs" => match value.parse::<u32>() {
                Ok(count) if (1..=MOST_SEGMENTS).contains(&count) => segments = f64::from(count),
                _ => {
                    return value_err!(
                        "ST_Buffer takes a whole `quad_segs` from 1 to {MOST_SEGMENTS}"
                    )
                }
            },
            "mitre_limit" | "miter_limit" => match value.parse::<f64>() {
                Ok(ratio) if ratio >= 1.0 && ratio.is_finite() => limit = ratio,
                _ => return value_err!("ST_Buffer takes a `mitre_limit` of 1 or more"),
            },
            "endcap" => match value.to_ascii_lowercase().as_str() {
                "round" => cap = "round",
                "flat" | "butt" => cap = "flat",
                "square" => cap = "square",
                _ => return value_err!("ST_Buffer takes the `endcap` round, flat or square"),
            },
            "join" => match value.to_ascii_lowercase().as_str() {
                "round" => join = "round",
                "mitre" | "miter" => join = "mitre",
                "bevel" => join = "bevel",
                _ => return value_err!("ST_Buffer takes the `join` round, mitre or bevel"),
            },
            _ => {
                return value_err!(
                    "ST_Buffer takes the styles `quad_segs`, `endcap`, `join` and `mitre_limit`"
                )
            }
        }
    }
    // The length of a segment of an arc over the radius, for `segments` in a quarter circle.
    let step = 2.0 * (std::f64::consts::PI / (4.0 * segments)).sin();
    // The circle of a point takes the angle of a segment, a little wide so that the count of
    // the segments does not round up.
    let turn = std::f64::consts::PI / (2.0 * segments) * (1.0 + 1e-12);
    let style = |arc: f64| {
        BufferStyle::new(distance)
            .line_cap(match cap {
                "round" => LineCap::Round(arc),
                "flat" => LineCap::Butt,
                _ => LineCap::Square,
            })
            .line_join(match join {
                "round" => LineJoin::Round(arc),
                // The sharpest corner that stays a point has a length of `limit` distances.
                "mitre" => LineJoin::Miter(2.0 * (1.0 / limit).asin()),
                _ => LineJoin::Bevel,
            })
    };
    Ok([style(step), style(turn)])
}

/// The area within the distance of a style of a geometry: of `points` for its points, and of
/// `lines` for its lines and its polygons.
fn buffered(geometry: &Geometry, [lines, points]: &[BufferStyle<f64>; 2]) -> MultiPolygon {
    match geometry {
        Geometry::Point(_) | Geometry::MultiPoint(_) => geometry.buffer_with_style(points.clone()),
        // A line of points at one place is a point.
        Geometry::LineString(line) if line.0.windows(2).all(|pair| pair[0] == pair[1]) => {
            geometry.buffer_with_style(points.clone())
        }
        Geometry::GeometryCollection(parts) => {
            let parts = parts
                .0
                .iter()
                .map(|part| buffered(part, &[lines.clone(), points.clone()]));
            unary_union(&parts.collect::<Vec<_>>())
        }
        _ => geometry.buffer_with_style(lines.clone()),
    }
}

/// The area within a distance of a geometry, or of a polygon without its part within the
/// distance of its boundary for a negative distance.
pub(super) fn st_buffer(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let is_text = arrays
        .get(2)
        .is_some_and(|array| array.as_string_view_opt().is_some());
    derived(arrays, rows, Empty::Derived, |i, geometry| {
        let Some(distance) = number(&arrays[1], i) else {
            return Ok(None);
        };
        if !distance.is_finite() {
            return value_err!("ST_Buffer takes a distance that is not NaN or infinite");
        }
        let style = match arrays.get(2) {
            Some(words) if is_text => match text(words, i) {
                Some(words) => styles(distance, words)?,
                None => return Ok(None),
            },
            Some(segments) => match integer(segments, i) {
                Some(segments) => styles(distance, &format!("quad_segs={segments}"))?,
                None => return Ok(None),
            },
            None => styles(distance, "")?,
        };
        Ok(Some(areas(buffered(&geometry, &style))))
    })
}

/// The triangles between the points of a geometry of which no circle through the corners of
/// one has another point inside.
pub(super) fn st_delaunaytriangles(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    derived(arrays, rows, Empty::Derived, |_, geometry| {
        let points = MultiPoint(geometry.coords_iter().map(Point).collect());
        let triangles = match points.unconstrained_triangulation() {
            Ok(triangles) => triangles,
            Err(error) => return value_err!("ST_DelaunayTriangles: {error}"),
        };
        let polygons = triangles
            .into_iter()
            .map(|t| Geometry::Polygon(t.to_polygon()));
        Ok(Some(Geometry::GeometryCollection(GeometryCollection(
            polygons.collect(),
        ))))
    })
}

/// Collects polygons from `geometry` into `out`, rejecting any non-empty point or line.
fn collect_polygons(geometry: Geometry, out: &mut Vec<Polygon>, function: &str) -> Result<()> {
    if geometry.is_empty() {
        return Ok(());
    }
    match geometry {
        Geometry::Polygon(polygon) => out.push(polygon),
        Geometry::MultiPolygon(polygons) => out.extend(polygons.0),
        Geometry::GeometryCollection(parts) => {
            for part in parts.0 {
                collect_polygons(part, out, function)?;
            }
        }
        _ => return value_err!("{function} takes polygons"),
    }
    Ok(())
}

/// The polygons of the geometry of argument `n`, which has no other parts that are not empty.
fn polygons(
    arrays: &[ArrayRef],
    n: usize,
    i: usize,
    function: &str,
) -> Result<Option<MultiPolygon>> {
    bytes(&arrays[n], i)
        .map(|bytes| polygons_of(bytes, function))
        .transpose()
}

/// The polygons of a geometry, which has no other parts that are not empty.
pub(super) fn polygons_of(bytes: &[u8], function: &str) -> Result<MultiPolygon> {
    let geometry = value(bytes)?;
    let from_collection = matches!(geometry, Geometry::GeometryCollection(_));
    let mut out = Vec::new();
    collect_polygons(geometry, &mut out, function)?;
    Ok(if from_collection && out.len() > 1 {
        unary_union(&out)
    } else {
        MultiPolygon(out)
    })
}

fn overlay(
    arrays: &[ArrayRef],
    rows: usize,
    function: &str,
    f: impl Fn(&MultiPolygon, &MultiPolygon) -> MultiPolygon,
) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        if arrays[..2].iter().any(|array| bytes(array, i).is_none()) {
            out.append_null();
            continue;
        }
        let sides = (
            polygons(arrays, 0, i, function)?,
            polygons(arrays, 1, i, function)?,
        );
        let (Some(a), Some(b)) = sides else {
            out.append_null();
            continue;
        };
        result.clear();
        wkb::put_value(&mut result, &areas(f(&a, &b)));
        out.append_value(&result);
    }
    Ok(Arc::new(out.finish()))
}

pub(super) fn st_union(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    overlay(arrays, rows, "ST_Union", |a, b| a.union(b))
}

pub(super) fn st_difference(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    overlay(arrays, rows, "ST_Difference", |a, b| a.difference(b))
}

pub(super) fn st_symdifference(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    overlay(arrays, rows, "ST_SymDifference", |a, b| a.xor(b))
}
