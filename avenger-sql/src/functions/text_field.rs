//! Controlled single-line text input primitive (`Layout.text_input`).

use std::sync::Arc;

use avenger_chart::{
    chart_field,
    proto::{Layout, TextInput},
    Chart,
};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, BinaryViewBuilder, BooleanArray},
        compute::cast,
        datatypes::{DataType, FieldRef},
    },
    common::{plan_datafusion_err, plan_err, Result},
    logical_expr::{
        ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
        Volatility,
    },
};

#[derive(Debug, PartialEq, Eq, Hash)]
struct TextFieldView(Signature);

pub(crate) fn udf() -> ScalarUDF {
    ScalarUDF::new_from_impl(TextFieldView(Signature::variadic_any(
        Volatility::Immutable,
    )))
}

fn text(col: &ArrayRef, row: usize) -> Result<String> {
    if col.is_null(row) {
        return Ok(String::new());
    }
    let s = cast(col, &DataType::Utf8)?;
    let s = s
        .as_any()
        .downcast_ref::<datafusion::arrow::array::StringArray>()
        .unwrap();
    Ok(s.value(row).to_owned())
}

fn flag(col: &ArrayRef, row: usize) -> Result<bool> {
    if col.is_null(row) {
        return Ok(false);
    }
    let b = cast(col, &DataType::Boolean)?;
    let b = b.as_any().downcast_ref::<BooleanArray>().unwrap();
    Ok(b.value(row))
}

impl ScalarUDFImpl for TextFieldView {
    fn name(&self) -> &str {
        "$text_field"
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
        let [value_col, id_col, placeholder_col, update_col, clear_col, autofocus_col, disabled_col] =
            arrays.as_slice()
        else {
            return plan_err!("invalid text_field arguments");
        };
        let mut out = BinaryViewBuilder::with_capacity(n);
        for i in 0..n {
            if value_col.is_null(i) {
                return plan_err!("text_field: value must be a non-null single-line STRING");
            }
            let value = text(value_col, i)?;
            let placeholder = text(placeholder_col, i)?;
            if value.contains(['\r', '\n']) || placeholder.contains(['\r', '\n']) {
                return plan_err!("text_field: value and placeholder must be single-line strings");
            }
            let update_str = text(update_col, i)?;
            let submit = match update_str.as_str() {
                "" | "input" => false,
                "submit" => true,
                other => {
                    return plan_err!(
                        "text_field: update must be 'input' or 'submit', got '{other}'"
                    )
                }
            };
            let clear_on_submit = flag(clear_col, i)?;
            if clear_on_submit && !submit {
                return plan_err!("text_field: clear_on_submit requires update => 'submit'");
            }
            let autofocus = flag(autofocus_col, i)?;
            let disabled = flag(disabled_col, i)?;
            let id = text(id_col, i)?;
            let input = TextInput {
                value,
                placeholder,
                submit,
                clear_on_submit,
                autofocus,
                disabled,
            };
            let layout = Layout::builder()
                .id(id)
                .classes(["text-input"])
                .interactive(true)
                .text_input(input);
            let bytes = Chart::builder(layout)
                .build()
                .and_then(avenger_chart_datafusion::functions::intermediate::encode)
                .map_err(|e| plan_datafusion_err!("text_field: {e}"))?;
            out.append_value(bytes);
        }
        Ok(ColumnarValue::Array(Arc::new(out.finish())))
    }
}
