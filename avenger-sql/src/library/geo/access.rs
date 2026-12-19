//! The functions that read the parts of a geometry: its boundary, the outer ring of a polygon,
//! and its parts and its points by their places. Each copies coordinates with their Z and M.

use std::sync::Arc;

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, BinaryViewBuilder, Int64Builder},
        datatypes::Int64Type,
    },
    common::Result,
};

use super::{
    kernel::{bytes, unknown},
    wkb::{self, Sequence, COLLECTION, LINE, MULTILINE, MULTIPOINT, MULTIPOLYGON, POINT, POLYGON},
};
use crate::library::error::value_err;

fn integer(array: &ArrayRef, i: usize) -> Option<i64> {
    let array = array.as_primitive::<Int64Type>();
    let i = if array.len() == 1 { 0 } else { i };
    array.is_valid(i).then(|| array.value(i))
}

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
            (_, true) => Some(wkb::parts(bytes, 0)?.len()),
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
                let mut ends: Vec<(Vec<u64>, &Sequence, usize)> = Vec::new();
                for line in all.iter().filter(|line| line.count > 0) {
                    for place in [0, line.count - 1] {
                        let key = wkb::numbers(bytes, line, place);
                        match ends.iter().position(|end| end.0 == key) {
                            Some(found) => drop(ends.remove(found)),
                            None => ends.push((key, line, place)),
                        }
                    }
                }
                if ends.is_empty() {
                    empty(out, MULTIPOINT);
                    return Ok(true);
                }
                wkb::put_header(out, MULTIPOINT, z, m);
                wkb::put_count(out, ends.len());
                for (_, line, place) in ends {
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
