//! The conditional functions.

use datafusion::{
    arrow::datatypes::DataType,
    common::DFSchema,
    functions::expr_fn as f,
    logical_expr::{case, cast, lit, when, Expr, ExprSchemable},
};

use super::Function;

/// Conditional functions can coerce a NULL arm to BYTES and cast the other
/// arm from BinaryView to Binary. Restore the chart field only if every
/// non-null result came from a chart.
fn chart_case(value: Expr, schema: &DFSchema) -> Expr {
    if all_charts(&value, schema) {
        super::subquery::chart(cast(value, DataType::BinaryView))
    } else {
        value
    }
}

/// Restore any extension metadata (`avenger.chart`, `geoarrow.wkb`, `avenger.literal`,
/// `avenger.enum`, `avenger.union`, or nested struct/array extensions) that DataFusion's `CASE` /
/// `COALESCE` / `NULLIF` drops, using the known resolved type `ty`.
pub(crate) fn preserve_case_field(value: Expr, ty: &super::Ty, schema: &DFSchema) -> Expr {
    if *ty == super::Ty::Chart {
        return chart_case(value, schema);
    }
    let field = ty.field("");
    if !crate::types::has_extension(&field) {
        return value;
    }
    let current = value.to_field(schema).ok().map(|(_, f)| f);
    if current.as_ref().is_some_and(|f| {
        super::Ty::of_field(f)
            .as_ref()
            .is_some_and(|c| super::form::same_type(c, ty))
    }) {
        return value;
    }
    super::form::cast_to_field(value, &field)
}

/// Whether every non-NULL branch of the conditional `value` is a chart, and at least one is.
fn all_charts(value: &Expr, schema: &DFSchema) -> bool {
    let check = |branches: &mut dyn Iterator<Item = &Expr>| -> bool {
        let mut chart = false;
        for mut expr in branches {
            while let Expr::Cast(cast) = expr {
                if !matches!(
                    cast.field.data_type(),
                    DataType::Binary | DataType::BinaryView
                ) {
                    return false;
                }
                expr = &cast.expr;
            }
            if matches!(expr, Expr::Literal(v, _) if v.is_null()) {
                continue;
            }
            if !expr
                .to_field(schema)
                .is_ok_and(|(_, f)| crate::functions::composition::is_chart(&f))
            {
                return false;
            }
            chart = true;
        }
        chart
    };
    match value {
        Expr::Case(case) => check(
            &mut (case.when_then_expr.iter())
                .map(|(_, then)| then.as_ref())
                .chain(case.else_expr.as_deref()),
        ),
        Expr::ScalarFunction(call) => check(&mut call.args.iter()),
        _ => false,
    }
}

pub(super) fn functions() -> Vec<Function> {
    vec![
        Function::scalar("IF", "Returns one of two values by a condition.")
            .description("The two results take one type, their common supertype.")
            .param("condition", "The condition. `NULL` counts as `FALSE`.")
            .param("true_result", "The result when the condition is `TRUE`.")
            .param(
                "else_result",
                "The result when the condition is `FALSE` or `NULL`.",
            )
            .form(
                "(condition: BOOL, true_result: T, else_result: T) -> T where T: ANY",
                |call| {
                    // DataFusion rewrites a boolean searched CASE into AND/OR,
                    // which can run the skipped branch in a mixed batch.
                    if *call.var("T") == super::Ty::Bool {
                        return Ok(case(call.arg(0))
                            .when(lit(true), call.arg(1))
                            .otherwise(call.arg(2))?);
                    }
                    Ok(preserve_case_field(
                        when(call.arg(0), call.arg(1)).otherwise(call.arg(2))?,
                        call.var("T"),
                        call.context.schema,
                    ))
                },
            )
            .safe()
            .example("IF(1 < 2, 'yes', 'no')", "'yes'")
            .example("IF(NULL, 1, 2)", "2"),
        Function::scalar(
            "IFNULL",
            "Returns a value, or another value when it is `NULL`.",
        )
        .param("value", "The value.")
        .param("null_result", "The result when the value is `NULL`.")
        .form("(value: T, null_result: T) -> T where T: ANY", |call| {
            Ok(preserve_case_field(
                f::coalesce(vec![call.arg(0), call.arg(1)]),
                call.var("T"),
                call.context.schema,
            ))
        })
        .safe()
        .example("IFNULL(NULL, 0)", "0")
        .example("IFNULL(5, 0)", "5"),
        Function::scalar(
            "COALESCE",
            "Returns the first of its values that is not `NULL`.",
        )
        .description("Returns `NULL` when every value is `NULL`.")
        .param("values", "The values, of one common supertype.")
        .form("(values: T...) -> T where T: ANY", |call| {
            Ok(preserve_case_field(
                f::coalesce(call.rest()),
                call.var("T"),
                call.context.schema,
            ))
        })
        .safe()
        .example("COALESCE(NULL, 'b', 'c')", "'b'"),
        Function::scalar(
            "NULLIF",
            "Returns `NULL` when two values are equal, or the first value.",
        )
        .param("value", "The value.")
        .param(
            "value_to_match",
            "The value whose equality makes the result `NULL`.",
        )
        .form("(value: T, value_to_match: T) -> T where T: ANY", |call| {
            call.key("T")?;
            Ok(preserve_case_field(
                f::nullif(call.arg(0), call.arg(1)),
                call.var("T"),
                call.context.schema,
            ))
        })
        .safe()
        .example("NULLIF(0, 0)", "NULL")
        .example("NULLIF(5, 0)", "5"),
    ]
}
