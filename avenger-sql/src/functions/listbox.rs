//! A virtualized list. SQL retains the typed values behind its opaque tokens.
use avenger_chart::{
    chart_field,
    proto::{Layout, ListBox, ListOption},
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
struct ListView(Signature);

pub(crate) fn udf() -> ScalarUDF {
    ScalarUDF::new_from_impl(ListView(Signature::variadic_any(Volatility::Immutable)))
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

fn build(args: &[ArrayRef], i: usize) -> Result<avenger_chart::proto::ListBoxBuilder> {
    let [rows, _, selected, name, fallback, empty, disabled] = args else {
        return plan_err!("invalid listbox arguments");
    };
    let list = match rows.data_type() {
        DataType::List(_) => rows.as_list::<i32>().value(i),
        DataType::LargeList(_) => rows.as_list::<i64>().value(i),
        _ => return plan_err!("expected listbox options"),
    };
    let Some(items) = list.as_struct_opt() else {
        return plan_err!("expected listbox option records");
    };
    let [token, label, group, unavailable] = items.columns() else {
        return plan_err!("invalid listbox option");
    };
    for (field, expected) in
        items
            .fields()
            .iter()
            .zip(["token", "label", "group_label", "disabled"])
    {
        let ty = field.data_type();
        // SQL gives a column of bare NULLs the default integer type.
        let valid = if expected == "group_label"
            && group.null_count() == items.len()
            && *ty == DataType::Int64
        {
            true
        } else if expected == "disabled" {
            matches!(ty, DataType::Boolean)
        } else {
            matches!(
                ty,
                DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8 | DataType::Null
            )
        };
        if !field.name().eq_ignore_ascii_case(expected) || !valid {
            return plan_err!("listbox expects STRUCT<token STRING, label STRING, group_label STRING, disabled BOOL>");
        }
    }
    let mut options = Vec::with_capacity(items.len());
    let mut keys = std::collections::HashSet::new();
    for n in 0..items.len() {
        if items.is_null(n) || token.is_null(n) || unavailable.is_null(n) {
            return plan_err!("listbox tokens and disabled flags cannot be NULL");
        }
        let token = text(token, n)?;
        let label = text(label, n)?;
        if token.is_empty() {
            return plan_err!("listbox needs nonempty tokens");
        }
        if label.trim().is_empty() {
            return plan_err!("listbox: provide a nonempty label for {token}");
        }
        if !keys.insert(token.clone()) {
            return plan_err!("listbox: conflicting option metadata for {token}");
        }
        options.push(
            ListOption::builder()
                .token(token)
                .label(label)
                .group(text(group, n)?)
                .disabled(flag(unavailable, n)?),
        );
    }
    let mut menu = ListBox::builder().options(options);
    if !selected.is_null(i) {
        menu = menu.selected(text(selected, i)?);
    }
    Ok(menu
        .value_label(text(fallback, i)?)
        .no_options_label(if empty.is_null(i) {
            "No options".into()
        } else {
            text(empty, i)?
        })
        .name(text(name, i)?)
        .disabled(flag(disabled, i)?))
}

impl ScalarUDFImpl for ListView {
    fn name(&self) -> &str {
        "$listbox"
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
            let trigger = Layout::builder()
                .id(text(&arrays[1], i)?)
                .classes(["listbox"])
                .interactive(true)
                .listbox(menu);
            let bytes = Chart::builder(trigger)
                .build()
                .and_then(avenger_chart_datafusion::functions::intermediate::encode)
                .map_err(|e| plan_datafusion_err!("listbox: {e}"))?;
            out.append_value(bytes);
        }
        Ok(ColumnarValue::Array(Arc::new(out.finish())))
    }
}
