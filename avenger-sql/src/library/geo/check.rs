//! The functions of the validity of a geometry and of the places along a line.

use std::sync::Arc;

use datafusion::{
    arrow::array::{ArrayRef, BooleanArray, Float64Array},
    common::Result,
};
use geo::{
    line_intersection::line_intersection, Closest, ClosestPoint, Distance, Euclidean,
    LineIntersection, Validation,
};
use geo_types::{Coord, Geometry, Line, LineString};

use super::{
    kernel::{bytes, number, point_xy, value},
    shape::{shapes, Body, Shape},
    wkb::{LINE, POINT},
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

pub(super) fn st_isvalid(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |geometry| Ok(geometry.is_valid()))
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
    for (n, (la, a)) in segments.iter().enumerate() {
        for (m, (lb, b)) in segments.iter().enumerate().skip(n + 1) {
            // The boxes of most pairs are apart.
            if a.start.x.max(a.end.x) < b.start.x.min(b.end.x)
                || b.start.x.max(b.end.x) < a.start.x.min(a.end.x)
                || a.start.y.max(a.end.y) < b.start.y.min(b.end.y)
                || b.start.y.max(b.end.y) < a.start.y.min(a.end.y)
            {
                continue;
            }
            let at = match line_intersection(*a, *b) {
                None => continue,
                Some(LineIntersection::Collinear { .. }) => return false,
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
                .map(|p| (p.x().to_bits(), p.y().to_bits()))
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
        let (LINE, Body::Coords(numbers)) = (shape.kind, &shape.body) else {
            return value_err!("ST_LineInterpolatePoint takes a line");
        };
        let Some(fraction) = number(&arrays[1], i) else {
            return Ok(None);
        };
        if !(0.0..=1.0).contains(&fraction) {
            return value_err!("ST_LineInterpolatePoint takes a fraction from 0 to 1");
        }
        let points: Vec<&[f64]> = numbers.chunks(dims).collect();
        let length = |pair: &[&[f64]]| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
        let mut left = fraction * points.windows(2).map(length).sum::<f64>();
        let mut found = points.first().map(|point| point.to_vec());
        for pair in points.windows(2) {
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
        Ok((total > 0.0 && best.is_finite())
            .then(|| at / total)
            .or(Some(0.0)))
    };
    let values = (0..rows).map(row).collect::<Result<Vec<_>>>()?;
    Ok(Arc::new(Float64Array::from(values)))
}
