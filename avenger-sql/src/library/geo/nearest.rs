//! The nearest points of two geometries.

use std::sync::Arc;

use datafusion::{
    arrow::array::{ArrayRef, BinaryViewBuilder},
    common::Result,
};
use geo::{
    line_intersection::{line_intersection, LineIntersection},
    Intersects,
};
use geo_types::{Coord, Geometry, Line, Polygon};

use super::{
    kernel::{bytes, value},
    wkb,
};

/// A segment together with its bounding box `[min_x, min_y, max_x, max_y]`.
type Segment = ([Coord; 2], [f64; 4]);

fn segment(a: Coord, b: Coord) -> Segment {
    (
        [a, b],
        [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)],
    )
}

/// What a search reads of a geometry.
#[derive(Default)]
struct Pieces {
    /// The segments of the lines and of the rings. A point is a segment of no length, and so
    /// is a line of one point.
    segments: Vec<Segment>,
    polygons: Vec<Polygon>,
    /// One point of each point, line and polygon.
    firsts: Vec<Coord>,
}

impl Pieces {
    fn of(bytes: &[u8]) -> Result<Self> {
        let mut pieces = Self::default();
        pieces.read(value(bytes)?);
        Ok(pieces)
    }

    fn read(&mut self, geometry: Geometry) {
        match geometry {
            Geometry::Point(point) => {
                self.firsts.push(point.0);
                self.segments.push(segment(point.0, point.0));
            }
            Geometry::LineString(line) => {
                self.firsts.extend(line.0.first());
                self.line(&line.0);
            }
            Geometry::Polygon(polygon) => {
                if polygon.exterior().0.is_empty() {
                    return;
                }
                self.firsts.push(polygon.exterior().0[0]);
                self.ring(&polygon.exterior().0);
                for hole in polygon.interiors() {
                    self.ring(&hole.0);
                }
                self.polygons.push(polygon);
            }
            Geometry::MultiPoint(points) => {
                for point in points.0 {
                    self.read(Geometry::Point(point));
                }
            }
            Geometry::MultiLineString(lines) => {
                for line in lines.0 {
                    self.read(Geometry::LineString(line));
                }
            }
            Geometry::MultiPolygon(polygons) => {
                for polygon in polygons.0 {
                    self.read(Geometry::Polygon(polygon));
                }
            }
            Geometry::GeometryCollection(parts) => {
                for part in parts.0 {
                    self.read(part);
                }
            }
            _ => {}
        }
    }

    /// A ring that does not end at its first point has a segment that closes it.
    fn ring(&mut self, ring: &[Coord]) {
        self.line(ring);
        if let ([first, ..], [.., last]) = (ring, ring) {
            if first != last {
                self.segments.push(segment(*last, *first));
            }
        }
    }

    fn line(&mut self, line: &[Coord]) {
        match line {
            [] => {}
            [point] => self.segments.push(segment(*point, *point)),
            _ => self
                .segments
                .extend(line.windows(2).map(|pair| segment(pair[0], pair[1]))),
        }
    }
}

/// The Euclidean distance between two coordinates, scaling down only when their difference
/// overflows `f64` so comparisons never turn into `NaN`.
fn distance(a: Coord, b: Coord) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// The point of the segment that is nearest to `p`.
fn onto(p: Coord, [from, to]: [Coord; 2]) -> Coord {
    let half = |c: Coord| Coord {
        x: c.x * 0.5,
        y: c.y * 0.5,
    };
    let (along, to_p) = (to - from, p - from);
    let length = along.x.hypot(along.y);
    let (along, to_p, length) = if length.is_finite() && to_p.x.is_finite() && to_p.y.is_finite() {
        (along, to_p, length)
    } else {
        let (a, b) = (half(to) - half(from), half(p) - half(from));
        (a, b, a.x.hypot(a.y))
    };
    if !(length > 0.0 && length.is_finite()) {
        return from;
    }
    // The direction of the segment as a vector of length one, so that no square of a large
    // length is infinite.
    let t = (to_p.x * (along.x / length) + to_p.y * (along.y / length)) / length;
    if t <= 0.0 || t.is_nan() {
        from
    } else if t >= 1.0 {
        to
    } else {
        let interp = |a: f64, b: f64| {
            let d = b - a;
            if d.is_finite() {
                a + d * t
            } else {
                a * (1.0 - t) + b * t
            }
        };
        Coord {
            x: interp(from.x, to.x),
            y: interp(from.y, to.y),
        }
    }
}

/// The least distance between two segments, with the point of each.
fn between(s: [Coord; 2], t: [Coord; 2], boxes_overlap: bool) -> (f64, Coord, Coord) {
    if boxes_overlap && s[0] != s[1] && t[0] != t[1] {
        let shared = match line_intersection(Line::new(s[0], s[1]), Line::new(t[0], t[1])) {
            Some(LineIntersection::SinglePoint { intersection, .. }) => Some(intersection),
            Some(LineIntersection::Collinear { intersection }) => Some(intersection.start),
            None => None,
        };
        if let Some(point) = shared {
            return (0.0, point, point);
        }
    }
    let pairs = [
        (s[0], onto(s[0], t)),
        (s[1], onto(s[1], t)),
        (onto(t[0], s), t[0]),
        (onto(t[1], s), t[1]),
    ];
    let mut best = (distance(pairs[0].0, pairs[0].1), pairs[0].0, pairs[0].1);
    for &(a, b) in &pairs[1..] {
        let d = distance(a, b);
        if !d.is_nan() && (best.0.is_nan() || d < best.0) {
            best = (d, a, b);
        }
    }
    best
}

/// The nearest points of two geometries, of the first and then of the second, or `None` when a
/// geometry has no points. Geometries that meet give one point that both have.
fn nearest(a: &Pieces, b: &Pieces) -> Option<(Coord, Coord)> {
    // A part that is inside a polygon and does not touch its rings has each of its points
    // inside.
    let inside = |points: &[Coord], polygons: &[Polygon]| {
        let within = |p: &&Coord| polygons.iter().any(|polygon| polygon.intersects(*p));
        points.iter().find(within).copied()
    };
    if let Some(point) = inside(&b.firsts, &a.polygons).or_else(|| inside(&a.firsts, &b.polygons)) {
        return Some((point, point));
    }
    let mut best: Option<(f64, Coord, Coord)> = None;
    for &(s, sb) in &a.segments {
        for &(t, tb) in &b.segments {
            let lower = wkb::apart(&sb, &tb);
            if best.is_some_and(|best| lower >= best.0) {
                continue;
            }
            let found = between(s, t, lower == 0.0);
            if !found.0.is_nan() && best.is_none_or(|best| found.0 < best.0) {
                best = Some(found);
            }
            if found.0 == 0.0 {
                return Some((found.1, found.2));
            }
        }
    }
    best.map(|(_, a, b)| (a, b))
}

/// What `write` gives of the nearest points of the two geometries of each row, or `NULL` where
/// a geometry is `NULL` or has no points.
fn nearest_of(
    arrays: &[ArrayRef],
    rows: usize,
    write: impl Fn(&mut Vec<u8>, Coord, Coord),
) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        match nearest(&Pieces::of(a)?, &Pieces::of(b)?) {
            Some((a, b)) => {
                result.clear();
                write(&mut result, a, b);
                out.append_value(&result);
            }
            None => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}

/// The line from the point of the first geometry that is nearest to the second, to the point
/// of the second that is nearest to the first.
pub(super) fn st_shortestline(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    nearest_of(arrays, rows, |out, a, b| {
        wkb::put_line(out, [(a.x, a.y), (b.x, b.y)].into_iter())
    })
}

/// The point of the first geometry that is nearest to the second.
pub(super) fn st_closestpoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    nearest_of(arrays, rows, |out, a, _| wkb::put_point(out, a.x, a.y))
}
