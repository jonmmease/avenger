//! Group by the encoded values but return the original first occurrence.
use super::kernel::{range, Lists};
use crate::library::{interval, structure};
use datafusion::{
    arrow::{
        array::{make_array, Array, ArrayRef, AsArray, BooleanArray, ListArray},
        datatypes::{ArrowPrimitiveType, DataType, Float16Type, Float32Type, Float64Type},
        row::{Row, RowConverter, Rows, SortField},
    },
    common::Result,
};
use std::{collections::HashSet, sync::Arc};

// Arrow sorts float keys by total order, which distinguishes signed zero
// and NaN bit patterns. Use one negative NaN so that it sorts before negative
// infinity. The original values keep their signs and NaN payloads.
fn normalize(a: &ArrayRef) -> Result<ArrayRef> {
    macro_rules! floats {
        ($t:ty) => {{
            type F = <$t as ArrowPrimitiveType>::Native;
            let zero = F::default();
            Arc::new(a.as_primitive::<$t>().unary::<_, $t>(|v| {
                if v == zero {
                    zero
                } else if v.is_nan() {
                    -F::NAN
                } else {
                    v
                }
            }))
        }};
    }
    Ok(match a.data_type() {
        DataType::Float16 => floats!(Float16Type),
        DataType::Float32 => floats!(Float32Type),
        DataType::Float64 => floats!(Float64Type),
        DataType::Struct(_)
        | DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(..)
        | DataType::ListView(_)
        | DataType::Dictionary(..) => {
            let data = a.to_data();
            let children = data
                .child_data()
                .iter()
                .map(|c| Ok(normalize(&make_array(c.clone()))?.to_data()))
                .collect::<Result<_>>()?;
            make_array(data.into_builder().child_data(children).build()?)
        }
        _ => a.clone(),
    })
}

fn prepare(mut values: ArrayRef) -> Result<ArrayRef> {
    if let Some(ty) = interval::canonical(values.data_type()) {
        values = structure::convert(&values, &ty)?;
    }
    normalize(&values)
}
pub(super) fn encode(values: ArrayRef) -> Result<Rows> {
    encode_key(prepare(values)?)
}
fn encode_key(values: ArrayRef) -> Result<Rows> {
    let converter = RowConverter::new(vec![SortField::new(values.data_type().clone())])?;
    Ok(converter.convert_columns(&[values])?)
}

pub(super) fn list_keys(list: &ListArray, column: &ArrayRef) -> Result<ArrayRef> {
    let offsets = list.value_offsets();
    let base = offsets[0] as usize;
    let len = offsets[list.len()] as usize - base;
    let mut values = column.slice(base, len);
    // A null list can have hidden children. Keep their positions for
    // gather indices, but never try to convert a hidden interval value.
    if list.null_count() > 0 && interval::canonical(values.data_type()).is_some() {
        let hidden = BooleanArray::from_iter(
            (0..list.len())
                .flat_map(|i| std::iter::repeat_n(Some(list.is_null(i)), range(list, i).len())),
        );
        values = datafusion::arrow::compute::nullif(&values, &hidden)?;
    }
    prepare(values)
}

pub(super) struct Keys {
    base: usize,
    rows: Rows,
}

impl Keys {
    pub(super) fn new(list: &ListArray) -> Result<Self> {
        let base = list.value_offsets()[0] as usize;
        let rows = encode_key(list_keys(list, list.values())?)?;
        Ok(Self { base, rows })
    }

    pub(super) fn at(&self, index: usize) -> Row<'_> {
        self.rows.row(index - self.base)
    }
}

pub(super) fn apply(list: &ListArray, check: bool, ty: &DataType) -> Result<ArrayRef> {
    if list.value_offsets()[0] == list.value_offsets()[list.len()] {
        return if check {
            Ok(Arc::new(BooleanArray::from_iter(
                (0..list.len()).map(|i| list.is_valid(i).then_some(true)),
            )))
        } else {
            Ok(Arc::new(list.clone()))
        };
    }
    let keys = Keys::new(list)?;
    let mut seen = HashSet::new();
    if check {
        let result = BooleanArray::from_iter((0..list.len()).map(|row| {
            seen.clear();
            list.is_valid(row)
                .then(|| range(list, row).all(|i| seen.insert(keys.at(i))))
        }));
        return Ok(Arc::new(result));
    }
    let mut out = Lists::new(list.len());
    for row in 0..list.len() {
        if list.is_null(row) {
            out.null();
            continue;
        }
        seen.clear();
        out.extend(
            range(list, row)
                .filter(|&i| seen.insert(keys.at(i)))
                .map(|i| i as u32),
        )?;
    }
    out.finish(ty, Some(list.values()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::arrow::{
        array::{DictionaryArray, Float64Array, Int32Array, IntervalDayTimeArray, StructArray},
        buffer::{NullBuffer, OffsetBuffer},
        datatypes::{Field, Int32Type, IntervalDayTime},
    };

    fn groups(values: ArrayRef, offsets: Vec<i32>) -> ArrayRef {
        let f = Field::new_list_field(values.data_type().clone(), true);
        let list = ListArray::new(f.into(), OffsetBuffer::new(offsets.into()), values, None);
        let sliced = list.slice(1, list.len() - 1);
        apply(&sliced, false, list.data_type()).unwrap()
    }

    #[test]
    fn original_float_bits_survive_grouping() {
        let nan = f64::from_bits(0x7ff8000000000001);
        let a = groups(
            Arc::new(Float64Array::from(vec![
                8.,
                -0.,
                0.,
                nan,
                f64::NAN,
                0.,
                -0.,
            ])),
            vec![0, 1, 5, 7],
        );
        let list = a.as_list::<i32>();
        assert_eq!(list.value_offsets(), [0, 2, 3]);
        let out = list.values().as_primitive::<Float64Type>();
        assert_eq!(out.value(0).to_bits(), (-0.0f64).to_bits());
        assert_eq!(out.value(1).to_bits(), nan.to_bits());
        assert_eq!(out.value(2).to_bits(), 0);
    }

    #[test]
    fn dictionary_children_and_hidden_values() {
        let dict = DictionaryArray::<Int32Type>::try_new(
            Int32Array::from(vec![0, 1, 2, 3]),
            Arc::new(Float64Array::from(vec![0., -0., 1., 2.])),
        )
        .unwrap();
        let f = Field::new("x", dict.data_type().clone(), true);
        let values = StructArray::new(
            vec![f].into(),
            vec![Arc::new(dict)],
            Some(NullBuffer::from(vec![true, true, false, false])),
        );
        let out = groups(Arc::new(values), vec![0, 0, 4]);
        assert_eq!(out.as_list::<i32>().value_length(0), 2);
    }

    #[test]
    fn hidden_intervals_do_not_need_microsecond_precision() {
        use datafusion::arrow::array::DurationNanosecondArray;
        let values = DurationNanosecondArray::from(vec![123, 1000, 1000]);
        let list = ListArray::new(
            Field::new_list_field(values.data_type().clone(), false).into(),
            OffsetBuffer::new(vec![0, 1, 3].into()),
            Arc::new(values),
            Some(NullBuffer::from(vec![false, true])),
        );
        let flags = apply(&list, true, &DataType::Boolean).unwrap();
        assert_eq!(
            flags.as_boolean().iter().collect::<Vec<_>>(),
            [None, Some(false)]
        );
        let out = apply(&list, false, list.data_type()).unwrap();
        assert!(out.is_null(0));
        assert_eq!(out.as_list::<i32>().value_length(1), 1);
    }

    #[test]
    fn equivalent_day_time_keys() {
        let values = IntervalDayTimeArray::from(vec![
            IntervalDayTime::new(0, 86_400_000),
            IntervalDayTime::new(1, 0),
        ]);
        let out = groups(Arc::new(values), vec![0, 0, 2]);
        assert_eq!(out.as_list::<i32>().value_length(0), 1);
    }
}
