//! Safe arithmetic checks each result before narrowing to the SQL type.
//! Decimal multiplication and cube roots use an exact intermediate.

use datafusion::{
    arrow::{
        array::{ArrayRef, AsArray, Decimal128Array, Decimal256Array, Float64Array, Int64Array},
        datatypes::{i256, DataType, Decimal128Type, Decimal256Type, Float64Type, Int64Type},
    },
    common::{internal_err, Result},
    logical_expr::{
        ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use num_bigint::{BigInt, Sign};
use num_traits::{Signed, ToPrimitive};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Op {
    Add,
    Subtract,
    Multiply,
    Negate,
    Cbrt,
}

pub(super) fn functions() -> impl Iterator<Item = Arc<ScalarUDF>> {
    [Op::Add, Op::Subtract, Op::Multiply, Op::Negate, Op::Cbrt]
        .into_iter()
        .map(Op::udf)
}

impl Op {
    pub(super) fn udf(self) -> Arc<ScalarUDF> {
        let n = if matches!(self, Self::Negate | Self::Cbrt) {
            1
        } else {
            2
        };
        Arc::new(ScalarUDF::new_from_impl(Arithmetic {
            op: self,
            signature: Signature::any(n, Volatility::Immutable),
        }))
    }

    fn integer(self, x: i64, y: i64) -> Option<i64> {
        match self {
            Self::Add => x.checked_add(y),
            Self::Subtract => x.checked_sub(y),
            Self::Multiply => x.checked_mul(y),
            Self::Negate => x.checked_neg(),
            Self::Cbrt => unreachable!("CBRT promotes integers to floats"),
        }
    }

    fn float(self, x: f64, y: f64) -> Option<f64> {
        let value = match self {
            Self::Add => x + y,
            Self::Subtract => x - y,
            Self::Multiply => x * y,
            Self::Negate => -x,
            Self::Cbrt => x.cbrt(),
        };
        // An infinite operand is allowed. Only an infinity produced by
        // finite operands denotes overflow.
        (!(value.is_infinite() && x.is_finite() && y.is_finite())).then_some(value)
    }

    fn decimal(self, x: BigInt, y: BigInt, unit: &BigInt) -> BigInt {
        match self {
            Self::Add => x + y,
            Self::Subtract => x - y,
            Self::Negate => -x,
            Self::Multiply => {
                let product = x * y;
                let rounded = (product.abs() + unit / 2u32) / unit;
                if product.is_negative() {
                    -rounded
                } else {
                    rounded
                }
            }
            Self::Cbrt => {
                // For x stored in units of 10^-s, the scaled root is the
                // cube root of x * 10^(2s). Compare to (floor + 1/2)^3.
                let scaled = x.abs() * unit * unit;
                let mut root = scaled.cbrt();
                if scaled * 8u32 >= (&root * 2u32 + 1u32).pow(3) {
                    root += 1;
                }
                if x.is_negative() {
                    -root
                } else {
                    root
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Arithmetic {
    op: Op,
    signature: Signature,
}

impl ScalarUDFImpl for Arithmetic {
    fn name(&self) -> &str {
        match self.op {
            Op::Add => "$safe_add",
            Op::Subtract => "$safe_subtract",
            Op::Multiply => "$safe_multiply",
            Op::Negate => "$safe_negate",
            Op::Cbrt => "$decimal_cbrt",
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        let x = &types[0];
        if types.iter().any(|t| t != x)
            || !(x.is_decimal()
                || (self.op != Op::Cbrt && matches!(x, DataType::Int64 | DataType::Float64)))
        {
            return internal_err!("Invalid arguments to {}: {types:?}", self.name());
        }
        Ok(x.clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(
                datafusion::arrow::array::new_empty_array(args.return_field.data_type()),
            ));
        }
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let x = &arrays[0];
        // The unary operations ignore the second input.
        let y = arrays.get(1).unwrap_or(x);
        let op = self.op;
        let out: ArrayRef = match x.data_type() {
            DataType::Int64 => Arc::new(
                x.as_primitive::<Int64Type>()
                    .iter()
                    .zip(y.as_primitive::<Int64Type>())
                    .map(|(a, b)| op.integer(a?, b?))
                    .collect::<Int64Array>(),
            ),
            DataType::Float64 => Arc::new(
                x.as_primitive::<Float64Type>()
                    .iter()
                    .zip(y.as_primitive::<Float64Type>())
                    .map(|(a, b)| op.float(a?, b?))
                    .collect::<Float64Array>(),
            ),
            DataType::Decimal128(p, s) => {
                let unit = BigInt::from(10u32).pow(*s as u32);
                let out = x
                    .as_primitive::<Decimal128Type>()
                    .iter()
                    .zip(y.as_primitive::<Decimal128Type>())
                    .map(|(a, b)| {
                        let n = op.decimal(a?.into(), b?.into(), &unit).to_i128()?;
                        (n.checked_abs()? < 10i128.pow(38)).then_some(n)
                    })
                    .collect::<Decimal128Array>();
                Arc::new(out.with_precision_and_scale(*p, *s)?)
            }
            DataType::Decimal256(p, s) => {
                let unit = BigInt::from(10u32).pow(*s as u32);
                let big = |n: i256| BigInt::from_signed_bytes_le(&n.to_le_bytes());
                let out = x
                    .as_primitive::<Decimal256Type>()
                    .iter()
                    .zip(y.as_primitive::<Decimal256Type>())
                    .map(|(a, b)| to_bignumeric(op.decimal(big(a?), big(b?), &unit)))
                    .collect::<Decimal256Array>();
                Arc::new(out.with_precision_and_scale(*p, *s)?)
            }
            _ => return internal_err!("Invalid numeric input"),
        };
        super::columnar(out, &args.args)
    }
}

pub(super) fn to_bignumeric(sum: BigInt) -> Option<i256> {
    if sum.bits() > 253 {
        return None;
    }
    let mut bytes = if sum.sign() == Sign::Minus {
        [255; 32]
    } else {
        [0; 32]
    };
    let v = sum.to_signed_bytes_le();
    bytes[..v.len()].copy_from_slice(&v);
    let n = i256::from_le_bytes(bytes);
    (n.wrapping_abs() < i256::from_i128(10).checked_pow(76)?).then_some(n)
}

#[test]
fn scalar_inputs_on_empty_batches() {
    use datafusion::common::ScalarValue;
    super::check_empty_batch(
        &Op::Add.udf(),
        vec![ScalarValue::from(1i64), ScalarValue::from(2i64)],
    );
    super::check_empty_batch(
        &Op::Cbrt.udf(),
        vec![ScalarValue::Decimal128(Some(1), 38, 9)],
    );
}
