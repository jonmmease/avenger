//! A geometry's well-known text, as PostGIS reads and writes it.

use std::str::FromStr;

use ::wkb::{
    writer::{write_geometry, WriteOptions},
    Endianness,
};
use geo_traits::{
    Dimensions, GeometryCollectionTrait, GeometryTrait, GeometryType, LineStringTrait,
    MultiLineStringTrait, MultiPolygonTrait, PolygonTrait,
};
use wkt::Wkt;

use super::wkb::{header, sequences, Header, COLLECTION, DEPTH, LINE, POINT, POLYGON};

/// Appends `value` as PostGIS writes a coordinate: its shortest decimal text, with at most
/// fifteen digits after the point, and with an exponent outside 1e-8 to 1e15.
fn number(out: &mut String, value: f64) {
    if value.is_nan() {
        return out.push_str("NaN");
    }
    if value.is_infinite() {
        return out.push_str(if value > 0.0 { "Infinity" } else { "-Infinity" });
    }
    if value == 0.0 {
        return out.push('0');
    }
    let size = value.abs();
    if size > 1e-8 && size < 1e15 {
        return out.push_str(&rounded(&format!("{value}")));
    }
    let text = format!("{value:e}");
    let (digits, exponent) = text.split_once('e').expect("an exponent");
    out.push_str(&rounded(digits));
    out.push('e');
    if !exponent.starts_with('-') {
        out.push('+');
    }
    out.push_str(exponent);
}

/// The decimal `text` with at most fifteen digits after its point, rounded to the nearest, or
/// to an even digit from halfway, and without zeros at its end.
fn rounded(text: &str) -> String {
    let Some((whole, fraction)) = text.split_once('.') else {
        return text.to_string();
    };
    if fraction.len() <= 15 {
        return text.to_string();
    }
    let (negative, whole) = match whole.strip_prefix('-') {
        Some(whole) => (true, whole),
        None => (false, whole),
    };
    let mut digits: Vec<u8> = (whole.bytes().chain(fraction.bytes().take(15)))
        .map(|digit| digit - b'0')
        .collect();
    let rest = &fraction.as_bytes()[15..];
    let halfway = rest[0] == b'5' && rest[1..].iter().all(|digit| *digit == b'0');
    let odd = digits.last().is_some_and(|digit| digit % 2 == 1);
    if rest[0] > b'5' || (rest[0] == b'5' && (!halfway || odd)) {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
            if digits[i] < 9 {
                digits[i] += 1;
                break;
            }
            digits[i] = 0;
        }
    }
    let point = digits.len() - 15;
    let mut out = String::from(if negative { "-" } else { "" });
    out.extend(digits[..point].iter().map(|digit| (digit + b'0') as char));
    let fraction = &digits[point..];
    let kept = fraction.len() - fraction.iter().rev().take_while(|d| **d == 0).count();
    if kept > 0 {
        out.push('.');
        out.extend(fraction[..kept].iter().map(|digit| (digit + b'0') as char));
    }
    out
}

/// Appends the coordinates of a sequence of `count` coordinates at `at`, and returns the offset
/// after them.
fn coordinates(
    out: &mut String,
    bytes: &[u8],
    h: &Header,
    at: usize,
    count: usize,
) -> Option<usize> {
    let end = at.checked_add(count.checked_mul(8 * h.dimensions())?)?;
    if end > bytes.len() {
        return None;
    }
    for i in 0..count {
        if i > 0 {
            out.push(',');
        }
        for n in 0..h.dimensions() {
            if n > 0 {
                out.push(' ');
            }
            number(out, h.number(bytes, at + (i * h.dimensions() + n) * 8));
        }
    }
    Some(end)
}

/// Appends the text of the geometry at `at`, with its name unless it is a part of a multi
/// geometry, and returns the offset after it.
fn geometry(out: &mut String, bytes: &[u8], at: usize, named: bool, depth: usize) -> Option<usize> {
    let h = header(bytes, at)?;
    if named {
        out.push_str(match h.kind {
            POINT => "POINT",
            LINE => "LINESTRING",
            POLYGON => "POLYGON",
            4 => "MULTIPOINT",
            5 => "MULTILINESTRING",
            6 => "MULTIPOLYGON",
            _ => "GEOMETRYCOLLECTION",
        });
        out.push_str(match (h.z, h.m) {
            (true, true) => " ZM ",
            (true, false) => " Z ",
            (false, true) => " M ",
            (false, false) => "",
        });
    }
    let empty = |out: &mut String| {
        if named && !(h.z || h.m) {
            out.push(' ');
        }
        out.push_str("EMPTY");
    };
    let mut at = h.body;
    if h.kind == POINT {
        let end = at.checked_add(8 * h.dimensions())?;
        if end > bytes.len() {
            return None;
        }
        if h.number(bytes, at).is_nan() && h.number(bytes, at + 8).is_nan() {
            empty(out);
            return Some(end);
        }
        out.push('(');
        coordinates(out, bytes, &h, at, 1)?;
        out.push(')');
        return Some(end);
    }
    let count = h.word(bytes, at)?;
    at += 4;
    if count == 0 {
        empty(out);
        return Some(at);
    }
    out.push('(');
    match h.kind {
        LINE => at = coordinates(out, bytes, &h, at, count)?,
        POLYGON => {
            for ring in 0..count {
                if ring > 0 {
                    out.push(',');
                }
                out.push('(');
                at = coordinates(out, bytes, &h, at + 4, h.word(bytes, at)?)?;
                out.push(')');
            }
        }
        _ => {
            for part in 0..count {
                if part > 0 {
                    out.push(',');
                }
                at = geometry(out, bytes, at, h.kind == COLLECTION, depth.checked_sub(1)?)?;
            }
        }
    }
    out.push(')');
    Some(at)
}

/// The well-known text of the geometry of `bytes`, or `None` for bytes that the reader does not
/// know.
pub(super) fn text(bytes: &[u8]) -> Option<String> {
    let mut out = String::new();
    geometry(&mut out, bytes, 0, true, super::wkb::DEPTH)?;
    Some(out)
}

/// The reason that PostGIS does not read `geometry`: a line of one point, or a ring that has no
/// points, is not closed, or has fewer than four points.
fn invalid<G: GeometryTrait<T = f64>>(geometry: &G) -> Option<&'static str> {
    fn line(line: &impl LineStringTrait<T = f64>) -> Option<&'static str> {
        (line.num_coords() == 1).then_some("a line has one point")
    }
    fn polygon(polygon: &impl PolygonTrait<T = f64>) -> Option<&'static str> {
        use geo_traits::CoordTrait;
        (polygon.exterior().into_iter().chain(polygon.interiors())).find_map(|ring| {
            let count = ring.num_coords();
            if count == 0 {
                return Some("a ring has no points");
            }
            let (first, last) = (ring.coord(0)?, ring.coord(count - 1)?);
            let same_xy = (first.x(), first.y()) == (last.x(), last.y());
            let same_z = !matches!(ring.dim(), Dimensions::Xyz | Dimensions::Xyzm)
                || first.nth(2) == last.nth(2);
            if !(same_xy && same_z) {
                Some("a ring is not closed")
            } else if count < 4 {
                Some("a ring has fewer than four points")
            } else {
                None
            }
        })
    }
    match geometry.as_type() {
        GeometryType::LineString(l) => line(l),
        GeometryType::Polygon(p) => polygon(p),
        GeometryType::MultiLineString(lines) => lines.line_strings().find_map(|l| line(&l)),
        GeometryType::MultiPolygon(polygons) => polygons.polygons().find_map(|p| polygon(&p)),
        GeometryType::GeometryCollection(parts) => parts.geometries().find_map(|g| invalid(&g)),
        _ => None,
    }
}

/// `text` with the dimensions that PostGIS reads from the count of the numbers of a geometry's
/// first point: ` Z` after the name of a geometry of three numbers and ` ZM` after one of four,
/// where the text names no dimensions.
fn dimensioned(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut rest = text;
    while let Some(start) = rest.find(|c: char| c.is_ascii_alphabetic()) {
        let end = start
            + (rest[start..].find(|c: char| !c.is_ascii_alphabetic()))
                .unwrap_or(rest.len() - start);
        let (word, after) = (&rest[start..end], rest[end..].trim_start());
        out.push_str(&rest[..end]);
        rest = &rest[end..];
        let names = [
            "POINT",
            "LINESTRING",
            "POLYGON",
            "MULTIPOINT",
            "MULTILINESTRING",
            "MULTIPOLYGON",
        ];
        if !names.iter().any(|name| word.eq_ignore_ascii_case(name)) || !after.starts_with('(') {
            continue;
        }
        // Restrict inspection to this geometry's balanced `(...)` body so a leading EMPTY does
        // not bleed into a sibling geometry in a collection.
        let mut depth = 0usize;
        let mut close = after.len();
        for (idx, byte) in after.bytes().enumerate() {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        close = idx;
                        break;
                    }
                }
                _ => {}
            }
        }
        let body = &after[..close];
        let point = body
            .split([',', '(', ')'])
            .map(str::trim)
            .find(|part| !part.is_empty() && !part.eq_ignore_ascii_case("EMPTY"))
            .unwrap_or("");
        match point.split_whitespace().count() {
            3 => out.push_str(" Z"),
            4 => out.push_str(" ZM"),
            _ => {}
        }
    }
    out.push_str(rest);
    out
}

/// Gives each collection of `bytes` from `at` the Z and the M that its text names and those of
/// its parts, which the writer of the bytes leaves out, and returns those of the geometry at
/// `at` with the offset after it. `geometry` is the geometry of the text at `at`.
fn dimension_collections<G: GeometryTrait<T = f64>>(
    bytes: &mut [u8],
    at: usize,
    geometry: &G,
) -> Option<(bool, bool, usize)> {
    let h = header(bytes, at)?;
    let GeometryType::GeometryCollection(collection) = geometry.as_type() else {
        let end = sequences(bytes, at, &mut |_| {})?;
        return Some((h.z, h.m, end));
    };
    let (mut z, mut m) = match collection.dim() {
        Dimensions::Xyz => (true, false),
        Dimensions::Xym => (false, true),
        Dimensions::Xyzm => (true, true),
        _ => (false, false),
    };
    let mut next = h.body + 4;
    for part in collection.geometries() {
        let (part_z, part_m, end) = dimension_collections(bytes, next, &part)?;
        (z, m, next) = (z || part_z, m || part_m, end);
    }
    let code = COLLECTION + 1000 * u32::from(z) + 2000 * u32::from(m);
    bytes[at + 1..at + 5].copy_from_slice(&code.to_le_bytes());
    Some((z, m, next))
}

/// The well-known binary of the geometry of the well-known text `text`, or the reason that the
/// text is not a geometry.
pub(super) fn read(text: &str) -> Result<Vec<u8>, String> {
    let trimmed = text.trim_start();
    if (trimmed.get(..5)).is_some_and(|start| start.eq_ignore_ascii_case("SRID=")) {
        return Err("a geometry has no SRID".to_string());
    }
    // The parser calls itself for each geometry inside another, so text with more of them
    // than a geometry holds is refused before the parser reads it.
    let deep = "more than 32 geometries are inside each other";
    let mut depth = 0_usize;
    for byte in text.bytes() {
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        // A polygon inside the most multi geometries and collections has two more.
        if depth > DEPTH + 2 {
            return Err(deep.to_string());
        }
    }
    let geometry = Wkt::<f64>::from_str(&dimensioned(text)).map_err(|error| error.to_string())?;
    if let Some(reason) = invalid(&geometry) {
        return Err(reason.to_string());
    }
    let mut bytes = Vec::new();
    let options = WriteOptions {
        endianness: Endianness::LittleEndian,
    };
    write_geometry(&mut bytes, &geometry, &options).map_err(|error| error.to_string())?;
    dimension_collections(&mut bytes, 0, &geometry);
    if sequences(&bytes, 0, &mut |_| {}).is_none() {
        return Err(deep.to_string());
    }
    Ok(bytes)
}
