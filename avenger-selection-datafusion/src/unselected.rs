//! A plan without the conditions of its filters that test a selection, for a value that must hold
//! still while a selection moves, such as the extent of the bins of a histogram.

use avenger_datafusion_shared::transform_down_shared;
use datafusion::{
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Result,
    },
    logical_expr::{
        expr::ScalarFunction,
        utils::{conjunction, split_conjunction_owned},
        Expr, Filter, LogicalPlan,
    },
};

use crate::lower::is_selected;

/// `plan` without each condition of its filters that tests a selection, or `None` when no filter
/// of the plan tests one. A filter is the conjunction of its conditions, and the plan drops each
/// that holds a `selected` call, so it reads every row that some state of the selections lets
/// through: `WHERE selected($brush) AND island = 'Dream'` filters by the island alone, and
/// `WHERE NOT selected($brush)` does not filter. A `selected` call outside a filter stays. A
/// shared node over a changed input is a new node, in the plan's subqueries too.
pub fn unselected(plan: &LogicalPlan) -> Result<Option<LogicalPlan>> {
    let rewritten = transform_down_shared(plan.clone(), &mut |mut node| {
        let mut changed = false;
        // A filter that drops out leaves its input, which can be a filter that tests a selection.
        while let LogicalPlan::Filter(filter) = &node {
            let conditions = split_conjunction_owned(filter.predicate.clone());
            let count = conditions.len();
            let kept: Vec<Expr> = (conditions.into_iter())
                .filter(|condition| !tests_selection(condition))
                .collect();
            if kept.len() == count {
                break;
            }
            changed = true;
            node = match conjunction(kept) {
                Some(predicate) => {
                    LogicalPlan::Filter(Filter::try_new(predicate, filter.input.clone())?)
                }
                None => filter.input.as_ref().clone(),
            };
        }
        Ok(match changed {
            true => Transformed::yes(node),
            false => Transformed::no(node),
        })
    })?;
    Ok(rewritten.transformed.then_some(rewritten.data))
}

/// Whether `expr` holds a `selected` call.
fn tests_selection(expr: &Expr) -> bool {
    let mut tests = false;
    expr.apply(|expr| {
        if matches!(expr, Expr::ScalarFunction(ScalarFunction { func, .. }) if is_selected(func)) {
            tests = true;
            return Ok(TreeNodeRecursion::Stop);
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("the walk does not fail");
    tests
}
