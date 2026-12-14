//! `PERCENTILE_CONT` and `PERCENTILE_DISC`, which compute their percentiles exactly, as GoogleSQL
//! does: the position of a percentile among the values comes from the exact value of the
//! `FLOAT64` percentile, not from a rounded product, `NaN` sorts before the other values, and
//! `RESPECT NULLS` sorts the `NULL`s before them.

use std::{cmp::Ordering, sync::Arc};

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, BooleanArray},
        compute::{cast, concat},
        datatypes::{DataType, Field, FieldRef, Float64Type},
        row::{RowConverter, SortField},
    },
    common::{exec_err, utils::SingleRowListArrayBuilder, Result, ScalarValue},
    logical_expr::{
        function::{AccumulatorArgs, StateFieldsArgs},
        utils::format_state_name,
        Accumulator, AggregateUDF, AggregateUDFImpl, Signature, Volatility,
    },
};

/// Whether a percentile interpolates between the two nearest values or picks one of the values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Cont,
    Disc,
}

impl Kind {
    /// The name of the function in a plan.
    fn name(self) -> &'static str {
        match self {
            Kind::Cont => "$percentile_cont",
            Kind::Disc => "$percentile_disc",
        }
    }

    /// The name of the function in a script, which its errors give.
    fn written(self) -> &'static str {
        match self {
            Kind::Cont => "PERCENTILE_CONT",
            Kind::Disc => "PERCENTILE_DISC",
        }
    }

    /// The kind of the function named `name` in a plan.
    pub(crate) fn of(name: &str) -> Option<Kind> {
        [Kind::Cont, Kind::Disc]
            .into_iter()
            .find(|kind| kind.name() == name)
    }
}

/// The aggregate of a percentile of the values of a group, of the values and the percentile, which
/// takes the `NULL` values as the lowest values when `respect_nulls` holds and leaves them out
/// otherwise.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct Percentile {
    pub kind: Kind,
    pub respect_nulls: bool,
    signature: Signature,
}

/// The aggregate of a percentile of the kind `kind`.
pub(crate) fn udaf(kind: Kind, respect_nulls: bool) -> Arc<AggregateUDF> {
    Arc::new(AggregateUDF::new_from_impl(Percentile {
        kind,
        respect_nulls,
        signature: Signature::any(2, Volatility::Immutable),
    }))
}

impl AggregateUDFImpl for Percentile {
    fn name(&self) -> &str {
        self.kind.name()
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(match self.kind {
            Kind::Cont => DataType::Float64,
            Kind::Disc => arg_types[0].clone(),
        })
    }

    /// The values of the group, with their `NULL`s, and the percentile, which the accumulator of
    /// a merge reads from the states alone.
    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let value = args.input_fields[0].data_type().clone();
        let values = DataType::List(Arc::new(Field::new_list_field(value, true)));
        Ok(vec![
            Arc::new(Field::new(
                format_state_name(args.name, "values"),
                values,
                true,
            )),
            Arc::new(Field::new(
                format_state_name(args.name, "percentile"),
                DataType::Float64,
                true,
            )),
        ])
    }

    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(PercentileAccumulator {
            kind: self.kind,
            respect_nulls: self.respect_nulls,
            data_type: args.return_field.data_type().clone(),
            values: Vec::new(),
            percentile: None,
        }))
    }
}

#[derive(Debug)]
struct PercentileAccumulator {
    kind: Kind,
    respect_nulls: bool,
    /// The type of the result.
    data_type: DataType,
    values: Vec<ArrayRef>,
    percentile: Option<f64>,
}

impl PercentileAccumulator {
    /// The percentile of the rows of `percentiles`, which is one value for the call, checked as
    /// the analysis checks a literal, since a variable or a query parameter gives its value only
    /// when the plan runs.
    fn read_percentile(&mut self, percentiles: &ArrayRef) -> Result<()> {
        if self.percentile.is_some() || percentiles.is_empty() {
            return Ok(());
        }
        let name = self.kind.written();
        let percentile = match ScalarValue::try_from_array(percentiles, 0)? {
            ScalarValue::Float64(Some(percentile)) => percentile,
            ScalarValue::Float64(None) | ScalarValue::Null => {
                return exec_err!("Argument 2 to {name} must be non-NULL");
            }
            other => return exec_err!("Argument 2 to {name} is a {}", other.data_type()),
        };
        if !(0.0..=1.0).contains(&percentile) {
            return exec_err!("Argument 2 to {name} must be between 0 and 1");
        }
        self.percentile = Some(percentile);
        Ok(())
    }
}

impl Accumulator for PercentileAccumulator {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.read_percentile(&values[1])?;
        if !values[0].is_empty() {
            self.values.push(Arc::clone(&values[0]));
        }
        Ok(())
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        let values = match self.values.as_slice() {
            [] => datafusion::arrow::array::new_empty_array(&self.input_type()),
            arrays => concat(&arrays.iter().map(|a| a.as_ref()).collect::<Vec<_>>())?,
        };
        let values = SingleRowListArrayBuilder::new(values)
            .with_nullable(true)
            .build_list_scalar();
        Ok(vec![values, ScalarValue::Float64(self.percentile)])
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        let lists = states[0].as_list::<i32>();
        for index in 0..lists.len() {
            if lists.is_valid(index) {
                let values = lists.value(index);
                if !values.is_empty() {
                    self.values.push(values);
                }
            }
        }
        let percentiles = states[1].as_primitive::<Float64Type>();
        if self.percentile.is_none() {
            self.percentile = percentiles.iter().flatten().next();
        }
        Ok(())
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let null = ScalarValue::try_from(&self.data_type);
        let Some(percentile) = self.percentile else {
            return null;
        };
        let values = match self.values.as_slice() {
            [] => return null,
            arrays => concat(&arrays.iter().map(|a| a.as_ref()).collect::<Vec<_>>())?,
        };
        match self.kind {
            Kind::Cont => {
                let values = cast(&values, &DataType::Float64)?;
                let value = cont(
                    values.as_primitive::<Float64Type>(),
                    percentile,
                    self.respect_nulls,
                );
                Ok(ScalarValue::Float64(value))
            }
            Kind::Disc => disc(&values, percentile, self.respect_nulls),
        }
    }

    fn size(&self) -> usize {
        size_of_val(self)
            + (self.values.iter())
                .map(|values| values.get_array_memory_size())
                .sum::<usize>()
    }
}

impl PercentileAccumulator {
    /// The type of the values, which is the type of the result of `PERCENTILE_DISC`.
    fn input_type(&self) -> DataType {
        match self.kind {
            Kind::Cont => DataType::Float64,
            Kind::Disc => self.data_type.clone(),
        }
    }
}

/// The order of the values: `NaN` first, as GoogleSQL orders it.
fn order(a: &f64, b: &f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
    }
}

/// The value at `percentile` of `values`, interpolated between the two nearest values. With
/// `respect_nulls`, the `NULL`s come first: a position on a `NULL` gives `NULL`, and a position
/// between a `NULL` and a value gives the value.
fn cont(
    values: &datafusion::arrow::array::Float64Array,
    percentile: f64,
    respect_nulls: bool,
) -> Option<f64> {
    let nulls = if respect_nulls {
        values.null_count()
    } else {
        0
    };
    let mut sorted: Vec<f64> = values.iter().flatten().collect();
    let count = nulls + sorted.len();
    if count == 0 {
        return None;
    }
    sorted.sort_unstable_by(order);
    let at = |index: u64| {
        let index = index as usize;
        (index >= nulls).then(|| sorted[index - nulls])
    };
    let position = position(percentile, (count - 1) as u64);
    if position.exact {
        return at(position.index);
    }
    match (at(position.index), at(position.index + 1)) {
        (Some(low), Some(high)) => Some(low * position.low + high * position.high),
        (low, high) => high.or(low),
    }
}

/// The value at `percentile` of `values`: the first value whose fraction of the values at or
/// before it reaches the percentile. With `respect_nulls`, the `NULL`s come first.
fn disc(values: &ArrayRef, percentile: f64, respect_nulls: bool) -> Result<ScalarValue> {
    let nulls = values.null_count();
    let count = match respect_nulls {
        true => values.len(),
        false => values.len() - nulls,
    };
    if count == 0 {
        return ScalarValue::try_from(values.data_type());
    }
    // The order of the values, `NULL`s first, and `NaN` before the other floats.
    let first = SortField::new_with_options(
        DataType::Boolean,
        datafusion::arrow::compute::SortOptions {
            descending: false,
            nulls_first: true,
        },
    );
    let keys = super::interval_key::keys(values)?;
    let field = SortField::new_with_options(
        keys.data_type().clone(),
        datafusion::arrow::compute::SortOptions {
            descending: false,
            nulls_first: true,
        },
    );
    let (fields, columns) = match values.data_type() {
        DataType::Float16 | DataType::Float32 | DataType::Float64 => {
            let floats = cast(values, &DataType::Float64)?;
            let numbers: BooleanArray = (floats.as_primitive::<Float64Type>().iter())
                .map(|value| value.map(|value| !value.is_nan()))
                .collect();
            (
                vec![first, field],
                vec![Arc::new(numbers) as ArrayRef, Arc::clone(values)],
            )
        }
        _ => (vec![field], vec![keys]),
    };
    let rows = RowConverter::new(fields)?.convert_columns(&columns)?;
    let mut sorted: Vec<usize> = (0..values.len()).collect();
    sorted.sort_unstable_by(|a, b| rows.row(*a).cmp(&rows.row(*b)));
    let index = disc_index(percentile, count as u64) as usize;
    let index = match respect_nulls {
        true => index,
        false => nulls + index,
    };
    ScalarValue::try_from_array(values, sorted[index])
}

/// The position of a percentile among the values, from the first at 0 to the last at `last`: the
/// index of the value at or before it, whether it falls on that value, and the weights of that
/// value and the next.
#[derive(Debug, PartialEq)]
struct Position {
    index: u64,
    exact: bool,
    low: f64,
    high: f64,
}

/// `percentile`, a value from 0 to 1, as `mantissa * 2^exponent`.
fn decompose(percentile: f64) -> (u64, i32) {
    let bits = percentile.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    match exponent {
        0 => (fraction, -1074),
        _ => (fraction | (1 << 52), exponent - 1075),
    }
}

/// `value * 2^-shift`.
fn scaled(value: u128, shift: u32) -> f64 {
    // In two steps, since `2^-shift` alone can be below the least normal float.
    let step = shift.min(64);
    value as f64 * 2f64.powi(-(step as i32)) * 2f64.powi(-((shift - step) as i32))
}

/// The exact position of `percentile * last`: the product of the percentile's mantissa and `last`
/// takes at most 117 bits.
fn position(percentile: f64, last: u64) -> Position {
    let at = |index| Position {
        index,
        exact: true,
        low: 1.0,
        high: 0.0,
    };
    if percentile == 0.0 || last == 0 {
        return at(0);
    }
    if percentile == 1.0 {
        return at(last);
    }
    let (mantissa, exponent) = decompose(percentile);
    let shift = exponent.unsigned_abs();
    let product = mantissa as u128 * last as u128;
    if shift >= 128 {
        // The product is below 1 at this scale, so the position is before the second value.
        let high = scaled(product, shift);
        return Position {
            index: 0,
            exact: product == 0,
            low: 1.0 - high,
            high,
        };
    }
    let rest = product & ((1 << shift) - 1);
    Position {
        index: (product >> shift) as u64,
        exact: rest == 0,
        low: scaled((1 << shift) - rest, shift),
        high: scaled(rest, shift),
    }
}

/// The index of the value of `PERCENTILE_DISC` among `count` values: the least index `i` with
/// `(i + 1) / count >= percentile`, computed exactly.
fn disc_index(percentile: f64, count: u64) -> u64 {
    if percentile == 0.0 {
        return 0;
    }
    if percentile == 1.0 {
        return count - 1;
    }
    let (mantissa, exponent) = decompose(percentile);
    let shift = exponent.unsigned_abs();
    let product = mantissa as u128 * count as u128;
    let ceiling = match shift >= 128 {
        true => u128::from(product > 0),
        false => (product >> shift) + u128::from(product & ((1 << shift) - 1) != 0),
    };
    (ceiling as u64).saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::arrow::array::{Float64Array, Int64Array, StringArray};

    #[test]
    fn positions_come_from_the_exact_percentile() {
        // 0.29 is below 29/100 as a float, so the position is just before the value at 29, which
        // the interpolation of the weights rounds to that value.
        let at = position(0.29, 100);
        assert_eq!((at.index, at.exact), (28, false));
        assert_eq!(28.0 * at.low + 29.0 * at.high, 29.0);
        // 0.07 is above 7/100, so the 8th value of 100 is the first to reach it.
        assert_eq!(disc_index(0.07, 100), 7);
        assert_eq!(disc_index(0.5, 4), 1);
        assert_eq!(disc_index(1.0, 3), 2);
        assert_eq!(disc_index(0.0, 3), 0);
        assert_eq!(
            position(0.5, 2),
            Position {
                index: 1,
                exact: true,
                low: 1.0,
                high: 0.0
            }
        );
    }

    #[test]
    fn interpolations_follow_googlesql() {
        let values = |values: &[Option<f64>]| Float64Array::from(values.to_vec());
        let ignore = |v: &[Option<f64>], p| cont(&values(v), p, false);
        let respect = |v: &[Option<f64>], p| cont(&values(v), p, true);
        let (inf, nan) = (f64::INFINITY, f64::NAN);
        assert_eq!(
            ignore(&[Some(0.1), Some(0.7)], 0.3),
            Some(0.27999999999999997)
        );
        assert_eq!(
            ignore(&[Some(0.1), Some(0.7)], 0.7),
            Some(0.5199999999999999)
        );
        assert_eq!(ignore(&[Some(1.0), Some(inf)], 0.0), Some(1.0));
        assert_eq!(ignore(&[Some(1.0), Some(inf)], 0.5), Some(inf));
        assert!(ignore(&[Some(-inf), Some(inf)], 0.5).unwrap().is_nan());
        assert_eq!(ignore(&[Some(inf), Some(1.0), Some(nan)], 0.5), Some(1.0));
        assert!(ignore(&[Some(1.0), Some(nan), Some(2.0)], 0.25)
            .unwrap()
            .is_nan());
        assert_eq!(ignore(&[None, None], 0.5), None);
        let some = [Some(1.0), Some(2.0), None, Some(40.0)];
        assert_eq!(ignore(&some, 0.5), Some(2.0));
        assert_eq!(respect(&some, 0.5), Some(1.5));
        assert_eq!(respect(&[None, Some(1.0)], 0.1), Some(1.0));
        assert_eq!(respect(&[None, None, Some(1.0)], 0.4), None);
        assert_eq!(respect(&[None, None, Some(1.0)], 0.5), None);
        assert_eq!(respect(&[None, None, Some(1.0), Some(3.0)], 0.6), Some(1.0));
    }

    #[test]
    fn discrete_percentiles_follow_googlesql() {
        let ints: ArrayRef = Arc::new(Int64Array::from(vec![None, Some(3), Some(1)]));
        assert_eq!(
            disc(&ints, 0.0, false).unwrap(),
            ScalarValue::Int64(Some(1))
        );
        assert_eq!(disc(&ints, 0.0, true).unwrap(), ScalarValue::Int64(None));
        assert_eq!(disc(&ints, 0.5, true).unwrap(), ScalarValue::Int64(Some(1)));
        let floats: ArrayRef = Arc::new(Float64Array::from(vec![f64::INFINITY, 1.0, f64::NAN]));
        assert_eq!(
            disc(&floats, 0.5, false).unwrap(),
            ScalarValue::Float64(Some(1.0))
        );
        let strings: ArrayRef = Arc::new(StringArray::from(vec!["b", "a", "c"]));
        assert_eq!(disc(&strings, 0.5, false).unwrap(), ScalarValue::from("b"));
    }
}
