//! GoogleSQL counts bits in a signed 64-bit value or a byte string.
//! Aggregates skip nulls and distinguish an empty group from a zero mask.

pub(crate) mod bytes;
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, Int64Array},
        datatypes::{DataType, Field, FieldRef, Int64Type},
    },
    common::{internal_err, utils::SingleRowListArrayBuilder, Result, ScalarValue},
    logical_expr::{
        function::{AccumulatorArgs, StateFieldsArgs},
        utils::format_state_name,
        Accumulator, AggregateUDF, AggregateUDFImpl, ColumnarValue, ReversedUDAF,
        ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

// Borrow the original slices, including non-zero offsets. Casting to Binary
// would copy view buffers and narrow LargeBinary offsets to 32 bits.
fn masks(input: &ArrayRef) -> Result<Box<dyn Iterator<Item = Option<&[u8]>> + '_>> {
    Ok(match input.data_type() {
        DataType::Binary => Box::new(input.as_binary::<i32>().iter()),
        DataType::LargeBinary => Box::new(input.as_binary::<i64>().iter()),
        DataType::BinaryView => Box::new(input.as_binary_view().iter()),
        DataType::FixedSizeBinary(_) => Box::new(input.as_fixed_size_binary().iter()),
        ty => return internal_err!("Expected a byte mask, got {ty}"),
    })
}

pub(super) static COUNT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Count(Signature::any(
        1,
        Volatility::Immutable,
    ))))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Count(Signature);
impl ScalarUDFImpl for Count {
    fn name(&self) -> &str {
        "$bit_count"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int64)
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(
                datafusion::arrow::array::new_empty_array(args.return_field.data_type()),
            ));
        }
        let input = args.args[0].to_array(1)?;
        let result = match input.data_type() {
            DataType::Int64 => Int64Array::from_iter(
                input
                    .as_primitive::<Int64Type>()
                    .iter()
                    .map(|v| v.map(|n| i64::from(n.count_ones()))),
            ),
            _ => Int64Array::from_iter(
                masks(&input)?
                    .map(|v| v.map(|bytes| bytes.iter().map(|b| i64::from(b.count_ones())).sum())),
            ),
        };
        super::columnar(Arc::new(result), &args.args)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(super) enum Op {
    And,
    Or,
    Xor,
}
impl Op {
    fn name(self) -> &'static str {
        match self {
            Self::And => "$bit_and",
            Self::Or => "$bit_or",
            Self::Xor => "$bit_xor",
        }
    }
    pub(super) fn named(name: &str) -> Option<Self> {
        [Self::And, Self::Or, Self::Xor]
            .into_iter()
            .find(|op| op.name() == name)
    }
    pub(super) fn integer(self) -> Arc<AggregateUDF> {
        Arc::new(AggregateUDF::new_from_impl(Masks {
            op: self,
            signature: Signature::exact(vec![DataType::Int64], Volatility::Immutable),
        }))
    }

    fn fold(self, x: i64, y: i64) -> i64 {
        match self {
            Self::And => x & y,
            Self::Or => x | y,
            Self::Xor => x ^ y,
        }
    }

    fn keep(self, set: u64, total: u64) -> bool {
        match self {
            Self::And => set == total,
            Self::Or => set > 0,
            Self::Xor => set % 2 == 1,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Masks {
    op: Op,
    signature: Signature,
}

impl AggregateUDFImpl for Masks {
    fn name(&self) -> &str {
        self.op.name()
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int64)
    }
    fn reverse_expr(&self) -> ReversedUDAF {
        ReversedUDAF::Identical
    }
    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let ty = if args.is_distinct && self.op == Op::Xor {
            DataType::List(Arc::new(Field::new_list_field(DataType::Int64, true)))
        } else {
            DataType::Int64
        };
        Ok(vec![Arc::new(Field::new(
            format_state_name(args.name, "mask"),
            ty,
            true,
        ))])
    }
    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        // AND and OR are idempotent. XOR needs the original distinct values,
        // since the same mask may reach two different partial groups.
        Ok(Box::new(Integer {
            op: self.op,
            mask: None,
            seen: (args.is_distinct && self.op == Op::Xor).then(HashSet::new),
        }))
    }
    fn create_sliding_accumulator(&self, _: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(Moving {
            op: self.op,
            live: 0,
            bits: [0; 64],
        }))
    }
}

#[derive(Debug)]
struct Integer {
    op: Op,
    mask: Option<i64>,
    seen: Option<HashSet<i64>>,
}

impl Integer {
    fn add(&mut self, values: &ArrayRef) {
        for n in values.as_primitive::<Int64Type>().iter().flatten() {
            if self.seen.as_mut().is_some_and(|s| !s.insert(n)) {
                continue;
            }
            self.mask = Some(self.mask.map_or(n, |m| self.op.fold(m, n)));
        }
    }
}
impl Accumulator for Integer {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.add(&values[0]);
        Ok(())
    }
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        if let Some(s) = &self.seen {
            let array = Int64Array::from_iter_values(s.iter().copied());
            return Ok(vec![SingleRowListArrayBuilder::new(Arc::new(array))
                .with_nullable(true)
                .build_list_scalar()]);
        }
        Ok(vec![self.evaluate()?])
    }
    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        if self.seen.is_some() {
            for list in states[0].as_list::<i32>().iter().flatten() {
                self.add(&list)
            }
        } else {
            self.add(&states[0])
        }
        Ok(())
    }
    fn evaluate(&mut self) -> Result<ScalarValue> {
        Ok(ScalarValue::Int64(self.mask))
    }
    fn size(&self) -> usize {
        size_of_val(self)
            + self
                .seen
                .as_ref()
                .map_or(0, |s| s.capacity() * size_of::<i64>())
    }
}

// Only a moving frame needs the multiplicity of each bit.
#[derive(Debug)]
struct Moving {
    op: Op,
    live: u64,
    bits: [u64; 64],
}
impl Moving {
    fn change(&mut self, column: &ArrayRef, remove: bool) {
        for x in column.as_primitive::<Int64Type>().iter().flatten() {
            if remove {
                self.live -= 1
            } else {
                self.live += 1
            }
            let mut ones = x as u64;
            while ones != 0 {
                let count = &mut self.bits[ones.trailing_zeros() as usize];
                if remove {
                    *count -= 1
                } else {
                    *count += 1
                }
                ones &= ones - 1;
            }
        }
    }
}
impl Accumulator for Moving {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.change(&values[0], false);
        Ok(())
    }
    fn supports_retract_batch(&self) -> bool {
        true
    }
    fn retract_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.change(&values[0], true);
        Ok(())
    }
    fn evaluate(&mut self) -> Result<ScalarValue> {
        let mask = (self.live > 0).then(|| {
            self.bits.iter().enumerate().fold(0i64, |v, (i, &n)| {
                v | ((self.op.keep(n, self.live) as i64) << i)
            })
        });
        Ok(ScalarValue::Int64(mask))
    }
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        internal_err!("Sliding masks have no partial groups")
    }
    fn merge_batch(&mut self, _: &[ArrayRef]) -> Result<()> {
        internal_err!("Sliding masks have no partial groups")
    }
    fn size(&self) -> usize {
        size_of_val(self)
    }
}

#[test]
fn no_scalar_evaluation_on_empty_batches() {
    super::check_empty_batch(&COUNT, vec![ScalarValue::from(1i64)]);
    for f in [&bytes::FINISH, &bytes::SAFE_FINISH] {
        super::check_empty_batch(f, vec![ScalarValue::Null, ScalarValue::from("bad")]);
    }
}
