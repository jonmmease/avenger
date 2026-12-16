//! Exact conversions at a decimal boundary. A floating token still has
//! its original digits. A value in an inferred FLOAT64 array has already
//! rounded to binary64, so scaling the token would give a different answer.
use super::Ty;
use crate::library::error::value_err;
use datafusion::{arrow::datatypes::i256, common::ScalarValue};

use datafusion::{
    arrow::{
        array::{AsArray, Decimal128Array, Decimal256Array},
        datatypes::{DataType, Float64Type},
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use std::sync::{Arc, LazyLock};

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

/// Arrow's string cast cannot read every decimal exponent. A quoted
/// decimal literal must be exactly representable, unlike a float token
/// converted to the type of another argument.
pub(crate) fn scientific_literal(text: &str, ty: &Ty) -> Option<ScalarValue> {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E'])?;
    let exponent = exponent.parse::<i64>().ok()?;
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = whole.bytes().chain(fraction.bytes());
    if mantissa.is_empty() || mantissa == "." || !digits.clone().all(|d| d.is_ascii_digit()) {
        return None;
    }
    let trailing = digits.rev().take_while(|&d| d == b'0').count();
    if trailing < whole.len() + fraction.len()
        && exponent < fraction.len() as i64 - trailing as i64 - i64::from(scale(ty))
    {
        return None;
    }
    from_token(unsigned, text.starts_with('-'), ty)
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

/// A decimal-to-double cast through the unscaled integer rounds twice.
/// Parse the exact decimal string to get one correctly rounded float.
pub(crate) fn to_float(value: Expr) -> Expr {
    super::cast(super::cast(value, DataType::Utf8), DataType::Float64)
}

pub(crate) fn to_decimal(value: Expr, ty: &DataType, safe: bool) -> Expr {
    let fun = if safe { &SAFE_DECIMAL } else { &DECIMAL };
    fun.call(vec![
        super::cast(value, DataType::Float64),
        super::cast(super::null(), ty.clone()),
    ])
}
pub(super) static DECIMAL: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| converter(false));
pub(super) static SAFE_DECIMAL: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| converter(true));
fn converter(safe: bool) -> Arc<ScalarUDF> {
    Arc::new(ScalarUDF::new_from_impl(DecimalCast {
        safe,
        signature: Signature::any(2, Volatility::Immutable),
    }))
}
#[derive(Debug, PartialEq, Eq, Hash)]
struct DecimalCast {
    safe: bool,
    signature: Signature,
}
impl ScalarUDFImpl for DecimalCast {
    fn name(&self) -> &str {
        if self.safe {
            "$safe_decimal"
        } else {
            "$decimal"
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(types[1].clone())
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(
                datafusion::arrow::array::new_empty_array(args.return_field.data_type()),
            ));
        }
        let input = args.args[0].to_array(1)?;
        let target = args.return_field.data_type();
        let Some(ty) = Ty::of_arrow(target) else {
            return exec_err!("Invalid decimal type {target}");
        };
        let mut values = input.as_primitive::<Float64Type>().iter().map(|x| match x {
            None => Ok(None),
            Some(x) => match from_float(x, &ty) {
                Some(value) => Ok(Some(value)),
                None if self.safe => Ok(None),
                None => value_err!("Cannot cast {x} to {ty}"),
            },
        });
        let array: datafusion::arrow::array::ArrayRef = match target {
            DataType::Decimal128(p, s) => {
                let a = values
                    .by_ref()
                    .map(|v| {
                        v.map(|x| match x {
                            Some(ScalarValue::Decimal128(n, ..)) => n,
                            _ => None,
                        })
                    })
                    .collect::<Result<Decimal128Array>>()?;
                Arc::new(a.with_precision_and_scale(*p, *s)?)
            }
            DataType::Decimal256(p, s) => {
                let a = values
                    .map(|v| {
                        v.map(|x| match x {
                            Some(ScalarValue::Decimal256(n, ..)) => n,
                            _ => None,
                        })
                    })
                    .collect::<Result<Decimal256Array>>()?;
                Arc::new(a.with_precision_and_scale(*p, *s)?)
            }
            _ => return exec_err!("Invalid decimal type {target}"),
        };
        super::columnar(array, &args.args[..1])
    }
}
