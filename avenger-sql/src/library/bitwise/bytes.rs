//! A partial byte mask is always zero-padded on the right. Keep mismatches
//! until finalization so SAFE affects only the group or frame being read.
use super::{Op, *};
use crate::library::{error::value_err, is_parameter, Ty};
use datafusion::{
    arrow::array::{BinaryArray, BinaryBuilder},
    common::{exec_err, scalar::ScalarStructBuilder},
    logical_expr::Expr,
};
use std::collections::BTreeMap;

const INVALID: &str = "Bitwise mode must be 'STRICT' or 'PAD'";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Mode {
    Strict,
    Pad,
    Null,
}
impl Mode {
    fn parse(value: &ScalarValue) -> Option<Self> {
        if value.is_null() {
            return Some(Self::Null);
        }
        match (value, value.try_as_str().flatten()) {
            (ScalarValue::Int64(Some(1)), _) | (_, Some("STRICT")) => Some(Self::Strict),
            (ScalarValue::Int64(Some(2)), _) | (_, Some("PAD")) => Some(Self::Pad),
            _ => None,
        }
    }
}

pub(crate) fn mode(expr: &Expr, ty: &DataType) -> Option<Expr> {
    match expr {
        Expr::Literal(v, _) if Mode::parse(v).is_some() => Some(expr.clone()),
        _ if is_parameter(expr) => match Ty::of_arrow(ty)? {
            Ty::String => Some(expr.clone()),
            Ty::Int64 => Some(datafusion::logical_expr::expr_fn::cast(
                expr.clone(),
                DataType::Int64,
            )),
            _ => None,
        },
        _ => None,
    }
}

// Keep the mode in the output projection. A variable shared with another
// expression can become a projected column. Reading it inside an accumulator
// fails after partial merge and when the global group has no input rows.
pub(crate) fn finish(mask: Expr, mode: Option<Expr>, safe: bool) -> Expr {
    let udf = if safe { &SAFE_FINISH } else { &FINISH };
    udf.call(vec![
        mask,
        mode.unwrap_or_else(|| Expr::Literal(ScalarValue::from("STRICT"), None)),
    ])
}

pub(crate) static FINISH: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| finish_udf(false));
pub(crate) static SAFE_FINISH: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| finish_udf(true));
fn finish_udf(safe: bool) -> Arc<ScalarUDF> {
    Arc::new(ScalarUDF::new_from_impl(Finish {
        safe,
        signature: Signature::any(2, Volatility::Immutable),
    }))
}
#[derive(Debug, PartialEq, Eq, Hash)]
struct Finish {
    safe: bool,
    signature: Signature,
}
impl ScalarUDFImpl for Finish {
    fn name(&self) -> &str {
        if self.safe {
            "$safe_byte_mask"
        } else {
            "$byte_mask"
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Binary)
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(
                datafusion::arrow::array::new_empty_array(args.return_field.data_type()),
            ));
        }
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let masks = arrays[0].as_struct();
        let bytes = masks.column(0).as_binary::<i32>();
        let mismatch = masks.column(1).as_boolean();
        let mut out = BinaryBuilder::new();
        // The mode is a single value for the whole call. An empty output
        // batch has no groups to validate.
        if !masks.is_empty() {
            let Some(mode) = Mode::parse(&ScalarValue::try_from_array(&arrays[1], 0)?) else {
                return exec_err!("{INVALID}");
            };
            for i in 0..masks.len() {
                if masks.is_null(i) || bytes.is_null(i) {
                    out.append_null();
                } else if mode == Mode::Null || (mode == Mode::Strict && mismatch.value(i)) {
                    if self.safe {
                        out.append_null();
                    } else if mode == Mode::Null {
                        return value_err!("Bitwise mode must not be NULL");
                    } else {
                        return value_err!("Bitwise masks must have equal lengths in STRICT mode");
                    }
                } else {
                    out.append_value(bytes.value(i));
                }
            }
        }
        crate::library::columnar(Arc::new(out.finish()), &args.args)
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(in crate::library) struct Bytes {
    name: String,
    op: Op,
    signature: Signature,
}
pub(in crate::library) fn udaf(op: Op) -> Arc<AggregateUDF> {
    Arc::new(AggregateUDF::new_from_impl(Bytes {
        name: format!("{}_bytes", op.name()),
        op,
        signature: Signature::any(1, Volatility::Immutable),
    }))
}
pub(in crate::library) fn named(name: &str) -> Option<Arc<AggregateUDF>> {
    Some(udaf(Op::named(name.strip_suffix("_bytes")?)?))
}

fn fields() -> [Field; 2] {
    [
        Field::new("mask", DataType::Binary, true),
        Field::new("mismatch", DataType::Boolean, false),
    ]
}

impl Bytes {
    fn make(&self, args: AccumulatorArgs, moving: bool) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(Fold {
            op: self.op,
            mask: None,
            mismatch: false,
            seen: (args.is_distinct && self.op == Op::Xor).then(HashSet::new),
            moving: moving.then(Frame::default),
        }))
    }
}
impl AggregateUDFImpl for Bytes {
    fn name(&self) -> &str {
        &self.name
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Struct(fields().into_iter().collect()))
    }
    fn reverse_expr(&self) -> ReversedUDAF {
        ReversedUDAF::Identical
    }
    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let field = |name, ty| Arc::new(Field::new(format_state_name(args.name, name), ty, true));
        Ok(if args.is_distinct && self.op == Op::Xor {
            vec![field(
                "masks",
                DataType::List(Arc::new(Field::new_list_field(DataType::Binary, true))),
            )]
        } else {
            vec![
                field("mask", DataType::Binary),
                field("mismatch", DataType::Boolean),
            ]
        })
    }
    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        self.make(args, false)
    }
    fn create_sliding_accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        self.make(args, true)
    }
}

#[derive(Debug)]
struct Fold {
    op: Op,
    mask: Option<Vec<u8>>,
    mismatch: bool,
    seen: Option<HashSet<Vec<u8>>>,
    moving: Option<Frame>,
}
impl Fold {
    fn add(&mut self, input: &ArrayRef) -> Result<()> {
        let column = masks(input)?.flatten();
        if let Some(frame) = &mut self.moving {
            frame.change(column, false);
            return Ok(());
        }
        for value in column {
            if let Some(s) = &mut self.seen {
                if s.contains(value) {
                    continue;
                }
                s.insert(value.to_vec());
            }
            let Some(mask) = &mut self.mask else {
                self.mask = Some(value.to_vec());
                continue;
            };
            self.mismatch |= mask.len() != value.len();
            mask.resize(mask.len().max(value.len()), 0);
            for (i, out) in mask.iter_mut().enumerate() {
                *out = self.op.fold(
                    i64::from(*out),
                    i64::from(value.get(i).copied().unwrap_or(0)),
                ) as u8;
            }
        }
        Ok(())
    }
}
impl Accumulator for Fold {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.add(&values[0])
    }
    fn supports_retract_batch(&self) -> bool {
        self.moving.is_some()
    }
    fn retract_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        let Some(frame) = &mut self.moving else {
            return internal_err!("Cannot retract a partial mask");
        };
        frame.change(masks(&values[0])?.flatten(), true);
        Ok(())
    }
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        if let Some(s) = &self.seen {
            let array = BinaryArray::from_iter_values(s.iter());
            return Ok(vec![SingleRowListArrayBuilder::new(Arc::new(array))
                .with_nullable(true)
                .build_list_scalar()]);
        }
        Ok(vec![
            ScalarValue::Binary(self.mask.clone()),
            ScalarValue::Boolean(Some(self.mismatch)),
        ])
    }
    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        if self.seen.is_some() {
            for list in states[0].as_list::<i32>().iter().flatten() {
                self.add(&list)?
            }
        } else {
            self.add(&states[0])?;
            self.mismatch |= states[1].as_boolean().true_count() != 0;
        }
        Ok(())
    }
    fn evaluate(&mut self) -> Result<ScalarValue> {
        let (mask, mismatch) = match &self.moving {
            Some(frame) => (frame.mask(self.op), frame.lengths.len() > 1),
            None => (self.mask.clone(), self.mismatch),
        };
        let [value, flag] = fields();
        ScalarStructBuilder::new()
            .with_scalar(value, ScalarValue::Binary(mask))
            .with_scalar(flag, ScalarValue::Boolean(Some(mismatch)))
            .build()
    }
    fn size(&self) -> usize {
        size_of_val(self)
            + self.mask.as_ref().map_or(0, Vec::capacity)
            + self.seen.as_ref().map_or(0, |s| {
                s.capacity() * size_of::<Vec<u8>>() + s.iter().map(Vec::capacity).sum::<usize>()
            })
            + self.moving.as_ref().map_or(0, |f| {
                f.bits.capacity() * size_of::<[u64; 8]>()
                    + f.lengths.len() * size_of::<(usize, u64)>()
            })
    }
}

#[derive(Debug, Default)]
struct Frame {
    live: u64,
    lengths: BTreeMap<usize, u64>,
    bits: Vec<[u64; 8]>,
}
impl Frame {
    fn change<'a>(&mut self, values: impl Iterator<Item = &'a [u8]>, remove: bool) {
        for value in values {
            let n = value.len();
            let count = self.lengths.entry(n).or_default();
            if remove {
                self.live -= 1;
                *count -= 1;
                if *count == 0 {
                    self.lengths.remove(&n);
                }
            } else {
                self.live += 1;
                *count += 1;
                if n > self.bits.len() {
                    self.bits.resize(n, [0; 8]);
                }
            }
            for (&byte, counts) in value.iter().zip(&mut self.bits) {
                for (i, count) in counts.iter_mut().enumerate() {
                    if byte & (1 << i) != 0 {
                        if remove {
                            *count -= 1
                        } else {
                            *count += 1
                        }
                    }
                }
            }
        }
        if remove {
            self.bits
                .truncate(self.lengths.last_key_value().map_or(0, |(&n, _)| n));
        }
    }
    fn mask(&self, op: Op) -> Option<Vec<u8>> {
        (self.live > 0).then(|| {
            self.bits
                .iter()
                .map(|counts| {
                    counts.iter().enumerate().fold(0u8, |byte, (i, &set)| {
                        byte | ((op.keep(set, self.live) as u8) << i)
                    })
                })
                .collect()
        })
    }
}
