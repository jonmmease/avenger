//! Per-list arithmetic. Sums check overflow after cancellation.
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, ListArray, PrimitiveArray},
        datatypes::{
            i256, ArrowPrimitiveType, DataType, Decimal128Type, Decimal256Type,
            DurationMicrosecondType, Float64Type, Int64Type, IntervalMonthDayNano,
            IntervalMonthDayNanoType, IntervalUnit, IntervalYearMonthType, TimeUnit,
        },
    },
    common::{exec_err, Result},
};
use num_bigint::{BigInt, Sign};
use num_traits::{Signed, ToPrimitive};
use std::sync::Arc;

use super::kernel::range;

pub(super) fn reduce(list: &ListArray, avg: bool, safe: bool, ty: &DataType) -> Result<ArrayRef> {
    let rows = Rows {
        list,
        avg,
        safe,
        ty,
    };
    Ok(match list.value_type() {
        DataType::Int64 if avg => {
            rows.map::<Int64Type, Float64Type>(|it| mean(it.map(|i| i as f64)))?
        }
        DataType::Int64 => {
            rows.map::<Int64Type, Int64Type>(|it| it.map(i128::from).sum::<i128>().try_into().ok())?
        }
        DataType::Float64 => {
            rows.map::<Float64Type, Float64Type>(|it| if avg { mean(it) } else { float_sum(it) })?
        }
        DataType::Decimal128(..) => rows.map::<Decimal128Type, Decimal128Type>(|it| {
            let mut sum = i256::ZERO;
            let mut count = 0i128;
            for n in it {
                sum += i256::from_i128(n);
                count += 1;
            }
            if avg {
                let d = i256::from_i128(count);
                let rem = sum % d;
                sum /= d;
                if rem.wrapping_abs() * i256::from_i128(2) >= d {
                    sum += if rem < i256::ZERO {
                        -i256::ONE
                    } else {
                        i256::ONE
                    };
                }
            }
            sum.to_i128().filter(|v| v.unsigned_abs() < 10u128.pow(38))
        })?,
        DataType::Decimal256(..) => rows.map::<Decimal256Type, Decimal256Type>(|it| {
            let mut sum = BigInt::ZERO;
            let mut count = 0i64;
            for n in it {
                sum += BigInt::from_signed_bytes_le(&n.to_le_bytes());
                count += 1;
            }
            if avg {
                let rem = &sum % count;
                sum /= count;
                if rem.abs() * 2 >= BigInt::from(count) {
                    sum += rem.signum();
                }
            }
            if sum.bits() > 253 {
                return None;
            }
            let mut bytes = if sum.is_negative() {
                [255; 32]
            } else {
                [0; 32]
            };
            let v = sum.to_signed_bytes_le();
            bytes[..v.len()].copy_from_slice(&v);
            let n = i256::from_le_bytes(bytes);
            (n.wrapping_abs() < i256::from_i128(10).checked_pow(76)?).then_some(n)
        })?,
        DataType::Interval(IntervalUnit::YearMonth) if avg => rows
            .map::<IntervalYearMonthType, IntervalMonthDayNanoType>(|it| {
                let (total, count) = it.fold((0i128, 0i128), |(sum, count), v| {
                    (sum + i128::from(v), count + 1)
                });
                let months = total / count;
                if months.abs() > 120_000 {
                    return None;
                }
                let days = total % count * 30;
                let micros = days % count * 86_400_000_000 / count;
                Some(IntervalMonthDayNano::new(
                    months as i32,
                    (days / count) as i32,
                    (micros * 1000) as i64,
                ))
            })?,
        DataType::Interval(IntervalUnit::YearMonth) => rows
            .map::<IntervalYearMonthType, IntervalYearMonthType>(|it| {
                let sum = it.map(i128::from).sum::<i128>();
                (sum.abs() <= 120_000).then_some(sum as i32)
            })?,
        DataType::Duration(TimeUnit::Microsecond) => rows
            .map::<DurationMicrosecondType, DurationMicrosecondType>(|it| {
                let (total, count) = it.fold((0i128, 0i128), |(sum, count), v| {
                    (sum + i128::from(v), count + 1)
                });
                let us = if avg { total / count } else { total };
                (us.abs() <= 3_660_000i128 * 86_400_000_000).then_some(us as i64)
            })?,
        DataType::Interval(IntervalUnit::MonthDayNano) => {
            rows.map::<IntervalMonthDayNanoType, IntervalMonthDayNanoType>(|it| {
                let (mut months, mut days, mut nanos, mut count) = (0i128, 0i128, 0i128, 0i128);
                for v in it {
                    months += i128::from(v.months);
                    days += i128::from(v.days);
                    nanos += i128::from(v.nanoseconds);
                    count += 1;
                }
                if avg {
                    days += months % count * 30;
                    nanos += days % count * 86_400_000_000_000;
                    months /= count;
                    days /= count;
                    nanos = nanos / count / 1000 * 1000;
                }
                // GoogleSQL limits the month and day parts independently.
                // The Arrow nanosecond field has a tighter bound than SQL.
                if months.abs() > 120_000 || days.abs() > 3_660_000 {
                    return None;
                }
                Some(IntervalMonthDayNano::new(
                    months.try_into().ok()?,
                    days.try_into().ok()?,
                    nanos.try_into().ok()?,
                ))
            })?
        }
        _ => return exec_err!("Unsupported array reduction to {ty}"),
    })
}

struct Rows<'a> {
    list: &'a ListArray,
    ty: &'a DataType,
    avg: bool,
    safe: bool,
}

impl Rows<'_> {
    fn map<I: ArrowPrimitiveType, O: ArrowPrimitiveType>(
        &self,
        reduce: impl Fn(&mut dyn Iterator<Item = I::Native>) -> Option<O::Native>,
    ) -> Result<ArrayRef> {
        let values = self.list.values().as_primitive::<I>();
        let output = (0..self.list.len())
            .map(|row| {
                if self.list.is_null(row) {
                    return Ok(None);
                }
                let mut items = range(self.list, row)
                    .filter(|i| values.is_valid(*i))
                    .map(|i| values.value(i))
                    .peekable();
                if items.peek().is_none() {
                    return Ok(None);
                }
                let value = reduce(&mut items);
                if value.is_none() && !self.safe {
                    let name = if self.avg { "ARRAY_AVG" } else { "ARRAY_SUM" };
                    return Err(crate::library::error::value_error(format!(
                        "{name} overflow"
                    )));
                }
                Ok(value)
            })
            .collect::<Result<PrimitiveArray<O>>>()?;
        Ok(Arc::new(output.with_data_type(self.ty.clone())))
    }
}

// The GoogleSQL evaluator updates a running binary64 mean, including for
// integers. Order matters for cancellation, infinities and delta overflow.
fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut mean = 0.0;
    for (i, x) in values.enumerate() {
        let delta = x - mean;
        if !delta.is_finite() && x.is_finite() && mean.is_finite() {
            return None;
        }
        mean += delta / (i + 1) as f64;
    }
    Some(mean)
}

// A finite binary64 value is an integer multiple of 2^-1074. Summing those
// integers allows cancellation even after a partial sum would overflow.
fn float_sum(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut sum = BigInt::ZERO;
    let mut special = 0.0;
    for x in values {
        if !x.is_finite() {
            special += x;
            continue;
        }
        let bits = x.to_bits();
        let exponent = ((bits >> 52) & 2047) as usize;
        let mut mantissa = bits & ((1 << 52) - 1);
        if exponent > 0 {
            mantissa |= 1 << 52
        }
        let term = BigInt::from(mantissa) << exponent.saturating_sub(1);
        if x.is_sign_negative() {
            sum -= term
        } else {
            sum += term
        }
    }
    if !special.is_finite() {
        return Some(special);
    }
    let sign = if sum.sign() == Sign::Minus {
        1 << 63
    } else {
        0
    };
    let magnitude = sum.magnitude();
    let shift = magnitude.bits().saturating_sub(53);
    if shift > 2045 {
        return None;
    }
    if shift == 0 {
        return Some(f64::from_bits(sign | magnitude.to_u64()?));
    }
    // Keep the leading 53 bits. Round ties to even, allowing a carry
    // into the exponent. Reject exact sums beyond the largest finite value.
    let top = (magnitude >> shift).to_u64()?;
    let trailing = magnitude.trailing_zeros()?;
    if shift == 2045 && top == (1 << 53) - 1 && trailing < shift {
        return None;
    }
    let round = magnitude.bit(shift - 1) && (trailing < shift - 1 || top & 1 == 1);
    Some(f64::from_bits(
        sign | ((shift << 52) + top + u64::from(round)),
    ))
}
