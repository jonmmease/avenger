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
        datatypes::DataType,
    },
    common::{exec_err, DataFusionError, Result, ScalarValue},
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};

use datafusion::{functions::expr_fn as f, logical_expr::lit};

use super::{lit_str, null_when, Call, Function};

// Evaluation of a physical scalar expression is synchronous. Tag SQL value
// errors only while a SAFE lambda is evaluating, preserving the ordinary
// DataFusion execution error (including its display and source) elsewhere.
thread_local! { static IN_SAFE_BODY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[derive(Debug)]
struct ValueError(String);
impl std::fmt::Display for ValueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ValueError {}

macro_rules! value_err {
    ($($arg:tt)*)=>{Err($crate::library::error::value_error(format!($($arg)*)))};
}
pub(crate) use value_err;

pub(crate) fn value_error(message: String) -> DataFusionError {
    if IN_SAFE_BODY.get() {
        DataFusionError::External(Box::new(ValueError(message)))
    } else {
        datafusion::common::exec_datafusion_err!("{message}")
    }
}
fn catchable(error: &DataFusionError) -> bool {
    use datafusion::arrow::error::ArrowError;
    match error {
        DataFusionError::External(e) => e.is::<ValueError>(),
        DataFusionError::ArrowError(e, _) => matches!(
            e.as_ref(),
            ArrowError::CastError(_)
                | ArrowError::DivideByZero
                | ArrowError::ArithmeticOverflow(_)
                | ArrowError::ParseError(_)
        ),
        DataFusionError::Context(_, e) | DataFusionError::Diagnostic(_, e) => catchable(e),
        DataFusionError::Shared(e) => catchable(e),
        _ => false,
    }
}
pub(crate) fn safe_body<T>(eval: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_SAFE_BODY.set(self.0)
        }
    }
    let _restore = Restore(IN_SAFE_BODY.replace(true));
    match eval() {
        Ok(value) => Ok(Some(value)),
        Err(error) if catchable(&error) => Ok(None),
        Err(error) => Err(error),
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
    for e in [
        DataFusionError::ResourcesExhausted("limit".into()),
        DataFusionError::Execution("unknown".into()),
        DataFusionError::Internal("plan".into()),
    ] {
        assert!(safe_body::<()>(|| Err(e)).is_err());
    }
    assert!(
        safe_body::<()>(|| Err(value_error("bad".into()).context("body")))
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        value_error("bad".into()),
        DataFusionError::Execution(_)
    ));
}
