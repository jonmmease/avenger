//! Composite monotonic stream provenance `(tick_id, pos)` encoded as sortable 16-byte
//! `FixedSizeBinary(16)` values.
//!
//! Each signed `i64` component is sign-flipped (`^ (1u64 << 63)`) and written big-endian so
//! unsigned bytewise lexicographic order matches Rust's `(i64, i64)` order identically. This lets
//! DataFusion's native `MAX` and `GREATEST` operate directly on `__avenger_origin` columns.

use datafusion::{
    arrow::{
        array::{FixedSizeBinaryArray, FixedSizeBinaryBuilder, Int64Array},
        datatypes::{DataType, Field},
    },
    common::ScalarValue,
};

/// Hidden provenance column injected into `STREAM_NEW(...)` scans for `INSERT INTO`.
pub const ORIGIN: &str = "__avenger_origin";

/// Byte width of an encoded [`Provenance`].
pub const ORIGIN_BYTES: i32 = 16;

/// Arrow field descriptor for [`ORIGIN`].
pub fn origin_field() -> Field {
    Field::new(ORIGIN, DataType::FixedSizeBinary(ORIGIN_BYTES), false)
}

/// Composite monotonic provenance `(tick_id, pos)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Provenance {
    pub tick_id: i64,
    pub pos: i64,
}

impl Provenance {
    pub const fn new(tick_id: i64, pos: i64) -> Self {
        Self { tick_id, pos }
    }

    /// Tick provenance for timer-only `INSERT INTO` statements without `STREAM_NEW`.
    pub const fn timer(tick_id: i64) -> Self {
        Self { tick_id, pos: 0 }
    }

    /// Tick provenance for reactive non-stream `INSERT INTO` statements and `STREAM_CHANGES`.
    pub const fn reactive(tick_id: i64) -> Self {
        Self {
            tick_id,
            pos: i64::MAX,
        }
    }

    /// Encode into sign-flipped big-endian 16 bytes so lexicographic order matches `Ord`.
    pub const fn encode(self) -> [u8; 16] {
        let t = ((self.tick_id as u64) ^ (1u64 << 63)).to_be_bytes();
        let p = ((self.pos as u64) ^ (1u64 << 63)).to_be_bytes();
        [
            t[0], t[1], t[2], t[3], t[4], t[5], t[6], t[7], p[0], p[1], p[2], p[3], p[4], p[5],
            p[6], p[7],
        ]
    }

    /// Decode from 16 sign-flipped big-endian bytes.
    pub fn decode(bytes: &[u8]) -> Self {
        debug_assert_eq!(bytes.len(), 16);
        let t = u64::from_be_bytes(bytes[0..8].try_into().expect("8 tick bytes"));
        let p = u64::from_be_bytes(bytes[8..16].try_into().expect("8 pos bytes"));
        Self {
            tick_id: (t ^ (1u64 << 63)) as i64,
            pos: (p ^ (1u64 << 63)) as i64,
        }
    }

    /// Convert to a DataFusion `ScalarValue::FixedSizeBinary(16, Some(...))`.
    pub fn scalar(self) -> ScalarValue {
        ScalarValue::FixedSizeBinary(ORIGIN_BYTES, Some(self.encode().to_vec()))
    }
}

/// Build a non-null `FixedSizeBinary(16)` array from [`Provenance`] values.
pub fn origin_array(iter: impl IntoIterator<Item = Provenance>) -> FixedSizeBinaryArray {
    let iter = iter.into_iter();
    let (lower, _) = iter.size_hint();
    let mut builder = FixedSizeBinaryBuilder::with_capacity(lower, ORIGIN_BYTES);
    for p in iter {
        builder
            .append_value(p.encode())
            .expect("16-byte provenance fits FixedSizeBinary(16)");
    }
    builder.finish()
}

/// Build a non-null `FixedSizeBinary(16)` array from already-encoded 16-byte slices.
pub fn origin_array_from_bytes(iter: impl IntoIterator<Item = [u8; 16]>) -> FixedSizeBinaryArray {
    let iter = iter.into_iter();
    let (lower, _) = iter.size_hint();
    let mut builder = FixedSizeBinaryBuilder::with_capacity(lower, ORIGIN_BYTES);
    for bytes in iter {
        builder
            .append_value(bytes)
            .expect("16-byte provenance fits FixedSizeBinary(16)");
    }
    builder.finish()
}

/// Build a `FixedSizeBinary(16)` array repeating `provenance` `len` times.
pub fn constant_origin_array(provenance: Provenance, len: usize) -> FixedSizeBinaryArray {
    let encoded = provenance.encode();
    let mut builder = FixedSizeBinaryBuilder::with_capacity(len, ORIGIN_BYTES);
    for _ in 0..len {
        builder
            .append_value(encoded)
            .expect("16-byte provenance fits FixedSizeBinary(16)");
    }
    builder.finish()
}

/// Build a `FixedSizeBinary(16)` array for host `avenger.events` rows carrying `(tick_id, host_seq)`.
pub fn host_origin_array(tick_id: i64, host_seq: &Int64Array) -> FixedSizeBinaryArray {
    origin_array(
        host_seq
            .values()
            .iter()
            .map(|&pos| Provenance::new(tick_id, pos)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_preserves_signed_lexicographic_order() {
        let samples = [
            Provenance::new(i64::MIN, i64::MIN),
            Provenance::new(i64::MIN, 0),
            Provenance::new(i64::MIN, i64::MAX),
            Provenance::new(-1, -1),
            Provenance::new(-1, 0),
            Provenance::new(0, i64::MIN),
            Provenance::new(0, 0),
            Provenance::new(0, 1),
            Provenance::new(0, i64::MAX),
            Provenance::new(1, 0),
            Provenance::new(1, 10),
            Provenance::new(1, 11),
            Provenance::new(1, i64::MAX),
            Provenance::new(i64::MAX, 0),
            Provenance::new(i64::MAX, i64::MAX),
        ];
        for pair in samples.windows(2) {
            assert!(pair[0] < pair[1]);
            assert!(
                pair[0].encode() < pair[1].encode(),
                "bytes out of order for {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
        for p in samples {
            assert_eq!(Provenance::decode(&p.encode()), p);
        }
    }
}
