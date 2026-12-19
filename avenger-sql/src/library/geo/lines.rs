//! The functions that give a geometry with other points along its lines and its rings: fewer
//! points, by the distance from a line or by the area of a triangle, and cut corners. The points
//! keep their Z and their M.

use std::{cmp::Reverse, collections::BinaryHeap};

use datafusion::{arrow::array::ArrayRef, common::Result};
use geo::SimplifyIdx;
use geo_types::{Coord, LineString};

use super::{
    access::integer,
    kernel::number,
    shape::{shapes, Body, Shape},
    wkb::LINE,
};
use crate::library::error::value_err;

/// What a sequence of points is in its geometry.
#[derive(Clone, Copy, PartialEq)]
enum Path {
    Line,
    Outer,
    Hole,
}

/// The geometry with `path` of each of its lines and its rings. Where `path` gives none, the
/// result leaves out the line, the hole, or the polygon of the outer ring. The result is `None`
/// for a geometry with points of which nothing stays.
fn rewritten(
    shape: Shape,
    path: &impl Fn(Vec<f64>, usize, Path) -> Option<Vec<f64>>,
) -> Option<Shape> {
    if shape.is_empty() {
        return Some(shape);
    }
    let dims = shape.dims();
    let Shape { kind, z, m, body } = shape;
    let body = match body {
        Body::Coords(numbers) if kind == LINE => Body::Coords(path(numbers, dims, Path::Line)?),
        Body::Coords(numbers) => Body::Coords(numbers),
        Body::Rings(rings) => {
            let mut rings = rings.into_iter();
            let outer = path(rings.next()?, dims, Path::Outer)?;
            let holes = rings.filter_map(|ring| path(ring, dims, Path::Hole));
            Body::Rings(std::iter::once(outer).chain(holes).collect())
        }
        Body::Parts(parts) => {
            let parts = parts.into_iter().filter_map(|part| rewritten(part, path));
            let parts: Vec<Shape> = parts.collect();
            if parts.is_empty() {
                return None;
            }
            Body::Parts(parts)
        }
    };
    Some(Shape { kind, z, m, body })
}

fn xy(numbers: &[f64], dims: usize) -> Vec<Coord> {
    let points = numbers.chunks_exact(dims);
    points.map(|p| Coord { x: p[0], y: p[1] }).collect()
}

/// The points of `numbers` at the places of `keep`.
fn kept(numbers: &[f64], dims: usize, keep: &[usize]) -> Vec<f64> {
    let points = keep.iter().map(|i| &numbers[i * dims..(i + 1) * dims]);
    points.flatten().copied().collect()
}

/// The geometry without the points of its lines and its rings that are nearer than a distance
/// to the line between the points that stay.
pub(super) fn st_simplify(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let Some(tolerance) = number(&arrays[1], i) else {
            return Ok(None);
        };
        if tolerance.is_nan() || tolerance < 0.0 {
            return value_err!("ST_Simplify takes a tolerance of 0 or more");
        }
        Ok(rewritten(shape, &|numbers, dims, path| {
            let keep = LineString(xy(&numbers, dims)).simplify_idx(tolerance);
            let out = kept(&numbers, dims, &keep);
            let stays = match (path, out.len() / dims) {
                // A line that goes down to two points at one place has no length.
                (Path::Line, 2) => out.len() == numbers.len() || out[..2] != out[dims..dims + 2],
                (Path::Line, _) => true,
                (_, points) => points >= 4,
            };
            stays.then_some(out)
        }))
    })
}

/// The places of the points that stay when the point of the smallest triangle with the points
/// beside it goes, until the smallest triangle has the area `tolerance` or `least` points stay.
fn of_large_triangles(points: &[Coord], least: usize, tolerance: f64) -> Vec<usize> {
    let n = points.len();
    let area = |a: usize, b: usize, c: usize| {
        let (a, b, c) = (points[a], points[b], points[c]);
        ((b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y)).abs() / 2.0
    };
    let mut before: Vec<usize> = (0..n).map(|i| i.saturating_sub(1)).collect();
    let mut after: Vec<usize> = (1..=n).collect();
    // The area of the triangle of each point now, which the entries of the heap can be behind.
    let mut now = vec![f64::INFINITY; n];
    let mut gone = vec![false; n];
    let mut heap = BinaryHeap::new();
    for (i, now) in now.iter_mut().enumerate().take(n.saturating_sub(1)).skip(1) {
        *now = area(i - 1, i, i + 1);
        heap.push(Reverse((now.to_bits(), i)));
    }
    let mut count = n;
    while let Some(Reverse((bits, i))) = heap.pop() {
        if gone[i] || now[i].to_bits() != bits {
            continue;
        }
        // An area or a tolerance that is not a number ends the work.
        let small = now[i] < tolerance;
        if count <= least || !small {
            break;
        }
        gone[i] = true;
        count -= 1;
        let (left, right) = (before[i], after[i]);
        (after[left], before[right]) = (right, left);
        for j in [left, right] {
            if j > 0 && j + 1 < n {
                // A point beside a point that went has no smaller area than that point had.
                now[j] = area(before[j], j, after[j]).max(now[i]);
                heap.push(Reverse((now[j].to_bits(), j)));
            }
        }
    }
    let mut keep = Vec::with_capacity(count);
    let mut i = 0;
    while i < n {
        keep.push(i);
        i = after[i];
    }
    keep
}

/// The geometry without the points of its lines and its rings whose triangle with the points
/// beside them has less than an area.
pub(super) fn st_simplifyvw(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let Some(tolerance) = number(&arrays[1], i) else {
            return Ok(None);
        };
        Ok(rewritten(shape, &|numbers, dims, path| {
            let least = match path {
                Path::Line => 2,
                Path::Outer => 4,
                Path::Hole => 0,
            };
            let keep = of_large_triangles(&xy(&numbers, dims), least, tolerance);
            (path == Path::Line || keep.len() >= 4).then(|| kept(&numbers, dims, &keep))
        }))
    })
}

/// The points of a line or a ring with each corner cut: two points in its place, a quarter of
/// the way along each of its two segments. A line keeps its ends.
fn cut(numbers: &[f64], dims: usize, ring: bool) -> Vec<f64> {
    let points: Vec<&[f64]> = numbers.chunks_exact(dims).collect();
    let n = points.len();
    if n < 3 {
        return numbers.to_vec();
    }
    let at = |i: usize, part: f64| {
        let (from, to) = (points[i], points[i + 1]);
        (0..dims).map(move |d| from[d] + (to[d] - from[d]) * part)
    };
    let mut out = Vec::with_capacity(2 * numbers.len());
    if !ring {
        out.extend(points[0]);
    }
    for i in 0..n - 1 {
        if ring || i > 0 {
            out.extend(at(i, 0.25));
        }
        if ring || i + 2 < n {
            out.extend(at(i, 0.75));
        }
    }
    if ring {
        out.extend_from_within(..dims);
    } else {
        out.extend(points[n - 1]);
    }
    out
}

/// The geometry with the corners of its lines and its rings cut, once or a count of times.
pub(super) fn st_chaikinsmoothing(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let times = match arrays.get(1) {
            Some(times) => integer(times, i),
            None => Some(1),
        };
        let Some(times) = times else {
            return Ok(None);
        };
        if !(1..=5).contains(&times) {
            return value_err!("ST_ChaikinSmoothing takes a count of passes from 1 to 5");
        }
        Ok(rewritten(shape, &|mut numbers, dims, path| {
            for _ in 0..times {
                numbers = cut(&numbers, dims, path != Path::Line);
            }
            Some(numbers)
        }))
    })
}
