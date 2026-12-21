//! The functions that read a geometry: its type and its counts, its boundary, its rings, its
//! parts and its points by their places, its box, and its lengths. A function that copies
//! coordinates keeps their Z and M.

use std::{
    collections::{hash_map::Entry, HashMap},
    sync::Arc,
};

use datafusion::{
    arrow::array::{
        ArrayRef, BinaryViewBuilder, BooleanArray, Float64Array, Int64Array, Int64Builder,
        StringViewArray,
    },
    common::Result,
};

use super::{
    kernel::{bytes, integer, non_finite, point_xy, unknown},
    shape::{Body, Shape},
    wkb::{
        self, Bounds, Header, Sequence, COLLECTION, LINE, MULTILINE, MULTIPOINT, MULTIPOLYGON,
        POINT, POLYGON,
    },
};
use crate::library::error::value_err;

/// The coordinate sequences of the geometry of `bytes`.
fn sequences(bytes: &[u8]) -> Result<Vec<Sequence>> {
    let mut all = Vec::new();
    match wkb::sequences(bytes, 0, &mut |s| all.push(*s)) {
        Some(_) => Ok(all),
        None => unknown(),
    }
}

/// The values of a function of one geometry that gives a count.
fn counts(arrays: &[ArrayRef], rows: usize, count: fn(&[u8]) -> Option<usize>) -> Result<ArrayRef> {
    let mut out = Int64Builder::with_capacity(rows);
    for i in 0..rows {
        match bytes(&arrays[0], i) {
            Some(bytes) => out.append_value(count(bytes).map_or_else(unknown, Ok)? as i64),
            None => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}

pub(super) fn st_npoints(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    counts(arrays, rows, wkb::count)
}

/// The count of the parts of a multi geometry or a collection. Another geometry is one part.
/// A geometry without points has none.
pub(super) fn st_numgeometries(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    counts(arrays, rows, |bytes| {
        let header = wkb::header(bytes, 0)?;
        match (wkb::count(bytes)?, header.kind >= MULTIPOINT) {
            (0, _) => Some(0),
            (_, true) => header.word(bytes, header.body),
            (_, false) => Some(1),
        }
    })
}

/// The values of a function that gives a geometry of a geometry and, with `indexed`, of a
/// place, or `NULL` where `part` writes none.
fn parts(
    arrays: &[ArrayRef],
    rows: usize,
    indexed: bool,
    part: fn(&[u8], i64, &mut Vec<u8>) -> Result<bool>,
) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        let n = if indexed {
            integer(&arrays[1], i)
        } else {
            Some(0)
        };
        let (Some(bytes), Some(n)) = (bytes(&arrays[0], i), n) else {
            out.append_null();
            continue;
        };
        result.clear();
        match part(bytes, n, &mut result)? {
            true => out.append_value(&result),
            false => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}

/// Part `n` from 1 of a multi geometry or a collection. Another geometry is its own part 1.
/// A geometry without points has no parts.
pub(super) fn st_geometryn(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, true, |bytes, n, out| {
        let Some(header) = wkb::header(bytes, 0) else {
            return unknown();
        };
        let place = n.checked_sub(1).and_then(|i| usize::try_from(i).ok());
        let range = if wkb::count(bytes).map_or_else(unknown, Ok)? == 0 {
            None
        } else if header.kind >= MULTIPOINT {
            let Some(parts) = wkb::parts(bytes, 0) else {
                return unknown();
            };
            place.and_then(|i| parts.get(i).copied())
        } else {
            (n == 1).then_some((0, bytes.len()))
        };
        Ok(range.is_some_and(|(start, end)| {
            out.extend(&bytes[start..end]);
            true
        }))
    })
}

/// The outer ring of a polygon as a line.
pub(super) fn st_exteriorring(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, false, |bytes, _, out| {
        let Some(header) = wkb::header(bytes, 0) else {
            return unknown();
        };
        let rings = sequences(bytes)?;
        if header.kind != POLYGON {
            return Ok(false);
        }
        wkb::put_header(out, LINE, header.z, header.m);
        match rings.first() {
            Some(ring) => wkb::put_coords(out, bytes, ring, 0, ring.count),
            None => wkb::put_count(out, 0),
        }
        Ok(true)
    })
}

/// Point `n` of a line, from 1, or from the end for a negative `n`.
pub(super) fn st_pointn(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, true, |bytes, n, out| {
        let Some(header) = wkb::header(bytes, 0) else {
            return unknown();
        };
        let lines = sequences(bytes)?;
        let (LINE, Some(line)) = (header.kind, lines.first()) else {
            return Ok(false);
        };
        let place = match n > 0 {
            true => usize::try_from(n - 1).ok(),
            false => usize::try_from(n.unsigned_abs())
                .ok()
                .and_then(|back| line.count.checked_sub(back)),
        };
        let Some(place) = place.filter(|place| n != 0 && *place < line.count) else {
            return Ok(false);
        };
        wkb::put_header(out, POINT, header.z, header.m);
        wkb::put_numbers(out, bytes, line, place);
        Ok(true)
    })
}

/// The boundary of a geometry: the rings of polygons as lines, the ends of lines that an odd
/// count of the lines have, and nothing of points.
pub(super) fn st_boundary(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, false, |bytes, _, out| {
        let Some(header) = wkb::header(bytes, 0) else {
            return unknown();
        };
        let all = sequences(bytes)?;
        let (z, m) = all
            .first()
            .map_or((header.z, header.m), |s| (s.header.z, s.header.m));
        // An empty boundary keeps the Z and the M of the geometry.
        let empty = |out: &mut Vec<u8>, kind: u32| {
            wkb::put_header(out, kind, z, m);
            match kind {
                POINT => (0..2 + usize::from(z) + usize::from(m))
                    .for_each(|_| out.extend(f64::NAN.to_le_bytes())),
                _ => wkb::put_count(out, 0),
            }
        };
        match header.kind {
            POINT | MULTIPOINT => empty(out, header.kind),
            LINE | MULTILINE => {
                // An end that two lines share is inside the lines, so the ends that remain
                // are those that an odd count of lines have.
                let mut seen: HashMap<[u64; 4], usize> = HashMap::new();
                let mut slots: Vec<Option<(&Sequence, usize)>> = Vec::new();
                for line in all.iter().filter(|line| line.count > 0) {
                    for place in [0, line.count - 1] {
                        let key = wkb::coordinate_bits(bytes, line, place);
                        match seen.entry(key) {
                            Entry::Occupied(entry) => {
                                let idx = entry.remove();
                                slots[idx] = None;
                            }
                            Entry::Vacant(entry) => {
                                entry.insert(slots.len());
                                slots.push(Some((line, place)));
                            }
                        }
                    }
                }
                let ends: Vec<(&Sequence, usize)> = slots.into_iter().flatten().collect();
                if ends.is_empty() {
                    empty(out, MULTIPOINT);
                    return Ok(true);
                }
                wkb::put_header(out, MULTIPOINT, z, m);
                wkb::put_count(out, ends.len());
                for (line, place) in ends {
                    wkb::put_header(out, POINT, z, m);
                    wkb::put_numbers(out, bytes, line, place);
                }
            }
            POLYGON | MULTIPOLYGON => match &all[..] {
                [] if header.kind == POLYGON => empty(out, MULTILINE),
                [] => empty(out, COLLECTION),
                [ring] => {
                    wkb::put_header(out, LINE, z, m);
                    wkb::put_coords(out, bytes, ring, 0, ring.count);
                }
                rings => {
                    wkb::put_header(out, MULTILINE, z, m);
                    wkb::put_count(out, rings.len());
                    for ring in rings {
                        wkb::put_header(out, LINE, z, m);
                        wkb::put_coords(out, bytes, ring, 0, ring.count);
                    }
                }
            },
            _ => return value_err!("ST_Boundary takes no geometry collection"),
        }
        Ok(true)
    })
}

/// The value that `f` gives of the geometry of the first argument of each row, or `NULL`.
fn each<T>(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(&[u8]) -> Result<Option<T>>,
) -> Result<Vec<Option<T>>> {
    let value = |i| bytes(&arrays[0], i).map_or(Ok(None), &f);
    (0..rows).map(value).collect()
}

fn integers(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(&[u8]) -> Result<Option<usize>>,
) -> Result<ArrayRef> {
    let values = each(arrays, rows, |bytes| Ok(f(bytes)?.map(|n| n as i64)))?;
    Ok(Arc::new(Int64Array::from(values)))
}

fn tests(arrays: &[ArrayRef], rows: usize, f: impl Fn(&[u8]) -> Result<bool>) -> Result<ArrayRef> {
    let values = each(arrays, rows, |bytes| f(bytes).map(Some))?;
    Ok(Arc::new(BooleanArray::from(values)))
}

fn numbers(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(&[u8]) -> Result<Option<f64>>,
) -> Result<ArrayRef> {
    Ok(Arc::new(Float64Array::from(each(arrays, rows, f)?)))
}

/// The header of a geometry, all of whose bytes are known.
fn head(bytes: &[u8]) -> Result<Header> {
    let header = wkb::header(bytes, 0).filter(|_| wkb::sequences(bytes, 0, &mut |_| {}).is_some());
    header.map_or_else(unknown, Ok)
}

/// Whether a geometry has a Z, and whether it has an M: those of its header, and of the parts
/// of a collection, whose own header can leave them out.
fn form(bytes: &[u8]) -> Result<(bool, bool)> {
    let header = wkb::header(bytes, 0).map_or_else(unknown, Ok)?;
    let (mut z, mut m) = (header.z, header.m);
    let known = wkb::sequences(bytes, 0, &mut |s| {
        (z, m) = (z || s.header.z, m || s.header.m)
    });
    known.map_or_else(unknown, |_| Ok((z, m)))
}

pub(super) fn st_geometrytype(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let names = each(arrays, rows, |bytes| {
        Ok(Some(match head(bytes)?.kind {
            POINT => "ST_Point",
            LINE => "ST_LineString",
            POLYGON => "ST_Polygon",
            MULTIPOINT => "ST_MultiPoint",
            MULTILINE => "ST_MultiLineString",
            MULTIPOLYGON => "ST_MultiPolygon",
            _ => "ST_GeometryCollection",
        }))
    })?;
    Ok(Arc::new(StringViewArray::from(names)))
}

/// The dimension of the type of a geometry: 0 of points, 1 of lines, 2 of polygons, and the
/// greatest of the parts of a collection, which is 0 without parts.
pub(super) fn st_dimension(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    integers(arrays, rows, |bytes| {
        let (dimension, _) = wkb::dimension(bytes, 0).map_or_else(unknown, Ok)?;
        Ok(Some(usize::from(dimension.unwrap_or(0))))
    })
}

pub(super) fn st_coorddim(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    integers(arrays, rows, |bytes| {
        let (z, m) = form(bytes)?;
        Ok(Some(2 + usize::from(z) + usize::from(m)))
    })
}

pub(super) fn st_isempty(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |bytes| {
        Ok(wkb::count(bytes).map_or_else(unknown, Ok)? == 0)
    })
}

/// Whether a geometry is closed: a point, a line that ends where it starts, a polygon, and
/// parts that all are closed. An empty geometry is not closed.
fn closed(shape: &Shape) -> bool {
    match &shape.body {
        Body::Coords(numbers) if shape.kind == POINT => !numbers.is_empty(),
        Body::Coords(numbers) => {
            let compared = 2 + usize::from(shape.z);
            let last = numbers.len().saturating_sub(shape.dims());
            !numbers.is_empty() && numbers[..compared] == numbers[last..last + compared]
        }
        Body::Rings(_) => !shape.is_empty(),
        Body::Parts(parts) => !parts.is_empty() && parts.iter().all(closed),
    }
}

pub(super) fn st_isclosed(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |bytes| Ok(closed(&Shape::of(bytes)?)))
}

pub(super) fn st_iscollection(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |bytes| Ok(head(bytes)?.kind >= MULTIPOINT))
}

pub(super) fn st_hasz(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |bytes| Ok(form(bytes)?.0))
}

pub(super) fn st_hasm(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    tests(arrays, rows, |bytes| Ok(form(bytes)?.1))
}

/// The count of the points of a line.
pub(super) fn st_numpoints(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    integers(arrays, rows, |bytes| {
        let header = wkb::header(bytes, 0).map_or_else(unknown, Ok)?;
        let count = wkb::count(bytes).map_or_else(unknown, Ok)?;
        Ok((header.kind == LINE).then_some(count))
    })
}

/// The count of the rings of a polygon after its first.
pub(super) fn st_numinteriorrings(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    integers(arrays, rows, |bytes| {
        let header = wkb::header(bytes, 0).map_or_else(unknown, Ok)?;
        let rings = sequences(bytes)?.len();
        Ok((header.kind == POLYGON).then(|| rings.saturating_sub(1)))
    })
}

/// The count of the rings of the polygons of a geometry.
pub(super) fn st_nrings(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    integers(arrays, rows, |bytes| {
        let rings = sequences(bytes)?.into_iter().filter(|s| s.ring.is_some());
        Ok(Some(rings.count()))
    })
}

/// Appends the point at coordinate `place` of a sequence, unless the coordinate is that of an
/// empty point.
fn put_point(out: &mut Vec<u8>, bytes: &[u8], sequence: &Sequence, place: usize) -> bool {
    let (x, y) = sequence.xy(bytes, place);
    if x.is_nan() && y.is_nan() {
        return false;
    }
    wkb::put_header(out, POINT, sequence.header.z, sequence.header.m);
    wkb::put_numbers(out, bytes, sequence, place);
    true
}

/// The geometry that has the first point of a geometry, with the numbers of the point: a
/// point, a line or the first ring of a polygon, and that of the first part of a multi geometry
/// or a collection.
fn first(shape: &Shape) -> Option<(&Shape, &[f64])> {
    match &shape.body {
        Body::Coords(numbers) => Some((shape, numbers.get(..shape.dims())?)),
        Body::Rings(rings) => Some((shape, rings.first()?.get(..shape.dims())?)),
        Body::Parts(parts) => first(parts.first()?),
    }
}

pub(super) fn st_startpoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    super::shape::shapes(arrays, rows, |_, shape| {
        Ok(first(&shape).map(|(part, numbers)| Shape {
            kind: POINT,
            z: part.z,
            m: part.m,
            body: Body::Coords(numbers.to_vec()),
        }))
    })
}

/// The last point of a line.
pub(super) fn st_endpoint(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, false, |bytes, _, out| {
        let header = wkb::header(bytes, 0).map_or_else(unknown, Ok)?;
        let all = sequences(bytes)?;
        Ok(match (header.kind, all.first()) {
            (LINE, Some(line)) if line.count > 0 => put_point(out, bytes, line, line.count - 1),
            _ => false,
        })
    })
}

/// Ring `n` of a polygon after its first, from 1, as a line.
pub(super) fn st_interiorringn(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, true, |bytes, n, out| {
        let header = wkb::header(bytes, 0).map_or_else(unknown, Ok)?;
        let rings = sequences(bytes)?;
        let ring = usize::try_from(n).ok().filter(|n| *n > 0);
        let (POLYGON, Some(ring)) = (header.kind, ring.and_then(|n| rings.get(n))) else {
            return Ok(false);
        };
        wkb::put_header(out, LINE, header.z, header.m);
        wkb::put_coords(out, bytes, ring, 0, ring.count);
        Ok(true)
    })
}

/// A side of the bounding box of a geometry: number `n` of `[min x, min y, max x, max y]`.
fn side(arrays: &[ArrayRef], rows: usize, n: usize) -> Result<ArrayRef> {
    numbers(arrays, rows, |bytes| {
        let b = match wkb::bounds(bytes) {
            Bounds::Box(b) => b,
            Bounds::NonFinite => return non_finite(),
            Bounds::Invalid => return unknown(),
        };
        Ok((b[0] <= b[2] && b[1] <= b[3]).then_some(b[n]))
    })
}

pub(super) fn st_xmin(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    side(arrays, rows, 0)
}

pub(super) fn st_ymin(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    side(arrays, rows, 1)
}

pub(super) fn st_xmax(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    side(arrays, rows, 2)
}

pub(super) fn st_ymax(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    side(arrays, rows, 3)
}

/// The bounding box of a geometry: a polygon, or a line or a point for a box without a width
/// or a height. An empty geometry is its own box.
pub(super) fn st_envelope(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, false, |bytes, _, out| {
        let [x0, y0, x1, y1] = match wkb::bounds(bytes) {
            Bounds::Box(b) => b,
            Bounds::NonFinite => return non_finite(),
            Bounds::Invalid => return unknown(),
        };
        match (!(x0 <= x1 && y0 <= y1), x0 == x1, y0 == y1) {
            (true, ..) => out.extend(bytes),
            (_, true, true) => wkb::put_point(out, x0, y0),
            (_, true, _) | (_, _, true) => wkb::put_line(out, [(x0, y0), (x1, y1)].into_iter()),
            _ => {
                wkb::put_header(out, POLYGON, false, false);
                wkb::put_count(out, 1);
                let corners = [(x0, y0), (x0, y1), (x1, y1), (x1, y0), (x0, y0)];
                wkb::put_ring(out, corners.into_iter());
            }
        }
        Ok(true)
    })
}

/// The points of a geometry as a multipoint, in their order, with the points that repeat.
pub(super) fn st_points(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    parts(arrays, rows, false, |bytes, _, out| {
        let header = wkb::header(bytes, 0).map_or_else(unknown, Ok)?;
        let all = sequences(bytes)?;
        let (mut z, mut m) = (header.z, header.m);
        for s in &all {
            (z, m) = (z || s.header.z, m || s.header.m);
        }
        wkb::put_header(out, MULTIPOINT, z, m);
        wkb::put_count(out, 0);
        let mut count = 0u32;
        for sequence in &all {
            let h = sequence.header;
            for place in 0..sequence.count {
                let (x, y) = sequence.xy(bytes, place);
                if x.is_nan() && y.is_nan() {
                    continue;
                }
                wkb::put_header(out, POINT, z, m);
                wkb::put_xy(out, x, y);
                // A point takes 0 for a Z or an M that only other parts have.
                for (wanted, has, n) in [(z, h.z, 2), (m, h.m, 2 + usize::from(h.z))] {
                    if wanted {
                        let number = has.then(|| h.number(bytes, sequence.at(place, n)));
                        out.extend(number.unwrap_or(0.0).to_le_bytes());
                    }
                }
                count += 1;
            }
        }
        out[5..9].copy_from_slice(&count.to_le_bytes());
        Ok(true)
    })
}

/// The sum of the lengths in x and y of the lines of a geometry, or of its rings.
fn lengths(arrays: &[ArrayRef], rows: usize, rings: bool) -> Result<ArrayRef> {
    numbers(arrays, rows, |bytes| {
        let mut total = 0.0;
        let known = wkb::sequences(bytes, 0, &mut |s| {
            if s.ring.is_some() != rings || s.header.kind == POINT {
                return;
            }
            for place in 1..s.count {
                let ((x0, y0), (x1, y1)) = (s.xy(bytes, place - 1), s.xy(bytes, place));
                total += (x1 - x0).hypot(y1 - y0);
            }
        });
        known.map_or_else(unknown, |_| Ok(Some(total)))
    })
}

pub(super) fn st_length(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    lengths(arrays, rows, false)
}

pub(super) fn st_perimeter(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    lengths(arrays, rows, true)
}

/// The angle of the direction from `a` to `b`, clockwise from the direction of y, from 0 to
/// 2π. Points at one place have no direction.
fn azimuth(a: (f64, f64), b: (f64, f64)) -> Option<f64> {
    use std::f64::consts::TAU;
    if a == b {
        return None;
    }
    let mut angle = (b.0 - a.0).atan2(b.1 - a.1);
    if angle < 0.0 {
        angle += TAU;
    }
    Some(if angle >= TAU { 0.0 } else { angle + 0.0 })
}

/// The x and y of the point of argument `n` of row `i`, or `None` for `NULL`. Another geometry
/// and an empty point are errors of `function`.
fn place(arrays: &[ArrayRef], n: usize, i: usize, function: &str) -> Result<Option<(f64, f64)>> {
    let Some(bytes) = bytes(&arrays[n], i) else {
        return Ok(None);
    };
    let (x, y) = point_xy(bytes, function)?;
    if x.is_nan() && y.is_nan() {
        return value_err!("{function} takes a point that is not empty");
    }
    Ok(Some((x, y)))
}

pub(super) fn st_azimuth(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let values = (0..rows).map(|i| {
        // A `NULL` argument gives `NULL` before another argument can be an error.
        if arrays.iter().any(|array| bytes(array, i).is_none()) {
            return Ok(None);
        }
        let ends = (
            place(arrays, 0, i, "ST_Azimuth")?,
            place(arrays, 1, i, "ST_Azimuth")?,
        );
        Ok(match ends {
            (Some(a), Some(b)) => azimuth(a, b),
            _ => None,
        })
    });
    Ok(Arc::new(Float64Array::from(
        values.collect::<Result<Vec<_>>>()?,
    )))
}

/// The angle from one direction to another, clockwise, from 0 to 2π: the directions of two
/// lines from their starts to their ends, of three points from the second to the first and to
/// the third, or of four points from the first to the second and from the third to the fourth.
pub(super) fn st_angle(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    // The start and the end of the line of argument `n`, or `None` for another geometry.
    let ends = |n: usize, i: usize| -> Result<Option<[(f64, f64); 2]>> {
        let Some(bytes) = bytes(&arrays[n], i) else {
            return Ok(None);
        };
        let header = wkb::header(bytes, 0).map_or_else(unknown, Ok)?;
        let all = sequences(bytes)?;
        Ok(match (header.kind, all.first()) {
            (LINE, Some(line)) if line.count > 0 => {
                Some([line.xy(bytes, 0), line.xy(bytes, line.count - 1)])
            }
            _ => None,
        })
    };
    let values = (0..rows).map(|i| {
        if arrays.iter().any(|array| bytes(array, i).is_none()) {
            return Ok(None);
        }
        let directions = if arrays.len() == 2 {
            (ends(0, i)?).zip(ends(1, i)?)
        } else {
            let mut points = Vec::with_capacity(arrays.len());
            for n in 0..arrays.len() {
                points.push(place(arrays, n, i, "ST_Angle")?);
            }
            (points.into_iter().collect::<Option<Vec<_>>>()).map(|p| match p.len() {
                3 => ([p[1], p[0]], [p[1], p[2]]),
                _ => ([p[0], p[1]], [p[2], p[3]]),
            })
        };
        let Some((first, second)) = directions else {
            return Ok(None);
        };
        let turns = azimuth(first[0], first[1]).zip(azimuth(second[0], second[1]));
        Ok(turns.map(|(from, to)| {
            use std::f64::consts::TAU;
            let diff = to - from;
            let angle = if diff < 0.0 { diff + TAU } else { diff };
            if angle >= TAU {
                0.0
            } else {
                angle + 0.0
            }
        }))
    });
    Ok(Arc::new(Float64Array::from(
        values.collect::<Result<Vec<_>>>()?,
    )))
}
