//! Calendar and fixed temporal buckets, using the origin supplied by analysis.
use super::{
    columnar,
    error::{is_value_error, value_err},
    generate::{in_domain, DAY, EPOCH},
    Ty,
};
use crate::types;
use chrono::{Datelike, NaiveDate};
use datafusion::{
    arrow::{
        array::{new_empty_array, Array, ArrayRef, AsArray, PrimitiveBuilder},
        datatypes::{
            ArrowPrimitiveType, DataType, Date32Type, IntervalMonthDayNano,
            IntervalMonthDayNanoType, TimestampMicrosecondType,
        },
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use std::sync::Arc;

#[derive(Debug, Hash, PartialEq, Eq)]
struct Bucket {
    safe: bool,
    signature: Signature,
}

pub(crate) fn udf(safe: bool) -> Arc<ScalarUDF> {
    Arc::new(ScalarUDF::new_from_impl(Bucket {
        safe,
        signature: Signature::any(3, Volatility::Immutable),
    }))
}

impl ScalarUDFImpl for Bucket {
    fn name(&self) -> &str {
        if self.safe {
            "$safe_temporal_bucket"
        } else {
            "$temporal_bucket"
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        match args {
            [value, width, origin]
                if value == origin
                    && *width == Ty::Interval.arrow()
                    && (*value == DataType::Date32
                        || *value == types::datetime()
                        || *value == types::timestamp()) =>
            {
                Ok(value.clone())
            }
            _ => exec_err!("Invalid argument types for {}", self.name()),
        }
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(args.return_type())));
        }
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let out = match arrays[0].data_type() {
            DataType::Date32 => self.apply::<Date32Type>(&arrays)?,
            _ => self.apply::<TimestampMicrosecondType>(&arrays)?,
        };
        columnar(out, &args.args)
    }
}

impl Bucket {
    fn apply<T>(&self, arrays: &[ArrayRef]) -> Result<ArrayRef>
    where
        T: ArrowPrimitiveType,
        T::Native: Into<i64> + TryFrom<i64>,
    {
        let values = arrays[0].as_primitive::<T>();
        let widths = arrays[1].as_primitive::<IntervalMonthDayNanoType>();
        let origins = arrays[2].as_primitive::<T>();
        let ty = values.data_type();
        let mut out = PrimitiveBuilder::<T>::with_capacity(values.len()).with_data_type(ty.clone());
        for i in 0..values.len() {
            if arrays.iter().any(|a| a.is_null(i)) {
                out.append_null();
                continue;
            }
            match lower(
                ty,
                values.value(i).into(),
                widths.value(i),
                origins.value(i).into(),
            ) {
                Ok(v) => match T::Native::try_from(v) {
                    Ok(value) => out.append_value(value),
                    Err(_) => return exec_err!("Temporal bucket result does not fit its type"),
                },
                Err(e) if self.safe && is_value_error(&e) => out.append_null(),
                Err(e) => return Err(e),
            }
        }
        Ok(Arc::new(out.finish()))
    }
}

fn lower(ty: &DataType, value: i64, width: IntervalMonthDayNano, origin: i64) -> Result<i64> {
    let date = *ty == DataType::Date32;
    if !in_domain(value, date) || !in_domain(origin, date) {
        return value_err!("Bucket input and origin must be in years 1 through 9999");
    }
    let nanos = i128::from(width.days) * i128::from(DAY) * 1000 + i128::from(width.nanoseconds);
    if width.months > 0 && nanos == 0 {
        if *ty == types::timestamp() {
            return value_err!("Bucketing a TIMESTAMP requires a fixed duration");
        }
        return calendar(value, origin, width.months, if date { 1 } else { DAY });
    }
    if width.months != 0 || nanos <= 0 {
        return value_err!(
            "A bucket width must be positive and cannot combine months with a fixed duration"
        );
    }
    let units = if date { i128::from(DAY) * 1000 } else { 1000 };
    if nanos % units != 0 {
        return value_err!(
            "The bucket width must be a whole number of {}",
            if date { "days" } else { "microseconds" }
        );
    }
    let stride = nanos / units;
    let v = i128::from(value);
    let boundary = v - (v - i128::from(origin)).rem_euclid(stride);
    match i64::try_from(boundary) {
        Ok(v) if in_domain(v, date) => Ok(v),
        _ => value_err!("Bucket start is outside the supported date range"),
    }
}

fn calendar(value: i64, origin: i64, months: i32, units: i64) -> Result<i64> {
    let date = |v: i64| {
        i32::try_from(v.div_euclid(units))
            .ok()?
            .checked_add(EPOCH)
            .and_then(NaiveDate::from_num_days_from_ce_opt)
    };
    let (Some(input), Some(anchor)) = (date(value), date(origin)) else {
        return value_err!("Bucket input is outside the supported date range");
    };
    let index = |d: NaiveDate| i64::from(d.year()) * 12 + i64::from(d.month0());
    let stride = i64::from(months);
    let offset = (index(input) - index(anchor)).rem_euclid(stride);
    let mut month = index(input) - offset;
    // Compare the original days before clamping the output. Two month ends
    // have the same day for this comparison, even across a leap year.
    let at_end = |d: NaiveDate| d.succ_opt().is_some_and(|next| next.day() == 1);
    let day = if at_end(input) && at_end(anchor) {
        anchor.day()
    } else {
        input.day()
    };
    let time = origin.rem_euclid(units);
    if offset == 0 && (day, value.rem_euclid(units)) < (anchor.day(), time) {
        month -= stride;
    }
    if !(12..120_000).contains(&month) {
        return value_err!("Bucket start is outside the supported date range");
    }
    let first = NaiveDate::from_ymd_opt((month / 12) as i32, (month % 12) as u32 + 1, 1).unwrap();
    let last = first
        .checked_add_months(chrono::Months::new(1))
        .unwrap()
        .pred_opt()
        .unwrap();
    let result = first.with_day(anchor.day()).unwrap_or(last);
    Ok(i64::from(result.num_days_from_ce() - EPOCH) * units + time)
}

#[test]
fn empty_batch_skips_a_zero_width() {
    use datafusion::common::ScalarValue;
    super::check_empty_batch(
        &udf(false),
        vec![
            ScalarValue::Date32(Some(1)),
            ScalarValue::IntervalMonthDayNano(Some(IntervalMonthDayNano::new(0, 0, 0))),
            ScalarValue::Date32(Some(0)),
        ],
    );
}
