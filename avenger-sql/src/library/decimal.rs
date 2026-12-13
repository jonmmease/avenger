//! Exact conversions at a decimal boundary. A floating token still has
//! its original digits. A value in an inferred FLOAT64 array has already
//! rounded to binary64, so scaling the token would give a different answer.
use super::Ty;
use datafusion::{arrow::datatypes::i256, common::ScalarValue};

fn decimal(value: i256, ty: &Ty) -> Option<ScalarValue> {
    match ty {
        Ty::Numeric if value.checked_abs()? < i256::from_i128(10i128.pow(38)) => {
            Some(ScalarValue::Decimal128(Some(value.to_i128()?), 38, 9))
        }
        Ty::BigNumeric if value.checked_abs()? < i256::from_i128(10).checked_pow(76)? => {
            Some(ScalarValue::Decimal256(Some(value), 76, 38))
        }
        _ => None,
    }
}

fn scale(ty: &Ty) -> i32 {
    if *ty == Ty::Numeric {
        9
    } else {
        38
    }
}

/// Integer significand times 5^scale, followed by one binary shift.
pub(crate) fn from_float(x: f64, ty: &Ty) -> Option<ScalarValue> {
    if !x.is_finite() {
        return None;
    }
    let bits = x.to_bits();
    let exponent = ((bits >> 52) & 2047) as i32;
    // Subnormal values round to zero even at scale 38.
    if exponent == 0 {
        return decimal(i256::ZERO, ty);
    }
    let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let scale = scale(ty);
    let shift = exponent - 1023 - 52 + scale;
    let n = i256::from_i128(i128::from(mantissa)) * i256::from_i128(5).checked_pow(scale as u32)?;
    let v = if shift >= 0 {
        let by = u8::try_from(shift).ok()?;
        if n > i256::MAX >> by {
            return None;
        }
        n << by
    } else if shift < -200 {
        // n has at most 142 bits.
        i256::ZERO
    } else {
        let by = (-shift) as u8;
        (n + (i256::ONE << (by - 1))) >> by
    };
    decimal(if x.is_sign_negative() { -v } else { v }, ty)
}

/// Round a scalar token once, using the first discarded digit. Parsing a
/// token through f64 first loses digits above the exact integer range.
pub(crate) fn from_token(text: &str, negative: bool, ty: &Ty) -> Option<ScalarValue> {
    let (digits, exponent) = match text.split_once(['e', 'E']) {
        Some((m, e)) => (
            m,
            e.parse::<i64>().unwrap_or(if e.starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            }),
        ),
        None => (text, 0),
    };
    let fraction = digits.split_once('.').map_or(0, |(_, f)| f.len());
    let digits = digits.replace('.', "");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return decimal(i256::ZERO, ty);
    }
    let keep =
        (digits.len() as i64 - fraction as i64 + i64::from(scale(ty))).saturating_add(exponent);
    if keep < 0 {
        return decimal(i256::ZERO, ty);
    }
    if keep > 76 {
        return None;
    }
    let keep = keep as usize;
    let mut n = i256::ZERO;
    for d in digits.bytes().chain(std::iter::repeat(b'0')).take(keep) {
        n = n * i256::from_i128(10) + i256::from_i128(i128::from(d - b'0'));
    }
    if digits.as_bytes().get(keep).is_some_and(|d| *d >= b'5') {
        n += i256::ONE;
    }
    decimal(if negative { -n } else { n }, ty)
}
