//! MIN and MAX compare the elapsed length of intervals but return the calendar
//! components of an input. Partial aggregates carry just that interval.
use super::interval_key::keys;
use datafusion::{
    arrow::{
        array::ArrayRef,
        datatypes::DataType,
        row::{OwnedRow, RowConverter, Rows, SortField},
    },
    common::{Result, ScalarValue},
    logical_expr::{
        function::AccumulatorArgs, Accumulator, AggregateUDF, AggregateUDFImpl, Signature,
        Volatility,
    },
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Extreme {
    maximum: bool,
    signature: Signature,
}
pub(crate) fn extreme(maximum: bool) -> Arc<AggregateUDF> {
    Arc::new(AggregateUDF::new_from_impl(Extreme {
        maximum,
        signature: Signature::any(1, Volatility::Immutable),
    }))
}
impl AggregateUDFImpl for Extreme {
    fn name(&self) -> &str {
        if self.maximum {
            "$interval_max"
        } else {
            "$interval_min"
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(types[0].clone())
    }
    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(Best::new(self.maximum, args, false)?))
    }
    fn create_sliding_accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(Best::new(self.maximum, args, true)?))
    }
}

// Sliding frames can evict the representative of a tie while another
// representation remains, so count the different payloads separately.
#[derive(Debug)]
struct Best {
    maximum: bool,
    null: ScalarValue,
    value: Option<(OwnedRow, ScalarValue)>,
    window: Option<BTreeMap<OwnedRow, (usize, ScalarValue)>>,
}

impl Best {
    fn new(maximum: bool, args: AccumulatorArgs, sliding: bool) -> Result<Self> {
        Ok(Self {
            maximum,
            null: ScalarValue::try_from(args.return_field.data_type())?,
            value: None,
            window: sliding.then(BTreeMap::new),
        })
    }

    /// The original bytes break ties only in a sliding window, where
    /// removing a row must remove that exact representation.
    fn ordered(&self, values: &ArrayRef) -> Result<Rows> {
        let mut columns = vec![keys(values)?];
        if self.window.is_some() {
            columns.push(values.clone());
        }
        let fields = columns
            .iter()
            .map(|a| SortField::new(a.data_type().clone()))
            .collect();
        Ok(RowConverter::new(fields)?.convert_columns(&columns)?)
    }
}

impl Accumulator for Best {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        let array = &values[0];
        let rows = self.ordered(array)?;
        let valid = (0..array.len()).filter(|i| array.is_valid(*i));
        if let Some(window) = &mut self.window {
            for i in valid {
                use std::collections::btree_map::Entry;
                match window.entry(rows.row(i).owned()) {
                    Entry::Occupied(mut e) => e.get_mut().0 += 1,
                    Entry::Vacant(e) => {
                        e.insert((1, ScalarValue::try_from_array(array, i)?));
                    }
                }
            }
        } else {
            let better = |ord: std::cmp::Ordering| {
                if self.maximum {
                    ord.is_gt()
                } else {
                    ord.is_lt()
                }
            };
            if let Some(i) = valid.reduce(|a, b| {
                if better(rows.row(b).cmp(&rows.row(a))) {
                    b
                } else {
                    a
                }
            }) {
                if self
                    .value
                    .as_ref()
                    .is_none_or(|(key, _)| better(rows.row(i).cmp(&key.row())))
                {
                    self.value =
                        Some((rows.row(i).owned(), ScalarValue::try_from_array(array, i)?));
                }
            }
        }
        Ok(())
    }
    fn supports_retract_batch(&self) -> bool {
        self.window.is_some()
    }
    fn retract_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        let array = &values[0];
        let rows = self.ordered(array)?;
        let Some(window) = &mut self.window else {
            return datafusion::common::internal_err!(
                "Retraction requires a sliding interval aggregate"
            );
        };
        for i in (0..array.len()).filter(|i| array.is_valid(*i)) {
            let key = rows.row(i).owned();
            if let Some((count, _)) = window.get_mut(&key) {
                *count -= 1;
                if *count == 0 {
                    window.remove(&key);
                }
            }
        }
        Ok(())
    }
    fn evaluate(&mut self) -> Result<ScalarValue> {
        let v = match &self.window {
            None => self.value.as_ref().map(|(_, v)| v),
            Some(window) => {
                let entry = if self.maximum {
                    window.last_key_value()
                } else {
                    window.first_key_value()
                };
                entry.map(|(_, (_, v))| v)
            }
        };
        Ok(v.unwrap_or(&self.null).clone())
    }
    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        self.update_batch(states)
    }
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        Ok(vec![self.evaluate()?])
    }
    fn size(&self) -> usize {
        std::mem::size_of_val(self)
            + self.window.as_ref().map_or(0, |m| {
                m.len() * std::mem::size_of::<(OwnedRow, usize, ScalarValue)>()
            })
    }
}
