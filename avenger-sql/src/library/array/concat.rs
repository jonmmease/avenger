//! ARRAY_CONCAT_AGG collects arrays using the ordinary ARRAY_AGG accumulator.
//! Keep input boundaries through filtering, ordering, merging and windowing.
use super::{
    distinct::Keys,
    kernel::{range, Lists},
};
use crate::library::columnar;
use datafusion::{
    arrow::{
        array::{new_empty_array, Array, AsArray, BinaryArray},
        datatypes::DataType,
    },
    common::{exec_err, Result, ScalarValue},
    logical_expr::{
        lit, ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
        Volatility,
    },
};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

pub(crate) static CONCAT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Concat(Signature::any(
        3,
        Volatility::Immutable,
    ))))
});

pub(crate) fn finish(lists: Expr, distinct: bool, limit: Option<Expr>) -> Expr {
    CONCAT.call(vec![
        lists,
        lit(distinct),
        limit.unwrap_or_else(|| lit(i64::MAX)),
    ])
}

#[derive(Debug, Eq, PartialEq, Hash)]
struct Concat(Signature);

impl ScalarUDFImpl for Concat {
    fn name(&self) -> &str {
        "$array_concat_agg"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        match types {
            [DataType::List(child), DataType::Boolean, DataType::Int64]
                if matches!(child.data_type(), DataType::List(_)) =>
            {
                Ok(child.data_type().clone())
            }
            _ => exec_err!("Invalid ARRAY_CONCAT_AGG input types"),
        }
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [input, ColumnarValue::Scalar(ScalarValue::Boolean(Some(distinct))), ColumnarValue::Scalar(ScalarValue::Int64(limit))] =
            args.args.as_slice()
        else {
            return exec_err!("Expected constant ARRAY_CONCAT_AGG options");
        };
        let Some(limit) = limit.filter(|n| *n >= 0) else {
            return exec_err!("ARRAY_CONCAT_AGG LIMIT must be a non-null, non-negative integer");
        };
        let ty = args.return_field.data_type();
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(ty)));
        }
        let array = input.to_array(1)?;
        let groups = array.as_list::<i32>();
        let lists = groups.values().as_list::<i32>();
        let keys = distinct.then(|| Keys::new(groups)).transpose()?;
        let mut seen = HashSet::new();
        let mut out = Lists::new(groups.len());
        for i in 0..groups.len() {
            if groups.is_null(i) {
                out.null();
                continue;
            }
            seen.clear();
            // LIMIT counts non-null arrays, even those contributing no elements.
            let mut arrays = range(groups, i)
                .filter(|&j| lists.is_valid(j))
                .filter(|&j| keys.as_ref().is_none_or(|k| seen.insert(k.at(j))))
                .take(usize::try_from(limit).unwrap_or(usize::MAX))
                .peekable();
            if arrays.peek().is_none() {
                out.null();
                continue;
            }
            out.extend(arrays.flat_map(|j| range(lists, j)).map(|k| k as u32))?;
        }
        columnar(out.finish(ty, Some(lists.values()))?, &args.args)
    }
}

// DataFusion's list comparator sorts null elements last in ascending order.
// Encode the same keys as DISTINCT so element nulls sort first and the two
// signs of zero compare equal. The SQL sort options govern whole null arrays.
pub(crate) static SORT_KEY: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(SortKey(Signature::any(
        1,
        Volatility::Immutable,
    ))))
});

#[derive(Debug, Eq, PartialEq, Hash)]
struct SortKey(Signature);

impl ScalarUDFImpl for SortKey {
    fn name(&self) -> &str {
        "$array_concat_sort_key"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Binary)
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let values = args.args[0].to_array(1)?;
        let nulls = values.logical_nulls();
        let rows = super::distinct::encode(values)?.try_into_binary()?;
        let (offsets, bytes, _) = rows.into_parts();
        let out = BinaryArray::try_new(offsets, bytes, nulls)?;
        columnar(Arc::new(out), &args.args)
    }
}
