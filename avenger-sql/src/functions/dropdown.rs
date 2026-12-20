//! Private constructor of the select-only trigger. SQL keeps the typed values.
//! Only the display rows and opaque value tokens cross into the chart.
use avenger_chart::{
    chart_field,
    proto::{Dropdown, DropdownOption, Layout, TextBox},
    Chart,
};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, BinaryViewBuilder},
        datatypes::{DataType, FieldRef},
    },
    common::{plan_datafusion_err, plan_err, Result, ScalarValue},
    logical_expr::{
        ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
        Volatility,
    },
};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq, Hash)]
struct Trigger(Signature);

pub(crate) fn udf() -> ScalarUDF {
    ScalarUDF::new_from_impl(Trigger(Signature::variadic_any(Volatility::Immutable)))
}

fn text(a: &ArrayRef, i: usize) -> Result<String> {
    let v = ScalarValue::try_from_array(a, i)?;
    Ok(v.try_as_str().flatten().unwrap_or_default().to_owned())
}
fn flag(a: &ArrayRef, i: usize) -> Result<bool> {
    Ok(matches!(
        ScalarValue::try_from_array(a, i)?,
        ScalarValue::Boolean(Some(true))
    ))
}

fn build(args: &[ArrayRef], i: usize) -> Result<avenger_chart::proto::DropdownBuilder> {
    let [rows, selected, fallback, placeholder, empty, name, disabled] = args else {
        return plan_err!("invalid dropdown arguments");
    };
    let list = match rows.data_type() {
        DataType::List(_) => rows.as_list::<i32>().value(i),
        DataType::LargeList(_) => rows.as_list::<i64>().value(i),
        _ => return plan_err!("expected dropdown options"),
    };
    let Some(items) = list.as_struct_opt() else {
        return plan_err!("expected dropdown option records");
    };
    let [token, label, group, unavailable] = items.columns() else {
        return plan_err!("invalid dropdown option");
    };
    let mut options = Vec::with_capacity(items.len());
    let mut keys = std::collections::HashSet::new();
    for n in 0..items.len() {
        let token = text(token, n)?;
        let label = text(label, n)?;
        if label.trim().is_empty() {
            return plan_err!("dropdown: provide a nonempty label for {token}");
        }
        if !keys.insert(token.clone()) {
            return plan_err!("dropdown: conflicting option metadata for {token}");
        }
        options.push(
            DropdownOption::builder()
                .token(token)
                .label(label)
                .group(text(group, n)?)
                .disabled(flag(unavailable, n)?),
        );
    }
    Ok(Dropdown::builder()
        .options(options)
        .selected(text(selected, i)?)
        .fallback(text(fallback, i)?)
        .placeholder(text(placeholder, i)?)
        .empty_label(text(empty, i)?)
        .name(text(name, i)?)
        .disabled(flag(disabled, i)?))
}

impl ScalarUDFImpl for Trigger {
    fn name(&self) -> &str {
        "$dropdown_view"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }
    fn return_field_from_args(&self, _: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(chart_field(self.name(), false)))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let n = args.number_rows;
        let arrays = args
            .args
            .into_iter()
            .map(|v| v.into_array(n))
            .collect::<Result<Vec<_>>>()?;
        let mut out = BinaryViewBuilder::with_capacity(n);
        for i in 0..n {
            let menu = build(&arrays, i)?;
            // Reserve one line independent of the selected label's width.
            let trigger = Layout::builder()
                .id("trigger")
                .interactive(true)
                .dropdown(menu)
                .children([TextBox::new("")]);
            let bytes = Chart::builder(trigger)
                .build()
                .and_then(|chart| chart.to_bytes())
                .map_err(|e| plan_datafusion_err!("dropdown: {e}"))?;
            out.append_value(bytes);
        }
        Ok(ColumnarValue::Array(Arc::new(out.finish())))
    }
}
