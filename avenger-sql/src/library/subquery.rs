//! The value of a scalar subquery, which is `NULL` when its query gives no row.
//!
//! DataFusion takes the nullability of a scalar subquery from its column, so the subquery of an
//! expression that is never `NULL`, such as a literal, is declared as never `NULL`, and its run
//! over no row fails. An internal function returns its argument and declares a result that can
//! be `NULL`. The subquery is not a constant, so the optimizer keeps the call.
//!
//! DataFusion's physical plan of a scalar subquery declares its type and its nullability, and no
//! metadata, so the subquery of a chart loses the extension name that marks a chart. Another
//! internal function returns its argument and declares the field of a chart, which can be `NULL`.

use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::datatypes::{DataType, FieldRef},
    common::Result,
    logical_expr::{
        ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};

/// `value`, declared as a value that can be `NULL`.
pub(crate) fn nullable(value: Expr) -> Expr {
    NULLABLE.call(vec![value])
}

pub(super) static NULLABLE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Nullable {
        signature: Signature::any(1, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Nullable {
    signature: Signature,
}

impl ScalarUDFImpl for Nullable {
    fn name(&self) -> &str {
        "$nullable"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    // The field of this type that DataFusion builds can be `NULL`.
    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn invoke_with_args(&self, mut args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        Ok(args.args.swap_remove(0))
    }
}

/// `value`, a chart, declared as a chart that can be `NULL`.
pub(crate) fn chart(value: Expr) -> Expr {
    CHART.call(vec![value])
}

pub(super) static CHART: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(ChartValue {
        signature: Signature::any(1, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct ChartValue {
    signature: Signature,
}

impl ScalarUDFImpl for ChartValue {
    fn name(&self) -> &str {
        "$chart_value"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn return_field_from_args(&self, _args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(avenger_chart::chart_field("chart", true)))
    }

    fn invoke_with_args(&self, mut args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        Ok(args.args.swap_remove(0))
    }
}

/// `value`, the chart of the view of the instance of a component whose id is `id`, with `id` as
/// the component of each of its layers, so the marks of the instance have identities qualified by
/// it. With `guide`, the side of a guide component, the view is a guide, which draws in the guide
/// area of the plot that its call overlays, and without one, the view draws over the plot of its
/// host, and its layers fit no scale. With `focusable`, the instance takes the keyboard focus.
pub(crate) fn component(value: Expr, id: &str, guide: Option<&str>, focusable: bool) -> Expr {
    use datafusion::logical_expr::lit;
    COMPONENT.call(vec![
        value,
        lit(id),
        lit(guide.unwrap_or("")),
        lit(focusable),
    ])
}

pub(super) static COMPONENT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Component {
        signature: Signature::any(4, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Component {
    signature: Signature,
}

impl ScalarUDFImpl for Component {
    fn name(&self) -> &str {
        "$component"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn return_field_from_args(&self, _args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(avenger_chart::chart_field("chart", true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::{common::exec_datafusion_err, scalar::ScalarValue};
        let ColumnarValue::Scalar(
            ScalarValue::Utf8(Some(id))
            | ScalarValue::Utf8View(Some(id))
            | ScalarValue::LargeUtf8(Some(id)),
        ) = &args.args[1]
        else {
            return Err(exec_datafusion_err!("the id of a component is a literal"));
        };
        let ColumnarValue::Scalar(
            ScalarValue::Utf8(Some(guide))
            | ScalarValue::Utf8View(Some(guide))
            | ScalarValue::LargeUtf8(Some(guide)),
        ) = &args.args[2]
        else {
            return Err(exec_datafusion_err!(
                "the placement of a component is a literal"
            ));
        };
        let side = match guide.as_str() {
            "" => None,
            "top" => Some(avenger_chart::proto::Side::Top),
            "left" => Some(avenger_chart::proto::Side::Left),
            "right" => Some(avenger_chart::proto::Side::Right),
            _ => Some(avenger_chart::proto::Side::Bottom),
        };
        let ColumnarValue::Scalar(ScalarValue::Boolean(Some(focusable))) = &args.args[3] else {
            return Err(exec_datafusion_err!(
                "the focus of a component is a literal"
            ));
        };
        let error = |error: avenger_chart::ChartError| exec_datafusion_err!("{error}");
        let array = args.args[0].to_array(args.number_rows)?;
        let charts =
            avenger_chart::charts_from_arrow(&array, avenger_chart::Decode::Auto).map_err(error)?;
        let charts: Vec<Option<avenger_chart::Chart>> = (charts.into_iter())
            .map(|chart| {
                chart.map(|chart| {
                    let chart = match side {
                        None => chart.with_component(id).fitting_no_scale(),
                        Some(side) => chart.with_component(id).as_guide(side),
                    };
                    match focusable {
                        true => chart.focusable(),
                        false => chart,
                    }
                })
            })
            .collect();
        let array =
            avenger_chart::charts_to_arrow(charts.iter().map(Option::as_ref)).map_err(error)?;
        Ok(ColumnarValue::Array(Arc::new(array)))
    }
}
