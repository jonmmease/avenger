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
    kernel::{bytes, finite, non_finite, flag, number, point_xy, unknown, value},
    shape::{shapes, Body, Shape},
    wkb::{self, LINE, MULTIPOINT, POINT},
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

/// The points of a line with the length in x and y of the line before each of them.
struct Along<'a> {
    points: Vec<&'a [f64]>,
    before: Vec<f64>,
}

impl<'a> Along<'a> {
    fn of(numbers: &'a [f64], dims: usize) -> Result<Self> {
        let points: Vec<&[f64]> = numbers.chunks(dims).collect();
        let mut before = Vec::with_capacity(points.len());
        let mut length = 0.0;
        for (i, point) in points.iter().enumerate() {
            if let Some(last) = i.checked_sub(1).map(|i| points[i]) {
                length += (point[0] - last[0]).hypot(point[1] - last[1]);
            }
            before.push(length);
        }
        if points
            .iter()
            .any(|p| !(p[0].is_finite() && p[1].is_finite()))
        {
            return non_finite();
        }
        if !length.is_finite() {
            return value_err!("the length of the line is infinite");
        }
        Ok(Self { points, before })
    }

    /// The point at a fraction of the length, with the Z and M between those of the points of
    /// its segment, and the count of the points of the line up to it. A line without points
    /// gives none.
    fn at(&self, fraction: f64) -> Option<(Vec<f64>, usize)> {
        let n = self.points.len();
        let total = *self.before.last()?;
        // The ends of the line are exact, and the first end comes before a segment without
        // length.
        if fraction == 0.0 {
            return Some((self.points[0].to_vec(), 1));
        }
        if fraction == 1.0 || total == 0.0 {
            return Some((self.points[n - 1].to_vec(), n));
        }
        let target = fraction * total;
        // The first segment with a length that reaches the place.
        let mut i = self.before[1..].partition_point(|length| *length < target);
        while i + 2 < n && self.before[i + 1] == self.before[i] {
            i += 1;
        }
        let (from, to) = (self.points[i], self.points[i + 1]);
        let part = (target - self.before[i]) / (to[0] - from[0]).hypot(to[1] - from[1]);
        if part >= 1.0 {
            return Some((to.to_vec(), i + 2));
        }
        let point = from.iter().zip(to).map(|(a, b)| a + (b - a) * part);
        Some((point.collect(), i + 1))
    }
}

/// The numbers of the line of a function, with the error of the function for another geometry.
fn line_of<'a>(shape: &'a Shape, function: &str) -> Result<&'a [f64]> {
    match (shape.kind, &shape.body) {
        (LINE, Body::Coords(numbers)) => Ok(numbers),
        _ => value_err!("{function} takes a line"),
    }
}

/// The point at a fraction of the length in x and y of a line, with the Z and M between those
/// of the points of its segment.
pub(super) fn st_lineinterpolatepoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let Some(fraction) = number(&arrays[1], i) else {
            return Ok(None);
        };
        let numbers = line_of(&shape, "ST_LineInterpolatePoint")?;
        if !(0.0..=1.0).contains(&fraction) {
            return value_err!("ST_LineInterpolatePoint takes a fraction from 0 to 1");
        }
        let found = Along::of(numbers, shape.dims())?.at(fraction);
        Ok(Some(Shape {
            kind: POINT,
            body: Body::Coords(found.map(|found| found.0).unwrap_or_default()),
            ..shape
        }))
    })
}

/// The part of a line between two fractions of its length in x and y: the points that
/// `ST_LineInterpolatePoint` gives for the fractions, and the points of the line between them.
pub(super) fn st_linesubstring(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let (Some(start), Some(end)) = (number(&arrays[1], i), number(&arrays[2], i)) else {
            return Ok(None);
        };
        let numbers = line_of(&shape, "ST_LineSubstring")?;
        if !((0.0..=1.0).contains(&start) && (0.0..=1.0).contains(&end)) {
            return value_err!("ST_LineSubstring takes fractions from 0 to 1");
        }
        if start > end {
            return value_err!("ST_LineSubstring takes a start that is not after the end");
        }
        let dims = shape.dims();
        let along = Along::of(numbers, dims)?;
        let (Some((first, after)), Some((last, up_to))) = (along.at(start), along.at(end)) else {
            return Ok(None);
        };
        let mut out = first;
        if start < end {
            let between = along.points.get(after..up_to).unwrap_or_default();
            for point in between.iter().copied().chain([&last[..]]) {
                if out[out.len() - dims..] != *point {
                    out.extend_from_slice(point);
                }
            }
        }
        let kind = if out.len() == dims { POINT } else { LINE };
        let body = Body::Coords(out);
        Ok(Some(Shape {
            kind,
            body,
            ..shape
        }))
    })
}

/// The most points that `ST_LineInterpolatePoints` gives.
const MOST_POINTS: f64 = (1 << 20) as f64;

/// The points at the multiples of a fraction of the length in x and y of a line, or the one
/// point at the fraction.
pub(super) fn st_lineinterpolatepoints(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let repeat = match arrays.get(2) {
            Some(repeat) => flag(repeat, i),
            None => Some(true),
        };
        let (Some(fraction), Some(repeat)) = (number(&arrays[1], i), repeat) else {
            return Ok(None);
        };
        let numbers = line_of(&shape, "ST_LineInterpolatePoints")?;
        if !(0.0..=1.0).contains(&fraction) {
            return value_err!("ST_LineInterpolatePoints takes a fraction from 0 to 1");
        }
        let count = match repeat && fraction > 0.0 {
            true => (1.0 / fraction).floor(),
            false => 1.0,
        };
        if count > MOST_POINTS {
            return value_err!("ST_LineInterpolatePoints gives no more than {MOST_POINTS} points");
        }
        let along = Along::of(numbers, shape.dims())?;
        let point = |k: usize| Shape {
            kind: POINT,
            z: shape.z,
            m: shape.m,
            body: Body::Coords(match along.at((k as f64 * fraction).min(1.0)) {
                Some((point, _)) => point,
                None => Vec::new(),
            }),
        };
        if count == 1.0 || numbers.is_empty() {
            return Ok(Some(point(1)));
        }
        let points = (1..=count as usize).map(point).collect();
        Ok(Some(Shape {
            kind: MULTIPOINT,
            z: shape.z,
            m: shape.m,
            body: Body::Parts(points),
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
