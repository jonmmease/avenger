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

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(avenger_chart::chart_field("chart", true)
            .data_type()
            .clone())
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
/// host, and its layers fit no scale. `focus` says whether the instance takes the keyboard focus,
/// and whether its view draws its own focus ring.
pub(crate) fn component(value: Expr, id: &str, guide: Option<&str>, focus: Focus) -> Expr {
    use datafusion::logical_expr::lit;
    COMPONENT.call(vec![
        value,
        lit(id),
        lit(guide.unwrap_or("")),
        lit(focus.as_str()),
    ])
}

/// Whether an instance of a component takes the keyboard focus, and who draws its focus ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Focus {
    /// The instance never has the focus.
    None,
    /// The instance takes the focus, and the app draws its ring.
    Ring,
    /// The instance takes the focus, and its view draws its own ring.
    OwnRing,
}

impl Focus {
    /// The literal that carries the focus to the call of `$component`.
    fn as_str(self) -> &'static str {
        match self {
            Focus::None => "",
            Focus::Ring => "ring",
            Focus::OwnRing => "own_ring",
        }
    }

    fn from_str(focus: &str) -> Self {
        match focus {
            "ring" => Focus::Ring,
            "own_ring" => Focus::OwnRing,
            _ => Focus::None,
        }
    }
}

/// The string literal of the argument `index` of a call of `$component`, or an error that names
/// `what` the argument gives.
fn literal_str<'a>(args: &'a ScalarFunctionArgs, index: usize, what: &str) -> Result<&'a str> {
    use datafusion::{common::exec_datafusion_err, scalar::ScalarValue};
    match &args.args[index] {
        ColumnarValue::Scalar(
            ScalarValue::Utf8(Some(text))
            | ScalarValue::Utf8View(Some(text))
            | ScalarValue::LargeUtf8(Some(text)),
        ) => Ok(text),
        _ => Err(exec_datafusion_err!(
            "the {what} of a component is a literal"
        )),
    }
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
        use datafusion::common::exec_datafusion_err;
        let id = literal_str(&args, 1, "id")?;
        let side = match literal_str(&args, 2, "guide side")? {
            "" => None,
            "top" => Some(avenger_chart::proto::Side::Top),
            "left" => Some(avenger_chart::proto::Side::Left),
            "right" => Some(avenger_chart::proto::Side::Right),
            _ => Some(avenger_chart::proto::Side::Bottom),
        };
        let focus = Focus::from_str(literal_str(&args, 3, "focus")?);
        let error = |error: avenger_chart::ChartError| exec_datafusion_err!("{error}");
        let array = args.args[0].to_array(args.number_rows)?;
        let charts =
            avenger_chart::charts_from_arrow(&array, avenger_chart::Decode::Auto).map_err(error)?;
        let charts: Vec<Option<avenger_chart::Chart>> = (charts.into_iter())
            .map(|chart| {
                chart.map(|chart| {
                    let chart = match side {
                        None => chart
                            .with_scope(id, avenger_chart::proto::ScopeKind::Tool)
                            .fitting_no_scale(),
                        Some(side) => chart
                            .with_scope(id, avenger_chart::proto::ScopeKind::Component)
                            .as_guide(side),
                    };
                    match focus {
                        Focus::None => chart,
                        Focus::Ring => chart.focusable(),
                        Focus::OwnRing => chart.focusable().own_focus_ring(),
                    }
                })
            })
            .collect();
        let array =
            avenger_chart::charts_to_arrow(charts.iter().map(Option::as_ref)).map_err(error)?;
        Ok(ColumnarValue::Array(Arc::new(array)))
    }
}
