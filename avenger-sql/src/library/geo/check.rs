//! The functions of the validity of a geometry and of the places along a line.

use std::sync::Arc;

use datafusion::{
    arrow::array::{ArrayRef, BooleanArray, Float64Array},
    common::Result,
};
use geo::{
    line_intersection::line_intersection, Closest, ClosestPoint, CoordsIter, Distance, Euclidean,
    LineIntersection, Validation,
};
use geo_types::{Coord, Geometry, Line, LineString, Polygon};

use super::{
    kernel::{bytes, finite, non_finite, number, point_xy, unknown, value},
    shape::{shapes, Body, Shape},
    wkb::{self, LINE, POINT},
};
use crate::library::error::value_err;

fn tests(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(Geometry) -> Result<bool>,
) -> Result<ArrayRef> {
    let test = |i| match bytes(&arrays[0], i) {
        Some(bytes) => f(value(bytes)?).map(Some),
        None => Ok(None),
    };
    let values = (0..rows).map(test).collect::<Result<Vec<_>>>()?;
    Ok(Arc::new(BooleanArray::from(values)))
}

/// Whether each ring of the polygons of `bytes` has four points or more and ends where it
/// starts.
fn closed(bytes: &[u8]) -> bool {
    let mut ok = true;
    let known = wkb::sequences(bytes, 0, &mut |s| {
        if s.ring.is_some() && (s.count < 4 || s.xy(bytes, 0) != s.xy(bytes, s.count - 1)) {
            ok = false;
        }
    });
    known.is_some() && ok
}

/// Whether the inside of a polygon is one piece: no chain of rings that touch each other at
/// different points goes around a part of it.
fn connected(polygon: &Polygon) -> bool {
    let rings: Vec<&LineString> = std::iter::once(polygon.exterior())
        .chain(polygon.interiors())
        .collect();
    // Each place where two rings touch, with each of the two rings.
    let mut touches = Vec::new();
    for (a, first) in rings.iter().enumerate() {
        for (b, second) in rings.iter().enumerate().skip(a + 1) {
            for one in first.lines() {
                for other in second.lines() {
                    if apart(&one, &other) {
                        continue;
                    }
                    let found = line_intersection(one, other);
                    if let Some(LineIntersection::SinglePoint { intersection, .. }) = found {
                        let place = (
                            (intersection.x + 0.0).to_bits(),
                            (intersection.y + 0.0).to_bits(),
                        );
                        touches.extend([(place, a), (place, b)]);
                    }
                }
            }
        }
    }
    touches.sort_unstable();
    touches.dedup();
    // The rings and the places are the nodes of a graph, which has a loop when a touch joins
    // two nodes that other touches join already.
    let mut places: Vec<_> = touches.iter().map(|(place, _)| *place).collect();
    places.dedup();
    let mut group: Vec<usize> = (0..rings.len() + places.len()).collect();
    fn top(group: &mut [usize], mut node: usize) -> usize {
        while group[node] != node {
            group[node] = group[group[node]];
            node = group[node];
        }
        node
    }
    for (place, ring) in &touches {
        let place = rings.len() + places.partition_point(|other| other < place);
        let (a, b) = (top(&mut group, *ring), top(&mut group, place));
        if a == b {
            return false;
        }
        group[a] = b;
    }
    true
}

/// Whether the rings of the polygons of a geometry do not meet themselves, and the inside of
/// each polygon is one piece.
fn sound(geometry: &Geometry) -> bool {
    let polygon = |polygon: &Polygon| {
        std::iter::once(polygon.exterior())
            .chain(polygon.interiors())
            .all(|ring| simple_lines(&[ring]))
            && connected(polygon)
    };
    match geometry {
        Geometry::Polygon(p) => polygon(p),
        Geometry::MultiPolygon(polygons) => polygons.0.iter().all(polygon),
        Geometry::GeometryCollection(parts) => parts.0.iter().all(sound),
        _ => true,
    }
}

pub(super) fn st_isvalid(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let test = |i| {
        let Some(bytes) = bytes(&arrays[0], i) else {
            return Ok(None);
        };
        let geometry = wkb::value(bytes).map_or_else(unknown, Ok)?;
        let valid = finite(&geometry)
            && closed(bytes)
            && geometry.is_valid()
            && sound(&geometry);
        Ok(Some(valid))
    };
    let values = (0..rows).map(test).collect::<Result<Vec<_>>>()?;
    Ok(Arc::new(BooleanArray::from(values)))
}

/// Whether the boxes of two segments share no point.
fn apart(a: &Line, b: &Line) -> bool {
    a.start.x.max(a.end.x) < b.start.x.min(b.end.x)
        || b.start.x.max(b.end.x) < a.start.x.min(a.end.x)
        || a.start.y.max(a.end.y) < b.start.y.min(b.end.y)
        || b.start.y.max(b.end.y) < a.start.y.min(a.end.y)
}

/// Whether lines meet only where a line may: a segment and the next at their point, the two
/// ends of a closed line, and two lines at an end of each.
fn simple_lines(lines: &[&LineString]) -> bool {
    let closed = |line: &LineString| line.0.len() > 1 && line.0.first() == line.0.last();
    let end = |line: &LineString, c: Coord| {
        !closed(line) && (line.0.first() == Some(&c) || line.0.last() == Some(&c))
    };
    let segments: Vec<(usize, Line)> = (lines.iter().enumerate())
        .flat_map(|(l, line)| line.lines().map(move |segment| (l, segment)))
        .filter(|(_, segment)| segment.start != segment.end)
        .collect();
    let first = |n: usize| n == 0 || segments[n - 1].0 != segments[n].0;
    let last = |n: usize| n + 1 == segments.len() || segments[n + 1].0 != segments[n].0;
    // The segments in the order of their least x, so that the test of a segment ends at the
    // first segment that starts after it.
    let low = |n: usize| segments[n].1.start.x.min(segments[n].1.end.x);
    let high = |n: usize| segments[n].1.start.x.max(segments[n].1.end.x);
    let mut order: Vec<usize> = (0..segments.len()).collect();
    order.sort_by(|a, b| low(*a).total_cmp(&low(*b)));
    for (at, i) in order.iter().enumerate() {
        for j in &order[at + 1..] {
            if low(*j) > high(*i) {
                break;
            }
            let (n, m) = (*i.min(j), *i.max(j));
            let ((la, a), (lb, b)) = (&segments[n], &segments[m]);
            if apart(a, b) {
                continue;
            }
            let at = match line_intersection(*a, *b) {
                None => continue,
                Some(LineIntersection::Collinear { .. }) => return false,
                Some(LineIntersection::SinglePoint {
                    is_proper: true, ..
                }) => return false,
                Some(LineIntersection::SinglePoint { intersection, .. }) => intersection,
            };
            let allowed = if la != lb {
                end(lines[*la], at) && end(lines[*lb], at)
            } else if m == n + 1 {
                at == a.end
            } else {
                closed(lines[*la]) && first(n) && last(m) && at == a.start
            };
            if !allowed {
                return false;
            }
        }
    }
    true
}

fn simple(geometry: &Geometry) -> bool {
    match geometry {
        Geometry::LineString(line) => simple_lines(&[line]),
        Geometry::MultiLineString(lines) => simple_lines(&lines.0.iter().collect::<Vec<_>>()),
        Geometry::Polygon(polygon) => std::iter::once(polygon.exterior())
            .chain(polygon.interiors())
            .all(|ring| simple_lines(&[ring])),
        Geometry::MultiPolygon(polygons) => {
            (polygons.0.iter()).all(|polygon| simple(&Geometry::Polygon(polygon.clone())))
        }
        Geometry::MultiPoint(points) => {
            let mut places: Vec<(u64, u64)> = (points.0.iter())
                .map(|p| ((p.x() + 0.0).to_bits(), (p.y() + 0.0).to_bits()))
                .collect();
            places.sort_unstable();
            places.windows(2).all(|pair| pair[0] != pair[1])
        }
        Geometry::GeometryCollection(parts) => parts.0.iter().all(simple),
        _ => true,
    }
}

pub(super) fn st_issimple(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |geometry| Ok(simple(&geometry)))
}

/// Whether a line is closed and simple.
pub(super) fn st_isring(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |geometry| match &geometry {
        _ if geometry.coords_count() == 0 => Ok(false),
        Geometry::LineString(line) => {
            Ok(line.0.len() > 1 && line.0.first() == line.0.last() && simple(&geometry))
        }
        _ => value_err!("ST_IsRing takes a line"),
    })
}

/// The point at a fraction of the length in x and y of a line, with the Z and M between those
/// of the points of its segment.
pub(super) fn st_lineinterpolatepoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let dims = shape.dims();
        let Some(fraction) = number(&arrays[1], i) else {
            return Ok(None);
        };
        let (LINE, Body::Coords(numbers)) = (shape.kind, &shape.body) else {
            return value_err!("ST_LineInterpolatePoint takes a line");
        };
        if !(0.0..=1.0).contains(&fraction) {
            return value_err!("ST_LineInterpolatePoint takes a fraction from 0 to 1");
        }
        let points: Vec<&[f64]> = numbers.chunks(dims).collect();
        if !points.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
            return non_finite();
        }
        let length = |pair: &[&[f64]]| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
        let mut left = fraction * points.windows(2).map(length).sum::<f64>();
        let mut found = points.first().map(|point| point.to_vec());
        // The ends of the line are exact, and the first end comes before a segment without
        // length.
        let between = if fraction == 0.0 {
            &[][..]
        } else {
            &points[..]
        };
        if fraction == 1.0 {
            found = points.last().map(|point| point.to_vec());
        }
        for pair in between.windows(2) {
            if fraction == 1.0 {
                break;
            }
            let piece = length(pair);
            if left <= piece && piece > 0.0 {
                let part = left / piece;
                found = Some(
                    (0..dims)
                        .map(|n| pair[0][n] + (pair[1][n] - pair[0][n]) * part)
                        .collect(),
                );
                break;
            }
            left -= piece;
            found = Some(pair[1].to_vec());
        }
        Ok(Some(Shape {
            kind: POINT,
            body: Body::Coords(found.unwrap_or_default()),
            ..shape
        }))
    })
}

/// The fraction of the length of a line at its point that is nearest to a point.
pub(super) fn st_linelocatepoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let row = |i| {
        let (Some(line), Some(point)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            return Ok(None);
        };
        let Geometry::LineString(line) = value(line)? else {
            return value_err!("ST_LineLocatePoint takes a line");
        };
        let (x, y) = point_xy(point, "ST_LineLocatePoint")?;
        if x.is_nan() && y.is_nan() {
            return Ok(None);
        }
        if !(x.is_finite() && y.is_finite()) {
            return non_finite();
        }
        let point = geo_types::Point::new(x, y);
        let total: f64 = line
            .lines()
            .map(|s| Euclidean.distance(s.start, s.end))
            .sum();
        let (mut best, mut before, mut at) = (f64::INFINITY, 0.0, 0.0);
        for segment in line.lines() {
            let nearest = match segment.closest_point(&point) {
                Closest::Intersection(c) | Closest::SinglePoint(c) => c,
                Closest::Indeterminate => segment.start_point(),
            };
            let distance = Euclidean.distance(nearest, point);
            if distance < best {
                best = distance;
                at = before + Euclidean.distance(segment.start_point(), nearest);
            }
            before += Euclidean.distance(segment.start, segment.end);
        }
        let found = total > 0.0 && best.is_finite();
        Ok(Some(if found {
            (at / total).clamp(0.0, 1.0)
        } else {
            0.0
        }))
    };
    let values = (0..rows).map(row).collect::<Result<Vec<_>>>()?;
    Ok(Arc::new(Float64Array::from(values)))
}
