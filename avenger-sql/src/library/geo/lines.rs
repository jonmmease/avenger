//! The functions that simplify lines and rings while preserving Z and M.

use datafusion::{arrow::array::ArrayRef, common::Result};
use geo::SimplifyIdx;
use geo_types::{Coord, LineString};

use super::{
    kernel::{non_finite, number},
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
