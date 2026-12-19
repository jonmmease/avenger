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
use geo_types::{Coord, Line, LineString, Polygon};

use super::{
    kernel::bytes,
    shape::{Body, Shape},
    wkb,
};
use crate::library::error::value_err;

/// What a search reads of a geometry.
#[derive(Default)]
struct Pieces {
    /// The segments of the lines and of the rings. A point is a segment of no length, and so
    /// is a line of one point.
    segments: Vec<[Coord; 2]>,
    polygons: Vec<Polygon>,
    /// One point of each point, line and polygon.
    firsts: Vec<Coord>,
}

impl Pieces {
    fn of(bytes: &[u8]) -> Result<Self> {
        let mut pieces = Self::default();
        pieces.read(&Shape::of(bytes)?)?;
        Ok(pieces)
    }

    fn read(&mut self, shape: &Shape) -> Result<()> {
        let dims = shape.dims();
        let coords = |numbers: &[f64]| -> Result<Vec<Coord>> {
            if numbers
                .chunks(dims)
                .any(|c| !(c[0].is_finite() && c[1].is_finite()))
            {
                return value_err!("the geometry has a coordinate that is NaN or infinite");
            }
            let coords = numbers.chunks(dims).map(|c| Coord { x: c[0], y: c[1] });
            Ok(coords.collect())
        };
        match &shape.body {
            Body::Coords(numbers) => {
                let line = coords(numbers)?;
                self.firsts.extend(line.first());
                self.line(&line);
            }
            Body::Rings(rings) => {
                let rings = rings.iter().map(|ring| coords(ring));
                let mut rings = rings.collect::<Result<Vec<_>>>()?.into_iter();
                let Some(outer) = rings.next().filter(|outer| !outer.is_empty()) else {
                    return Ok(());
                };
                self.firsts.push(outer[0]);
                self.ring(&outer);
                let holes: Vec<LineString> = rings.map(LineString).collect();
                holes.iter().for_each(|hole| self.ring(&hole.0));
                self.polygons.push(Polygon::new(LineString(outer), holes));
            }
            Body::Parts(parts) => parts.iter().try_for_each(|part| self.read(part))?,
        }
        Ok(())
    }

    /// A ring that does not end at its first point has a segment that closes it.
    fn ring(&mut self, ring: &[Coord]) {
        self.line(ring);
        if let ([first, ..], [.., last]) = (ring, ring) {
            if first != last {
                self.segments.push([*last, *first]);
            }
        }
    }

    fn line(&mut self, line: &[Coord]) {
        match line {
            [] => {}
            [point] => self.segments.push([*point, *point]),
            _ => (self.segments).extend(line.windows(2).map(|pair| [pair[0], pair[1]])),
        }
    }
}

/// The point of the segment that is nearest to `p`.
fn onto(p: Coord, [from, to]: [Coord; 2]) -> Coord {
    // Halves, and the direction of the segment as a vector of length one, so that very large
    // and very small numbers give numbers.
    let (along, to_p) = (to * 0.5 - from * 0.5, p * 0.5 - from * 0.5);
    let length = along.x.hypot(along.y);
    if length == 0.0 {
        return from;
    }
    let t = (to_p.x * (along.x / length) + to_p.y * (along.y / length)) / length;
    let along = to - from;
    match t {
        t if t <= 0.0 => from,
        t if t >= 1.0 => to,
        t => from + along * t,
    }
}

/// The least distance between two segments, with the point of each.
fn between(s: [Coord; 2], t: [Coord; 2]) -> (f64, Coord, Coord) {
    if s[0] != s[1] && t[0] != t[1] {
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
    let distance = |(a, b): (Coord, Coord)| (a.x * 0.5 - b.x * 0.5).hypot(a.y * 0.5 - b.y * 0.5);
    let mut best = (distance(pairs[0]), pairs[0].0, pairs[0].1);
    for pair in &pairs[1..] {
        if distance(*pair) < best.0 {
            best = (distance(*pair), pair.0, pair.1);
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
    for s in &a.segments {
        for t in &b.segments {
            let found = between(*s, *t);
            if best.is_none_or(|best| found.0 < best.0) {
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
