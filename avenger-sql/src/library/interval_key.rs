//! Keys for grouping and ordering intervals. The original array remains the
//! payload, so a comparison never changes a calendar calculation.
use super::Ty;
pub(crate) use avenger_interval::{has_interval, key_type};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, ListArray},
        datatypes::DataType,
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use std::sync::{Arc, LazyLock};

impl Ty {
    pub(crate) fn contains_interval(&self) -> bool {
        match self {
            Ty::Interval => true,
            Ty::Array(t) => t.contains_interval(),
            Ty::Struct(fields) => fields.iter().any(|(_, t)| t.contains_interval()),
            _ => false,
        }
    }
}

pub(crate) fn key(value: Expr) -> Expr {
    KEY.call(vec![value])
}

pub(crate) fn keys(array: &ArrayRef) -> Result<ArrayRef> {
    Ok(avenger_interval::keys(array)?)
}

pub(super) static KEY: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Key(Signature::any(
        1,
        Volatility::Immutable,
    ))))
});
#[derive(Debug, PartialEq, Eq, Hash)]
struct Key(Signature);
impl ScalarUDFImpl for Key {
    fn name(&self) -> &str {
        "$interval_key"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(key_type(&types[0]))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        super::columnar(keys(&args.args[0].to_array(1)?)?, &args.args)
    }
}

/// Return one of the original values. Evaluating operands in the UDF
/// avoids repeating a volatile argument in a comparison and its result.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Choice {
    NullIf,
    Least,
    Greatest,
}
#[derive(Debug, PartialEq, Eq, Hash)]
struct Choose {
    choice: Choice,
    signature: Signature,
}
fn choice(choice: Choice) -> Arc<ScalarUDF> {
    Arc::new(ScalarUDF::new_from_impl(Choose {
        choice,
        signature: Signature::variadic_any(Volatility::Immutable),
    }))
}
pub(super) static NULL_IF: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| choice(Choice::NullIf));
pub(super) static LEAST: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| choice(Choice::Least));
pub(super) static GREATEST: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| choice(Choice::Greatest));
impl ScalarUDFImpl for Choose {
    fn name(&self) -> &str {
        match self.choice {
            Choice::NullIf => "$interval_nullif",
            Choice::Least => "$interval_least",
            Choice::Greatest => "$interval_greatest",
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(types[0].clone())
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::arrow::{
            array::new_null_array,
            compute::interleave,
            row::{RowConverter, SortField},
        };
        let mut arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let n = arrays[0].len();
        let null = arrays.len();
        let indices = if matches!(self.choice, Choice::NullIf) {
            let equal = super::subquery::sql_equal(arrays[0].as_ref(), arrays[1].as_ref(), false)?;
            (0..n)
                .map(|i| {
                    if equal(i, i) == Some(true) {
                        (null, 0)
                    } else {
                        (0, i)
                    }
                })
                .collect::<Vec<_>>()
        } else {
            let converter =
                RowConverter::new(vec![SortField::new(key_type(arrays[0].data_type()))])?;
            let keys = arrays
                .iter()
                .map(|a| Ok(converter.convert_columns(&[keys(a)?])?))
                .collect::<Result<Vec<_>>>()?;
            (0..n)
                .map(|i| {
                    let mut best = 0;
                    for (j, array) in arrays.iter().enumerate() {
                        if array.is_null(i) {
                            return (null, 0);
                        }
                        let order = keys[j].row(i).cmp(&keys[best].row(i));
                        if match self.choice {
                            Choice::Least => order.is_lt(),
                            _ => order.is_gt(),
                        } {
                            best = j;
                        }
                    }
                    (best, i)
                })
                .collect()
        };
        arrays.push(new_null_array(args.return_field.data_type(), 1));
        let refs = arrays.iter().map(|a| a.as_ref()).collect::<Vec<_>>();
        super::columnar(interleave(&refs, &indices)?, &args.args)
    }
}

/// Deduplicate an ordered ARRAY_AGG by comparison key, keeping the first
/// input representation of each key and the order of the surviving rows.
pub(crate) static DISTINCT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Distinct(Signature::any(
        1,
        Volatility::Immutable,
    ))))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Distinct(Signature);
impl ScalarUDFImpl for Distinct {
    fn name(&self) -> &str {
        "$interval_distinct"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(types[0].clone())
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::arrow::{
            array::UInt32Array,
            buffer::OffsetBuffer,
            compute::take,
            row::{RowConverter, SortField},
        };
        let array = args.args[0].to_array(1)?;
        let DataType::List(field) = array.data_type() else {
            return exec_err!("Expected a list of intervals");
        };
        let list = array.as_list::<i32>();
        let key = keys(list.values())?;
        let converter = RowConverter::new(vec![SortField::new(key.data_type().clone())])?;
        let rows = converter.convert_columns(&[key])?;
        let mut seen = std::collections::HashSet::new();
        let mut indices = Vec::new();
        let lengths = list.value_offsets().windows(2).map(|range| {
            seen.clear();
            for i in range[0]..range[1] {
                if seen.insert(rows.row(i as usize)) {
                    indices.push(i as u32);
                }
            }
            seen.len()
        });
        let offsets = OffsetBuffer::from_lengths(lengths);
        let values = take(list.values(), &UInt32Array::from(indices), None)?;
        let result = ListArray::try_new(field.clone(), offsets, values, list.nulls().cloned())?;
        super::columnar(Arc::new(result), &args.args)
    }
}
