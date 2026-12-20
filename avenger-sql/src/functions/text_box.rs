//! A scalar chart per value. Preserve the field metadata even for literal labels.
use avenger_chart::{
    chart_field,
    functions::{text_box, text_options, Arg},
};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, BinaryViewBuilder},
        compute::cast,
        datatypes::{DataType, FieldRef},
    },
    common::{plan_datafusion_err, plan_err, Result, ScalarValue},
    logical_expr::{
        simplify::{ExprSimplifyResult, SimplifyContext},
        ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq, Hash)]
struct TextBox(Signature);

pub(crate) fn udf() -> ScalarUDF {
    // Formatting and measurement happen in the viewer. These bytes depend
    // only on the arguments, so an unchanged label can reuse the chart plan.
    ScalarUDF::new_from_impl(TextBox(Signature::user_defined(Volatility::Immutable)))
}

fn options<'a>(values: impl Iterator<Item = Option<&'a ScalarValue>>) -> Result<Vec<Option<Arg>>> {
    text_options()
        .iter()
        .zip(values)
        .map(|(param, value)| {
            super::arg(value.ok_or_else(|| {
                plan_datafusion_err!("text_box() needs a constant for `{}`", param.name)
            })?)
        })
        .collect()
}

// Validate types in planning. Check values for loss when a folded list or row is available.
fn candidates(array: &ArrayRef, row: usize, ty: &DataType) -> Result<Option<ArrayRef>> {
    if array.is_null(row) || array.data_type() == &DataType::Null {
        return Ok(None);
    }
    let items = match array.data_type() {
        DataType::List(_) => array.as_list::<i32>().value(row),
        DataType::LargeList(_) => array.as_list::<i64>().value(row),
        DataType::FixedSizeList(..) => array.as_fixed_size_list().value(row),
        _ => return plan_err!("text_box() measure_over needs an array"),
    };
    let from = items.data_type();
    if from == ty {
        return Ok(Some(items));
    }
    let converted = cast(&items, ty)?;
    if from != &DataType::Null && cast(&converted, from)?.as_ref() != items.as_ref() {
        return plan_err!("text_box() measure_over would lose precision converting {from} to {ty}");
    }
    Ok(Some(converted))
}

fn build(
    value: ArrayRef,
    items: Option<ArrayRef>,
    opts: &[Option<Arg>],
) -> Result<avenger_chart::Chart> {
    text_box(
        value,
        items,
        opts,
        avenger_chart_datafusion::functions::FORMAT_SYNTAXES,
    )
    .map_err(|e| plan_datafusion_err!("text_box(): {e}"))
}

impl ScalarUDFImpl for TextBox {
    fn name(&self) -> &str {
        "text_box"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn coerce_types(&self, types: &[DataType]) -> Result<Vec<DataType>> {
        let mut types = types.to_vec();
        // A bare NULL has no formatting type. Use the candidates to choose it,
        // just as if the caller had written CAST(NULL AS ...).
        if let [DataType::Null, DataType::List(field)
        | DataType::LargeList(field)
        | DataType::FixedSizeList(field, _), ..] = types.as_slice()
        {
            types[0] = field.data_type().clone();
        }
        Ok(types)
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }
    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        if args.arg_fields.len() != 2 + text_options().len() {
            return plan_err!("text_box() needs a value and its options");
        }
        let ty = args.arg_fields[0].data_type();
        let from = args.arg_fields[1].data_type();
        match from {
            DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _) => {
                let t = f.data_type();
                if t != ty
                    && t != &DataType::Null
                    && !((t.is_numeric() && ty.is_numeric())
                        || (t.is_string() && ty.is_string())
                        || (t.is_temporal() && ty.is_temporal()))
                {
                    return plan_err!("text_box() measure_over needs values of type {ty}, got {t}");
                }
            }
            DataType::Null => {}
            _ => return plan_err!("text_box() measure_over needs an array"),
        }
        if let Some(list) = args.scalar_arguments[1] {
            candidates(&list.to_array_of_size(1)?, 0, ty)?;
        }
        if args.scalar_arguments[2..].iter().all(Option::is_some) {
            let opts = options(args.scalar_arguments[2..].iter().copied())?;
            build(datafusion::arrow::array::new_null_array(ty, 1), None, &opts)?;
        }
        Ok(Arc::new(chart_field("text_box", false)))
    }
    fn simplify(&self, args: Vec<Expr>, info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        let ty = info.get_data_type(&args[0])?;
        let opts = options(args[2..].iter().map(|expr| match expr {
            Expr::Literal(v, _) => Some(v),
            _ => None,
        }))?;
        let items = if let Expr::Literal(list, _) = &args[1] {
            candidates(&list.to_array_of_size(1)?, 0, &ty)?
        } else {
            None
        };
        build(
            datafusion::arrow::array::new_null_array(&ty, 1),
            items,
            &opts,
        )?;
        Ok(ExprSimplifyResult::Original(args))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let rows = args.number_rows;
        let mut values = args.args.into_iter();
        let value = values
            .next()
            .ok_or_else(|| plan_datafusion_err!("missing text_box value"))?
            .into_array(rows)?;
        let list = values
            .next()
            .ok_or_else(|| plan_datafusion_err!("missing measure_over"))?
            .into_array(rows)?;
        let opts = options(values.as_slice().iter().map(|v| match v {
            ColumnarValue::Scalar(s) => Some(s),
            _ => None,
        }))?;
        let mut builder = BinaryViewBuilder::with_capacity(rows);
        for row in 0..rows {
            let chart = build(
                value.slice(row, 1),
                candidates(&list, row, value.data_type())?,
                &opts,
            )?;
            builder.append_value(
                avenger_chart_datafusion::functions::intermediate::encode(chart)
                    .map_err(|e| plan_datafusion_err!("text_box(): {e}"))?,
            );
        }
        Ok(ColumnarValue::Array(Arc::new(builder.finish())))
    }
}
