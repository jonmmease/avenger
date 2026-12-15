//! Private JS envelope. The bound signature fixes the preorder of nodes.
//! Each node describes three 8-byte-aligned spans (validity, offsets, values).
use super::{
    columnar::{self, invalid, Buffers, Selection},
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

pub(super) struct Input<'a> {
    pub ty: &'a ValueType,
    pub array: ArrayRef,
    pub broadcast: bool,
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
    let mut bytes = vec![0; 32 * (1 + inputs.len())];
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
    put(&mut bytes, 4, inputs.len());
    let single = Selection {
        start: 0,
        len: 1,
        rows: None,
    };
    for (i, input) in inputs.iter().enumerate() {
        let range = if input.broadcast { &single } else { sel };
        let b = Buffers::gather(
            input.ty,
            &input.array,
            range,
            limit.checked_sub(bytes.len()).ok_or_else(invalid)?,
        )?;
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
    for (i, want) in [REPLY as usize + phase, 0, n, 1, 1, 0, bytes.len(), 0, n]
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
    let mut r = Reader { bytes, cursor: 64 };
    let nulls = columnar::validity(r.span(10)?, n, word(bytes, 9)?)?;
    let offsets = r.span(12)?;
    let values = r.span(14)?;
    if r.cursor != bytes.len() {
        return Err(invalid());
    }
    columnar::array(ty, n, nulls, offsets, values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::arrow::array::Float64Array;

    #[test]
    fn sliced_numeric_packet_is_canonical_and_checked() {
        let a = Float64Array::from(vec![Some(99.), Some(2.), None, Some(3.), Some(42.)]);
        let input = Input {
            ty: &ValueType::Float64,
            array: Arc::new(a.slice(1, 3)),
            broadcast: false,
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
