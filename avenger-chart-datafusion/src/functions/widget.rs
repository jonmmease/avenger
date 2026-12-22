//! The aggregate of one bound call of a widget: its widget without the values of a fitted domain,
//! and the summary of its column, which its accumulator computes.

use std::{collections::BTreeSet, sync::Arc};

use arrow::{
    array::{new_empty_array, Array, ArrayRef, AsArray},
    compute::{cast, filter, is_not_null},
    datatypes::{DataType, Field, FieldRef},
    row::{RowConverter, SortField},
};
use avenger_chart::{
    chart_field,
    functions::{WidgetSummary, WidgetTemplate},
    list_value,
};
use datafusion_common::{exec_datafusion_err, Result, ScalarValue};
use datafusion_expr::{
    function::{AccumulatorArgs, StateFieldsArgs},
    Accumulator, AggregateUDFImpl, Signature, Volatility,
};

/// One bound call of a widget: its template and the field of its column. It takes the column of
/// the call, whose values it summarizes when the widget fits its domain to them: the least and
/// the greatest value of a slider or a range slider, and the distinct values of a radio group or
/// a check box list, without nulls, in ascending order. The summary has the type of the field, to
/// which the aggregate casts the values of a column of another type, as a widget of a variable
/// needs when its column and its variable hold one kind of values in two Arrow types. A widget
/// of a variable whose call gives no column summarizes nothing: a binding gives it a null of the
/// type of the values of its domain in the place of the column, and a field of that type.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WidgetInstance {
    template: WidgetTemplate,
    field: FieldRef,
    signature: Signature,
}

impl WidgetInstance {
    /// The bound call of `template` over the column `field`, or for a call without a column, over
    /// a null of the type of the values of the widget's domain, whose field `field` is.
    pub fn new(template: WidgetTemplate, field: FieldRef) -> Self {
        Self {
            template,
            field,
            signature: Signature::user_defined(Volatility::Immutable),
        }
    }

    /// The template and the field of the column.
    pub(crate) fn parts(&self) -> (&WidgetTemplate, &FieldRef) {
        (&self.template, &self.field)
    }

    /// The type of the values of the column, without its dictionary.
    fn value_type(&self) -> &DataType {
        match self.field.data_type() {
            DataType::Dictionary(_, values) => values,
            data_type => data_type,
        }
    }
}

impl AggregateUDFImpl for WidgetInstance {
    fn name(&self) -> &str {
        self.template.name()
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        Ok(arg_types.to_vec())
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }

    fn return_field(&self, _arg_fields: &[FieldRef]) -> Result<FieldRef> {
        Ok(Arc::new(chart_field(self.template.name(), true)))
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let item = Field::new_list_field(self.value_type().clone(), true);
        Ok(vec![Arc::new(Field::new(
            format!("{}[summary]", args.name),
            DataType::List(Arc::new(item)),
            true,
        ))])
    }

    fn accumulator(&self, _args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        let data_type = self.value_type().clone();
        let converter = match self.template.summary() {
            WidgetSummary::None => None,
            WidgetSummary::Extent | WidgetSummary::Items => {
                Some(RowConverter::new(vec![SortField::new(data_type.clone())])?)
            }
        };
        Ok(Box::new(WidgetAccumulator {
            instance: self.clone(),
            data_type,
            converter,
            rows: BTreeSet::new(),
        }))
    }
}

/// The summary of the column of one group: the encoded rows of its values, in ascending order,
/// which hold the least and the greatest value for an extent, and each distinct value for items.
#[derive(Debug)]
struct WidgetAccumulator {
    instance: WidgetInstance,
    data_type: DataType,
    /// The converter of the values to rows that compare as the values do, or `None` for a widget
    /// that summarizes nothing.
    converter: Option<RowConverter>,
    rows: BTreeSet<Box<[u8]>>,
}

impl WidgetAccumulator {
    /// Adds the values `values` of the column to the summary.
    fn add(&mut self, values: &ArrayRef) -> Result<()> {
        let Some(converter) = &self.converter else {
            return Ok(());
        };
        let values = match values.data_type() == &self.data_type {
            true => values.clone(),
            false => cast(values, &self.data_type)?,
        };
        let values = match values.null_count() {
            0 => values,
            _ => filter(&values, &is_not_null(&values)?)?,
        };
        let rows = converter.convert_columns(&[values])?;
        match self.instance.template.summary() {
            WidgetSummary::Items => {
                for row in &rows {
                    if !self.rows.contains(row.as_ref()) {
                        self.rows.insert(row.as_ref().into());
                    }
                }
            }
            _ => {
                let (least, greatest) = (rows.iter().min(), rows.iter().max());
                for row in least.into_iter().chain(greatest) {
                    self.rows.insert(row.as_ref().into());
                }
                // An extent holds its two ends.
                while self.rows.len() > 2 {
                    let second = (self.rows.iter().nth(1).cloned()).expect("a second row");
                    self.rows.remove(&second);
                }
            }
        }
        Ok(())
    }

    /// The values of the summary, in ascending order.
    fn values(&self) -> Result<ArrayRef> {
        let Some(converter) = &self.converter else {
            return Ok(new_empty_array(&self.data_type));
        };
        let parser = converter.parser();
        let rows = self.rows.iter().map(|row| parser.parse(row));
        let mut columns = converter.convert_rows(rows)?;
        Ok(columns.remove(0))
    }
}

impl Accumulator for WidgetAccumulator {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        match values.first() {
            Some(values) => self.add(values),
            None => Ok(()),
        }
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        let Some(state) = states.first() else {
            return Ok(());
        };
        let lists = state.as_list::<i32>();
        for row in 0..lists.len() {
            if lists.is_valid(row) {
                self.add(&lists.value(row))?;
            }
        }
        Ok(())
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        Ok(vec![ScalarValue::try_from_array(
            &list_value(self.values()?),
            0,
        )?])
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let template = &self.instance.template;
        let name = template.name();
        let values = match template.summary() {
            WidgetSummary::None => None,
            WidgetSummary::Extent | WidgetSummary::Items => Some(self.values()?),
        };
        let chart = (template.chart(values, super::FORMAT_SYNTAXES))
            .map_err(|error| exec_datafusion_err!("{name}(): {error}"))?;
        let bytes = super::intermediate::encode(chart)
            .map_err(|error| exec_datafusion_err!("{name}(): {error}"))?;
        Ok(ScalarValue::BinaryView(Some(bytes.to_vec())))
    }

    fn size(&self) -> usize {
        std::mem::size_of_val(self) + self.rows.iter().map(|row| row.len()).sum::<usize>()
    }
}
