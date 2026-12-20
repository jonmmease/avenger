//! A geometry as a tree of coordinate sequences, for the functions that give a geometry with
//! another layout than that of their argument: more or fewer points, parts, or numbers of a
//! point.

use std::sync::Arc;

use datafusion::{
    arrow::array::{ArrayRef, BinaryViewBuilder},
    common::Result,
};

use super::{
    kernel::{bytes, unknown},
    wkb::{self, header, COLLECTION, LINE, POINT, POLYGON},
};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shape {
    /// The kind of the geometry, 1 to 7: a point to a collection.
    pub kind: u32,
    pub z: bool,
    pub m: bool,
    pub body: Body,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Body {
    /// The numbers of the coordinates of a point or of a line. An empty point has none.
    Coords(Vec<f64>),
    /// The numbers of the coordinates of each ring of a polygon.
    Rings(Vec<Vec<f64>>),
    /// The parts of a multi geometry or of a collection.
    Parts(Vec<Shape>),
}

fn read(bytes: &[u8], at: usize, depth: usize) -> Option<(Shape, usize)> {
    let h = header(bytes, at)?;
    let numbers = |at: usize, count: usize| -> Option<(Vec<f64>, usize)> {
        let end = at.checked_add(count.checked_mul(8 * h.dimensions())?)?;
        let numbers = (at..end).step_by(8).map(|at| h.number(bytes, at));
        (end <= bytes.len()).then(|| (numbers.collect(), end))
    };
    let (body, end) = match h.kind {
        POINT => {
            let (mut point, end) = numbers(h.body, 1)?;
            if point[0].is_nan() && point[1].is_nan() {
                point.clear();
            }
            (Body::Coords(point), end)
        }
        LINE => {
            let (line, end) = numbers(h.body + 4, h.word(bytes, h.body)?)?;
            (Body::Coords(line), end)
        }
        POLYGON => {
            let (mut rings, mut at) = (Vec::new(), h.body + 4);
            for _ in 0..h.word(bytes, h.body)? {
                let (ring, end) = numbers(at + 4, h.word(bytes, at)?)?;
                rings.push(ring);
                at = end;
            }
            (Body::Rings(rings), at)
        }
        _ => {
            let (mut parts, mut at) = (Vec::new(), h.body + 4);
            for _ in 0..h.word(bytes, h.body)? {
                let (part, end) = read(bytes, at, depth.checked_sub(1)?)?;
                // A multi geometry holds geometries of its kind only.
                if h.kind != COLLECTION && part.kind != h.kind - 3 {
                    return None;
                }
                parts.push(part);
                at = end;
            }
            (Body::Parts(parts), at)
        }
    };
    let shape = Shape {
        kind: h.kind,
        z: h.z,
        m: h.m,
        body,
    };
    Some((shape, end))
}

impl Shape {
    /// The geometry of well-known binary.
    pub fn of(bytes: &[u8]) -> Result<Self> {
        match read(bytes, 0, wkb::DEPTH) {
            Some((shape, end)) if end == bytes.len() => Ok(shape),
            _ => unknown(),
        }
    }

    /// Whether every x and y coordinate of this geometry is finite.
    pub fn is_finite(&self) -> bool {
        let dims = self.dims();
        let coords_ok = |numbers: &[f64]| {
            numbers
                .chunks_exact(dims)
                .all(|c| c[0].is_finite() && c[1].is_finite())
        };
        match &self.body {
            Body::Coords(numbers) => coords_ok(numbers),
            Body::Rings(rings) => rings.iter().all(|ring| coords_ok(ring)),
            Body::Parts(parts) => parts.iter().all(Self::is_finite),
        }
    }

    /// Whether this geometry or any of its descendants have a Z and an M.
    pub fn effective_form(&self) -> (bool, bool) {
        let (mut z, mut m) = (self.z, self.m);
        if let Body::Parts(parts) = &self.body {
            for part in parts {
                let (pz, pm) = part.effective_form();
                (z, m) = (z || pz, m || pm);
            }
        }
        (z, m)
    }

    /// The geometry of `kind` without points.
    pub fn empty(kind: u32, z: bool, m: bool) -> Self {
        let body = match kind {
            POINT | LINE => Body::Coords(Vec::new()),
            POLYGON => Body::Rings(Vec::new()),
            _ => Body::Parts(Vec::new()),
        };
        Self { kind, z, m, body }
    }

    /// The count of the numbers of a coordinate.
    pub fn dims(&self) -> usize {
        2 + usize::from(self.z) + usize::from(self.m)
    }

    pub fn is_empty(&self) -> bool {
        match &self.body {
            Body::Coords(numbers) => numbers.is_empty(),
            Body::Rings(rings) => rings.iter().all(Vec::is_empty),
            Body::Parts(parts) => parts.iter().all(Self::is_empty),
        }
    }

    /// The geometry with a Z for `z` and an M for `m` in each of its parts: the number that a
    /// point has, or 0.
    pub fn with_form(self, z: bool, m: bool) -> Self {
        let (dims, has) = (self.dims(), (self.z, self.m));
        let fit = |numbers: Vec<f64>| -> Vec<f64> {
            let coordinate = |c: &[f64]| {
                let third = z.then(|| if has.0 { c[2] } else { 0.0 });
                let fourth = m.then(|| if has.1 { c[dims - 1] } else { 0.0 });
                [c[0], c[1]].into_iter().chain(third).chain(fourth)
            };
            numbers.chunks(dims).flat_map(coordinate).collect()
        };
        let body = match self.body {
            Body::Coords(numbers) => Body::Coords(fit(numbers)),
            Body::Rings(rings) => Body::Rings(rings.into_iter().map(fit).collect()),
            Body::Parts(parts) => {
                Body::Parts(parts.into_iter().map(|p| p.with_form(z, m)).collect())
            }
        };
        Self {
            kind: self.kind,
            z,
            m,
            body,
        }
    }

    /// Calls `each` with the numbers of each coordinate sequence in order, the kind of the
    /// geometry that has the sequence, and the count of the numbers of a coordinate.
    pub fn sequences_mut(&mut self, each: &mut impl FnMut(&mut Vec<f64>, u32, usize)) {
        let (kind, dims) = (self.kind, self.dims());
        match &mut self.body {
            Body::Coords(numbers) => each(numbers, kind, dims),
            Body::Rings(rings) => rings.iter_mut().for_each(|ring| each(ring, kind, dims)),
            Body::Parts(parts) => (parts.iter_mut()).for_each(|part| part.sequences_mut(each)),
        }
    }

    /// Appends the little-endian well-known binary of the geometry.
    pub fn write(&self, out: &mut Vec<u8>) {
        wkb::put_header(out, self.kind, self.z, self.m);
        let put = |out: &mut Vec<u8>, numbers: &[f64]| {
            numbers.iter().for_each(|n| out.extend(n.to_le_bytes()));
        };
        match &self.body {
            Body::Coords(numbers) if self.kind == POINT && numbers.is_empty() => {
                put(out, &[f64::NAN; 4][..self.dims()]);
            }
            Body::Coords(numbers) if self.kind == POINT => put(out, numbers),
            Body::Coords(numbers) => {
                wkb::put_count(out, numbers.len() / self.dims());
                put(out, numbers);
            }
            Body::Rings(rings) => {
                wkb::put_count(out, rings.len());
                for ring in rings {
                    wkb::put_count(out, ring.len() / self.dims());
                    put(out, ring);
                }
            }
            Body::Parts(parts) => {
                wkb::put_count(out, parts.len());
                parts.iter().for_each(|part| part.write(out));
            }
        }
    }
}

/// The geometries that `f` gives of the row and the geometry of the first argument of each row,
/// or `NULL` where the geometry is `NULL` or `f` gives none.
pub(super) fn shapes(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(usize, Shape) -> Result<Option<Shape>>,
) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        let shape = match bytes(&arrays[0], i) {
            Some(bytes) => f(i, Shape::of(bytes)?)?,
            None => None,
        };
        match shape {
            Some(shape) => {
                result.clear();
                shape.write(&mut result);
                out.append_value(&result);
            }
            None => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}
