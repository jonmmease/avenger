//! A flex item and its sizing expressions travel in one column, including
//! through the ordering and partial states of an aggregate composition.
use std::sync::{Arc, LazyLock};

use arrow::{
    array::{Array, ArrayRef, AsArray, StructArray},
    datatypes::{DataType, Field, FieldRef, Float64Type},
};
use avenger_chart::{
    chart_field, charts_from_arrow,
    functions::{Child, Composition},
    proto::{track::Size, Track},
    results::is_chart_field,
    Decode,
};
use datafusion_common::{
    exec_datafusion_err, exec_err, plan_datafusion_err, plan_err, Result, ScalarValue,
};
use datafusion_expr::{
    ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
    Volatility,
};

/// The named arguments after the chart, in the order of the struct fields.
pub const FLEX_OPTIONS: [&str; 5] = ["length", "grow", "min", "basis", "max"];

static FLEX_ITEM: LazyLock<DataType> = LazyLock::new(|| {
    let fields = std::iter::once(chart_field("child", true))
        .chain(FLEX_OPTIONS.map(|name| Field::new(name, DataType::Float64, true)));
    DataType::Struct(fields.collect())
});

pub fn is_flex_item(spec: &Composition, ty: &DataType) -> bool {
    spec.kind.is_stack() && ty == &*FLEX_ITEM
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Flex(Signature);

pub fn flex() -> ScalarUDF {
    ScalarUDF::new_from_impl(Flex(Signature::user_defined(Volatility::Immutable)))
}

impl ScalarUDFImpl for Flex {
    fn name(&self) -> &str {
        "avenger_flex"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn coerce_types(&self, types: &[DataType]) -> Result<Vec<DataType>> {
        if types.len() != 1 + FLEX_OPTIONS.len() {
            return plan_err!("flex() requires a chart and its sizing options");
        }
        let mut types = types.to_vec();
        types[1..].fill(DataType::Float64);
        Ok(types)
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(FLEX_ITEM.clone())
    }
    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        if args.arg_fields.len() != FLEX_OPTIONS.len() + 1 {
            return plan_err!("flex() requires a chart and its sizing options");
        }
        let child = &args.arg_fields[0];
        if !is_chart_field(child) && child.data_type() != &DataType::Null {
            return plan_err!("flex() requires a chart as its first argument");
        }
        // Diagnose fixed sizing mistakes even if the input table has no rows.
        // Computed dimensions are validated on the finished panel instead.
        if args.scalar_arguments[1..].iter().all(Option::is_some) {
            let mut values = [None; FLEX_OPTIONS.len()];
            for (value, arg) in values.iter_mut().zip(&args.scalar_arguments[1..]) {
                if let ScalarValue::Float64(n) = arg.unwrap().cast_to(&DataType::Float64)? {
                    *value = n.map(|n| n as f32);
                }
            }
            make_track(values)
                .map_err(|e| plan_datafusion_err!("{e}"))?
                .check_stack_size()
                .map_err(|e| plan_datafusion_err!("{e}"))?;
        }
        Ok(Arc::new(Field::new(self.name(), FLEX_ITEM.clone(), false)))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let DataType::Struct(fields) = args.return_type() else {
            return exec_err!("expected a flex item");
        };
        let mut columns = args
            .args
            .iter()
            .map(|v| v.clone().into_array(args.number_rows))
            .collect::<Result<Vec<_>>>()?;
        if columns[0].data_type() == &DataType::Null {
            columns[0] = arrow::array::new_null_array(&DataType::BinaryView, columns[0].len());
        }
        Ok(ColumnarValue::Array(Arc::new(StructArray::try_new(
            fields.clone(),
            columns,
            None,
        )?)))
    }
}

fn track_at(items: &StructArray, row: usize) -> Result<Track> {
    make_track(std::array::from_fn(|i| {
        let values = items.column(i + 1).as_primitive::<Float64Type>();
        (!values.is_null(row)).then(|| values.value(row) as f32)
    }))
    .map_err(|e| exec_datafusion_err!("{e}"))
}

fn make_track([length, grow, min, basis, max]: [Option<f32>; 5]) -> Result<Track, &'static str> {
    let size = match (length, grow) {
        (Some(_), Some(_)) => return Err("flex() takes either length or grow"),
        (Some(length), _) => Some(Size::Length(length)),
        (_, Some(grow)) => Some(Size::Share(grow)),
        _ => None,
    };
    Ok(Track {
        size,
        min,
        preferred: basis,
        max,
    })
}

/// Decode one chart argument after any ORDER BY has been applied.
pub(super) fn children(
    spec: &Composition,
    column: &ArrayRef,
    keys: Option<&ArrayRef>,
) -> Result<Vec<Child>> {
    let items = match column.data_type() {
        ty if is_flex_item(spec, ty) => Some(column.as_struct()),
        DataType::Struct(_) => return exec_err!("{}() received an invalid child", spec.name),
        _ => None,
    };
    let values = items.map_or(column, |items| items.column(0));
    let charts = if values.data_type() == &DataType::Null {
        vec![None; values.len()]
    } else {
        charts_from_arrow(values.as_ref(), Decode::Auto)
            .map_err(|error| exec_datafusion_err!("{}(): {error}", spec.name))?
    };
    charts
        .into_iter()
        .enumerate()
        .map(|(row, chart)| {
            let track = items
                .filter(|_| chart.is_some())
                .map(|items| track_at(items, row))
                .transpose()?;
            Ok(Child {
                chart,
                key: keys.map(|k| k.slice(row, 1)),
                track,
            })
        })
        .collect()
}
