//! SQL intervals retain their units through evaluation. A pure interval
//! is already a native sort and hash key. Only general values need three parts.

use crate::library::error::value_err;
use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::{
        array::{
            Array, ArrayRef, AsArray, DurationMicrosecondArray, Int32Array, Int64Array,
            IntervalMonthDayNanoArray, IntervalYearMonthArray,
        },
        datatypes::{
            DataType, DurationMicrosecondType, Int64Type, IntervalMonthDayNano,
            IntervalMonthDayNanoType, IntervalUnit, IntervalYearMonthType, TimeUnit,
        },
    },
    common::{exec_err, Result, ScalarValue},
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};

use super::DatePart;

const NANOS_PER_MICRO: i64 = 1_000;
const NANOS_PER_DAY: i64 = 86_400_000_000_000;

pub(super) const MICROS_PER_DAY: i64 = NANOS_PER_DAY / NANOS_PER_MICRO;

pub(super) fn fixed_parts(micros: i64) -> IntervalMonthDayNano {
    // Even i64::MIN microseconds fits in i32 days.
    IntervalMonthDayNano::new(
        0,
        (micros / MICROS_PER_DAY) as i32,
        micros % MICROS_PER_DAY * NANOS_PER_MICRO,
    )
}

/// Whether `INTERVAL count part` takes the part `part`.
pub(crate) fn takes(part: DatePart) -> bool {
    unit(part).is_some()
}

/// The unit of an interval of the part `part`, and the count of the unit in one part.
fn unit(part: DatePart) -> Option<(super::Ty, i64)> {
    use super::Ty::{Calendar, Fixed};
    Some(match part {
        DatePart::Year => (Calendar, 12),
        DatePart::Quarter => (Calendar, 3),
        DatePart::Month => (Calendar, 1),
        DatePart::Week(super::Weekday::Sunday) => (Fixed, 7 * MICROS_PER_DAY),
        DatePart::Day => (Fixed, MICROS_PER_DAY),
        other => (Fixed, other.micros()?),
    })
}

pub(crate) fn of_part(count: Expr, part: DatePart) -> Option<Expr> {
    let (family, scale) = unit(part)?;
    // Literal-only contexts such as LAG defaults see the same scalar as a
    // range literal. Keep overflow in the kernel so an unused arm stays lazy.
    let calendar = family == super::Ty::Calendar;
    if let Expr::Literal(ScalarValue::Int64(Some(n)), _) = &count {
        let value = n.checked_mul(scale).and_then(|v| {
            Some(if calendar {
                ScalarValue::IntervalYearMonth(Some(i32::try_from(v).ok()?))
            } else {
                ScalarValue::DurationMicrosecond(Some(v))
            })
        });
        if let Some(value) = value {
            return Some(Expr::Literal(value, None));
        }
    }
    let make = if calendar { &MONTHS } else { &MICROS };
    Some(make.call(vec![count, lit(scale)]))
}

/// The interval of `INTERVAL 'text' from TO to`, a literal, or the error of its text.
pub(crate) fn of_text(text: &str, from: DatePart, to: DatePart) -> Result<Expr, String> {
    let (months, days, nanos) = parts_of_text(text, from, to)?;
    let value = if matches!(to, DatePart::Month) {
        ScalarValue::IntervalYearMonth(Some(months))
    } else if matches!(from, DatePart::Year | DatePart::Month) {
        let nano = i64::try_from(nanos).map_err(|_| "INTERVAL is out of range")?;
        ScalarValue::new_interval_mdn(months, days, nano)
    } else {
        if nanos % 1000 != 0 {
            return Err("A fixed INTERVAL must be an exact number of microseconds".into());
        }
        let us = i128::from(days) * i128::from(MICROS_PER_DAY) + nanos / 1000;
        ScalarValue::DurationMicrosecond(Some(
            i64::try_from(us).map_err(|_| "INTERVAL is out of range")?,
        ))
    };
    Ok(Expr::Literal(value, None))
}

/// The months, days and nanoseconds of the text of `INTERVAL 'text' from TO to`, as GoogleSQL reads
/// it: `Y-M` for years and months, then days, then `H:M:S` for the parts of the time, each group
/// with a sign of its own, for the parts from `from` to `to`.
fn parts_of_text(text: &str, from: DatePart, to: DatePart) -> Result<(i32, i32, i128), String> {
    let invalid = || format!("Invalid INTERVAL value '{text}'");
    let rank = |part: DatePart| match part {
        DatePart::Year => Some(0),
        DatePart::Month => Some(1),
        DatePart::Day => Some(2),
        DatePart::Hour => Some(3),
        DatePart::Minute => Some(4),
        DatePart::Second => Some(5),
        _ => None,
    };
    let (Some(start), Some(end)) = (rank(from), rank(to)) else {
        return Err(format!(
            "Unsupported INTERVAL datetime fields {} TO {}",
            from.name(),
            to.name()
        ));
    };
    if start >= end {
        return Err(format!(
            "Unsupported INTERVAL datetime fields {} TO {}",
            from.name(),
            to.name()
        ));
    }
    let signed = |token: &str| -> (i64, String) {
        match token.strip_prefix('-') {
            Some(rest) => (-1, rest.to_string()),
            None => (1, token.trim_start_matches('+').to_string()),
        }
    };
    let number = |text: &str| text.parse::<i64>().map_err(|_| invalid());
    let mut tokens = text.split_whitespace();
    let (mut months, mut days, mut nanos) = (0i64, 0i64, 0i128);
    if start <= 1 {
        let (sign, token) = signed(tokens.next().ok_or_else(invalid)?);
        let value = match (start, end) {
            (0, _) => {
                let (years, rest) = token.split_once('-').ok_or_else(invalid)?;
                number(years)?
                    .checked_mul(12)
                    .and_then(|n| n.checked_add(number(rest).ok()?))
                    .ok_or_else(invalid)?
            }
            _ => number(&token)?,
        };
        months = sign * value;
    }
    if start <= 2 && end >= 2 {
        let (sign, token) = signed(tokens.next().ok_or_else(invalid)?);
        days = sign * number(&token)?;
    }
    if end >= 3 {
        let (sign, token) = signed(tokens.next().ok_or_else(invalid)?);
        let first = start.max(3);
        let fields: Vec<&str> = token.split(':').collect();
        if fields.len() != end - first + 1 {
            return Err(invalid());
        }
        let mut total: i128 = 0;
        for (offset, field) in fields.iter().enumerate() {
            let unit: i128 = match first + offset {
                3 => 3_600_000_000_000,
                4 => 60_000_000_000,
                _ => 1_000_000_000,
            };
            let value: i128 = match (first + offset, field.split_once('.')) {
                (5, Some((whole, fraction))) => {
                    if fraction.len() > 9 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(invalid());
                    }
                    let digits = format!("{fraction:0<9}");
                    i128::from(number(whole)?) * unit
                        + digits.parse::<i128>().map_err(|_| invalid())?
                }
                _ => i128::from(number(field)?) * unit,
            };
            total += value;
        }
        nanos = i128::from(sign) * total;
    }
    if tokens.next().is_some() {
        return Err(invalid());
    }
    let months = i32::try_from(months).map_err(|_| invalid())?;
    let days = i32::try_from(days).map_err(|_| invalid())?;

    Ok((months, days, nanos))
}

/// The interval of `days`, an `INT64`, such as the difference of two dates.
pub(crate) fn of_days(days: Expr) -> Expr {
    MICROS.call(vec![days, lit(MICROS_PER_DAY)])
}

/// Preserve literal status for negative defaults. Defer overflow to evaluation.
pub(crate) fn negate(interval: Expr) -> Expr {
    use ScalarValue::*;
    let folded = match &interval {
        Expr::Literal(IntervalYearMonth(Some(n)), _) => {
            n.checked_neg().map(|v| IntervalYearMonth(Some(v)))
        }
        Expr::Literal(DurationMicrosecond(Some(n)), _) => {
            n.checked_neg().map(|v| DurationMicrosecond(Some(v)))
        }
        Expr::Literal(IntervalMonthDayNano(Some(v)), _) => multiply_parts(*v, -1)
            .ok()
            .map(|v| IntervalMonthDayNano(Some(v))),
        _ => None,
    };
    match folded {
        Some(scalar) => Expr::Literal(scalar, None),
        None => multiply(interval, lit(-1)),
    }
}

/// `interval * factor`, for an `INT64` factor: each part of the interval times the factor.
pub(crate) fn multiply(interval: Expr, factor: Expr) -> Expr {
    MULTIPLY.call(vec![interval, factor])
}

/// `interval / divisor`, for an `INT64` divisor.
pub(crate) fn divide(interval: Expr, divisor: Expr) -> Expr {
    DIVIDE.call(vec![interval, divisor])
}

fn lit(value: i64) -> Expr {
    Expr::Literal(ScalarValue::Int64(Some(value)), None)
}

pub(super) static MONTHS: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| udf(Op::Months, 2));
pub(super) static MICROS: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| udf(Op::Micros, 2));
pub(crate) static MONTH_COUNT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| udf(Op::MonthCount, 1));
pub(super) static MULTIPLY: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| udf(Op::Multiply, 2));
pub(super) static DIVIDE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| udf(Op::Divide, 2));

fn udf(op: Op, args: usize) -> Arc<ScalarUDF> {
    Arc::new(ScalarUDF::new_from_impl(IntervalFunction {
        op,
        signature: Signature::any(args, Volatility::Immutable),
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Op {
    Months,
    Micros,
    MonthCount,
    Multiply,
    Divide,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct IntervalFunction {
    op: Op,
    signature: Signature,
}

impl ScalarUDFImpl for IntervalFunction {
    fn name(&self) -> &str {
        match self.op {
            Op::Months => "$interval_months",
            Op::Micros => "$interval_micros",
            Op::MonthCount => "$month_count",
            Op::Multiply => "$interval_multiply",
            Op::Divide => "$interval_divide",
        }
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(match self.op {
            Op::Months => DataType::Interval(IntervalUnit::YearMonth),
            Op::Micros => DataType::Duration(TimeUnit::Microsecond),
            Op::MonthCount => DataType::Int32,
            Op::Divide if !matches!(types[0], DataType::Duration(_)) => {
                DataType::Interval(IntervalUnit::MonthDayNano)
            }
            Op::Divide | Op::Multiply => types[0].clone(),
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let input = &arrays[0];
        if self.op == Op::MonthCount {
            let months = input.as_primitive::<IntervalYearMonthType>();
            return super::columnar(Arc::new(months.iter().collect::<Int32Array>()), &args.args);
        }
        let factor = ints(&arrays[1])?;
        let overflow = || crate::library::error::value_error("the interval is out of range".into());
        let result: ArrayRef = match args.return_field.data_type() {
            DataType::Interval(IntervalUnit::MonthDayNano) => {
                let parts = super::structure::convert(input, args.return_field.data_type())?;
                let iter = parts
                    .as_primitive::<IntervalMonthDayNanoType>()
                    .iter()
                    .zip(&factor);
                Arc::new(
                    iter.map(|(v, n)| {
                        v.zip(n)
                            .map(|(v, n)| match self.op {
                                Op::Multiply => multiply_parts(v, n),
                                _ => divide_parts(v, n),
                            })
                            .transpose()
                    })
                    .collect::<Result<IntervalMonthDayNanoArray>>()?,
                )
            }
            ty => {
                let counts = match input.data_type() {
                    DataType::Interval(IntervalUnit::YearMonth) => input
                        .as_primitive::<IntervalYearMonthType>()
                        .iter()
                        .map(|x| x.map(i64::from))
                        .collect(),
                    DataType::Duration(TimeUnit::Microsecond) => input
                        .as_primitive::<DurationMicrosecondType>()
                        .reinterpret_cast::<Int64Type>(),
                    _ => ints(input)?,
                };
                let iter = counts.iter().zip(&factor).map(|(v, n)| {
                    v.zip(n)
                        .map(|(v, n)| match self.op {
                            Op::Divide if n == 0 => {
                                value_err!("division by zero: an interval divided by 0")
                            }
                            Op::Divide => v.checked_div(n).ok_or_else(overflow),
                            _ => v.checked_mul(n).ok_or_else(overflow),
                        })
                        .transpose()
                });
                if matches!(ty, DataType::Duration(_)) {
                    Arc::new(iter.collect::<Result<DurationMicrosecondArray>>()?)
                } else {
                    Arc::new(
                        iter.map(|v| {
                            v?.map(|n| i32::try_from(n).map_err(|_| overflow()))
                                .transpose()
                        })
                        .collect::<Result<IntervalYearMonthArray>>()?,
                    )
                }
            }
        };
        super::columnar(result, &args.args)
    }
}

/// The array `array` as `INT64`s.
fn ints(array: &ArrayRef) -> Result<Int64Array> {
    let cast = datafusion::arrow::compute::cast(array, &DataType::Int64)?;
    Ok(cast.as_primitive::<Int64Type>().clone())
}

fn multiply_parts(value: IntervalMonthDayNano, n: i64) -> Result<IntervalMonthDayNano> {
    let months = i64::from(value.months).checked_mul(n);
    let days = i64::from(value.days).checked_mul(n);
    let nanos = value.nanoseconds.checked_mul(n);
    match (months, days, nanos) {
        (Some(months), Some(days), Some(nanos)) => {
            match (i32::try_from(months), i32::try_from(days)) {
                (Ok(months), Ok(days)) => Ok(IntervalMonthDayNano::new(months, days, nanos)),
                _ => value_err!("the interval is out of range"),
            }
        }
        _ => value_err!("the interval is out of range"),
    }
}

/// The quotient of an interval, as GoogleSQL divides one: the months, then the days with the
/// remainder of the months as 30 days each, then the time with the remainder of the days as 24
/// hours each, in microseconds.
fn divide_parts(value: IntervalMonthDayNano, n: i64) -> Result<IntervalMonthDayNano> {
    if n == 0 {
        return value_err!("division by zero: an interval divided by 0");
    }
    let months = i64::from(value.months);
    let days = i64::from(value.days) + months % n * 30;
    let nanos = i128::from(value.nanoseconds) + i128::from(days % n) * i128::from(NANOS_PER_DAY);
    let micros = nanos / i128::from(n) / i128::from(NANOS_PER_MICRO);
    match (
        (months / n).try_into(),
        (days / n).try_into(),
        (micros * i128::from(NANOS_PER_MICRO)).try_into(),
    ) {
        (Ok(m), Ok(d), Ok(t)) => Ok(IntervalMonthDayNano::new(m, d, t)),
        _ => value_err!("the interval is out of range"),
    }
}

/// Import only noncanonical interval leaves. Preserve other column layouts,
/// including field metadata and extension types.
pub(crate) fn canonical(ty: &DataType) -> Option<DataType> {
    use datafusion::arrow::datatypes::FieldRef;
    let field = |f: &FieldRef| {
        canonical(f.data_type()).map(|t| Arc::new(f.as_ref().clone().with_data_type(t)))
    };
    match ty {
        DataType::Interval(IntervalUnit::DayTime)
        | DataType::Duration(TimeUnit::Second | TimeUnit::Millisecond | TimeUnit::Nanosecond) => {
            Some(super::Ty::Fixed.arrow())
        }
        DataType::Dictionary(_, item)
            if matches!(item.as_ref(), DataType::Interval(_) | DataType::Duration(_)) =>
        {
            Some(super::Ty::of_arrow(item)?.arrow())
        }
        DataType::Dictionary(_, item) => canonical(item),
        DataType::List(f)
        | DataType::LargeList(f)
        | DataType::FixedSizeList(f, _)
        | DataType::ListView(f) => field(f).map(DataType::List),
        DataType::Struct(fields) => {
            let mut changed = false;
            let fields = fields
                .iter()
                .map(|f| match field(f) {
                    Some(new) => {
                        changed = true;
                        new
                    }
                    None => f.clone(),
                })
                .collect();
            changed.then_some(DataType::Struct(fields))
        }
        _ => None,
    }
}

pub(super) fn to_fixed(input: &ArrayRef) -> Result<ArrayRef> {
    use datafusion::arrow::datatypes::{
        DurationMillisecondType, DurationNanosecondType, DurationSecondType, IntervalDayTimeType,
    };
    let mut values = DurationMicrosecondArray::builder(input.len());
    for row in 0..input.len() {
        if input.is_null(row) {
            values.append_null();
            continue;
        }
        let us = match input.data_type() {
            DataType::Interval(IntervalUnit::DayTime) => {
                let v = input.as_primitive::<IntervalDayTimeType>().value(row);
                i128::from(v.days) * i128::from(MICROS_PER_DAY) + i128::from(v.milliseconds) * 1000
            }
            DataType::Duration(TimeUnit::Second) => {
                i128::from(input.as_primitive::<DurationSecondType>().value(row)) * 1_000_000
            }
            DataType::Duration(TimeUnit::Millisecond) => {
                i128::from(input.as_primitive::<DurationMillisecondType>().value(row)) * 1000
            }
            DataType::Duration(TimeUnit::Nanosecond) => {
                let ns = input.as_primitive::<DurationNanosecondType>().value(row);
                if ns % 1000 != 0 {
                    return exec_err!("A fixed INTERVAL must be an exact number of microseconds");
                }
                i128::from(ns / 1000)
            }
            ty => return exec_err!("Cannot convert {ty} to a fixed INTERVAL"),
        };
        values.append_value(i64::try_from(us).map_err(|_| {
            datafusion::common::exec_datafusion_err!("Fixed INTERVAL is out of range")
        })?);
    }
    Ok(Arc::new(values.finish()))
}
