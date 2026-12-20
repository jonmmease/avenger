//! Button and popup compositions. Their ordinary children retain their own
//! scopes, data and variables through chart assembly.
use avenger_chart::{
    chart_field,
    proto::{Action, Layout, NodeBuilder},
    Chart,
};
use datafusion::{
    arrow::{
        array::BinaryViewBuilder,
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
struct ActionView {
    popup: bool,
    signature: Signature,
}

pub(crate) fn udf(popup: bool) -> ScalarUDF {
    ScalarUDF::new_from_impl(ActionView {
        popup,
        signature: Signature::variadic_any(Volatility::Immutable),
    })
}
impl ScalarUDFImpl for ActionView {
    fn name(&self) -> &str {
        if self.popup {
            "$popup"
        } else {
            "$button"
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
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
        let [children @ .., id, disabled] = arrays.as_slice() else {
            return plan_err!("expected action arguments");
        };
        let (children, mode, receipt) = if self.popup {
            let [children @ .., mode, receipt] = children else {
                return plan_err!("missing popup options");
            };
            (children, Some(mode), Some(receipt))
        } else {
            (children, None, None)
        };
        let mut rows = vec![Vec::new(); n];
        for child in children {
            let charts =
                avenger_chart_datafusion::functions::intermediate::children(child.as_ref())
                    .map_err(|e| plan_datafusion_err!("{}: {e}", self.name()))?;
            for (row, chart) in rows.iter_mut().zip(charts) {
                let Some(chart) = chart else {
                    return plan_err!("{} requires non-null chart children", self.name());
                };
                row.push(NodeBuilder::from(chart));
            }
        }
        let mut out = BinaryViewBuilder::with_capacity(n);
        for (i, children) in rows.into_iter().enumerate() {
            let name = ScalarValue::try_from_array(id, i)?;
            let Some(Some(name)) = name.try_as_str() else {
                return plan_err!("expected an action id");
            };
            let disabled = matches!(
                ScalarValue::try_from_array(disabled, i)?,
                ScalarValue::Boolean(Some(true))
            );
            let mut children = children;
            let mode = mode
                .map(|m| ScalarValue::try_from_array(m, i))
                .transpose()?;
            let select = match mode.as_ref().and_then(|v| v.try_as_str().flatten()) {
                Some("select") => true,
                None | Some("form") => false,
                _ => return plan_err!("popup mode must be 'select' or 'form'"),
            };
            if self.popup && !select {
                let body = children.pop().unwrap();
                children.push(
                    Layout::builder()
                        .classes(["popup-panel"])
                        .children([body])
                        .into(),
                );
            }
            let mut action = Action::builder()
                .popup(self.popup)
                .disabled(disabled)
                .select_mode(select);
            if let Some(receipt) = receipt {
                let value = ScalarValue::try_from_array(receipt, i)?;
                if let Some(s) = value.try_as_str().flatten() {
                    action = action.close_session(s);
                }
            }
            let layout = Layout::builder()
                .classes([if select {
                    "popup-select"
                } else if self.popup {
                    "popup-trigger"
                } else {
                    "button"
                }])
                .id(name)
                .interactive(true)
                .role(if self.popup { "popup" } else { "button" })
                .action(action)
                .children(children);
            let bytes = Chart::builder(layout)
                .build()
                .and_then(avenger_chart_datafusion::functions::intermediate::encode)
                .map_err(|e| plan_datafusion_err!("{}: {e}", self.name()))?;
            out.append_value(bytes);
        }
        Ok(ColumnarValue::Array(Arc::new(out.finish())))
    }
}
