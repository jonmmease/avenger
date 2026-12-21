//! A geometry's well-known binary, read and written in place: the functions that need only
//! coordinates build no geometry value. The reader takes ISO and extended well-known binary and
//! gives `None` for bytes that it does not know, which are an error of the function.

/// The first words of a geometry: its kind (1 to 7, a point to a collection), whether its
/// coordinates have Z and M, its byte order, and the offset of what follows.
#[derive(Clone, Copy)]
pub(super) struct Header {
    pub kind: u32,
    pub z: bool,
    pub m: bool,
    pub little: bool,
    pub body: usize,
}

pub(super) const POINT: u32 = 1;
pub(super) const LINE: u32 = 2;
pub(super) const POLYGON: u32 = 3;
pub(super) const MULTIPOINT: u32 = 4;
pub(super) const MULTILINE: u32 = 5;
pub(super) const MULTIPOLYGON: u32 = 6;
pub(super) const COLLECTION: u32 = 7;

impl Header {
    /// The count of numbers of a coordinate.
    pub fn dimensions(&self) -> usize {
        2 + usize::from(self.z) + usize::from(self.m)
    }

    /// The 32-bit word at `at`.
    pub fn word(&self, bytes: &[u8], at: usize) -> Option<usize> {
        let raw: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        } as usize)
    }

    /// The number at `at`, which the caller has checked to be in `bytes`.
    pub fn number(&self, bytes: &[u8], at: usize) -> f64 {
        let raw: [u8; 8] = bytes[at..at + 8].try_into().expect("eight bytes");
        if self.little {
            f64::from_le_bytes(raw)
        } else {
            f64::from_be_bytes(raw)
        }
    }

    fn set(&self, bytes: &mut [u8], at: usize, value: f64) {
        let raw = if self.little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        bytes[at..at + 8].copy_from_slice(&raw);
    }
}

/// The header of the geometry at `at` in `bytes`.
pub(super) fn header(bytes: &[u8], at: usize) -> Option<Header> {
    let little = match *bytes.get(at)? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let mut header = Header {
        kind: 0,
        z: false,
        m: false,
        little,
        body: at + 5,
    };
    let code = header.word(bytes, at + 1)? as u32;
    // ISO codes add 1000 for Z, 2000 for M and 3000 for both. Extended codes set high bits, the
    // third of which says that an identifier of a reference system follows. The two encodings do
    // not mix.
    let high = code & 0xe000_0000;
    let low = code & 0x1fff_ffff;
    let iso = low / 1000;
    header.kind = low % 1000;
    if high != 0 && iso != 0 {
        return None;
    }
    header.z = iso == 1 || iso == 3 || code & 0x8000_0000 != 0;
    header.m = iso == 2 || iso == 3 || code & 0x4000_0000 != 0;
    if code & 0x2000_0000 != 0 {
        header.body += 4;
    }
    (iso <= 3 && (1..=7).contains(&header.kind)).then_some(header)
}

/// A coordinate sequence of a geometry: the sequence of a point or a line, or one ring of a
/// polygon.
#[derive(Clone, Copy)]
pub(super) struct Sequence {
    pub header: Header,
    /// The index of the ring in its polygon, of a ring.
    pub ring: Option<usize>,
    /// The offset of the first coordinate and the count of coordinates.
    pub start: usize,
    pub count: usize,
}

impl Sequence {
    /// The offset of number `n` of coordinate `i`.
    pub fn at(&self, i: usize, n: usize) -> usize {
        self.start + (i * self.header.dimensions() + n) * 8
    }

    /// The x and y of coordinate `i` in `bytes`.
    pub fn xy(&self, bytes: &[u8], i: usize) -> (f64, f64) {
        (
            self.header.number(bytes, self.at(i, 0)),
            self.header.number(bytes, self.at(i, 1)),
        )
    }

    /// Writes number `n` of coordinate `i` in `bytes`, a copy of the bytes of the sequence.
    pub fn set(&self, bytes: &mut [u8], i: usize, n: usize, value: f64) {
        self.header.set(bytes, self.at(i, n), value);
    }
}

/// Calls `each` with the coordinate sequences of the geometry at `at` in `bytes`, in order.
/// Returns the offset after the geometry, or `None` for bytes that this reader does not know.
pub(super) fn sequences(
    bytes: &[u8],
    at: usize,
    each: &mut impl FnMut(&Sequence),
) -> Option<usize> {
    sequences_within(bytes, at, each, DEPTH)
}

/// The most collections that a geometry can have inside each other. Bytes with more are not
/// known, so the readers have a bounded depth for any bytes.
pub(super) const DEPTH: usize = 32;

fn sequences_within(
    bytes: &[u8],
    at: usize,
    each: &mut impl FnMut(&Sequence),
    depth: usize,
) -> Option<usize> {
    let header = header(bytes, at)?;
    let mut at = header.body;
    let mut run = |ring: Option<usize>, start: usize, count: usize| -> Option<usize> {
        let end = start.checked_add(count.checked_mul(8 * header.dimensions())?)?;
        (end <= bytes.len()).then(|| {
            each(&Sequence {
                header,
                ring,
                start,
                count,
            });
            end
        })
    };
    match header.kind {
        POINT => run(None, at, 1),
        LINE => run(None, at + 4, header.word(bytes, at)?),
        POLYGON => {
            let rings = header.word(bytes, at)?;
            at += 4;
            for ring in 0..rings {
                at = run(Some(ring), at + 4, header.word(bytes, at)?)?;
            }
            Some(at)
        }
        _ => {
            let parts = header.word(bytes, at)?;
            at += 4;
            for _ in 0..parts {
                // A multi geometry holds geometries of its kind only.
                let part = self::header(bytes, at)?.kind;
                if header.kind != COLLECTION && part != header.kind - 3 {
                    return None;
                }
                at = sequences_within(bytes, at, each, depth.checked_sub(1)?)?;
            }
            Some(at)
        }
    }
}

/// The byte ranges of the parts of the multi geometry or the collection at `at`.
pub(super) fn parts(bytes: &[u8], at: usize) -> Option<Vec<(usize, usize)>> {
    let header = header(bytes, at)?;
    let count = header.word(bytes, header.body)?;
    let (mut parts, mut at) = (Vec::new(), header.body + 4);
    for _ in 0..count {
        let end = sequences(bytes, at, &mut |_| {})?;
        parts.push((at, end));
        at = end;
    }
    Some(parts)
}

/// The count of the coordinates of the geometry of `bytes`. An empty point has none.
pub(super) fn count(bytes: &[u8]) -> Option<usize> {
    let mut total = 0;
    sequences(bytes, 0, &mut |s| {
        let empty = s.header.kind == POINT && {
            let (x, y) = s.xy(bytes, 0);
            x.is_nan() && y.is_nan()
        };
        total += if empty { 0 } else { s.count };
    })?;
    Some(total)
}

/// The bits of the numbers of coordinate `place` of a sequence, with `-0.0` normalized to `0.0`.
pub(super) fn coordinate_bits(bytes: &[u8], sequence: &Sequence, place: usize) -> [u64; 4] {
    let mut out = [0u64; 4];
    for (n, slot) in out
        .iter_mut()
        .enumerate()
        .take(sequence.header.dimensions())
    {
        *slot = (sequence.header.number(bytes, sequence.at(place, n)) + 0.0).to_bits();
    }
    out
}

/// Appends the numbers of coordinate `place` of a sequence.
pub(super) fn put_numbers(out: &mut Vec<u8>, bytes: &[u8], sequence: &Sequence, place: usize) {
    for n in 0..sequence.header.dimensions() {
        out.extend((sequence.header.number(bytes, sequence.at(place, n))).to_le_bytes());
    }
}

/// Appends a count and `count` coordinates of a sequence from coordinate `from`.
pub(super) fn put_coords(
    out: &mut Vec<u8>,
    bytes: &[u8],
    sequence: &Sequence,
    from: usize,
    count: usize,
) {
    put_count(out, count);
    for place in from..from + count {
        put_numbers(out, bytes, sequence, place);
    }
}

/// The unsigned area of the geometry of `bytes`: its polygons, less their holes.
pub(super) fn area(bytes: &[u8]) -> Option<f64> {
    let mut total = 0.0;
    sequences(bytes, 0, &mut |s| {
        let Some(ring) = s.ring else { return };
        let mut twice = 0.0;
        if s.count > 0 {
            // The offsets from the first point keep the digits that the products of
            // coordinates far from the origin lose.
            let (x0, y0) = s.xy(bytes, 0);
            let (mut px, mut py) = (0.0, 0.0);
            for i in 1..s.count {
                let (x, y) = s.xy(bytes, i);
                let (x, y) = (x - x0, y - y0);
                twice += px * y - x * py;
                (px, py) = (x, y);
            }
        }
        let area = twice.abs() / 2.0;
        total += if ring == 0 { area } else { -area };
    })?;
    Some(total)
}

/// The result of reading a geometry's bounding box.
#[derive(Clone, Copy)]
pub(super) enum Bounds {
    Box([f64; 4]),
    NonFinite,
    Invalid,
}

/// The bounding box of the geometry of `bytes` as `[min x, min y, max x, max y]`. A geometry
/// with no coordinates has a box that meets no other. A non-finite x or y (other than an empty
/// point's `(NaN, NaN)`) gives `Bounds::NonFinite`.
pub(super) fn bounds(bytes: &[u8]) -> Bounds {
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut non_finite = false;
    let known = sequences(bytes, 0, &mut |s| {
        for i in 0..s.count {
            let (x, y) = s.xy(bytes, i);
            if s.header.kind == POINT && x.is_nan() && y.is_nan() {
                continue;
            }
            if !(x.is_finite() && y.is_finite()) {
                non_finite = true;
                return;
            }
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    });
    match (known, non_finite) {
        (None, _) => Bounds::Invalid,
        (Some(_), true) => Bounds::NonFinite,
        (Some(_), false) => Bounds::Box(b),
    }
}

/// The distance between two boxes, which is 0 where they meet and no more than the distance
/// between the geometries inside them.
pub(super) fn apart(a: &[f64; 4], b: &[f64; 4]) -> f64 {
    let dx = (a[0] - b[2]).max(b[0] - a[2]).max(0.0);
    let dy = (a[1] - b[3]).max(b[1] - a[3]).max(0.0);
    dx.hypot(dy)
}

/// The greatest dimension of the parts of the geometry at `at`: 0 of points, 1 of lines, 2 of
/// polygons, and `None` of a collection without parts. Returns it with the offset after the
/// geometry.
pub(super) fn dimension(bytes: &[u8], at: usize) -> Option<(Option<u8>, usize)> {
    dimension_within(bytes, at, DEPTH)
}

fn dimension_within(bytes: &[u8], at: usize, depth: usize) -> Option<(Option<u8>, usize)> {
    let header = header(bytes, at)?;
    if header.kind == COLLECTION {
        let parts = header.word(bytes, header.body)?;
        let (mut greatest, mut at) = (None, header.body + 4);
        for _ in 0..parts {
            let (part, end) = dimension_within(bytes, at, depth.checked_sub(1)?)?;
            (greatest, at) = (greatest.max(part), end);
        }
        return Some((greatest, at));
    }
    let end = sequences(bytes, at, &mut |_| {})?;
    Some((Some(((header.kind - 1) % 3) as u8), end))
}

/// The greatest dimension of the geometry at 0 without walking non-collection bodies.
/// Assumes the caller has already validated the bytes.
pub(super) fn top_dimension(bytes: &[u8]) -> Option<Option<u8>> {
    let header = header(bytes, 0)?;
    if header.kind == COLLECTION {
        return dimension(bytes, 0).map(|(dim, _)| dim);
    }
    Some(Some(((header.kind - 1) % 3) as u8))
}

/// The bounding boxes of the geometries of one call, by the place of their bytes. The rows of
/// a join repeat the geometries of its smaller side, and each repeat is a view of the same
/// bytes, so its box is found here and not computed again.
pub(super) struct Boxes([(usize, usize, Bounds); 256]);

impl Default for Boxes {
    fn default() -> Self {
        Self([(0, 0, Bounds::Invalid); 256])
    }
}

impl Boxes {
    pub fn of(&mut self, bytes: &[u8]) -> Bounds {
        // The box of a point costs less than a lookup.
        if bytes.len() <= 64 {
            return bounds(bytes);
        }
        let key = (bytes.as_ptr() as usize, bytes.len());
        // The high bits of a product mix all the bits of the address. A geometry takes the
        // first free slot of four from there, or the first slot when the four are taken.
        let home = ((key.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize;
        for step in 0..4 {
            let slot = &mut self.0[(home + step) % 256];
            if (slot.0, slot.1) == key {
                return slot.2;
            }
            if slot.1 == 0 {
                *slot = (key.0, key.1, bounds(bytes));
                return slot.2;
            }
        }
        self.0[home] = (key.0, key.1, bounds(bytes));
        self.0[home].2
    }
}

/// Appends the header of a little-endian geometry of `kind` with the dimensions of `z` and `m`.
pub(super) fn put_header(out: &mut Vec<u8>, kind: u32, z: bool, m: bool) {
    out.push(1);
    let code = kind + 1000 * u32::from(z) + 2000 * u32::from(m);
    out.extend(code.to_le_bytes());
}

pub(super) fn put_count(out: &mut Vec<u8>, count: usize) {
    out.extend((count as u32).to_le_bytes());
}

pub(super) fn put_xy(out: &mut Vec<u8>, x: f64, y: f64) {
    out.extend(x.to_le_bytes());
    out.extend(y.to_le_bytes());
}

/// Appends the point at `x` and `y`. A point whose coordinates are not numbers is empty.
pub(super) fn put_point(out: &mut Vec<u8>, x: f64, y: f64) {
    put_header(out, POINT, false, false);
    put_xy(out, x, y);
}

/// Appends a line.
pub(super) fn put_line(out: &mut Vec<u8>, coords: impl ExactSizeIterator<Item = (f64, f64)>) {
    put_header(out, LINE, false, false);
    put_ring(out, coords);
}

/// Appends the ring of a polygon, which has no header.
pub(super) fn put_ring(out: &mut Vec<u8>, coords: impl ExactSizeIterator<Item = (f64, f64)>) {
    put_count(out, coords.len());
    for (x, y) in coords {
        put_xy(out, x, y);
    }
}

/// Appends the empty geometry of `kind`: a point whose coordinates are not numbers, or a
/// geometry with no parts.
pub(super) fn put_empty(out: &mut Vec<u8>, kind: u32) {
    if kind == POINT {
        put_point(out, f64::NAN, f64::NAN);
    } else {
        put_header(out, kind, false, false);
        put_count(out, 0);
    }
}

/// The coordinates of a sequence of `count` coordinates at `at`, and the offset after them.
fn coords(
    bytes: &[u8],
    h: &Header,
    at: usize,
    count: usize,
) -> Option<(Vec<geo_types::Coord>, usize)> {
    let end = at.checked_add(count.checked_mul(8 * h.dimensions())?)?;
    if end > bytes.len() {
        return None;
    }
    let coords = (0..count).map(|i| {
        let at = at + i * 8 * h.dimensions();
        geo_types::Coord {
            x: h.number(bytes, at),
            y: h.number(bytes, at + 8),
        }
    });
    Some((coords.collect(), end))
}

/// The geometry at `at` as a value of the `geo` crate, which has x and y only, with the offset
/// after it. An empty point is a collection without parts. A multi geometry and a collection
/// leave out their parts without coordinates, which add nothing and to which `geo` gives a
/// distance.
fn value_at(bytes: &[u8], at: usize, depth: usize) -> Option<(geo_types::Geometry, usize)> {
    use geo_types::{
        Geometry, GeometryCollection, LineString, MultiLineString, MultiPoint, MultiPolygon, Point,
        Polygon,
    };
    let h = header(bytes, at)?;
    let mut at = h.body;
    if h.kind == POINT {
        let (coords, end) = coords(bytes, &h, at, 1)?;
        let geometry = if coords[0].x.is_nan() && coords[0].y.is_nan() {
            Geometry::GeometryCollection(GeometryCollection::default())
        } else {
            Geometry::Point(Point(coords[0]))
        };
        return Some((geometry, end));
    }
    let count = h.word(bytes, at)?;
    at += 4;
    let geometry = match h.kind {
        LINE => {
            let (coords, end) = coords(bytes, &h, at, count)?;
            at = end;
            Geometry::LineString(LineString(coords))
        }
        POLYGON => {
            let mut rings = Vec::new();
            for _ in 0..count {
                let (coords, end) = coords(bytes, &h, at + 4, h.word(bytes, at)?)?;
                at = end;
                rings.push(LineString(coords));
            }
            let mut rings = rings.into_iter();
            let exterior = rings.next().unwrap_or_else(|| LineString(Vec::new()));
            Geometry::Polygon(Polygon::new(exterior, rings.collect()))
        }
        _ => {
            let mut parts = Vec::new();
            for _ in 0..count {
                let (part, end) = value_at(bytes, at, depth.checked_sub(1)?)?;
                at = end;
                if !geo::HasDimensions::is_empty(&part) {
                    parts.push(part);
                }
            }
            let parts = parts.into_iter();
            match h.kind {
                4 => Geometry::MultiPoint(MultiPoint(
                    parts.filter_map(|part| part.try_into().ok()).collect(),
                )),
                5 => Geometry::MultiLineString(MultiLineString(
                    parts.filter_map(|part| part.try_into().ok()).collect(),
                )),
                6 => Geometry::MultiPolygon(MultiPolygon(
                    parts.filter_map(|part| part.try_into().ok()).collect(),
                )),
                _ => Geometry::GeometryCollection(GeometryCollection(parts.collect())),
            }
        }
    };
    Some((geometry, at))
}

/// The geometry of `bytes` as a value of the `geo` crate.
pub(super) fn value(bytes: &[u8]) -> Option<geo_types::Geometry> {
    value_at(bytes, 0, DEPTH).map(|(geometry, _)| geometry)
}

fn put_polygon(out: &mut Vec<u8>, polygon: &geo_types::Polygon) {
    put_header(out, POLYGON, false, false);
    let rings = std::iter::once(polygon.exterior()).chain(polygon.interiors());
    let rings: Vec<_> = rings.filter(|ring| !ring.0.is_empty()).collect();
    // A polygon without an outer ring has no rings.
    let count = if polygon.exterior().0.is_empty() {
        0
    } else {
        rings.len()
    };
    put_count(out, count);
    for ring in &rings[..count] {
        put_ring(out, ring.0.iter().map(|c| (c.x, c.y)));
    }
}

/// Appends the well-known binary of a value of the `geo` crate.
pub(super) fn put_value(out: &mut Vec<u8>, geometry: &geo_types::Geometry) {
    use geo_types::Geometry;
    let parts = |out: &mut Vec<u8>, kind: u32, count: usize| {
        put_header(out, kind, false, false);
        put_count(out, count);
    };
    match geometry {
        Geometry::Point(point) => put_point(out, point.x(), point.y()),
        Geometry::Line(line) => put_line(out, [line.start.x_y(), line.end.x_y()].into_iter()),
        Geometry::LineString(line) => put_line(out, line.0.iter().map(|c| (c.x, c.y))),
        Geometry::Polygon(polygon) => put_polygon(out, polygon),
        Geometry::Rect(rect) => put_polygon(out, &rect.to_polygon()),
        Geometry::Triangle(triangle) => put_polygon(out, &triangle.to_polygon()),
        Geometry::MultiPoint(points) => {
            parts(out, MULTIPOINT, points.0.len());
            (points.0.iter()).for_each(|point| put_point(out, point.x(), point.y()));
        }
        Geometry::MultiLineString(lines) => {
            parts(out, MULTILINE, lines.0.len());
            for line in &lines.0 {
                put_line(out, line.0.iter().map(|c| (c.x, c.y)));
            }
        }
        Geometry::MultiPolygon(polygons) => {
            parts(out, MULTIPOLYGON, polygons.0.len());
            polygons
                .0
                .iter()
                .for_each(|polygon| put_polygon(out, polygon));
        }
        Geometry::GeometryCollection(collection) => {
            parts(out, COLLECTION, collection.0.len());
            collection.0.iter().for_each(|part| put_value(out, part));
        }
    }
}
