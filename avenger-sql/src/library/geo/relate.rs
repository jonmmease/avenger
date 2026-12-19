//! The functions that compare two geometries: the matrix of the dimensions of what their
//! insides, their boundaries and their outsides share, the tests that read the matrix, and
//! their distances.

use std::sync::Arc;

use datafusion::{
    arrow::array::{Array, ArrayRef, AsArray, BooleanBuilder, Float64Builder, StringViewBuilder},
    common::Result,
};
use geo::{
    coords_iter::CoordsIter, line_measures::FrechetDistance, relate::IntersectionMatrix, Distance,
    Euclidean, Relate,
};
use geo_types::{Geometry, Point};

use super::{
    kernel::{bytes, value},
    wkb,
};
use crate::library::error::value_err;

/// The value that `f` gives of the matrix of the two geometries of each row.
fn related<T>(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(usize, IntersectionMatrix) -> Result<Option<T>>,
) -> Result<Vec<Option<T>>> {
    let row = |i| {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            return Ok(None);
        };
        f(i, value(a)?.relate(&value(b)?))
    };
    (0..rows).map(row).collect()
}

/// The nine characters of a matrix: `F`, `0`, `1` or `2` for each pair of the inside, the
/// boundary and the outside of the first geometry and of the second.
fn text(matrix: &IntersectionMatrix) -> String {
    let debug = format!("{matrix:?}");
    debug
        .trim_start_matches("IntersectionMatrix(")
        .trim_end_matches(')')
        .to_string()
}

/// The matrix of two geometries, or whether the matrix matches a pattern.
pub(super) fn st_relate(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let Some(patterns) = arrays.get(2) else {
        let mut out = StringViewBuilder::with_capacity(rows);
        for matrix in related(arrays, rows, |_, matrix| Ok(Some(text(&matrix))))? {
            out.append_option(matrix);
        }
        return Ok(Arc::new(out.finish()));
    };
    let patterns = patterns.as_string_view();
    let mut out = BooleanBuilder::with_capacity(rows);
    for i in 0..rows {
        let pattern = if patterns.len() == 1 { 0 } else { i };
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        if patterns.is_null(pattern) {
            out.append_null();
            continue;
        }
        match value(a)?
            .relate(&value(b)?)
            .matches(patterns.value(pattern))
        {
            Ok(matches) => out.append_value(matches),
            Err(_) => {
                return value_err!(
                "ST_Relate takes a pattern of nine characters, each `T`, `F`, `*`, `0`, `1` or `2`"
            )
            }
        }
    }
    Ok(Arc::new(out.finish()))
}

fn test(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(&IntersectionMatrix) -> bool,
) -> Result<ArrayRef> {
    let mut out = BooleanBuilder::with_capacity(rows);
    for value in related(arrays, rows, |_, matrix| Ok(Some(f(&matrix))))? {
        out.append_option(value);
    }
    Ok(Arc::new(out.finish()))
}

pub(super) fn st_contains(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_contains)
}

pub(super) fn st_within(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_within)
}

pub(super) fn st_covers(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_covers)
}

pub(super) fn st_coveredby(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_coveredby)
}

pub(super) fn st_touches(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_touches)
}

pub(super) fn st_crosses(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_crosses)
}

pub(super) fn st_overlaps(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_overlaps)
}

pub(super) fn st_disjoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_disjoint)
}

pub(super) fn st_equals(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_equal_topo)
}

pub(super) fn st_containsproperly(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    test(arrays, rows, IntersectionMatrix::is_contains_properly)
}

/// The number that `f` gives of the two geometries of each row, or `NULL` where a geometry is
/// `NULL` or has no points.
fn measured(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(&Geometry, &Geometry) -> Result<f64>,
) -> Result<ArrayRef> {
    let mut out = Float64Builder::with_capacity(rows);
    for i in 0..rows {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        let empty = |bytes: &[u8]| -> Result<bool> {
            Ok(wkb::count(bytes).map_or_else(super::kernel::unknown, Ok)? == 0)
        };
        if empty(a)? || empty(b)? {
            out.append_null();
            continue;
        }
        out.append_value(f(&value(a)?, &value(b)?)?);
    }
    Ok(Arc::new(out.finish()))
}

pub(super) fn st_distance(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    measured(arrays, rows, |a, b| Ok(Euclidean.distance(a, b)))
}

/// The greatest distance from a point of one geometry to the other geometry, of the points
/// that the geometries give.
pub(super) fn st_hausdorffdistance(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    measured(arrays, rows, |a, b| {
        let farthest = |from: &Geometry, to: &Geometry| {
            let distances = from
                .coords_iter()
                .map(|c| Euclidean.distance(&Geometry::Point(Point(c)), to));
            distances.fold(0.0, f64::max)
        };
        Ok(farthest(a, b).max(farthest(b, a)))
    })
}

/// The Fréchet distance of the points of two geometries, in their order.
pub(super) fn st_frechetdistance(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    measured(arrays, rows, |a, b| {
        let line = |g: &Geometry| geo_types::LineString(g.coords_iter().collect());
        Ok(Euclidean.frechet_distance(&line(a), &line(b)))
    })
}
