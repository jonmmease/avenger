//! The functions that simplify lines and rings while preserving Z and M, and join lines at
//! their ends.

use std::{cmp::Ordering, collections::HashMap};

use datafusion::{arrow::array::ArrayRef, common::Result};
use geo::SimplifyIdx;
use geo_types::{Coord, LineString};

use super::{
    kernel::{non_finite, number},
    shape::{shapes, Body, Shape},
    wkb::{COLLECTION, LINE, MULTILINE},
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
        // PostGIS takes out the points on the line between the points beside them for a
        // tolerance of 0, at which `geo` takes out none.
        let tolerance = tolerance.max(f64::MIN_POSITIVE);
        let finite = std::cell::Cell::new(true);
        let simplified = rewritten(shape, &|numbers, dims, path| {
            let points = xy(&numbers, dims);
            // The distances of `geo` compare the coordinates.
            if !points.iter().all(|c| c.x.is_finite() && c.y.is_finite()) {
                finite.set(false);
                return Some(numbers);
            }
            let keep = LineString(points).simplify_idx(tolerance);
            let out = kept(&numbers, dims, &keep);
            let stays = match (path, out.len() / dims) {
                // A line that goes down to two points at one place has no length.
                (Path::Line, 2) => out.len() == numbers.len() || out[..2] != out[dims..dims + 2],
                (Path::Line, _) => true,
                (_, points) => points >= 4,
            };
            stays.then_some(out)
        });
        if !finite.get() {
            return non_finite();
        }
        Ok(simplified)
    })
}

/// A point of a line to join: its x, its y, and its Z or 0.
type Place = [f64; 3];

fn order(a: &Place, b: &Place) -> Ordering {
    a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1]))
}

/// Adds the lines of a geometry, each with `0.0` for `-0.0`.
/// A line at one place is left out. `z` becomes whether the lines have a Z, and lines of which
/// only some have are an error.
fn gather(shape: &Shape, lines: &mut Vec<Vec<Place>>, z: &mut Option<bool>) -> Result<()> {
    match &shape.body {
        Body::Coords(numbers) if shape.kind == LINE && !numbers.is_empty() => {
            if z.replace(shape.z).is_some_and(|z| z != shape.z) {
                return value_err!("ST_LineMerge takes lines of the same dimensions");
            }
            let points = numbers.chunks_exact(shape.dims());
            let places = points.map(|p| [p[0] + 0.0, p[1] + 0.0, if shape.z { p[2] } else { 0.0 }]);
            let line: Vec<Place> = places.collect();
            if line.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                return non_finite();
            }
            if line.iter().any(|p| p[..2] != line[0][..2]) {
                lines.push(line);
            }
        }
        Body::Parts(parts) => parts.iter().try_for_each(|part| gather(part, lines, z))?,
        _ => {}
    }
    Ok(())
}

/// The lines joined at each place where exactly two of their ends meet.
///
/// A joined line has the direction of most of its parts. With as many parts each way, it starts
/// at its lower end, and a closed line has the direction of its first part. A closed line of
/// parts that meet nothing else starts at the lowest end of its parts. Of the points of a line
/// at one place, the line keeps the one nearer its lower end. The lines are in the order of
/// their points.
fn merged(lines: &[Vec<Place>]) -> Vec<Vec<Place>> {
    let key = |p: &Place| (p[0].to_bits(), p[1].to_bits());
    // The endpoint of a line: the line index, and whether the end is its last point.
    let end_place = |(line, last): (usize, bool)| -> Place {
        let line = &lines[line];
        if last {
            line[line.len() - 1]
        } else {
            line[0]
        }
    };
    let at = |end: (usize, bool)| key(&end_place(end));
    let mut ends: HashMap<(u64, u64), Vec<(usize, bool)>> = HashMap::new();
    for end in (0..lines.len()).flat_map(|line| [(line, false), (line, true)]) {
        ends.entry(at(end)).or_default().push(end);
    }
    let mut used = vec![false; lines.len()];
    // The parts of the chain that starts at an end of a line, each with whether it goes
    // against its direction.
    let chain = |mut end: (usize, bool), used: &mut Vec<bool>| {
        let mut parts = Vec::new();
        loop {
            used[end.0] = true;
            parts.push(end);
            let leaves = (end.0, !end.1);
            let next = match &ends[&at(leaves)][..] {
                [a, b] => *(if *a == leaves { b } else { a }),
                _ => break,
            };
            if used[next.0] {
                break;
            }
            end = next;
        }
        parts
    };
    let mut out = Vec::new();
    // First the chains from a place where one end or more than two ends meet, then the closed
    // chains that are left.
    for open in [true, false] {
        for end in (0..lines.len()).flat_map(|line| [(line, false), (line, true)]) {
            if used[end.0] || (open && ends[&at(end)].len() == 2) {
                continue;
            }
            let mut parts = chain(end, &mut used);
            let against = parts.iter().filter(|part| part.1).count();
            let first = end_place(parts[0]);
            let last = end_place((parts[parts.len() - 1].0, !parts[parts.len() - 1].1));
            let turn = match (2 * against).cmp(&parts.len()) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal if key(&first) == key(&last) => parts
                    .iter()
                    .min_by_key(|part| part.0)
                    .is_some_and(|part| part.1),
                Ordering::Equal => order(&last, &first).is_lt(),
            };
            if turn {
                parts.reverse();
                parts.iter_mut().for_each(|part| part.1 = !part.1);
            }
            if !open {
                let lowest = (0..parts.len())
                    .min_by(|a, b| order(&end_place(parts[*a]), &end_place(parts[*b])));
                parts.rotate_left(lowest.unwrap_or(0));
            }
            let mut line: Vec<Place> = Vec::new();
            for (part, against) in parts {
                let points = &lines[part];
                match against {
                    true => line.extend(points.iter().rev()),
                    false => line.extend(points.iter()),
                }
            }
            // Of the points at one place, the line keeps the one nearer its lower end.
            let back = order(&line[0], &line[line.len() - 1]).is_gt();
            if back {
                line.reverse();
            }
            line.dedup_by(|b, a| a[..2] == b[..2]);
            if back {
                line.reverse();
            }
            out.push(line);
        }
    }
    out.sort_by(|a, b| {
        let places = a.iter().zip(b).map(|(a, b)| order(a, b));
        places
            .fold(Ordering::Equal, Ordering::then)
            .then(a.len().cmp(&b.len()))
    });
    out
}

/// The lines of a geometry, joined at each place where exactly two of their ends meet. The
/// result has the Z of the lines and no M.
pub(super) fn st_linemerge(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, shape| {
        if shape.is_empty() {
            return Ok(Some(shape));
        }
        let (mut lines, mut z) = (Vec::new(), None);
        gather(&shape, &mut lines, &mut z)?;
        let z = z == Some(true);
        let line = |line: Vec<Place>| {
            let numbers = line.iter().flat_map(|p| &p[..if z { 3 } else { 2 }]);
            Shape {
                kind: LINE,
                z,
                m: false,
                body: Body::Coords(numbers.copied().collect()),
            }
        };
        let mut lines: Vec<Shape> = merged(&lines).into_iter().map(line).collect();
        Ok(Some(match lines.len() {
            0 => Shape::empty(COLLECTION, false, false),
            1 => lines.remove(0),
            _ => Shape {
                kind: MULTILINE,
                z,
                m: false,
                body: Body::Parts(lines),
            },
        }))
    })
}
