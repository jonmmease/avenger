//! Target bindings and placeholder tracking for `text_input`.

use std::collections::HashSet;

use datafusion::{
    common::{
        tree_node::{TreeNode, TreeNodeRecursion},
        ScalarValue,
    },
    logical_expr::{expr::ScalarFunction, Expr, LogicalPlan},
};

/// The name of the first parameter of a widget function, which names what the widget writes.
pub(crate) const TARGET: &str = "target";

/// The target of a widget call: what its first argument names.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Target {
    pub name: String,
    pub value: Expr,
}

/// The target argument of a widget of the variable `name`, whose value `value` reads, the
/// placeholder of the variable: a struct of one field, whose name is the name of the variable and
/// whose value is its value. A run binds the placeholder, and the simplifier folds the struct to
/// a literal before it binds the call, so the chart of the call declares the variable with the
/// value of the run.
pub(crate) fn variable_target(name: &str, value: Expr) -> Expr {
    let name = Expr::Literal(ScalarValue::from(name), None);
    datafusion::functions::core::expr_fn::named_struct(vec![name, value])
}

/// Recover the variable name and placeholder or bound value of a widget target.
pub(crate) fn target_of(expr: &Expr) -> Option<Target> {
    match expr {
        Expr::Literal(ScalarValue::Struct(fields), _) if fields.num_columns() == 1 => {
            let value = ScalarValue::try_from_array(fields.column(0), 0).ok()?;
            Some(Target {
                name: fields.fields()[0].name().clone(),
                value: Expr::Literal(value, None),
            })
        }
        Expr::ScalarFunction(ScalarFunction { func, args }) if func.name() == "named_struct" => {
            match &args[..] {
                [Expr::Literal(name, _), value] => Some(Target {
                    name: name.try_as_str().flatten()?.to_string(),
                    value: value.clone(),
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The ids of the placeholders whose values the rows of `plan` read, in its subqueries too. The
/// target of a `text_input` call is not such a read: it names the variable that the input sets,
/// and gives the chart the first value of the variable, so the rows of the charts beside it stay
/// the same when the variable changes.
pub(crate) fn placeholders(plan: &LogicalPlan) -> HashSet<String> {
    fn collect(expr: &Expr, ids: &mut HashSet<String>) {
        expr.apply(|expr| {
            match expr {
                Expr::Placeholder(placeholder) => {
                    ids.insert(placeholder.id.clone());
                }
                Expr::ScalarFunction(call) if call.func.name() == super::text_input::NAME => {
                    // Both targets initialize the view. Only the options read variables.
                    for arg in call.args.iter().skip(2) {
                        collect(arg, ids);
                    }
                    return Ok(TreeNodeRecursion::Jump);
                }
                _ => {}
            }
            Ok(TreeNodeRecursion::Continue)
        })
        .expect("the walk does not fail");
    }
    let mut ids = HashSet::new();
    plan.apply_with_subqueries(|plan| {
        plan.apply_expressions(|expr| {
            collect(expr, &mut ids);
            Ok(TreeNodeRecursion::Continue)
        })
    })
    .expect("the walk does not fail");
    ids
}
