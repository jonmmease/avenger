//! The functions that give a geometry with other points: points in another order, added,
//! removed or moved to a grid, with other numbers, or the parts of one kind.

use std::collections::HashSet;

use datafusion::{arrow::array::ArrayRef, common::Result};

use super::{
    kernel::{bytes, integer, non_finite, number},
    shape::{shapes, Body, Shape},
    wkb::{LINE, MULTIPOINT, POINT, POLYGON},
};
use crate::library::error::value_err;

/// Puts the coordinates of a sequence in the opposite order.
fn reverse(numbers: &mut Vec<f64>, dims: usize) {
    *numbers = (numbers.chunks(dims).rev().flatten().copied()).collect();
}

pub(super) fn st_reverse(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, mut shape| {
        shape.sequences_mut(&mut |numbers, _, dims| reverse(numbers, dims));
        Ok(Some(shape))
    })
}

pub(super) fn st_flipcoordinates(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, mut shape| {
        shape.sequences_mut(&mut |numbers, _, dims| {
            numbers.chunks_mut(dims).for_each(|c| c.swap(0, 1));
        });
        Ok(Some(shape))
    })
}

pub(super) fn st_force2d(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, shape| {
        Ok(Some(shape.with_form(false, false)))
    })
}

pub(super) fn st_force3d(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, shape| {
        Ok(Some(shape.with_form(true, false)))
    })
}

/// The numbers of a line, which another geometry is not.
fn line<'a>(shape: &'a mut Shape, function: &str) -> Result<&'a mut Vec<f64>> {
    match (shape.kind, &mut shape.body) {
        (LINE, Body::Coords(numbers)) => Ok(numbers),
        _ => value_err!("{function} takes a line"),
    }
}

/// The numbers of the point of argument `n` of row `i` as a coordinate of a line with `z` and
/// `m`: the point's Z and M, or 0 for one that it lacks. `None` for `NULL`.
fn coordinate(
    arrays: &[ArrayRef],
    n: usize,
    i: usize,
    (z, m): (bool, bool),
    function: &str,
) -> Result<Option<Vec<f64>>> {
    let Some(bytes) = bytes(&arrays[n], i) else {
        return Ok(None);
    };
    let point = Shape::of(bytes)?;
    let numbers = match (point.kind, &point.body) {
        (POINT, Body::Coords(numbers)) if !numbers.is_empty() => numbers,
        _ => return value_err!("{function} takes a point that is not empty"),
    };
    let mut coordinate = numbers[..2].to_vec();
    for (wanted, has, at) in [(z, point.z, 2), (m, point.m, 2 + usize::from(point.z))] {
        if wanted {
            coordinate.push(if has { numbers[at] } else { 0.0 });
        }
    }
    Ok(Some(coordinate))
}

/// The line with a point added before the point at a place from 0, or after its last point
/// for no place or the place -1.
pub(super) fn st_addpoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, mut shape| {
        let (dims, form) = (shape.dims(), (shape.z, shape.m));
        let place = match arrays.get(2) {
            Some(place) => integer(place, i),
            None => Some(-1),
        };
        // A `NULL` argument gives `NULL` before another argument can be an error.
        let (Some(place), true) = (place, bytes(&arrays[1], i).is_some()) else {
            return Ok(None);
        };
        let numbers = line(&mut shape, "ST_AddPoint")?;
        let Some(point) = coordinate(arrays, 1, i, form, "ST_AddPoint")? else {
            return Ok(None);
        };
        let count = numbers.len() / dims;
        let at = match usize::try_from(place) {
            Ok(place) if place <= count => place,
            Err(_) if place == -1 => count,
            _ => return value_err!("ST_AddPoint takes a place from 0 to {count}, or -1"),
        };
        numbers.splice(at * dims..at * dims, point);
        Ok(Some(shape))
    })
}

/// The line without the point at a place from 0.
pub(super) fn st_removepoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, mut shape| {
        let dims = shape.dims();
        let Some(place) = integer(&arrays[1], i) else {
            return Ok(None);
        };
        let numbers = line(&mut shape, "ST_RemovePoint")?;
        let count = numbers.len() / dims;
        if count < 3 {
            return value_err!("ST_RemovePoint takes a line of three points or more");
        }
        let Some(at) = usize::try_from(place).ok().filter(|at| *at < count) else {
            return value_err!("ST_RemovePoint takes a place from 0 to {}", count - 1);
        };
        numbers.drain(at * dims..(at + 1) * dims);
        Ok(Some(shape))
    })
}

/// The line with another point at a place from 0, or from the end for a negative place.
pub(super) fn st_setpoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, mut shape| {
        let (dims, form) = (shape.dims(), (shape.z, shape.m));
        let (Some(place), true) = (integer(&arrays[1], i), bytes(&arrays[2], i).is_some()) else {
            return Ok(None);
        };
        let numbers = line(&mut shape, "ST_SetPoint")?;
        let Some(point) = coordinate(arrays, 2, i, form, "ST_SetPoint")? else {
            return Ok(None);
        };
        let count = (numbers.len() / dims) as i64;
        let from_start = if place < 0 { place + count } else { place };
        if !(0..count).contains(&from_start) {
            return value_err!("ST_SetPoint takes a place from {} to {}", -count, count - 1);
        }
        let at = from_start as usize * dims;
        numbers.splice(at..at + dims, point);
        Ok(Some(shape))
    })
}

/// Moves each x and each y to the nearest multiple of a size, where the size is more than 0.
/// A line and a ring keep one of their points that follow each other at one place. A line of
/// one point, a ring of fewer than four, and a part without points are left out.
fn snap(shape: &mut Shape, sizes: (f64, f64)) {
    let dims = shape.dims();
    let grid = |numbers: &mut Vec<f64>, merge: bool| {
        let mut out: Vec<f64> = Vec::with_capacity(numbers.len());
        for c in numbers.chunks_mut(dims) {
            for (n, size) in [sizes.0, sizes.1].into_iter().enumerate() {
                if size > 0.0 {
                    c[n] = (c[n] / size).round_ties_even() * size;
                }
            }
            if !merge || out.len() < dims || out[out.len() - dims..] != *c {
                out.extend_from_slice(c);
            }
        }
        *numbers = out;
    };
    match &mut shape.body {
        Body::Coords(numbers) if shape.kind == POINT => grid(numbers, false),
        Body::Coords(numbers) => {
            grid(numbers, true);
            if numbers.len() < 2 * dims {
                numbers.clear();
            }
        }
        Body::Rings(rings) => {
            rings.iter_mut().for_each(|ring| grid(ring, true));
            if rings.first().is_some_and(|ring| ring.len() < 4 * dims) {
                rings.clear();
            }
            rings.retain(|ring| ring.len() >= 4 * dims);
        }
        Body::Parts(parts) => {
            parts.iter_mut().for_each(|part| snap(part, sizes));
            parts.retain(|part| !part.is_empty());
        }
    }
}

pub(super) fn st_snaptogrid(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, mut shape| {
        let x = number(&arrays[1], i);
        let y = arrays.get(2).map_or(x, |y| number(y, i));
        let (Some(x), Some(y)) = (x, y) else {
            return Ok(None);
        };
        if !(x >= 0.0 && x.is_finite() && y >= 0.0 && y.is_finite()) {
            return value_err!("ST_SnapToGrid takes grid sizes that are finite and not negative");
        }
        // As in PostGIS, a geometry stays as it is where the two sizes are 0 or it has no points.
        if (x > 0.0 || y > 0.0) && !shape.is_empty() {
            snap(&mut shape, (x, y));
        }
        Ok(Some(shape))
    })
}

/// Appends to `found` the geometries of `kind` in a collection, without those that are empty.
fn extract(shape: Shape, kind: u32, found: &mut Vec<Shape>) {
    if shape.kind == kind && !shape.is_empty() {
        found.push(shape);
    } else if let Body::Parts(parts) = shape.body {
        (parts.into_iter()).for_each(|part| extract(part, kind, found));
    }
}

/// The parts of a geometry that are points, lines or polygons, for the kinds 1, 2 and 3: a
/// multi geometry of the parts of a collection, and a geometry of that kind as it is. Another
/// geometry gives the empty geometry of the kind, or the empty multi geometry for a multi
/// geometry.
pub(super) fn st_collectionextract(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, shape| {
        let Some(kind) = integer(&arrays[1], i) else {
            return Ok(None);
        };
        let Some(kind) = u32::try_from(kind).ok().filter(|k| (1..=3).contains(k)) else {
            return value_err!("ST_CollectionExtract takes the kind 1, 2 or 3");
        };
        let (z, m) = (shape.z, shape.m);
        Ok(Some(match shape.kind {
            7 => {
                let mut found = Vec::new();
                extract(shape, kind, &mut found);
                // The parts of a collection can differ in their Z and M: the result has those
                // of any part, and the collection's own without parts.
                let any = |f: fn(&Shape) -> bool, own: bool| match found.is_empty() {
                    true => own,
                    false => found.iter().any(f),
                };
                let (z, m) = (any(|part| part.z, z), any(|part| part.m, m));
                let parts = found.into_iter().map(|part| part.with_form(z, m));
                Shape {
                    kind: kind + 3,
                    z,
                    m,
                    body: Body::Parts(parts.collect()),
                }
            }
            own if own == kind || own == kind + 3 => shape,
            own if own >= MULTIPOINT => Shape::empty(kind + 3, z, m),
            _ => Shape::empty(kind, z, m),
        }))
    })
}

/// Turns the rings of the polygons of a geometry: when `cw` is true, outer rings clockwise and
/// holes counter-clockwise; when `cw` is false, outer rings counter-clockwise and holes
/// clockwise. Non-polygon geometries stay as they are.
fn orient(shape: &mut Shape, cw: bool) {
    let dims = shape.dims();
    match &mut shape.body {
        Body::Rings(rings) => {
            for (n, ring) in rings.iter_mut().enumerate() {
                let points: Vec<&[f64]> = ring.chunks(dims).collect();
                // The sum is from the first point, so that large coordinates keep its sign.
                let (x0, y0) = points.first().map_or((0.0, 0.0), |p| (p[0], p[1]));
                let twice: f64 = (points.windows(2))
                    .map(|pair| {
                        (pair[0][0] - x0) * (pair[1][1] - y0)
                            - (pair[1][0] - x0) * (pair[0][1] - y0)
                    })
                    .sum();
                let flip = if cw {
                    (twice > 0.0) == (n == 0)
                } else {
                    (twice < 0.0) == (n == 0)
                };
                if flip {
                    reverse(ring, dims);
                }
            }
        }
        Body::Parts(parts) => parts.iter_mut().for_each(|part| orient(part, cw)),
        Body::Coords(_) => {}
    }
}

pub(super) fn st_forcepolygoncw(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, mut shape| {
        orient(&mut shape, true);
        Ok(Some(shape))
    })
}

pub(super) fn st_forcepolygonccw(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, mut shape| {
        orient(&mut shape, false);
        Ok(Some(shape))
    })
}

/// Removes the points of a geometry that repeat: a point of a line or of a ring with all the
/// numbers of the point before it, while the line keeps two points and the ring four, and a
/// point of a multipoint that is the same as an earlier one. Empty members of multi-geometries
/// and collections are removed.
fn distinct(shape: &mut Shape) {
    if shape.kind == MULTIPOINT {
        if let Body::Parts(parts) = &mut shape.body {
            let mut seen: HashSet<[u64; 4]> = HashSet::with_capacity(parts.len());
            let mut kept: Vec<Shape> = Vec::with_capacity(parts.len());
            for part in parts.drain(..) {
                if part.is_empty() {
                    continue;
                }
                let Body::Coords(ref numbers) = part.body else {
                    continue;
                };
                if numbers.iter().any(|n| n.is_nan()) {
                    kept.push(part);
                    continue;
                }
                let mut key = [0u64; 4];
                for (slot, &n) in key.iter_mut().zip(numbers) {
                    *slot = (n + 0.0).to_bits();
                }
                if seen.insert(key) {
                    kept.push(part);
                }
            }
            *parts = kept;
        }
        return;
    }
    if let Body::Parts(parts) = &mut shape.body {
        parts.iter_mut().for_each(distinct);
        parts.retain(|part| !part.is_empty());
        return;
    }
    shape.sequences_mut(&mut |numbers, kind, dims| {
        let (count, least) = (numbers.len() / dims, if kind == POLYGON { 4 } else { 2 });
        if kind == POINT || count <= least {
            return;
        }
        let mut out = numbers[..dims].to_vec();
        for (i, c) in numbers.chunks(dims).enumerate().skip(1) {
            let spare = count + out.len() / dims > least + i;
            if !(spare && out[out.len() - dims..] == *c) {
                out.extend_from_slice(c);
            }
        }
        *numbers = out;
    });
}

pub(super) fn st_removerepeatedpoints(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, mut shape| {
        distinct(&mut shape);
        Ok(Some(shape))
    })
}

/// The most points that `ST_Segmentize` adds to a geometry.
const MOST_POINTS: usize = 1 << 20;

/// The geometry with points added to its lines and its rings, so that no segment is longer in
/// x and y than a length. The points divide a segment in equal parts, in each of its numbers.
pub(super) fn st_segmentize(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |i, mut shape| {
        let Some(longest) = number(&arrays[1], i) else {
            return Ok(None);
        };
        if longest.is_nan() || longest <= 0.0 {
            return value_err!("ST_Segmentize takes a length that is more than 0");
        }
        // The points that the result can still take, and whether any x/y coordinate was non-finite.
        let mut spare = Some(MOST_POINTS);
        let mut has_non_finite = false;
        shape.sequences_mut(&mut |numbers, kind, dims| {
            if kind == POINT || numbers.is_empty() || spare.is_none() || has_non_finite {
                return;
            }
            if numbers
                .chunks(dims)
                .any(|c| !(c[0].is_finite() && c[1].is_finite()))
            {
                has_non_finite = true;
                return;
            }
            let mut out = numbers[..dims].to_vec();
            for pair in numbers.windows(2 * dims).step_by(dims) {
                let (a, b) = pair.split_at(dims);
                let pieces = ((b[0] - a[0]).hypot(b[1] - a[1]) / longest).ceil().max(1.0);
                spare = spare
                    .and_then(|spare| (pieces <= spare as f64).then(|| spare - pieces as usize));
                if spare.is_none() {
                    return;
                }
                for piece in 1..pieces as u64 {
                    let part = |n: usize| a[n] + (b[n] - a[n]) * piece as f64 / pieces;
                    out.extend((0..dims).map(part));
                }
                out.extend_from_slice(b);
            }
            *numbers = out;
        });
        if has_non_finite {
            return non_finite();
        }
        if spare.is_none() {
            return value_err!("ST_Segmentize gives no more than {MOST_POINTS} points");
        }
        Ok(Some(shape))
    })
}
