//! Private JS envelope. The bound signature fixes the preorder of nodes.
//! Each node describes three 8-byte-aligned spans (validity, offsets, values).
use super::{
    columnar::{self, invalid, Selection},
    *,
};
use datafusion::arrow::array::ArrayRef;
pub(super) const TARGET: usize = 8 << 20;
const REPLY: u32 = 1 << 31;
const WORDS: usize = 8;

fn put(data: &mut [u8], i: usize, x: usize) {
    data[4 * i..4 * i + 4].copy_from_slice(&(x as u32).to_le_bytes());
}
fn word(data: &[u8], i: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(
        data.get(4 * i..4 * i + 4)
            .ok_or_else(invalid)?
            .try_into()
            .unwrap(),
    ) as usize)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    Column,
    // Scalar SQL literals are materialized once per row by the bridge.
    Broadcast,
    // NOT AGGREGATE arguments are materialized once per callback.
    Constant,
}

pub(super) struct Input<'a> {
    pub ty: &'a ValueType,
    pub array: ArrayRef,
    pub shape: Shape,
}

// Minimum bytes that will coexist in the bridge. Struct children have
// positions even under null parents. List contents, masks and variable
// values are charged as they grow by the JS builder.
fn minimum(ty: &ValueType, n: u64) -> u64 {
    match ty {
        ValueType::Boolean => n.div_ceil(8),
        ValueType::Int64 | ValueType::Float64 | ValueType::Timestamp => n * 8,
        ValueType::Date => n * 4,
        ValueType::Numeric => n * 16,
        ValueType::BigNumeric => n * 32,
        ValueType::String | ValueType::Bytes => (n + 1) * 4,
        ValueType::Array(child) => (n + 1) * 4 + minimum(child, 0),
        ValueType::Struct(fields) => fields.iter().map(|(_, ty)| minimum(ty, n)).sum(),
    }
}

pub(super) fn preflight(input: &[u8], def: &Definition, rows: usize) -> Result<()> {
    let held = input.len() as u64;
    let isolated = if def.kind == Kind::Scalar {
        0
    } else {
        held.checked_sub(32 * (1 + word(input, 4)? as u64) + word(input, 5)? as u64)
            .ok_or_else(invalid)?
    };
    // Aggregate init/update/merge produce state, finalize a single cell.
    let n = match word(input, 0)? {
        0 => rows as u64,
        4 => 1,
        _ if held + isolated > 96 << 20 => {
            return exec_err!("JavaScript call exceeds the bridge memory budget")
        }
        _ => return Ok(()),
    };
    let builder = minimum(&def.output, n);
    let result = builder + 32 * (1 + columnar::nodes(&def.output) as u64);
    if result > MAX_BYTES as u64 || held + isolated + builder + result > 96 << 20 {
        return exec_err!("JavaScript call exceeds the bridge memory budget");
    }
    Ok(())
}

pub(super) fn request(inputs: &[Input<'_>], sel: &Selection<'_>, limit: usize) -> Result<Vec<u8>> {
    encode(inputs, sel, limit, 0, &[])
}
pub(super) fn encode(
    inputs: &[Input<'_>],
    sel: &Selection<'_>,
    limit: usize,
    phase: usize,
    states: &[&[u8]],
) -> Result<Vec<u8>> {
    let nodes = inputs
        .iter()
        .map(|input| columnar::nodes(input.ty))
        .sum::<usize>();
    if nodes > 1024 {
        return Err(invalid());
    }
    let mut bytes = vec![0; 32 * (1 + nodes)];
    put(&mut bytes, 0, phase);
    if !states.is_empty() {
        let base = bytes.len();
        bytes.extend((states.len() as u32).to_le_bytes());
        for state in states {
            if bytes.len() + 4 + state.len() > limit {
                return Err(invalid());
            }
            bytes.extend((state.len() as u32).to_le_bytes());
            bytes.extend_from_slice(state);
        }
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let used = bytes.len() - base;
        put(&mut bytes, 5, used);
    }
    if bytes.len() > limit {
        return Err(invalid());
    }

    put(&mut bytes, 2, sel.len);
    put(&mut bytes, 3, inputs.len());
    put(&mut bytes, 4, nodes);
    let single = Selection {
        start: 0,
        len: 1,
        rows: None,
    };
    let mut tree = columnar::Tree {
        buffers: Vec::with_capacity(nodes),
        left: crate::nested::LIMIT,
        bytes: limit - bytes.len(),
    };
    for input in inputs {
        let before = tree.left;
        tree.gather(
            input.ty,
            &input.array,
            if input.shape == Shape::Column {
                sel
            } else {
                &single
            },
        )?;
        if input.shape == Shape::Broadcast {
            let repeated = (before - tree.left)
                .checked_mul(sel.len.saturating_sub(1))
                .ok_or_else(invalid)?;
            tree.left = tree.left.checked_sub(repeated).ok_or_else(invalid)?;
        }
    }
    if tree.buffers.len() != nodes {
        return Err(invalid());
    }
    for (i, b) in tree.buffers.into_iter().enumerate() {
        let base = WORDS * (i + 1);
        put(&mut bytes, base, b.len);
        put(&mut bytes, base + 1, b.nulls);
        for (slot, buffer) in [b.validity, b.offsets, b.values].into_iter().enumerate() {
            if buffer.is_empty() {
                continue;
            }
            let pos = bytes.len();
            let end = (pos + buffer.len()).next_multiple_of(8);
            if end > limit {
                return Err(invalid());
            }
            put(&mut bytes, base + 2 + slot * 2, pos);
            put(&mut bytes, base + 3 + slot * 2, buffer.len());
            bytes.extend(buffer);
            bytes.resize(end, 0);
        }
    }
    let total = bytes.len();
    put(&mut bytes, 6, total);
    Ok(bytes)
}

struct Reader<'a> {
    bytes: &'a [u8],
    cursor: usize,
}
impl<'a> Reader<'a> {
    fn span(&mut self, i: usize) -> Result<&'a [u8]> {
        let start = word(self.bytes, i)?;
        let len = word(self.bytes, i + 1)?;
        if len == 0 && start == 0 {
            return Ok(&[]);
        }
        if start != self.cursor || len == 0 || len > self.bytes.len() - start {
            return Err(invalid());
        }
        let end = start + len;
        self.cursor = end.next_multiple_of(8);
        if self.cursor > self.bytes.len() || self.bytes[end..self.cursor].iter().any(|b| *b != 0) {
            return Err(invalid());
        }
        Ok(&self.bytes[start..end])
    }
}

pub(super) fn result(bytes: &[u8], ty: &ValueType, n: usize) -> Result<ArrayRef> {
    decode(bytes, ty, n, 0)
}

pub(super) fn state(bytes: &[u8], phase: usize) -> Result<&[u8]> {
    if bytes.len() < 40 || bytes.len() > MAX_BYTES {
        return Err(invalid());
    }
    for (i, want) in [
        REPLY as usize + phase,
        0,
        0,
        0,
        0,
        bytes.len() - 32,
        bytes.len(),
        0,
        1,
    ]
    .into_iter()
    .enumerate()
    {
        if word(bytes, i)? != want {
            return Err(invalid());
        }
    }
    let n = word(bytes, 9)?;
    if n > bytes.len() - 40
        || 40 + n.next_multiple_of(8) != bytes.len()
        || bytes[40 + n..].iter().any(|x| *x != 0)
    {
        return Err(invalid());
    }
    Ok(&bytes[40..40 + n])
}

pub(super) fn decode(bytes: &[u8], ty: &ValueType, n: usize, phase: usize) -> Result<ArrayRef> {
    let nodes = columnar::nodes(ty);
    for (i, want) in [REPLY as usize + phase, 0, n, 1, nodes, 0, bytes.len(), 0, n]
        .into_iter()
        .enumerate()
    {
        if word(bytes, i)? != want {
            return Err(invalid());
        }
    }
    if bytes.len() < 64 || bytes.len() > MAX_BYTES || n > 1_000_000 {
        return Err(invalid());
    }
    let cursor = 32 * (1 + nodes);
    if cursor > bytes.len() {
        return Err(invalid());
    }
    let mut r = Reader { bytes, cursor };
    let mut next = 1;
    let mut left = crate::nested::LIMIT;
    let out = r.array(ty, n, &mut next, &mut left, None)?;
    if r.cursor != bytes.len() || next != nodes + 1 {
        return Err(invalid());
    }
    Ok(out)
}
impl Reader<'_> {
    fn array(
        &mut self,
        ty: &ValueType,
        n: usize,
        node: &mut usize,
        left: &mut usize,
        parent: Option<&datafusion::arrow::buffer::NullBuffer>,
    ) -> Result<ArrayRef> {
        use datafusion::arrow::{
            array::{ListArray, StructArray},
            buffer::OffsetBuffer,
        };
        let base = *node * WORDS;
        *node += 1;
        if n > 1_000_000 || word(self.bytes, base)? != n {
            return Err(invalid());
        }
        let nulls = columnar::validity(self.span(base + 2)?, n, word(self.bytes, base + 1)?)?;
        if let Some(mask) = parent {
            if !nulls.as_ref().is_some_and(|b| b.contains(mask)) {
                return Err(invalid());
            }
        }
        let offsets = self.span(base + 4)?;
        let values = self.span(base + 6)?;
        match ty {
            ValueType::Array(child) => {
                if !values.is_empty() || offsets.len() != 4 * (n + 1) || word(offsets, 0)? != 0 {
                    return Err(invalid());
                }
                let mut indices = Vec::with_capacity(n + 1);
                indices.push(0i32);
                for i in 0..n {
                    let end = word(offsets, i + 1)?;
                    let start = indices[i] as usize;
                    if end < start
                        || end > *left
                        || (nulls.as_ref().is_some_and(|m| m.is_null(i)) && end != start)
                    {
                        return Err(invalid());
                    }
                    indices.push(end as i32);
                }
                let len = indices[n] as usize;
                *left -= len;
                let array = self.array(child, len, node, left, None)?;
                let DataType::List(field) = ty.arrow() else {
                    unreachable!()
                };
                Ok(Arc::new(ListArray::try_new(
                    field,
                    OffsetBuffer::new(indices.into()),
                    array,
                    nulls,
                )?))
            }
            ValueType::Struct(fields) => {
                if !values.is_empty() || !offsets.is_empty() {
                    return Err(invalid());
                }
                *left = left
                    .checked_sub(n.checked_mul(fields.len()).ok_or_else(invalid)?)
                    .ok_or_else(invalid)?;
                let columns = fields
                    .iter()
                    .map(|(_, t)| self.array(t, n, node, left, nulls.as_ref()))
                    .collect::<Result<Vec<_>>>()?;
                let DataType::Struct(schema) = ty.arrow() else {
                    unreachable!()
                };
                Ok(Arc::new(StructArray::try_new(schema, columns, nulls)?))
            }
            _ => columnar::array(ty, n, nulls, offsets, values),
        }
    }
}

/// A table reply starts with a checked directory and a padded u32 map.
/// Each following field is a normal one-column packet with the same M.
pub(super) fn table(
    bytes: &[u8],
    layout: &relation::Layout,
    rows: usize,
) -> Result<relation::Reply> {
    use datafusion::arrow::array::UInt32Array;
    let n = word(bytes, 2)?;
    let count = layout.outputs.len();
    if bytes.len() > MAX_BYTES
        || n > relation::MAX_ROWS
        || word(bytes, 0)? != REPLY as usize + 5
        || word(bytes, 1)? != usize::from(layout.gather)
        || word(bytes, 3)? != count
        || word(bytes, 4)? != bytes.len()
        || word(bytes, 5)? != 0
    {
        return Err(invalid());
    }
    let aligned = |end: usize| -> Result<usize> {
        let next = end.next_multiple_of(8);
        if bytes
            .get(end..next)
            .ok_or_else(invalid)?
            .iter()
            .any(|b| *b != 0)
        {
            return Err(invalid());
        }
        Ok(next)
    };
    let mut cursor = aligned(24 + 4 * count)?;
    let indices = if layout.gather {
        let end = cursor + 4 * n;
        let values = bytes
            .get(cursor..end)
            .ok_or_else(invalid)?
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect::<Vec<_>>();
        cursor = aligned(end)?;
        Some(UInt32Array::from(values))
    } else {
        None
    };
    let mut columns = vec![];
    for (i, (_, ty)) in layout.outputs.iter().enumerate() {
        let length = word(bytes, 6 + i)?;
        let end = cursor.checked_add(length).ok_or_else(invalid)?;
        columns.push(result(bytes.get(cursor..end).ok_or_else(invalid)?, ty, n)?);
        cursor = end;
    }
    if cursor != bytes.len() {
        return Err(invalid());
    }
    let reply = relation::Reply { indices, columns };
    reply.validate(layout, rows)?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::arrow::array::Float64Array;

    #[test]
    fn nested_constant_is_charged_once_per_partition() {
        use datafusion::arrow::{array::ListArray, datatypes::Int64Type};
        let ty = ValueType::Array(Box::new(ValueType::Int64));
        let array = ListArray::from_iter_primitive::<Int64Type, _, _>([Some([Some(1), Some(2)])]);
        let encode = |shape| {
            request(
                &[Input {
                    ty: &ty,
                    array: Arc::new(array.clone()),
                    shape,
                }],
                &Selection {
                    start: 0,
                    len: crate::nested::LIMIT / 2 + 1,
                    rows: None,
                },
                TARGET,
            )
        };
        assert!(encode(Shape::Constant).is_ok());
        assert!(encode(Shape::Broadcast).is_err());
    }

    #[test]
    fn sliced_numeric_packet_is_canonical_and_checked() {
        let a = Float64Array::from(vec![Some(99.), Some(2.), None, Some(3.), Some(42.)]);
        let input = Input {
            ty: &ValueType::Float64,
            array: Arc::new(a.slice(1, 3)),
            shape: Shape::Column,
        };
        let mut packet = request(
            &[input],
            &Selection {
                start: 0,
                len: 3,
                rows: None,
            },
            TARGET,
        )
        .unwrap();
        let mut expected = vec![0; 96];
        for (i, x) in [0, 0, 3, 1, 1, 0, 96, 0, 3, 1, 64, 1, 0, 0, 72, 24]
            .into_iter()
            .enumerate()
        {
            put(&mut expected, i, x)
        }
        expected[64] = 5;
        expected[72..80].copy_from_slice(&2f64.to_le_bytes());
        expected[88..].copy_from_slice(&3f64.to_le_bytes());
        assert_eq!(packet, expected);
        put(&mut packet, 0, REPLY as usize);
        let read = |p: &[u8]| result(p, &ValueType::Float64, 3);
        assert_eq!(read(&packet).unwrap().null_count(), 1);
        for byte in [0, 4, 8, 16, 24, 32, 36, 40, 52, 56, 64, 65, 80] {
            let mut bad = packet.clone();
            bad[byte] ^= 1;
            assert!(read(&bad).is_err(), "{byte}");
        }
    }
}
