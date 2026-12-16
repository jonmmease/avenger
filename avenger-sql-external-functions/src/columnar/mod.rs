//! Normalized Arrow buffers. Offsets and bitmaps always start at row zero.
//! No guest addresses, packet offsets or engine-specific types live here.
mod tree;
use super::ValueType;
use datafusion::arrow::array::{BinaryBuilder, Date32Array, TimestampMicrosecondArray};
use datafusion::arrow::{
    array::{Decimal128Array, Decimal256Array},
    datatypes::{i256, Decimal128Type, Decimal256Type},
};
use datafusion::{
    arrow::{
        array::{
            Array, ArrayRef, AsArray, BooleanArray, Float64Array, Int64Array, StringViewBuilder,
        },
        buffer::{BooleanBuffer, NullBuffer},
        datatypes::{DataType, Float64Type, Int64Type},
    },
    common::{DataFusionError, Result},
};
use std::sync::Arc;
use tree::HIDDEN;
pub use tree::{nodes, Tree};

pub fn invalid() -> DataFusionError {
    DataFusionError::Execution("Invalid external function column or buffer limit exceeded".into())
}

pub struct Buffers {
    pub len: usize,
    pub nulls: usize,
    pub validity: Vec<u8>,
    pub offsets: Vec<u8>,
    pub values: Vec<u8>,
}

pub fn bit(bits: &[u8], i: usize) -> bool {
    bits[i / 8] & (1 << (i % 8)) != 0
}

fn bitmap(bits: &[u8], n: usize) -> Result<BooleanBuffer> {
    if bits.len() != n.div_ceil(8) || (n..bits.len() * 8).any(|i| bit(bits, i)) {
        return Err(invalid());
    }
    Ok(BooleanBuffer::new(bits.to_vec().into(), 0, n))
}

pub fn validity(bits: &[u8], n: usize, nulls: usize) -> Result<Option<NullBuffer>> {
    if nulls == 0 && bits.is_empty() {
        return Ok(None);
    }
    let buffer = NullBuffer::new(bitmap(bits, n)?);
    if nulls == 0 || buffer.null_count() != nulls {
        return Err(invalid());
    }
    Ok(Some(buffer))
}

pub struct Selection<'a> {
    pub start: usize,
    pub len: usize,
    pub rows: Option<&'a [usize]>,
}
impl Selection<'_> {
    pub fn index(&self, i: usize) -> usize {
        self.rows
            .map_or(self.start + i, |rows| rows[self.start + i])
    }
}

impl Buffers {
    fn gather(ty: &ValueType, a: &ArrayRef, sel: &Selection<'_>, limit: usize) -> Result<Self> {
        let n = sel.len;
        if n.div_ceil(8) > limit
            || !ty.accepts(a.data_type())
            || (0..n).any(|i| sel.index(i) != HIDDEN && sel.index(i) >= a.len())
        {
            return Err(invalid());
        }
        let mut b = Self {
            len: n,
            nulls: 0,
            validity: vec![],
            offsets: vec![],
            values: vec![],
        };
        if a.null_count() != 0 || sel.rows.is_some() {
            b.validity.resize(n.div_ceil(8), 0);
            for i in 0..n {
                if sel.index(i) != HIDDEN && a.is_valid(sel.index(i)) {
                    b.validity[i / 8] |= 1 << (i % 8)
                } else {
                    b.nulls += 1
                }
            }
            if b.nulls == 0 {
                b.validity.clear()
            }
        }
        let limit = limit.checked_sub(b.validity.len()).ok_or_else(invalid)?;
        let valid = |i| b.nulls == 0 || bit(&b.validity, i);
        macro_rules! fixed {
            ($t:ty) => {{
                if n > limit / 8 {
                    return Err(invalid());
                }
                let values = a.as_primitive::<$t>();
                if cfg!(target_endian = "little") && b.nulls == 0 && sel.rows.is_none() {
                    b.values.extend_from_slice(
                        &values.values().inner().as_slice()[8 * sel.start..8 * (sel.start + n)],
                    );
                } else {
                    b.values.reserve_exact(n * 8);
                    for i in 0..n {
                        b.values.extend(if valid(i) {
                            values.value(sel.index(i)).to_le_bytes()
                        } else {
                            [0; 8]
                        });
                    }
                }
            }};
        }
        match ty {
            ValueType::Numeric | ValueType::BigNumeric => {
                let wide = ty == &ValueType::BigNumeric;
                let width = if wide { 32 } else { 16 };
                if n > limit / width {
                    return Err(invalid());
                }
                b.values.reserve_exact(n * width);
                for i in 0..n {
                    if !valid(i) {
                        b.values.resize(b.values.len() + width, 0);
                        continue;
                    }
                    let row = sel.index(i);
                    match a.data_type() {
                        DataType::Decimal128(_, 9) if !wide => {
                            let x = a.as_primitive::<Decimal128Type>().value(row);
                            if x.unsigned_abs() >= 10u128.pow(38) {
                                return Err(invalid());
                            }
                            b.values.extend(x.to_le_bytes());
                        }
                        DataType::Decimal256(_, 38) if wide => {
                            let x = a.as_primitive::<Decimal256Type>().value(row);
                            if x.wrapping_abs() >= i256::from_i128(10).wrapping_pow(76)
                                || x == i256::MIN
                            {
                                return Err(invalid());
                            }
                            b.values.extend(x.to_le_bytes());
                        }
                        _ => crate::decimal::normalize(a, row, wide, &mut b.values)?,
                    }
                }
            }
            ValueType::Struct(_) | ValueType::Array(_) => {}
            ValueType::Int64 | ValueType::Float64 if ty.arrow() != *a.data_type() => {
                if n > limit / 8 {
                    return Err(invalid());
                }
                b.values.reserve_exact(n * 8);
                // Cast only selected, visible values. Reject overflows even if a
                // nullable cast would normally turn them into null.
                use datafusion::common::ScalarValue;
                for i in 0..n {
                    if !valid(i) {
                        b.values.extend([0u8; 8]);
                        continue;
                    }
                    let x = ScalarValue::try_from_array(a, sel.index(i))?.cast_to(&ty.arrow())?;
                    match x {
                        ScalarValue::Int64(Some(x)) => b.values.extend(x.to_le_bytes()),
                        ScalarValue::Float64(Some(x)) => b.values.extend(x.to_le_bytes()),
                        _ => return Err(invalid()),
                    }
                }
            }
            ValueType::Float64 => fixed!(Float64Type),
            ValueType::Int64 => fixed!(Int64Type),
            ValueType::Boolean => {
                if n.div_ceil(8) > limit {
                    return Err(invalid());
                }
                b.values.resize(n.div_ceil(8), 0);
                for i in 0..n {
                    if valid(i) && a.as_boolean().value(sel.index(i)) {
                        b.values[i / 8] |= 1 << (i % 8)
                    }
                }
            }
            ValueType::Date | ValueType::Timestamp => {
                let date = ty == &ValueType::Date;
                let width = if date { 4 } else { 8 };
                if n > limit / width {
                    return Err(invalid());
                }
                b.values.reserve_exact(n * width);
                use datafusion::arrow::datatypes::*;
                for i in 0..n {
                    if !valid(i) {
                        b.values.resize(b.values.len() + width, 0);
                        continue;
                    }
                    let row = sel.index(i);
                    if date {
                        let d = match a.data_type() {
                            DataType::Date32 => a.as_primitive::<Date32Type>().value(row) as i64,
                            DataType::Date64 => {
                                let ms = a.as_primitive::<Date64Type>().value(row);
                                if ms % 86400000 != 0 {
                                    return Err(invalid());
                                }
                                ms / 86400000
                            }
                            _ => return Err(invalid()),
                        };
                        b.values.extend(crate::time::day(d)?.to_le_bytes());
                    } else {
                        let us = match a.data_type() {
                            DataType::Timestamp(TimeUnit::Second, _) => a
                                .as_primitive::<TimestampSecondType>()
                                .value(row)
                                .checked_mul(1_000_000),
                            DataType::Timestamp(TimeUnit::Millisecond, _) => a
                                .as_primitive::<TimestampMillisecondType>()
                                .value(row)
                                .checked_mul(1000),
                            DataType::Timestamp(TimeUnit::Microsecond, _) => {
                                Some(a.as_primitive::<TimestampMicrosecondType>().value(row))
                            }
                            DataType::Timestamp(TimeUnit::Nanosecond, _) => {
                                let ns = a.as_primitive::<TimestampNanosecondType>().value(row);
                                (ns % 1000 == 0).then_some(ns / 1000)
                            }
                            _ => None,
                        }
                        .ok_or_else(invalid)?;
                        b.values.extend(crate::time::instant(us)?.to_le_bytes());
                    }
                }
            }
            ValueType::String | ValueType::Bytes => {
                let room = limit.checked_sub((n + 1) * 4).ok_or_else(invalid)?;
                b.offsets.reserve_exact((n + 1) * 4);
                b.offsets.extend(0i32.to_le_bytes());
                for i in 0..n {
                    if valid(i) {
                        let row = sel.index(i);
                        let bytes = match a.data_type() {
                            DataType::Utf8 => a.as_string::<i32>().value(row).as_bytes(),
                            DataType::LargeUtf8 => a.as_string::<i64>().value(row).as_bytes(),
                            DataType::Utf8View => a.as_string_view().value(row).as_bytes(),
                            DataType::Binary => a.as_binary::<i32>().value(row),
                            DataType::LargeBinary => a.as_binary::<i64>().value(row),
                            DataType::BinaryView => a.as_binary_view().value(row),
                            DataType::FixedSizeBinary(_) => a.as_fixed_size_binary().value(row),
                            _ => return Err(invalid()),
                        };
                        if bytes.len() > room - b.values.len() {
                            return Err(invalid());
                        }
                        b.values.extend_from_slice(bytes);
                    }
                    b.offsets.extend((b.values.len() as i32).to_le_bytes());
                }
            }
        }
        Ok(b)
    }
}

/// Reconstruct only from checked, canonical slices. Guest bytes may be unaligned.
pub fn array(
    ty: &ValueType,
    n: usize,
    nulls: Option<NullBuffer>,
    offsets: &[u8],
    values: &[u8],
) -> Result<ArrayRef> {
    if nulls.as_ref().is_some_and(|m| m.len() != n) || n > crate::MAX_BYTES * 8 {
        return Err(invalid());
    }
    let valid = |i| nulls.as_ref().is_none_or(|b| b.is_valid(i));
    if !matches!(ty, ValueType::String | ValueType::Bytes) && !offsets.is_empty() {
        return Err(invalid());
    }
    macro_rules! numbers {
        ($t:ty,$a:ty) => {{
            let width = std::mem::size_of::<$t>();
            if n.checked_mul(width) != Some(values.len()) {
                return Err(invalid());
            }
            let mut data = Vec::with_capacity(n);
            for (i, bytes) in values.chunks_exact(width).enumerate() {
                if !valid(i) && bytes.iter().any(|x| *x != 0) {
                    return Err(invalid());
                }
                data.push(<$t>::from_le_bytes(bytes.try_into().unwrap()));
            }
            Arc::new(<$a>::new(data.into(), nulls))
        }};
    }
    Ok(match ty {
        ValueType::Numeric => {
            let data = numbers!(i128, Decimal128Array);
            data.validate_decimal_precision(38)?;
            Arc::new(Arc::unwrap_or_clone(data).with_precision_and_scale(38, 9)?)
        }
        ValueType::BigNumeric => {
            let data = numbers!(i256, Decimal256Array);
            data.validate_decimal_precision(76)?;
            Arc::new(Arc::unwrap_or_clone(data).with_precision_and_scale(76, 38)?)
        }
        ValueType::Array(_) | ValueType::Struct(_) => return Err(invalid()),
        ValueType::Int64 => numbers!(i64, Int64Array),
        ValueType::Float64 => numbers!(f64, Float64Array),
        ValueType::Boolean => {
            let data = bitmap(values, n)?;
            if (0..n).any(|i| !valid(i) && data.value(i)) {
                return Err(invalid());
            }
            Arc::new(BooleanArray::new(data, nulls))
        }
        ValueType::Date => {
            let a = numbers!(i32, Date32Array);
            for d in a.iter().flatten() {
                crate::time::day(d as i64)?;
            }
            a
        }
        ValueType::Timestamp => {
            let a = numbers!(i64, TimestampMicrosecondArray);
            for t in a.iter().flatten() {
                crate::time::instant(t)?;
            }
            Arc::new(Arc::unwrap_or_clone(a).with_timezone("UTC"))
        }
        ValueType::String | ValueType::Bytes => {
            if (n + 1).checked_mul(4) != Some(offsets.len()) || offsets[..4] != [0; 4] {
                return Err(invalid());
            }
            let mut start = 0;
            let mut out =
                StringViewBuilder::with_capacity(if ty == &ValueType::String { n } else { 0 });
            let mut binary = BinaryBuilder::with_capacity(
                if ty == &ValueType::Bytes { n } else { 0 },
                if ty == &ValueType::Bytes {
                    values.len()
                } else {
                    0
                },
            );
            for (i, bytes) in offsets[4..].chunks_exact(4).enumerate() {
                let end = u32::from_le_bytes(bytes.try_into().unwrap()) as usize;
                let span = values.get(start..end).ok_or_else(invalid)?;
                if valid(i) && ty == &ValueType::Bytes {
                    binary.append_value(span);
                } else if valid(i) {
                    out.append_value(std::str::from_utf8(span).map_err(|_| invalid())?);
                } else if span.is_empty() {
                    if ty == &ValueType::Bytes {
                        binary.append_null()
                    } else {
                        out.append_null()
                    }
                } else {
                    return Err(invalid());
                }
                start = end;
            }
            if start != values.len() {
                return Err(invalid());
            }
            if ty == &ValueType::Bytes {
                Arc::new(binary.finish())
            } else {
                Arc::new(out.finish())
            }
        }
    })
}
