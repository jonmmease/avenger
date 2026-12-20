//! The functions that give a new geometry from the algorithms of the `geo` crate: hulls, a
//! point on a geometry, simpler and smoother lines, buffers, triangles, and the overlays of
//! two geometries. The results have an x and a y only.

use std::sync::Arc;

use datafusion::{
    arrow::array::{Array, ArrayRef, AsArray, BinaryViewBuilder},
    common::Result,
};
use geo::{
    algorithm::bool_ops::unary_union,
    algorithm::buffer::{BufferStyle, LineCap, LineJoin},
    coords_iter::CoordsIter,
    Area, BooleanOps, Buffer, ConvexHull, InteriorPoint, MinimumRotatedRect,
    TriangulateDelaunayUnconstrained,
};
use geo_types::{
    Coord, Geometry, GeometryCollection, LineString, MultiPoint, MultiPolygon, Point, Polygon,
};

use super::{
    access::integer,
    intersection::Side,
    kernel::{bytes, number, unknown, value},
    overlay::{self, Overlay},
    wkb::{self, COLLECTION, LINE, POINT, POLYGON},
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
        result.clear();
        let points = wkb::count(bytes).map_or_else(unknown, Ok)?;
        match (points, empty) {
            (0, Empty::Itself) => result.extend(bytes),
            (0, Empty::Polygon) => wkb::put_value(&mut result, &areas(MultiPolygon(Vec::new()))),
            (0, Empty::Point) => wkb::put_point(&mut result, f64::NAN, f64::NAN),
            _ => match f(i, value(bytes)?)? {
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

/// The middle of the widest part of a polygon on a line of one y, with the width of the part.
/// The y is halfway between the points of the polygon that are nearest to the middle of its
/// height from below and from above, so the line passes through no point.
fn widest(polygon: &Polygon) -> Option<(f64, Coord)> {
    let heights = || polygon.coords_iter().map(|c| c.y);
    let (low, high) = (
        heights().fold(f64::INFINITY, f64::min),
        heights().fold(f64::NEG_INFINITY, f64::max),
    );
    let middle = low / 2.0 + high / 2.0;
    let (mut below, mut above) = (low, high);
    for y in heights() {
        if y <= middle {
            below = below.max(y);
        } else {
            above = above.min(y);
        }
    }
    let y = below / 2.0 + above / 2.0;
    if y <= below || y >= above {
        return None;
    }
    let rings = std::iter::once(polygon.exterior()).chain(polygon.interiors());
    let mut crossings: Vec<f64> = (rings.flat_map(|ring| ring.lines()))
        .filter(|s| (s.start.y <= y) != (s.end.y <= y))
        .map(|s| s.start.x + (y - s.start.y) * (s.end.x - s.start.x) / (s.end.y - s.start.y))
        .collect();
    crossings.sort_by(f64::total_cmp);
    let mut best = None;
    for part in crossings.chunks_exact(2) {
        let width = part[1] - part[0];
        if width > best.map_or(0.0, |(width, _)| width) {
            let x = part[0] / 2.0 + part[1] / 2.0;
            best = Some((width, Coord { x, y }));
        }
    }
    best
}

/// The first of the widest parts of the polygons of a geometry.
fn widest_of(geometry: &Geometry, best: &mut Option<(f64, Coord)>) {
    let mut polygon = |polygon: &Polygon| match (widest(polygon), &best) {
        (Some(found), Some(kept)) if found.0 <= kept.0 => {}
        (Some(found), _) => *best = Some(found),
        (None, _) => {}
    };
    match geometry {
        Geometry::Polygon(p) => polygon(p),
        Geometry::MultiPolygon(polygons) => polygons.0.iter().for_each(polygon),
        Geometry::GeometryCollection(parts) => {
            parts.0.iter().for_each(|part| widest_of(part, best));
        }
        _ => {}
    }
}

/// A point that is on a geometry: in a polygon, on a line, or one of its points.
pub(super) fn st_pointonsurface(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    derived(arrays, rows, Empty::Point, |_, geometry| {
        let mut best = None;
        widest_of(&geometry, &mut best);
        let point = match best {
            Some((_, at)) => Some(Point(at)),
            None => geometry.interior_point(),
        };
        Ok(Some(Geometry::Point(
            point.unwrap_or(Point::new(f64::NAN, f64::NAN)),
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
    let words = arrays.get(2).and_then(|array| array.as_string_view_opt());
    derived(arrays, rows, Empty::Derived, |i, geometry| {
        let Some(distance) = number(&arrays[1], i) else {
            return Ok(None);
        };
        if !distance.is_finite() {
            return value_err!("ST_Buffer takes a distance that is not NaN or infinite");
        }
        let style = match (words, arrays.get(2)) {
            (Some(words), _) => {
                let i = if words.len() == 1 { 0 } else { i };
                if words.is_null(i) {
                    return Ok(None);
                }
                styles(distance, words.value(i))?
            }
            (None, Some(segments)) => match integer(segments, i) {
                Some(segments) => styles(distance, &format!("quad_segs={segments}"))?,
                None => return Ok(None),
            },
            (None, None) => styles(distance, "")?,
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

/// The polygons of a geometry, which has no other parts that are not empty.
pub(super) fn polygons_of(bytes: &[u8], function: &str) -> Result<MultiPolygon> {
    Ok(match value(bytes)? {
        Geometry::Polygon(polygon) if polygon.exterior().0.is_empty() => MultiPolygon(Vec::new()),
        Geometry::Polygon(polygon) => MultiPolygon(vec![polygon]),
        Geometry::MultiPolygon(polygons) => polygons,
        _ if wkb::count(bytes) == Some(0) => MultiPolygon(Vec::new()),
        _ => return value_err!("{function} takes polygons"),
    })
}

/// The result of `overlay` of the geometries of two arguments. A side without points gives
/// the other side or itself, as it is. Two sides of polygons give the area of the polygons.
fn overlaid(arrays: &[ArrayRef], rows: usize, overlay: Overlay) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        let (value_a, value_b) = (value(a)?, value(b)?);
        let (empty_a, empty_b) = (wkb::count(a) == Some(0), wkb::count(b) == Some(0));
        let unchanged = match overlay {
            Overlay::Difference => (empty_a || empty_b).then_some(a),
            Overlay::Union if empty_a => Some(b),
            Overlay::SymDifference if empty_b => Some(a),
            _ if empty_b => Some(a),
            _ if empty_a => Some(b),
            _ => None,
        };
        if let Some(unchanged) = unchanged {
            out.append_value(unchanged);
            continue;
        }
        let (mut side_a, mut side_b) = (Side::default(), Side::default());
        side_a.add(&value_a);
        side_b.add(&value_b);
        result.clear();
        let polygons = |side: &Side| match (&side.points[..], &side.lines[..], side.gathered) {
            ([], [], false) => Some(MultiPolygon(side.areas.clone())),
            _ => None,
        };
        match (polygons(&side_a), polygons(&side_b)) {
            (Some(a), Some(b)) => {
                let area = match overlay {
                    Overlay::Union => a.union(&b),
                    Overlay::Difference => a.difference(&b),
                    Overlay::SymDifference => a.xor(&b),
                };
                wkb::put_value(&mut result, &areas(area));
            }
            _ => {
                // A result without pieces has the dimension of the first geometry, or with
                // both geometries the greater of their dimensions.
                let dimension = |bytes| wkb::dimension(bytes, 0).and_then(|d| d.0);
                let dimension = match overlay {
                    Overlay::Difference => dimension(a),
                    _ => dimension(a).max(dimension(b)),
                };
                let empty =
                    dimension.map_or(COLLECTION, |d| [POINT, LINE, POLYGON][usize::from(d)]);
                overlay::overlay(overlay, &side_a, &side_b).write(&mut result, empty);
            }
        }
        out.append_value(&result);
    }
    Ok(Arc::new(out.finish()))
}

pub(super) fn st_union(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    overlaid(arrays, rows, Overlay::Union)
}

pub(super) fn st_difference(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    overlaid(arrays, rows, Overlay::Difference)
}

pub(super) fn st_symdifference(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    overlaid(arrays, rows, Overlay::SymDifference)
}
