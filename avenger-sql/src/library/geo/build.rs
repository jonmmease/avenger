//! The functions that make a geometry from numbers or from other geometries.

use std::sync::Arc;

use datafusion::{
    arrow::{
        array::{ArrayRef, BinaryViewBuilder},
        datatypes::DataType,
    },
    common::Result,
};

use super::{
    kernel::{bytes, non_finite, number},
    shape::{shapes, Body, Shape},
    wkb::{self, COLLECTION, LINE, POINT, POLYGON},
};
use crate::library::error::value_err;

/// The points of the numbers of the arguments, which are an x, a y, and then a Z, an M, or
/// both.
fn points(arrays: &[ArrayRef], rows: usize, z: bool, m: bool) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut point = Vec::new();
    for i in 0..rows {
        let numbers: Option<Vec<f64>> = arrays.iter().map(|array| number(array, i)).collect();
        let Some(numbers) = numbers else {
            out.append_null();
            continue;
        };
        point.clear();
        wkb::put_header(&mut point, POINT, z, m);
        numbers.iter().for_each(|n| point.extend(n.to_le_bytes()));
        out.append_value(&point);
    }
    Ok(Arc::new(out.finish()))
}

pub(super) fn st_makepoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    points(arrays, rows, arrays.len() > 2, arrays.len() > 3)
}

pub(super) fn st_pointm(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    points(arrays, rows, false, true)
}

/// The rectangle between two corners, from the first corner.
pub(super) fn st_makeenvelope(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut polygon = Vec::new();
    for i in 0..rows {
        let corners: Option<Vec<f64>> = arrays.iter().map(|array| number(array, i)).collect();
        let Some(&[x0, y0, x1, y1]) = corners.as_deref() else {
            out.append_null();
            continue;
        };
        polygon.clear();
        wkb::put_header(&mut polygon, POLYGON, false, false);
        wkb::put_count(&mut polygon, 1);
        let ring = [(x0, y0), (x0, y1), (x1, y1), (x1, y0), (x0, y0)];
        wkb::put_ring(&mut polygon, ring.into_iter());
        out.append_value(&polygon);
    }
    Ok(Arc::new(out.finish()))
}

/// The polygon whose ring is a closed line.
pub(super) fn st_makepolygon(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, line| {
        let dims = line.dims();
        let (LINE, Body::Coords(ring)) = (line.kind, line.body) else {
            return value_err!("ST_MakePolygon takes a line");
        };
        if ring.len() < 4 * dims {
            return value_err!("ST_MakePolygon takes a line of four points or more");
        }
        if ring[..2] != ring[ring.len() - dims..ring.len() - dims + 2] {
            return value_err!("ST_MakePolygon takes a line that ends where it starts");
        }
        Ok(Some(Shape {
            kind: POLYGON,
            body: Body::Rings(vec![ring]),
            ..line
        }))
    })
}

/// The two geometries as one: a multi geometry of two points, two lines or two polygons, and
/// a collection of others. A `NULL` gives the other geometry.
pub(super) fn st_collect(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        let (a, b) = match (bytes(&arrays[0], i), bytes(&arrays[1], i)) {
            (Some(a), Some(b)) => (a, b),
            (Some(one), None) | (None, Some(one)) => {
                out.append_value(one);
                continue;
            }
            (None, None) => {
                out.append_null();
                continue;
            }
        };
        let (a, b) = (Shape::of(a)?, Shape::of(b)?);
        let (az, am) = a.effective_form();
        let (bz, bm) = b.effective_form();
        if (az, am) != (bz, bm) {
            return value_err!("ST_Collect takes geometries of the same dimensions");
        }
        let kind = match a.kind == b.kind && a.kind <= POLYGON {
            true => a.kind + 3,
            false => COLLECTION,
        };
        let (z, m) = (az, am);
        let body = Body::Parts(vec![a, b]);
        result.clear();
        Shape { kind, z, m, body }.write(&mut result);
        out.append_value(&result);
    }
    Ok(Arc::new(out.finish()))
}

/// A point, a line or a polygon as the multi geometry of it.
pub(super) fn st_multi(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    shapes(arrays, rows, |_, shape| {
        if shape.kind > POLYGON {
            return Ok(Some(shape));
        }
        let mut multi = Shape::empty(shape.kind + 3, shape.z, shape.m);
        if !shape.is_empty() {
            multi.body = Body::Parts(vec![shape]);
        }
        Ok(Some(multi))
    })
}

/// The point at a distance from a point: in the direction of an azimuth, or past a second
/// point in the direction from the first to the second.
pub(super) fn st_project(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let towards = arrays[1].data_type() == &DataType::BinaryView;
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    let point = |bytes: &[u8]| -> Result<Shape> {
        let shape = Shape::of(bytes)?;
        match &shape.body {
            _ if shape.kind != POINT => value_err!("ST_Project takes points"),
            Body::Coords(numbers) if numbers.iter().take(2).any(|n| !n.is_finite()) => {
                non_finite()
            }
            _ => Ok(shape),
        }
    };
    for i in 0..rows {
        let (Some(from), Some(distance)) = (
            bytes(&arrays[0], i),
            number(&arrays[2 - usize::from(!towards)], i),
        ) else {
            out.append_null();
            continue;
        };
        let projected = match towards {
            false => {
                let Some(azimuth) = number(&arrays[2], i) else {
                    out.append_null();
                    continue;
                };
                let mut from = point(from)?;
                if !(distance.is_finite() && azimuth.is_finite()) {
                    return value_err!(
                        "ST_Project takes a distance and an azimuth that are numbers"
                    );
                }
                if let Body::Coords(numbers) = &mut from.body {
                    if let [x, y, ..] = numbers.as_mut_slice() {
                        *x += distance * azimuth.sin();
                        *y += distance * azimuth.cos();
                        if !(x.is_finite() && y.is_finite()) {
                            return non_finite();
                        }
                    }
                }
                from
            }
            true => {
                let Some(to) = bytes(&arrays[1], i) else {
                    out.append_null();
                    continue;
                };
                let (from, mut to) = (point(from)?, point(to)?);
                if !distance.is_finite() {
                    return value_err!("ST_Project takes a distance that is a number");
                }
                if (from.z, from.m) != (to.z, to.m) {
                    return value_err!("ST_Project takes points of the same dimensions");
                }
                if let (Body::Coords(start), Body::Coords(end)) = (&from.body, &mut to.body) {
                    if start.is_empty() {
                        end.clear();
                    }
                    if let ([x0, y0, ..], [x1, y1, ..]) = (start.as_slice(), end.as_slice()) {
                        // Each number of the point goes on at its rate between the two points.
                        // Scale by 0.5 if the span overflows f64 so `inf / inf` never becomes NaN.
                        let (scale, length) = match (x1 - x0).hypot(y1 - y0) {
                            l if l.is_finite() => (1.0, l),
                            _ => (0.5, (x1 * 0.5 - x0 * 0.5).hypot(y1 * 0.5 - y0 * 0.5)),
                        };
                        if length > 0.0 && length.is_finite() {
                            for (end, start) in end.iter_mut().zip(start) {
                                let delta = (*end * scale - *start * scale) / length;
                                *end += delta * distance;
                            }
                            if !(end[0].is_finite() && end[1].is_finite()) {
                                return non_finite();
                            }
                        }
                    }
                }
                to
            }
        };
        if projected.is_empty() {
            out.append_null();
            continue;
        }
        result.clear();
        projected.write(&mut result);
        out.append_value(&result);
    }
    Ok(Arc::new(out.finish()))
}
