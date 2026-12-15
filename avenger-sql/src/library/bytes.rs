//! GoogleSQL's bitwise operators on `BYTES`: `~` of each byte; `&`, `|` and `^` of the bytes of
//! two values of equal length, which fail on lengths that differ; and `<<` and `>>` of the bits of
//! the bytes as one big-endian number, which keep the length and fail on a negative offset.

use crate::library::error::value_err;
use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, BinaryArray},
        compute::cast,
        datatypes::{DataType, Int64Type},
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};

use super::lit_str;

/// The bitwise operator `op` (`~`, `&`, `|`, `^`, `<<` or `>>`) of the bytes `x` and, but for
/// `~`, `y`: bytes, or an `INT64` offset for a shift.
pub(crate) fn bytes_bitwise(op: &str, x: Expr, y: Option<Expr>) -> Expr {
    let mut args = vec![lit_str(op), x];
    args.extend(y);
    BYTES_BITWISE.call(args)
}

pub(super) static BYTES_BITWISE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(BytesBitwise {
        signature: Signature::variadic_any(Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct BytesBitwise {
    signature: Signature,
}

/// `bytes` shifted by `offset` bits, to the left when `left`, as one big-endian number of their
/// length.
fn shifted(bytes: &[u8], offset: usize, left: bool) -> Vec<u8> {
    let bits = bytes.len() * 8;
    let mut out = vec![0u8; bytes.len()];
    for to in 0..bits {
        let from = match left {
            true => to.checked_add(offset).filter(|&from| from < bits),
            false => to.checked_sub(offset),
        };
        if let Some(from) = from {
            if bytes[from / 8] & (0x80 >> (from % 8)) != 0 {
                out[to / 8] |= 0x80 >> (to % 8);
            }
        }
    }
    out
}

impl ScalarUDFImpl for BytesBitwise {
    fn name(&self) -> &str {
        "$bytes_bitwise"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Binary)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let rows = args.number_rows;
        let ColumnarValue::Scalar(op) = &args.args[0] else {
            return exec_err!("the operator of $bytes_bitwise is a literal");
        };
        let op = op.try_as_str().flatten().unwrap_or_default().to_string();
        let x = cast(&args.args[1].clone().into_array(rows)?, &DataType::Binary)?;
        let x = x.as_binary::<i32>();
        let y = args
            .args
            .get(2)
            .map(|y| y.clone().into_array(rows))
            .transpose()?;
        // The second operand, cast once: an offset of a shift, or the bytes of the others.
        let offsets = match (op.as_str(), &y) {
            ("<<" | ">>", Some(y)) => Some(cast(y, &DataType::Int64)?),
            _ => None,
        };
        let bytes = match (op.as_str(), &y) {
            ("<<" | ">>" | "~", _) | (_, None) => None,
            (_, Some(y)) => Some(cast(y, &DataType::Binary)?),
        };
        let mut out: Vec<Option<Vec<u8>>> = Vec::with_capacity(x.len());
        for row in 0..x.len() {
            let pick = |array: &ArrayRef| if array.len() == 1 { 0 } else { row };
            if x.is_null(row) || y.as_ref().is_some_and(|y| y.is_null(pick(y))) {
                out.push(None);
                continue;
            }
            let a = x.value(row);
            let value = match op.as_str() {
                "~" => a.iter().map(|byte| !byte).collect(),
                "<<" | ">>" => {
                    let y = offsets.as_ref().expect("an offset");
                    let offset = y.as_primitive::<Int64Type>().value(pick(y));
                    if offset < 0 {
                        return value_err!("Bitwise shift by negative offset.");
                    }
                    shifted(a, offset as usize, op == "<<")
                }
                _ => {
                    let y = bytes.as_ref().expect("a value");
                    let b = y.as_binary::<i32>().value(pick(y));
                    if a.len() != b.len() {
                        return value_err!(
                            "Bitwise binary operator for BYTES requires equal length of the inputs. Got {} bytes on the left hand side and {} bytes on the right hand side.",
                            a.len(),
                            b.len()
                        );
                    }
                    let combine: fn(u8, u8) -> u8 = match op.as_str() {
                        "&" => |a, b| a & b,
                        "|" => |a, b| a | b,
                        _ => |a, b| a ^ b,
                    };
                    a.iter().zip(b).map(|(a, b)| combine(*a, *b)).collect()
                }
            };
            out.push(Some(value));
        }
        let out: ArrayRef = Arc::new(BinaryArray::from_iter(out));
        super::columnar(out, &args.args)
    }
}

/// GoogleSQL uses the stable Fingerprint64 algorithm, with the same bits
/// interpreted as a signed integer for both STRING and BYTES.
pub(super) static FINGERPRINT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Fingerprint {
        signature: Signature::any(1, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Fingerprint {
    signature: Signature,
}

impl ScalarUDFImpl for Fingerprint {
    fn name(&self) -> &str {
        "$farm_fingerprint"
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int64)
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let input = args.args[0].clone().into_array(args.number_rows)?;
        super::columnar(Arc::new(fingerprints(&input)?), &args.args)
    }
}

fn fingerprints(input: &ArrayRef) -> Result<datafusion::arrow::array::Int64Array> {
    let bytes = cast(input, &DataType::Binary)?;
    Ok(datafusion::arrow::array::Int64Array::from_iter(
        bytes
            .as_binary::<i32>()
            .iter()
            .map(|v| v.map(|b| farmhash2::fingerprint64(b) as i64)),
    ))
}

#[test]
fn fingerprint_reads_only_the_slice_and_keeps_nulls() {
    use datafusion::arrow::array::{Int64Array, StringArray};
    let input: ArrayRef = Arc::new(StringArray::from(vec![
        Some("skip"),
        None,
        Some("hello world"),
        Some("skip"),
    ]));
    let got = fingerprints(&input.slice(1, 2)).unwrap();
    assert_eq!(got, Int64Array::from(vec![None, Some(6381520714923946011)]));
}
