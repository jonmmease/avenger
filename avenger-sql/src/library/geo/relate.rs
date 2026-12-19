//! The functions that compare two geometries: the matrix of the dimensions of what their
//! insides, their boundaries and their outsides share, the tests that read the matrix, and
//! their distance.

use std::sync::Arc;

use datafusion::{
    arrow::array::{ArrayRef, BooleanBuilder, Float64Builder, StringViewBuilder},
    common::Result,
};
use geo::{
    coordinate_position::CoordPos, dimensions::Dimensions, relate::IntersectionMatrix, Distance,
    Euclidean, HasDimensions, Relate,
};

use super::kernel::{bytes, text as text_arg, value};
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
fn format_matrix(matrix: &IntersectionMatrix) -> String {
    const POSITIONS: [CoordPos; 3] = [CoordPos::Inside, CoordPos::OnBoundary, CoordPos::Outside];
    let mut out = String::with_capacity(9);
    for a in POSITIONS {
        for b in POSITIONS {
            out.push(match matrix.get(a, b) {
                Dimensions::Empty => 'F',
                Dimensions::ZeroDimensional => '0',
                Dimensions::OneDimensional => '1',
                Dimensions::TwoDimensional => '2',
            });
        }
    }
    out
}

/// The matrix of two geometries, or whether the matrix matches a pattern.
pub(super) fn st_relate(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let Some(patterns) = arrays.get(2) else {
        let mut out = StringViewBuilder::with_capacity(rows);
        for matrix in related(arrays, rows, |_, matrix| Ok(Some(format_matrix(&matrix))))? {
            out.append_option(matrix);
        }
        return Ok(Arc::new(out.finish()));
    };
    let mut out = BooleanBuilder::with_capacity(rows);
    for i in 0..rows {
        let (Some(a), Some(b), Some(pattern)) = (
            bytes(&arrays[0], i),
            bytes(&arrays[1], i),
            text_arg(patterns, i),
        ) else {
            out.append_null();
            continue;
        };
        match value(a)?.relate(&value(b)?).matches(pattern) {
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

/// The least Euclidean distance between two geometries, or `NULL` where either is `NULL` or empty.
pub(super) fn st_distance(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = Float64Builder::with_capacity(rows);
    for i in 0..rows {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        let (a, b) = (value(a)?, value(b)?);
        if a.is_empty() || b.is_empty() {
            out.append_null();
            continue;
        }
        out.append_value(Euclidean.distance(&a, &b));
    }
    Ok(Arc::new(out.finish()))
}
