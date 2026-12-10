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
