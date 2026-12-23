//! Row-predicate checks shared by mark binding and query-graph preparation.

use arrow::datatypes::DataType;
use avenger_chart::{
    functions::{channel_function, compositions, mark, Channel, Kind},
    layer::CoordKind,
};
use datafusion_common::{tree_node::TreeNode, DFSchema, ScalarValue};
use datafusion_expr::{
    expr::{AggregateFunction, ScalarFunction},
    Expr, ExprSchemable, Operator,
};

use super::composition::aggregate_name;

/// Whether a row predicate can run without first folding guards on fallible expressions.
pub fn simple_filter(expr: &Expr, schema: &DFSchema) -> bool {
    // The analyzer inserts casts even for ordinary comparisons of integer
    // columns with FLOAT64 variables and UTF-8 columns with STRING variables.
    // Only admit conversions that succeed for every input of the source type.
    let unsafe_part = expr.exists(|part| {
        let allowed = match part {
            Expr::Column(_)
            | Expr::Literal(_, _)
            | Expr::Placeholder(_)
            | Expr::Not(_)
            | Expr::IsNull(_)
            | Expr::IsNotNull(_) => true,
            Expr::BinaryExpr(binary) => matches!(
                binary.op,
                Operator::And
                    | Operator::Or
                    | Operator::Eq
                    | Operator::NotEq
                    | Operator::Lt
                    | Operator::LtEq
                    | Operator::Gt
                    | Operator::GtEq
                    | Operator::IsDistinctFrom
                    | Operator::IsNotDistinctFrom
            ),
            Expr::Cast(cast) => matches!(
                (cast.expr.get_type(schema)?, cast.field.data_type()),
                (DataType::Utf8, DataType::Utf8View)
                    | (
                        DataType::Int8 | DataType::Int16 | DataType::Int32,
                        DataType::Int64
                    )
                    | (
                        DataType::Int8
                            | DataType::Int16
                            | DataType::Int32
                            | DataType::Int64
                            | DataType::Float32,
                        DataType::Float64
                    )
            ),
            Expr::ScalarFunction(f) if f.func == datafusion::functions::core::get_field() => {
                matches!(f.args.as_slice(), [base, Expr::Literal(key, _)]
                    if matches!(base.get_type(schema)?, DataType::Struct(fields)
                        if key.try_as_str().flatten().is_some_and(|name| fields.find(name).is_some())))
            }
            _ => false,
        };
        Ok(!allowed)
    });
    matches!(unsafe_part, Ok(false))
}

/// Sub-expressions of a mark or composition aggregate call that must be bound before the optimizer
/// runs so `simplify()` can bind plan-time configuration. Returns `None` for any other aggregate,
/// signaling the caller to fall back to binding all placeholders in the call early.
///
/// Mirrors `unbound_mark` in `avenger-sql/src/functions/declaration.rs` and `bind` in
/// `avenger-sql/src/functions/composition.rs`.
pub fn early_aggregate_exprs<'a>(
    call: &'a AggregateFunction,
    schema: &DFSchema,
) -> Option<Vec<&'a Expr>> {
    let name = call.func.name();
    if let Some(spec) = mark(name) {
        let mut early = Vec::new();
        for sort in &call.params.order_by {
            early.push(&sort.expr);
        }
        if let Some(filter) = call.params.filter.as_deref() {
            if !simple_filter(filter, schema) {
                early.push(filter);
            }
        }
        let mut args = call.params.args.iter();
        for (declared, arg) in spec
            .channels
            .iter()
            .zip(args.by_ref().take(spec.channels.len()))
        {
            collect_early_channel(declared, arg, &mut early);
        }
        // Remaining arguments are properties, options, coord, and selections — all plan-time constants.
        early.extend(args);
        return Some(early);
    }
    if let Some(spec) = compositions().iter().find(|c| aggregate_name(c) == name) {
        let leading = if spec.kind.takes_key() { 2 } else { 1 };
        let mut early = Vec::new();
        early.extend(call.params.args.iter().skip(leading));
        for sort in &call.params.order_by {
            early.push(&sort.expr);
        }
        if let Some(filter) = call.params.filter.as_deref() {
            if !simple_filter(filter, schema) {
                early.push(filter);
            }
        }
        return Some(early);
    }
    None
}

fn unwrap_channel_expr(expr: &Expr) -> (Option<&[Expr]>, Option<Kind>, &Expr) {
    let (opts, expr) = match expr {
        Expr::ScalarFunction(ScalarFunction { func, args })
            if !args.is_empty() && channel_function(func.name()).is_some() =>
        {
            (Some(&args[1..]), &args[0])
        }
        _ => (None, expr),
    };
    let (kind, value) = match expr {
        Expr::ScalarFunction(ScalarFunction { func, args }) if !args.is_empty() => {
            if func.name() == Kind::Scaled.name() {
                (Some(Kind::Scaled), &args[0])
            } else if func.name() == Kind::Direct.name() {
                (Some(Kind::Direct), &args[0])
            } else {
                (None, expr)
            }
        }
        _ => (None, expr),
    };
    (opts, kind, value)
}

fn restyled_expr(expr: &Expr) -> Option<(&Expr, Vec<&Expr>)> {
    let Expr::ScalarFunction(ScalarFunction { func, args }) = expr else {
        return None;
    };
    if func.name() != "restyle" || args.is_empty() {
        return None;
    }
    let conditions = args[1..]
        .chunks(2)
        .map(|pair| match pair {
            [Expr::Literal(ScalarValue::Binary(Some(_)), _), value] => Some(value),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some((&args[0], conditions))
}

fn collect_early_channel<'a>(declared: &Channel, arg: &'a Expr, early: &mut Vec<&'a Expr>) {
    let (opts, kind, value) = unwrap_channel_expr(arg);
    if let Some(opts) = opts {
        early.extend(opts.iter());
    }
    if let Some((base, restyles)) = restyled_expr(value) {
        for cond_val in restyles {
            let (inner_opts, inner_kind, inner_val) = unwrap_channel_expr(cond_val);
            if let Some(inner_opts) = inner_opts {
                early.extend(inner_opts.iter());
            }
            collect_early_channel_value(declared, inner_val, inner_kind, early);
        }
        let (base_opts, base_kind, base_val) = unwrap_channel_expr(base);
        if let Some(base_opts) = base_opts {
            early.extend(base_opts.iter());
        }
        collect_early_channel_value(declared, base_val, base_kind.or(kind), early);
    } else {
        collect_early_channel_value(declared, value, kind, early);
    }
}

fn collect_early_channel_value<'a>(
    declared: &Channel,
    value: &'a Expr,
    explicit: Option<Kind>,
    early: &mut Vec<&'a Expr>,
) {
    if explicit == Some(Kind::Scaled) {
        early.push(value);
        return;
    }
    let can_bind_late = !value.column_refs().is_empty()
        || explicit == Some(Kind::Direct)
        || (declared.coord == CoordKind::Canvas && declared.field_kind() == declared.value_kind());
    if !can_bind_late {
        early.push(value);
    }
}
