//! The view of a text input is constant across a batch. Keep its bindings in
//! the expression so baked plans can initialize a new editor on each mount.
use super::widget::{target_of, Target};
use avenger_chart::{
    chart_field,
    functions::{widget, Arg},
    proto::{FlexDirection, Layout, NodeBuilder, TextBox},
    Chart,
};
use avenger_chart_datafusion::functions::FORMAT_SYNTAXES;
use datafusion::{
    arrow::datatypes::{DataType, FieldRef},
    common::{plan_datafusion_err, plan_err, Result, ScalarValue},
    logical_expr::{
        simplify::{ExprSimplifyResult, SimplifyContext},
        ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};
use std::sync::Arc;

pub(crate) const NAME: &str = "$text_input";

#[derive(Debug, PartialEq, Eq, Hash)]
struct TextInput(Signature);

pub(crate) fn udf() -> ScalarUDF {
    ScalarUDF::new_from_impl(TextInput(Signature::variadic_any(Volatility::Immutable)))
}

impl ScalarUDFImpl for TextInput {
    fn name(&self) -> &str {
        NAME
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }
    fn return_field_from_args(&self, _: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(chart_field(NAME, false)))
    }
    fn simplify(&self, args: Vec<Expr>, _: &SimplifyContext) -> Result<ExprSimplifyResult> {
        // Fold only the inner view. The outer component call supplies the
        // chart field metadata even when its child is a binary literal.
        if let Some(values) = args
            .iter()
            .map(|arg| match arg {
                Expr::Literal(v, _) => Some(v.clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
        {
            return Ok(ExprSimplifyResult::Simplified(Expr::Literal(
                build(&values)?,
                None,
            )));
        }
        Ok(ExprSimplifyResult::Original(args))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        // A lifted constant may arrive as a column of identical structs.
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(
                datafusion::arrow::array::new_empty_array(&DataType::BinaryView),
            ));
        }
        let values = args
            .args
            .into_iter()
            .map(|v| match v {
                ColumnarValue::Scalar(s) => Ok(s),
                ColumnarValue::Array(a) => ScalarValue::try_from_array(&a, 0),
            })
            .collect::<Result<Vec<_>>>()?;
        build(&values).map(ColumnarValue::Scalar)
    }
}

fn build(values: &[ScalarValue]) -> Result<ScalarValue> {
    let spec = widget("text_input").unwrap();
    let [target, count, value, options @ ..] = values else {
        return plan_err!("missing text_input arguments");
    };
    let binding = |value: &ScalarValue| {
        let Some(Target {
            name,
            value: Expr::Literal(initial, _),
        }) = target_of(&Expr::Literal(value.clone(), None))
        else {
            return plan_err!("text_input requires a bound variable");
        };
        Ok((name, initial.to_array()?))
    };
    let mut line = spec.call();
    let mut title = String::new();
    let controlled = if target.is_null() {
        let Some(text) = value
            .try_as_str()
            .flatten()
            .filter(|s| !s.contains(['\r', '\n']))
        else {
            return plan_err!("text_input(): value must be a non-null single-line STRING");
        };
        Some(text.to_owned())
    } else {
        let (name, initial) = binding(target)?;
        line.variable(&name, initial, false);
        title = name;
        None
    };
    let failed = |e: avenger_chart::functions::ArgError| plan_datafusion_err!("text_input(): {e}");
    if !count.is_null() {
        let (name, initial) = binding(count)?;
        line.output("submissions", &name, initial).map_err(failed)?;
    }
    let options = spec
        .params
        .iter()
        .zip(options)
        .map(|(param, value)| match param.name {
            "id" => Ok(Some(Arg::Str("line".into()))),
            "title" => {
                if let Some(s) = value.try_as_str().flatten() {
                    title = s.into();
                }
                Ok(Some(Arg::Bool(false)))
            }
            "initial_text"
                if !matches!(value, ScalarValue::Null)
                    && value
                        .try_as_str()
                        .flatten()
                        .is_none_or(|s| s.contains(['\r', '\n'])) =>
            {
                plan_err!("text_input(): initial_text must be a non-null single-line STRING")
            }
            _ => super::arg(value),
        })
        .collect::<Result<Vec<_>>>()?;
    line.options(&options).map_err(failed)?;
    let mut children = Vec::<NodeBuilder>::new();
    if !title.is_empty() {
        children.push(TextBox::new(title).into());
    }
    let line = match controlled {
        Some(text) => line.controlled(text, FORMAT_SYNTAXES),
        None => line
            .bind(FORMAT_SYNTAXES)
            .map_err(failed)?
            .chart(None, FORMAT_SYNTAXES),
    }
    .map_err(|e| plan_datafusion_err!("{e}"))?;
    children.push(
        Layout::builder()
            .id("editor")
            .flex_direction(FlexDirection::Column)
            .children([line])
            .into(),
    );
    let layout = Layout::builder()
        .flex_direction(FlexDirection::Column)
        .gap(4.)
        .children(children);
    let bytes = Chart::builder(layout)
        .build()
        .and_then(avenger_chart_datafusion::functions::intermediate::encode)
        .map_err(|e| plan_datafusion_err!("{e}"))?;
    Ok(ScalarValue::BinaryView(Some(bytes.into())))
}
