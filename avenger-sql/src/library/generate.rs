//! Inclusive calendar and elapsed-time sequences. Keep the signed count
//! separate from its scale so an overshooting step need not fit an interval.
use super::{columnar, error::value_err, lit_i64, DatePart};
use crate::types;
use chrono::{Datelike, NaiveDate};
use datafusion::{
    arrow::{
        array::{new_empty_array, Array, ArrayRef, AsArray, ListBuilder, PrimitiveBuilder},
        datatypes::{
            ArrowPrimitiveType, DataType, Date32Type, Int64Type, TimestampMicrosecondType,
        },
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use std::sync::Arc;

const LIMIT: usize = 16_000;
pub(super) const EPOCH: i32 = 719_163;
pub(super) const FIRST_DAY: i64 = -719_162;
pub(super) const LAST_DAY: i64 = 2_932_896;
pub(super) const DAY: i64 = super::interval::MICROS_PER_DAY;

// The Arrow representations admit years outside GoogleSQL's 1..=9999.
pub(super) fn in_domain(value: i64, date: bool) -> bool {
    let units = if date { 1 } else { DAY };
    (FIRST_DAY * units..(LAST_DAY + 1) * units).contains(&value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Step {
    Days,
    Months,
    Micros,
}
impl Step {
    pub(crate) fn of(part: DatePart, date: bool) -> Option<(Self, i64)> {
        if !date {
            return part.micros().map(|scale| (Self::Micros, scale));
        }
        Some(match part {
            DatePart::Day => (Self::Days, 1),
            DatePart::Week(_) => (Self::Days, 7),
            DatePart::Month => (Self::Months, 1),
            DatePart::Quarter => (Self::Months, 3),
            DatePart::Year => (Self::Months, 12),
            _ => return None,
        })
    }
    fn udf(self, safe: bool) -> Arc<ScalarUDF> {
        Arc::new(ScalarUDF::new_from_impl(Generate {
            step: self,
            safe,
            signature: Signature::any(4, Volatility::Immutable),
        }))
    }
    pub(crate) fn call(self, safe: bool, start: Expr, end: Expr, count: Expr, scale: i64) -> Expr {
        self.udf(safe).call(vec![start, end, count, lit_i64(scale)])
    }
    fn ty(self) -> DataType {
        match self {
            Self::Days | Self::Months => DataType::Date32,
            Self::Micros => types::timestamp(),
        }
    }
    fn advance(self, current: i64, delta: i128) -> Option<i64> {
        let next = i128::from(current) + delta;
        match self {
            Self::Days => i64::try_from(next).ok().filter(|v| in_domain(*v, true)),
            Self::Micros => i64::try_from(next).ok().filter(|v| in_domain(*v, false)),
            Self::Months => {
                let date = NaiveDate::from_num_days_from_ce_opt(
                    i32::try_from(current).ok()?.checked_add(EPOCH)?,
                )?;
                let months = chrono::Months::new(u32::try_from(delta.unsigned_abs()).ok()?);
                let date = if delta < 0 {
                    date.checked_sub_months(months)?
                } else {
                    date.checked_add_months(months)?
                };
                (1..=9999)
                    .contains(&date.year())
                    .then(|| i64::from(date.num_days_from_ce() - EPOCH))
            }
        }
    }
}

pub(super) fn functions() -> impl Iterator<Item = Arc<ScalarUDF>> {
    [Step::Days, Step::Months, Step::Micros]
        .into_iter()
        .flat_map(|step| [step.udf(false), step.udf(true)])
}

#[derive(Debug, Hash, PartialEq, Eq)]
struct Generate {
    step: Step,
    safe: bool,
    signature: Signature,
}

impl ScalarUDFImpl for Generate {
    fn name(&self) -> &str {
        match (self.step, self.safe) {
            (Step::Days, false) => "$generate_days",
            (Step::Days, true) => "$safe_generate_days",
            (Step::Months, false) => "$generate_months",
            (Step::Months, true) => "$safe_generate_months",
            (Step::Micros, false) => "$generate_instants",
            (Step::Micros, true) => "$safe_generate_instants",
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        let ty = self.step.ty();
        if types != [ty.clone(), ty.clone(), DataType::Int64, DataType::Int64] {
            return exec_err!("Invalid argument types for {}", self.name());
        }
        Ok(DataType::new_list(ty, true))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(args.return_type())));
        }
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let out = match self.step {
            Step::Micros => self.lists::<TimestampMicrosecondType>(&arrays)?,
            _ => self.lists::<Date32Type>(&arrays)?,
        };
        columnar(out, &args.args)
    }
}
impl Generate {
    fn lists<T>(&self, args: &[ArrayRef]) -> Result<ArrayRef>
    where
        T: ArrowPrimitiveType,
        T::Native: Into<i64> + TryFrom<i64>,
    {
        let start = args[0].as_primitive::<T>();
        let end = args[1].as_primitive::<T>();
        let counts = args[2].as_primitive::<Int64Type>();
        let scales = args[3].as_primitive::<Int64Type>();
        let mut builder =
            ListBuilder::new(PrimitiveBuilder::<T>::new().with_data_type(self.step.ty()));
        let mut row = Vec::new();
        'rows: for i in 0..start.len() {
            if args.iter().any(|a| a.is_null(i)) {
                builder.append(false);
                continue;
            }
            let delta = i128::from(counts.value(i)) * i128::from(scales.value(i));
            if delta == 0 {
                if self.safe {
                    builder.append(false);
                    continue;
                }
                return value_err!("Sequence step cannot be 0");
            }
            row.clear();
            let mut current = start.value(i).into();
            let last = end.value(i).into();
            let date = self.step != Step::Micros;
            if !in_domain(current, date) || !in_domain(last, date) {
                if self.safe {
                    builder.append(false);
                    continue;
                }
                return value_err!("Temporal array bounds must be in years 1 through 9999");
            }
            // Fixed steps have an exact length. Reject a huge range before
            // generating thousands of values for a row that will be discarded.
            let oversized = self.step != Step::Months
                && (i128::from(last) - i128::from(current)) / delta >= LIMIT as i128;
            while if delta > 0 {
                current <= last
            } else {
                current >= last
            } {
                if oversized || row.len() == LIMIT {
                    if !self.safe {
                        return value_err!(
                            "Cannot generate arrays with more than {LIMIT} elements"
                        );
                    }
                    builder.append(false);
                    continue 'rows;
                }
                let Ok(v) = T::Native::try_from(current) else {
                    return exec_err!("Invalid generated temporal value");
                };
                row.push(v);
                let Some(next) = self.step.advance(current, delta) else {
                    break;
                };
                current = next;
            }
            if builder.values().values_slice().len() + row.len() > i32::MAX as usize {
                return exec_err!("Generated arrays exceed the Arrow list offset limit");
            }
            builder.values().append_slice(&row);
            builder.append(true);
        }
        Ok(Arc::new(builder.finish()))
    }
}

#[test]
fn empty_batch_skips_a_zero_step() {
    use datafusion::common::ScalarValue;
    super::check_empty_batch(
        &Step::Days.udf(false),
        vec![
            ScalarValue::Date32(Some(0)),
            ScalarValue::Date32(Some(1)),
            0i64.into(),
            1i64.into(),
        ],
    );
}
