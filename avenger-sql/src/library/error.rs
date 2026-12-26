//! GoogleSQL's errors at run time: `$error_when(invalid, value, message, args...)` returns `value`,
//! and fails with `message` where `invalid` holds, as GoogleSQL's functions fail on an argument
//! out of their domain, such as `SQRT(-1)`. The message takes the text of each argument after it
//! at a `{}`, from the first row that fails, as GoogleSQL writes them. GoogleSQL's `ERROR` is
//! `$error_when` of each row.
//!
//! DataFusion's constant folding leaves a call that fails in place, so the error happens when the
//! query runs, and a branch of a `CASE` that no row takes doesn't fail.

use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray},
        datatypes::{DataType, FieldRef},
    },
    common::{
        diagnostic::DiagnosticKind, exec_datafusion_err, exec_err, DataFusionError, Diagnostic,
        Result, ScalarValue,
    },
    logical_expr::{
        ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};

use datafusion::{functions::expr_fn as f, logical_expr::lit};

use super::{lit_str, null_when, Call, Function};

// DataFusion's Execution carries only a string. Give SQL value failures a
// fixed diagnostic title, separate from the message supplied by ERROR() or
// a kernel. Display still prints the underlying execution error.
const VALUE_ERROR: &str = "Avenger SQL value error";

macro_rules! value_err {
    ($($arg:tt)*)=>{Err($crate::library::error::value_error(format!($($arg)*)))};
}
pub(crate) use value_err;

pub(crate) fn value_error(message: String) -> DataFusionError {
    exec_datafusion_err!("{message}").with_diagnostic(Diagnostic::new_error(VALUE_ERROR, None))
}

/// Only SQL value errors in the lambda body can null out a SAFE call.
pub(crate) fn is_value_error(error: &DataFusionError) -> bool {
    use datafusion::arrow::error::ArrowError;
    match error {
        DataFusionError::Diagnostic(d, e)
            if matches!(e.as_ref(), DataFusionError::Execution(_)) =>
        {
            d.kind == DiagnosticKind::Error && d.message == VALUE_ERROR
        }
        DataFusionError::ArrowError(e, _) => matches!(
            e.as_ref(),
            ArrowError::CastError(_)
                | ArrowError::DivideByZero
                | ArrowError::ArithmeticOverflow(_)
                | ArrowError::ParseError(_)
        ),
        DataFusionError::Context(_, e) | DataFusionError::Diagnostic(_, e) => is_value_error(e),
        DataFusionError::Shared(e) => is_value_error(e),
        _ => false,
    }
}

// These DataFusion kernels use untyped errors for value failures. Identify
// the producing function in the plan, before the error loses its origin.
// Never classify a generic execution or compute error at the SAFE boundary.
#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
enum Domain {
    Abs,
    Date,
    Timestamp,
    Series,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Checked {
    domain: Domain,
    inner: Arc<ScalarUDF>,
}

type Builtin = (Arc<ScalarUDF>, Arc<ScalarUDF>);
static CHECKED: LazyLock<[Builtin; 4]> = LazyLock::new(|| {
    use datafusion::functions::{datetime, math};
    [
        (Domain::Abs, math::abs()),
        (Domain::Date, datetime::make_date()),
        (
            Domain::Timestamp,
            datetime::to_timestamp(&Default::default()),
        ),
        (
            Domain::Series,
            datafusion::functions_nested::range::gen_series_udf(),
        ),
    ]
    .map(|(domain, inner)| {
        (
            inner.clone(),
            Arc::new(ScalarUDF::new_from_impl(Checked { domain, inner })),
        )
    })
});

pub(super) fn checked_functions() -> impl Iterator<Item = Arc<ScalarUDF>> {
    CHECKED.iter().map(|(_, checked)| checked.clone())
}

pub(crate) fn check_builtins(body: Expr) -> Result<Expr> {
    use datafusion::common::tree_node::{Transformed, TreeNode};
    Ok(body
        .transform_up(|mut expr| {
            if let Expr::ScalarFunction(f) = &mut expr {
                if let Some((_, checked)) = CHECKED.iter().find(|(inner, _)| *inner == f.func) {
                    f.func = checked.clone();
                    return Ok(Transformed::yes(expr));
                }
            }
            Ok(Transformed::no(expr))
        })?
        .data)
}

impl ScalarUDFImpl for Checked {
    fn name(&self) -> &str {
        match self.domain {
            Domain::Abs => "$checked_abs",
            Domain::Date => "$checked_date",
            Domain::Timestamp => "$checked_timestamp",
            Domain::Series => "$checked_series",
        }
    }

    fn signature(&self) -> &Signature {
        self.inner.signature()
    }

    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        self.inner.return_type(types)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::arrow::{datatypes::Int64Type, error::ArrowError};
        // A zero step and a failed allocation are both Execution errors.
        // Check the step on evaluated arguments, without repeating expressions.
        if self.domain == Domain::Series {
            let arrays = ColumnarValue::values_to_arrays(&args.args)?;
            let [start, end, step] = arrays.as_slice() else {
                return exec_err!("Expected GENERATE_ARRAY bounds and step");
            };
            let Some(step) = step.as_primitive_opt::<Int64Type>() else {
                return exec_err!("Expected INT64 step");
            };
            if step
                .iter()
                .enumerate()
                .any(|(i, s)| s == Some(0) && start.is_valid(i) && end.is_valid(i))
            {
                return value_err!("GENERATE_ARRAY step cannot be zero");
            }
        }
        match (self.domain, self.inner.invoke_with_args(args)) {
            (Domain::Abs, Err(DataFusionError::ArrowError(e, _)))
                if matches!(e.as_ref(), ArrowError::ComputeError(_)) =>
            {
                value_err!("{e}")
            }
            (Domain::Date | Domain::Timestamp, Err(DataFusionError::Execution(msg))) => {
                Err(value_error(msg))
            }
            (_, result) => result,
        }
    }
}

/// GoogleSQL's `ERROR`.
pub(super) fn functions() -> Vec<Function> {
    vec![Function::scalar("ERROR", "Fails the query with a message.")
        .description(
            "The query fails when a row reaches the call, so a branch of `IF` or `CASE` that no \
             row takes doesn't fail. The call takes the type of its place, as `NULL` does, and \
             `SAFE.ERROR` returns `NULL`.",
        )
        .param("message", "The message of the error.")
        .form("(message: STRING) -> ANY", |call| {
            let null = Expr::Literal(ScalarValue::Null, None);
            if call.safe {
                return Ok(null);
            }
            let message = f::coalesce(vec![
                call.arg(0),
                lit_str("ERROR function called with NULL value"),
            ]);
            Ok(error_when(lit(true), null, "{}", vec![message]))
        })
        .safe()
        .example("IF(2 > 1, 'ok', ERROR('no'))", "'ok'")
        .example("SAFE.ERROR('no')", "NULL")]
}

/// `value`, and where `invalid` holds, the error `message` for a call, or `NULL` for its `SAFE.`
/// form, as GoogleSQL's functions fail on an argument out of their domain.
pub(crate) fn guard(
    call: &Call,
    invalid: Expr,
    value: Expr,
    message: &str,
    args: Vec<Expr>,
) -> Expr {
    match call.safe {
        true => null_when(invalid, value),
        false => error_when(invalid, value, message, args),
    }
}

/// `value`, or the error `message` where `invalid` holds, with the text of each of `args` at a
/// `{}` of `message`.
pub(crate) fn error_when(invalid: Expr, value: Expr, message: &str, args: Vec<Expr>) -> Expr {
    let mut call = vec![invalid, value, lit_str(message)];
    call.extend(args);
    ERROR_WHEN.call(call)
}

pub(super) static ERROR_WHEN: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(ErrorWhen {
        signature: Signature::variadic_any(Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct ErrorWhen {
    signature: Signature,
}

/// The text of the value at `row` of `array`, as GoogleSQL writes an argument in a message: a
/// float without a fraction as an integer, a decimal without trailing zeros, and a string as it
/// is.
fn text(array: &ArrayRef, row: usize) -> String {
    if array.is_null(row) {
        return "NULL".to_string();
    }
    match ScalarValue::try_from_array(array, row) {
        Ok(ScalarValue::Float64(Some(value))) if value.fract() == 0.0 && value.abs() < 1e15 => {
            format!("{}", value as i64)
        }
        Ok(ScalarValue::Float64(Some(value))) => format!("{value}"),
        Ok(ScalarValue::Utf8(Some(s)) | ScalarValue::Utf8View(Some(s)))
        | Ok(ScalarValue::LargeUtf8(Some(s))) => s,
        // A decimal without the zeros of its scale, as GoogleSQL writes a `NUMERIC`.
        Ok(value @ (ScalarValue::Decimal128(..) | ScalarValue::Decimal256(..))) => {
            let text = value.to_string();
            match text.contains('.') {
                true => text.trim_end_matches('0').trim_end_matches('.').to_string(),
                false => text,
            }
        }
        Ok(value) => value.to_string(),
        Err(_) => "?".to_string(),
    }
}

impl ScalarUDFImpl for ErrorWhen {
    fn name(&self) -> &str {
        "$error_when"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[1].clone())
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::clone(&args.arg_fields[1]))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let rows = args.number_rows;
        let invalid = args.args[0].clone().into_array(rows)?;
        let invalid = invalid.as_boolean();
        if let Some(row) =
            (0..invalid.len()).find(|&row| invalid.is_valid(row) && invalid.value(row))
        {
            let ColumnarValue::Scalar(message) = &args.args[2] else {
                return exec_err!("the message of $error_when is a literal");
            };
            let Some(Some(message)) = message.try_as_str() else {
                return exec_err!("the message of $error_when is a string");
            };
            let mut message = message.to_string();
            for arg in &args.args[3..] {
                let array = arg.clone().into_array(rows)?;
                let value = text(&array, if array.len() == 1 { 0 } else { row });
                message = message.replacen("{}", &value, 1);
            }
            return value_err!("{message}");
        }
        Ok(args.args[1].clone())
    }
}

#[test]
fn safe_lambdas_catch_only_value_failures() {
    let error = value_error("bad".into());
    assert_eq!(error.strip_backtrace(), "Execution error: bad");
    assert!(matches!(error.find_root(), DataFusionError::Execution(_)));
    assert!(is_value_error(&error.context("body")));

    for error in [
        DataFusionError::ResourcesExhausted("limit".into()),
        DataFusionError::Execution(VALUE_ERROR.into()),
        DataFusionError::Execution("bad".into())
            .with_diagnostic(Diagnostic::new_error("unrelated", None)),
        DataFusionError::Internal("plan".into())
            .with_diagnostic(Diagnostic::new_error(VALUE_ERROR, None)),
    ] {
        assert!(!is_value_error(&error));
    }
}
