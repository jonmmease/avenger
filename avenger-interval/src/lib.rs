//! Elapsed-time keys shared by SQL grouping and selection panel matching.
//! Calendar arithmetic and displayed values keep the original intervals.
use arrow::{
    array::{Array, ArrayRef, AsArray, Decimal128Array, ListArray, StructArray},
    datatypes::{
        DataType, IntervalDayTimeType, IntervalMonthDayNano, IntervalMonthDayNanoType,
        IntervalUnit, IntervalYearMonthType,
    },
    error::ArrowError,
};
use std::sync::Arc;

const NANOS_PER_DAY: i128 = 86_400_000_000_000;

/// GoogleSQL compares intervals with 30 days per month and 24 hours per day.
pub fn comparison_nanos(value: IntervalMonthDayNano) -> i128 {
    let days = i128::from(value.months) * 30 + i128::from(value.days);
    days * NANOS_PER_DAY + i128::from(value.nanoseconds)
}

/// Whether a comparison needs to normalize interval or duration values at any depth.
pub fn has_interval(ty: &DataType) -> bool {
    match ty {
        DataType::Interval(_) | DataType::Duration(_) => true,
        DataType::Struct(fields) => fields.iter().any(|f| has_interval(f.data_type())),
        DataType::List(f)
        | DataType::LargeList(f)
        | DataType::FixedSizeList(f, _)
        | DataType::ListView(f) => has_interval(f.data_type()),
        _ => false,
    }
}

/// The Arrow type of the corresponding comparison key.
pub fn key_type(ty: &DataType) -> DataType {
    // A non-interval sibling (including a fixed-size list) is passed through by keys.
    if !has_interval(ty) {
        return ty.clone();
    }
    match ty {
        DataType::Interval(_) | DataType::Duration(_) => DataType::Decimal128(38, 0),
        DataType::Struct(fields) => DataType::Struct(
            fields
                .iter()
                .map(|f| f.as_ref().clone().with_data_type(key_type(f.data_type())))
                .collect(),
        ),
        DataType::List(f)
        | DataType::LargeList(f)
        | DataType::FixedSizeList(f, _)
        | DataType::ListView(f) => DataType::List(Arc::new(
            f.as_ref().clone().with_data_type(key_type(f.data_type())),
        )),
        t => t.clone(),
    }
}

/// Replace interval leaves with elapsed nanoseconds for comparison only.
/// Preserve nulls, list offsets, field names and non-interval values.
pub fn keys(array: &ArrayRef) -> Result<ArrayRef, ArrowError> {
    use arrow::datatypes::{
        DurationMicrosecondType, DurationMillisecondType, DurationNanosecondType,
        DurationSecondType, TimeUnit,
    };
    if !has_interval(array.data_type()) {
        return Ok(array.clone());
    }
    let target = key_type(array.data_type());
    macro_rules! durations {
        ($t:ty,$scale:expr) => {
            array
                .as_primitive::<$t>()
                .iter()
                .map(|v| v.map(|n| i128::from(n) * $scale))
                .collect::<Decimal128Array>()
        };
    }
    let result = match array.data_type() {
        DataType::Interval(IntervalUnit::MonthDayNano) => array
            .as_primitive::<IntervalMonthDayNanoType>()
            .iter()
            .map(|v| v.map(comparison_nanos))
            .collect(),
        DataType::Interval(IntervalUnit::YearMonth) => {
            durations!(IntervalYearMonthType, 30 * NANOS_PER_DAY)
        }
        DataType::Interval(IntervalUnit::DayTime) => array
            .as_primitive::<IntervalDayTimeType>()
            .iter()
            .map(|v| {
                v.map(|n| {
                    i128::from(n.days) * NANOS_PER_DAY + i128::from(n.milliseconds) * 1_000_000
                })
            })
            .collect(),
        DataType::Duration(TimeUnit::Second) => durations!(DurationSecondType, 1_000_000_000),
        DataType::Duration(TimeUnit::Millisecond) => durations!(DurationMillisecondType, 1_000_000),
        DataType::Duration(TimeUnit::Microsecond) => durations!(DurationMicrosecondType, 1_000),
        DataType::Duration(TimeUnit::Nanosecond) => durations!(DurationNanosecondType, 1),
        DataType::Struct(_) => {
            let DataType::Struct(fields) = target else {
                unreachable!()
            };
            let columns = array
                .as_struct()
                .columns()
                .iter()
                .map(keys)
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Arc::new(StructArray::try_new_with_length(
                fields,
                columns,
                array.nulls().cloned(),
                array.len(),
            )?));
        }
        DataType::List(_) => {
            let DataType::List(field) = target else {
                unreachable!()
            };
            let list = array.as_list::<i32>();
            return Ok(Arc::new(ListArray::try_new(
                field,
                list.offsets().clone(),
                keys(list.values())?,
                array.nulls().cloned(),
            )?));
        }
        DataType::LargeList(f) | DataType::FixedSizeList(f, _) | DataType::ListView(f) => {
            return keys(&arrow::compute::cast(array, &DataType::List(f.clone()))?)
        }
        other => {
            return Err(ArrowError::InvalidArgumentError(format!(
                "Unsupported interval key: {other}"
            )))
        }
    };
    Ok(Arc::new(result.with_precision_and_scale(38, 0)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::{
        array::{
            DurationSecondArray, IntervalDayTimeArray, IntervalMonthDayNanoArray,
            IntervalYearMonthArray,
        },
        datatypes::{Decimal128Type, IntervalDayTime, IntervalMonthDayNano},
    };

    #[test]
    fn interval_keys_preserve_nulls_and_widen_before_multiplying() {
        let day = 86_400_000_000_000i128;
        let read = |array: ArrayRef| {
            keys(&array)
                .unwrap()
                .as_primitive::<Decimal128Type>()
                .iter()
                .collect::<Vec<_>>()
        };
        let month = Some(day * 30);
        assert_eq!(
            read(Arc::new(IntervalYearMonthArray::from(vec![Some(1), None]))),
            [month, None]
        );
        assert_eq!(
            read(Arc::new(IntervalDayTimeArray::from(vec![
                IntervalDayTime::new(29, 86_400_000)
            ]))),
            [month]
        );
        assert_eq!(
            read(Arc::new(DurationSecondArray::from(vec![30 * 86_400]))),
            [month]
        );
        for (d, n) in [(i32::MIN, i64::MIN), (i32::MAX, i64::MAX)] {
            let value = IntervalMonthDayNano::new(d, d, n);
            assert_eq!(
                read(Arc::new(IntervalMonthDayNanoArray::from(vec![value]))),
                [Some(i128::from(d) * 31 * day + i128::from(n))]
            );
        }
    }
}
