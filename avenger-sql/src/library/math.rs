//! The math functions.

use super::numeric::Op;
use crate::library::error::value_err;
use std::sync::{Arc, LazyLock};

use datafusion::{
    common::ScalarValue,
    functions::expr_fn as f,
    logical_expr::{create_udf, lit, ColumnarValue, Expr, Operator, ScalarUDF, Volatility},
};

use super::{error::guard, lit_f64, null_if_any_null, null_when, Call, Function, Ty};

/// The numbers that a function of floats takes, in GoogleSQL's order of preference for an
/// `INT64`, which becomes a `FLOAT64`.
const FLOATS: &str = "FLOAT64 | NUMERIC | BIGNUMERIC";
const NUMBERS: &str = "INT64 | NUMERIC | BIGNUMERIC | FLOAT64";

fn safe_binary(name: &str, summary: &str, op: Op) -> Function {
    Function::scalar(name,summary)
        .description("A finite floating point calculation that overflows gives `NULL`. An infinite operand keeps its IEEE behavior. Errors while evaluating the arguments still propagate.")
        .note("Avenger stores up to 76 digits in a `BIGNUMERIC`. An out-of-range result gives `NULL` even when GoogleSQL can store a partial 77th digit.")
        .param("x","The first number.")
        .param("y","The second number.")
        .form(&format!("(x: T, y: T) -> T where T: {NUMBERS}"),move |call|Ok(op.udf().call(vec![call.arg(0),call.arg(1)])))
        .safe()
}

pub(super) fn functions() -> Vec<Function> {
    vec![
        Function::scalar("RANGE_BUCKET", "Returns the number of boundaries less than or equal to a point.")
            .description("An empty array gives 0. A null argument or a NaN point gives `NULL`. A decreasing boundary, `NULL` element or NaN element raises an error. Use `SAFE.RANGE_BUCKET` to return `NULL` for those rows.")
            .param("point","An orderable value.")
            .param("boundaries","An array in ascending order. Equal boundaries count separately.")
            .form("(point: T, boundaries: ARRAY<T>) -> INT64 where T: ANY", |call| super::array::Op::Bucket.plan(call))
            .safe()
            .example("RANGE_BUCKET(10, [0, 10, 10, 40])","3"),
        Function::scalar("GENERATE_UUID", "Returns a new lowercase random version 4 UUID for every row.")
            .form("() -> STRING", |_| Ok(f::uuid()))
            .safe(),
        Function::scalar("FARM_FINGERPRINT", "Returns the signed 64-bit FarmHash fingerprint of the bytes of a value.")
            .param("value", "Bytes, or a string encoded as UTF-8.")
            // GoogleSQL selects BYTES when an untyped NULL fits both forms.
            .form("(value: BYTES) -> INT64", |call| Ok(super::bytes::FINGERPRINT.call(vec![call.arg(0)])))
            .form("(value: STRING) -> INT64", |call| Ok(super::bytes::FINGERPRINT.call(vec![call.arg(0)])))
            .safe()
            .example("FARM_FINGERPRINT('hello world')", "6381520714923946011"),
        Function::scalar("PI", "Returns the ratio of the circumference of a circle to its diameter.")
            .form("() -> FLOAT64", |_| Ok(lit_f64(std::f64::consts::PI)))
            .safe(),
        Function::scalar("PI_NUMERIC", "Returns π rounded to nine decimal places.")
            .form("() -> NUMERIC", |_| Ok(lit(ScalarValue::Decimal128(Some(3_141_592_654), 38, 9))))
            .safe(),
        Function::scalar("PI_BIGNUMERIC", "Returns π rounded to 38 decimal places.")
            .form("() -> BIGNUMERIC", |_| {
                let digits = "314159265358979323846264338327950288420".parse().unwrap();
                Ok(lit(ScalarValue::Decimal256(Some(digits), 76, 38)))
            })
            .safe(),
        Function::scalar("ATAN2", "Returns the angle in radians from the positive x axis to the point (x, y).")
            .param("y", "The vertical coordinate.")
            .param("x", "The horizontal coordinate.")
            .form("(y: FLOAT64, x: FLOAT64) -> FLOAT64", |call| Ok(f::atan2(call.arg(0), call.arg(1))))
            .safe()
            .example("ATAN2(0, 1)", "0.0"),
        trig("SIN", "Returns the sine of a number."),
        trig("COS", "Returns the cosine of a number."),
        trig("TAN", "Returns the tangent of a number."),
        trig("ASIN", "Returns the inverse sine of a number."),
        trig("ACOS", "Returns the inverse cosine of a number."),
        trig("ATAN", "Returns the inverse tangent of a number."),
        trig("SEC", "Returns the secant of a number."),
        trig("CSC", "Returns the cosecant of a number."),
        trig("COT", "Returns the cotangent of a number."),
        trig("SINH", "Returns the hyperbolic sine of a number."),
        trig("COSH", "Returns the hyperbolic cosine of a number."),
        trig("TANH", "Returns the hyperbolic tangent of a number."),
        trig("ASINH", "Returns the inverse hyperbolic sine of a number."),
        trig("ACOSH", "Returns the inverse hyperbolic cosine of a number."),
        trig("ATANH", "Returns the inverse hyperbolic tangent of a number."),
        trig("SECH", "Returns the hyperbolic secant of a number."),
        trig("CSCH", "Returns the hyperbolic cosecant of a number."),
        trig("COTH", "Returns the hyperbolic cotangent of a number."),
        Function::scalar("ABS", "Returns the absolute value of a number.")
            .param("x", "The number.")
            .form(&format!("(x: T) -> T where T: {NUMBERS}"), |call| {
                Ok(f::abs(call.arg(0)))
            })
            .safe()
            .example("ABS(-3)", "3")
            .example("ABS(-2.5)", "2.5"),
        Function::scalar("SIGN", "Returns the sign of a number: -1, 0, or 1.")
            .description(
                "The result has the type of the number, so the sign of a `FLOAT64` is `-1.0`, \
                 `0.0` or `1.0`.",
            )
            .param("x", "The number.")
            .form(&format!("(x: T) -> T where T: {NUMBERS}"), |call| {
                Ok(f::signum(call.arg(0)))
            })
            .safe()
            .example("SIGN(-3)", "-1")
            .example("SIGN(2.5)", "1.0"),
        rounding(
            "ROUND",
            "Rounds a number to a number of decimal places.",
            "Rounds halfway values away from zero.",
            f::round,
        )
        .example("ROUND(2.5)", "3.0")
        .example("ROUND(-2.5)", "-3.0")
        .example("ROUND(1.2345, 2)", "1.23"),
        rounding(
            "TRUNC",
            "Truncates a number toward zero, to a number of decimal places.",
            "Drops the digits after the kept places, so a negative number truncates toward zero.",
            f::trunc,
        )
        .example("TRUNC(-2.7)", "-2.0")
        .example("TRUNC(1.2345, 2)", "1.23"),
        float_unary(
            "FLOOR",
            "Returns the greatest integral value that is not greater than a number.",
            f::floor,
        )
        .example("FLOOR(1.7)", "1.0")
        .example("FLOOR(-1.2)", "-2.0"),
        float_unary(
            "CEIL",
            "Returns the least integral value that is not less than a number.",
            f::ceil,
        )
        .example("CEIL(1.2)", "2.0")
        .example("CEIL(-1.7)", "-1.0"),
        float_unary(
            "CEILING",
            "Returns the least integral value that is not less than a number, as `CEIL` does.",
            f::ceil,
        )
        .example("CEILING(1.2)", "2.0"),
        Function::scalar(
            "RAND",
            "Returns a number of chance, at least 0 and less than 1, a new one for each row and \
             for each run.",
        )
        .form("() -> FLOAT64", |_| Ok(f::random()))
        .safe(),
        Function::scalar("SQRT", "Returns the square root of a number.")
            .param("x", "The number.")
            .form(&format!("(x: T) -> T where T: {FLOATS}"), |call| {
                let x = call.arg(0);
                let message = domain_message(
                    call,
                    &x,
                    "Argument to SQRT cannot be negative: {}",
                    "SQRT is undefined for negative value: SQRT({})",
                );
                let invalid = x.clone().lt(lit_f64(0.0));
                // DataFusion's sqrt fails on its own, so it reads `NULL` where GoogleSQL fails.
                let value = f::sqrt(null_when(invalid.clone(), x.clone()));
                Ok(guard(call, invalid, value, message, vec![x]))
            })
            .safe()
            .example("SQRT(16)", "4.0")
            .example("SAFE.SQRT(-1)", "NULL"),
        Function::scalar("BIT_COUNT","Counts the set bits in an integer or byte string.")
            .description("Counts a negative integer in its 64-bit two's complement representation. An empty byte string has no set bits.")
            .param("value","The integer or bytes to count.")
            .form("(value: INT64) -> INT64", |call| Ok(super::bitwise::COUNT.call(vec![call.arg(0)])))
            .form("(value: BYTES) -> INT64", |call| Ok(super::bitwise::COUNT.call(vec![call.arg(0)])))
            .safe()
            .example("BIT_COUNT(-1)","64")
            .example("BIT_COUNT(b'ABC')","7"),
        Function::scalar("IS_INF","Returns whether a number is positive or negative infinity.")
            .description("Returns false for a finite number or NaN and `NULL` for a null input.")
            .param("x","The number to test.")
            .form("(x: FLOAT64) -> BOOL",|call| Ok(f::abs(call.arg(0)).eq(lit_f64(f64::INFINITY))))
            .safe()
            .example("IS_INF(IEEE_DIVIDE(1, 0))","TRUE"),
        Function::scalar("IEEE_DIVIDE","Divides two numbers as floating point values, including division by zero.")
            .description("The sign of zero determines the sign of an infinite quotient. Zero divided by zero and infinity divided by infinity give NaN.")
            .param("x","The dividend.")
            .param("y","The divisor.")
            .form("(x: FLOAT64, y: FLOAT64) -> FLOAT64",|call|Ok(call.arg(0)/call.arg(1)))
            .safe()
            .example("IEEE_DIVIDE(5, 2)","2.5"),
        Function::scalar("CBRT","Returns the real cube root of a number.")
            .description("Returns a `FLOAT64` for an integer or a float. A decimal keeps its type and rounds to the nearest unit at its scale.")
            .param("x","A number of either sign.")
            .form(&format!("(x: T) -> T where T: {FLOATS}"),|call|{
                let x=call.arg(0);
                Ok(if call.type_of(&x)?.is_decimal(){ Op::Cbrt.udf().call(vec![x]) } else { f::cbrt(x) })
            })
            .safe()
            .example("CBRT(-8)","-2.0"),
        safe_binary("SAFE_ADD","Adds two numbers, returning `NULL` on overflow.",Op::Add)
            .example("SAFE_ADD(9223372036854775807, 1)","NULL"),
        safe_binary("SAFE_SUBTRACT","Subtracts the second number from the first, returning `NULL` on overflow.",Op::Subtract)
            .example("SAFE_SUBTRACT(3, 7)","-4"),
        safe_binary("SAFE_MULTIPLY","Multiplies two numbers, returning `NULL` on overflow.",Op::Multiply)
            .example("SAFE_MULTIPLY(3, 4)","12"),
        Function::scalar("SAFE_NEGATE","Changes the sign of a number, returning `NULL` on overflow.")
            .param("x","The number to negate.")
            .form(&format!("(x: T) -> T where T: {NUMBERS}"),|call|Ok(Op::Negate.udf().call(vec![call.arg(0)])))
            .safe()
            .example("SAFE_NEGATE(-9223372036854775808)","NULL"),
        Function::scalar(
            "IS_NAN",
            "Returns whether a number is NaN, the float that is not a number.",
        )
        .description("An infinity is a number, so `IS_NAN` returns `false` for it.")
        .param("x", "The number, which an `INT64` or a `NUMERIC` gives as a `FLOAT64`.")
        .form("(x: FLOAT64) -> BOOL", |call| Ok(f::isnan(call.arg(0))))
        .safe()
        .example("IS_NAN(CAST('NaN' AS FLOAT64))", "TRUE")
        .example("IS_NAN(2.5)", "FALSE"),
        float_unary("EXP", "Returns e raised to the power of a number.", f::exp)
            .example("EXP(0)", "1.0")
            .example("EXP(1)", "2.718281828459045"),
        Function::scalar("LN", "Returns the natural logarithm of a number.")
            .param("x", "The number, which is positive.")
            .form(&format!("(x: T) -> T where T: {FLOATS}"), |call| {
                let x = call.arg(0);
                Ok(ln(call, x))
            })
            .safe()
            .example("LN(1)", "0.0")
            .example("LN(10)", "2.302585092994046"),
        Function::scalar(
            "LOG",
            "Returns the logarithm of a number, natural or in a base.",
        )
        .param("x", "The number, which is positive.")
        .param(
            "base",
            "The base of the logarithm, which is positive and not 1. When omitted, the \
             logarithm is natural, as `LN` returns.",
        )
        .form(
            &format!("(x: T[, base: T]) -> T where T: {FLOATS}"),
            |call| {
                let x = call.arg(0);
                let Some(base) = call.value(1).cloned() else {
                    return Ok(ln(call, x));
                };
                let invalid = x
                    .clone()
                    .lt_eq(lit_f64(0.0))
                    .or(base.clone().lt_eq(lit_f64(0.0)))
                    .or(base.clone().eq(lit_f64(1.0)));
                let message = domain_message(
                    call,
                    &x,
                    "Floating point error in function: LOG({}, {})",
                    "LOG is undefined for zero or negative value, or when base equals 1: LOG({}, {})",
                );
                let value = f::log(base.clone(), x.clone());
                Ok(guard(call, invalid, value, message, vec![x, base]))
            },
        )
        .safe()
        .example("LOG(100, 10)", "2.0")
        .example("LOG(8, 2)", "3.0")
        .example("LOG(100)", "4.605170185988092"),
        Function::scalar("LOG10", "Returns the base 10 logarithm of a number.")
            .param("x", "The number, which is positive.")
            .form(&format!("(x: T) -> T where T: {FLOATS}"), |call| {
                let x = call.arg(0);
                let message = domain_message(
                    call,
                    &x,
                    "Floating point error in function: LOG10({})",
                    "LOG10 is undefined for zero or negative value: LOG10({})",
                );
                let invalid = x.clone().lt_eq(lit_f64(0.0));
                Ok(guard(call, invalid, f::log10(x.clone()), message, vec![x]))
            })
            .safe()
            .example("LOG10(1000)", "3.0"),
        power("POW", "Returns a number raised to a power.")
            .example("POW(2, 10)", "1024.0")
            .example("POW(2, -1)", "0.5"),
        power(
            "POWER",
            "Returns a number raised to a power, as `POW` does.",
        )
        .example("POWER(3, 2)", "9.0"),
        Function::scalar(
            "MOD",
            "Returns the remainder of dividing one number by another.",
        )
        .description("The remainder has the sign of the dividend. A divisor of 0 is an error.")
        .param("x", "The dividend.")
        .param("y", "The divisor.")
        .form(
            "(x: T, y: T) -> T where T: INT64 | NUMERIC | BIGNUMERIC",
            |call| Ok(divide(call, call.arg(0), Operator::Modulo, call.arg(1))),
        )
        .safe()
        .example("MOD(7, 3)", "1")
        .example("MOD(-7, 3)", "-1"),
        Function::scalar(
            "DIV",
            "Divides one number by another, and truncates the quotient toward zero.",
        )
        .description("A divisor of 0 is an error.")
        .param("x", "The dividend.")
        .param("y", "The divisor.")
        .form(
            "(x: T, y: T) -> T where T: INT64 | NUMERIC | BIGNUMERIC",
            |call| {
                let quotient = divide(call, call.arg(0), Operator::Divide, call.arg(1));
                // Integers divide toward zero, and a decimal quotient truncates.
                Ok(match call.var("T") {
                    Ty::Int64 => quotient,
                    _ => f::trunc(vec![quotient]),
                })
            },
        )
        .safe()
        .example("DIV(7, 2)", "3")
        .example("DIV(-7, 2)", "-3"),
        Function::scalar(
            "SAFE_DIVIDE",
            "Divides one number by another, or returns `NULL` for a divisor of 0.",
        )
        .param("x", "The dividend.")
        .param("y", "The divisor.")
        .form(&format!("(x: T, y: T) -> T where T: {FLOATS}"), |call| {
            Ok(call.arg(0) / f::nullif(call.arg(1), lit(0)))
        })
        .safe()
        .example("SAFE_DIVIDE(10, 4)", "2.5")
        .example("SAFE_DIVIDE(1, 0)", "NULL"),
        Function::scalar("GREATEST", "Returns the greatest of its values.")
            .description("Returns `NULL` when any value is `NULL`.")
            .param("values", "The values, of one type that orders.")
            .form("(values: T...) -> T where T: ANY", |call| {
                call.key("T")?;
                let values = call.rest();
                Ok(null_if_any_null(&values, f::greatest(values.clone())))
            })
            .safe()
            .example("GREATEST(1, 3, 2)", "3")
            .example("GREATEST(1, NULL)", "NULL"),
        Function::scalar("LEAST", "Returns the least of its values.")
            .description("Returns `NULL` when any value is `NULL`.")
            .param("values", "The values, of one type that orders.")
            .form("(values: T...) -> T where T: ANY", |call| {
                call.key("T")?;
                let values = call.rest();
                Ok(null_if_any_null(&values, f::least(values.clone())))
            })
            .safe()
            .example("LEAST(1, 3, 2)", "1")
            .example("LEAST('b', 'a')", "'a'"),
    ]
}

/// `LN(x)`, as `LN` and `LOG` without a base compute it.
fn ln(call: &Call, x: Expr) -> Expr {
    let message = domain_message(
        call,
        &x,
        "Floating point error in function: LN({})",
        "LN is undefined for zero or negative value: LN({})",
    );
    let invalid = x.clone().lt_eq(lit_f64(0.0));
    guard(call, invalid, f::ln(x.clone()), message, vec![x])
}

/// GoogleSQL's message for an argument out of a function's domain: `float` for floats, and
/// `decimal` for decimals.
fn domain_message(
    call: &Call,
    x: &Expr,
    float: &'static str,
    decimal: &'static str,
) -> &'static str {
    match call.type_of(x).is_ok_and(|ty| ty.is_decimal()) {
        true => decimal,
        false => float,
    }
}

/// A function of one number that GoogleSQL computes in floats, or in decimals for a decimal.
fn float_unary(name: &str, summary: &str, function: fn(Expr) -> Expr) -> Function {
    Function::scalar(name, summary)
        .param("x", "The number.")
        .form(&format!("(x: T) -> T where T: {FLOATS}"), move |call| {
            Ok(function(call.arg(0)))
        })
        .safe()
}

/// `ROUND(x [, digits])` or `TRUNC(x [, digits])`.
fn rounding(
    name: &str,
    summary: &str,
    description: &str,
    function: fn(Vec<Expr>) -> Expr,
) -> Function {
    Function::scalar(name, summary)
        .description(description)
        .param("x", "The number. An `INT64` rounds as a `FLOAT64`.")
        .param(
            "digits",
            "The number of decimal places to keep. A negative number rounds to the left of the \
             decimal point. When omitted, 0.",
        )
        .form(
            &format!("(x: T[, digits: INT64]) -> T where T: {FLOATS}"),
            move |call| {
                let mut args = vec![call.arg(0)];
                args.extend(call.value(1).cloned());
                Ok(function(args))
            },
        )
        .safe()
}

/// `POW(x, y)` or `POWER`.
fn power(name: &str, summary: &str) -> Function {
    Function::scalar(name, summary)
        .param("x", "The base.")
        .param("y", "The power.")
        .form(&format!("(x: T, y: T) -> T where T: {FLOATS}"), |call| {
            let (x, y) = (call.arg(0), call.arg(1));
            // GoogleSQL fails for a negative base and a fractional power, and for zero to a
            // negative power.
            let fractional = f::trunc(vec![y.clone()]).not_eq(y.clone());
            let negative = x.clone().lt(lit_f64(0.0)).and(fractional);
            let by_zero = x.clone().eq(lit_f64(0.0)).and(y.clone().lt(lit_f64(0.0)));
            // DataFusion's power of decimals fails on its own, so it reads `NULL` where GoogleSQL
            // fails.
            let base = null_when(negative.clone().or(by_zero.clone()), x.clone());
            let value = f::power(base, y.clone());
            let args = vec![x.clone(), y.clone()];
            if !call.type_of(&x).is_ok_and(|ty| ty.is_decimal()) {
                let message = "Floating point error in function: POW({}, {})";
                return Ok(guard(call, negative.or(by_zero), value, message, args));
            }
            // A decimal has a message of its own for each.
            let message =
                "Negative NUMERIC value cannot be raised to a fractional power: POW({}, {})";
            let value = guard(call, negative, value, message, args.clone());
            Ok(guard(
                call,
                by_zero,
                value,
                "division by zero: POW({}, {})",
                args,
            ))
        })
        .safe()
}

/// `x op y`, where `op` divides, and for `SAFE.`, `NULL` for a divisor of zero.
fn divide(call: &Call, x: Expr, op: Operator, y: Expr) -> Expr {
    let y = match call.safe {
        true => f::nullif(y, lit(0)),
        false => y,
    };
    datafusion::logical_expr::binary_expr(x, op, y)
}

/// The domain check and the result must read the same argument, even
/// for RAND(). Only the final result matters: the denominator of SECH
/// and CSCH may overflow and still yield a valid zero.
pub(super) static TRIG: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    use datafusion::arrow::{
        array::{AsArray, Float64Array},
        datatypes::{DataType, Float64Type},
    };
    use datafusion::common::exec_err;
    Arc::new(create_udf(
        "$trig",
        vec![DataType::Float64, DataType::Utf8, DataType::Boolean],
        DataType::Float64,
        Volatility::Immutable,
        Arc::new(|args| {
            let [input, ColumnarValue::Scalar(name), ColumnarValue::Scalar(ScalarValue::Boolean(Some(safe)))] =
                args
            else {
                return exec_err!("Expected a trig function and a SAFE flag");
            };
            let Some(Some(name)) = name.try_as_str() else {
                return exec_err!("Expected a trig function name");
            };
            let kernel: fn(f64) -> f64 = match name {
                "ASIN" => f64::asin,
                "ACOS" => f64::acos,
                "ACOSH" => f64::acosh,
                "ATANH" => f64::atanh,
                "SINH" => f64::sinh,
                "COSH" => f64::cosh,
                "SEC" => |x| x.cos().recip(),
                "CSC" => |x| x.sin().recip(),
                "COT" => |x| x.tan().recip(),
                "SECH" => |x| x.cosh().recip(),
                "CSCH" => |x| x.sinh().recip(),
                "COTH" => |x| x.tanh().recip(),
                _ => return exec_err!("Unknown guarded trig function {name}"),
            };
            let input = match input {
                ColumnarValue::Array(a) => a.clone(),
                ColumnarValue::Scalar(s) => s.to_array()?,
            };
            let mut output = Float64Array::builder(input.len());
            for x in input.as_primitive::<Float64Type>() {
                let Some(x) = x else {
                    output.append_null();
                    continue;
                };
                let y = kernel(x);
                if x.is_finite() && !y.is_finite() {
                    if !safe {
                        return value_err!("{name} argument out of range: {x}");
                    }
                    output.append_null();
                } else {
                    output.append_value(y);
                }
            }
            super::columnar(Arc::new(output.finish()), args)
        }),
    ))
});

fn trig(name: &'static str, summary: &str) -> Function {
    let function = Function::scalar(name, summary)
        .param("x", "The argument. Circular angles are in radians.")
        .form("(x: FLOAT64) -> FLOAT64", move |call| {
            let x = call.arg(0);
            Ok(match name {
                "SIN" => f::sin(x),
                "COS" => f::cos(x),
                "TAN" => f::tan(x),
                "ATAN" => f::atan(x),
                "TANH" => f::tanh(x),
                "ASINH" => f::asinh(x),
                _ => TRIG.call(vec![x, super::lit_str(name), lit(call.safe)]),
            })
        })
        .safe();
    match name {
        "SIN" => function.example("SIN(0)", "0.0"),
        "COS" => function.example("COS(0)", "1.0"),
        "ASIN" => function.example("SAFE.ASIN(2)", "NULL"),
        "SECH" => function.example("SECH(1000)", "0.0"),
        _ => function,
    }
}
