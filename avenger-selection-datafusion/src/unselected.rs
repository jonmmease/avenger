//! A plan without the conditions of its filters that test a selection, for a value that must hold
//! still while a selection moves, such as the extent of the bins of a histogram.

use avenger_datafusion_shared::transform_down_shared;
use datafusion::{
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Result,
    },
    logical_expr::{expr::ScalarFunction, lit, BinaryExpr, Expr, Filter, LogicalPlan, Operator},
};

use crate::lower::is_selected;

/// `plan` without what its filters test of a selection, or `None` when no filter of the plan
/// tests one. The plan reads every row that some state of the selections lets through, and it
/// reads no selection in a filter. Each filter keeps the conditions that test no selection,
/// through its `AND`s, its `OR`s, and its `NOT`s: `WHERE selected($brush) AND island = 'Dream'`
/// filters by the island alone, `WHERE island = 'Dream' AND (sex = 'male' OR selected($brush))`
/// too, since the selection can let every row of the island through, and `WHERE NOT (island =
/// 'Dream' OR selected($brush))` filters by `NOT island = 'Dream'`. A comparison, a `CASE`, or a
/// call that holds a `selected` call goes whole. A `selected` call outside a filter stays. A
/// shared node over a changed input is a new node, in the plan's subqueries too.
pub fn unselected(plan: &LogicalPlan) -> Result<Option<LogicalPlan>> {
    let rewritten = transform_down_shared(plan.clone(), &mut |mut node| {
        let mut changed = false;
        // A filter that drops out leaves its input, which can be a filter that tests a selection.
        while let LogicalPlan::Filter(filter) = &node {
            if !tests_selection(&filter.predicate) {
                break;
            }
            changed = true;
            node = match trim(&filter.predicate, true) {
                Trimmed::True => filter.input.as_ref().clone(),
                Trimmed::False => {
                    LogicalPlan::Filter(Filter::try_new(lit(false), filter.input.clone())?)
                }
                Trimmed::Condition(predicate) => {
                    LogicalPlan::Filter(Filter::try_new(predicate, filter.input.clone())?)
                }
            };
        }
        Ok(match changed {
            true => Transformed::yes(node),
            false => Transformed::no(node),
        })
    })?;
    Ok(rewritten.transformed.then_some(rewritten.data))
}

/// A condition without what it tests of a selection: a condition that tests none, or a constant.
#[derive(Debug, PartialEq)]
enum Trimmed {
    True,
    False,
    Condition(Expr),
}

/// `condition` without what it tests of a selection. Where `lets_more` holds, the result lets
/// through each row that `condition` lets through, whatever the selections hold, and where it
/// does not, the result lets through only rows that `condition` lets through, as the operand of
/// a `NOT` must. So the smallest part that holds a `selected` call becomes true where it lets
/// more through, and false under a `NOT`.
fn trim(condition: &Expr, lets_more: bool) -> Trimmed {
    if !tests_selection(condition) {
        return Trimmed::Condition(condition.clone());
    }
    match condition {
        Expr::BinaryExpr(BinaryExpr {
            left,
            op: op @ (Operator::And | Operator::Or),
            right,
        }) => {
            // An `AND` ends at a false side and passes a true side, and an `OR` the reverse.
            let and = *op == Operator::And;
            match (trim(left, lets_more), trim(right, lets_more)) {
                (Trimmed::Condition(left), Trimmed::Condition(right)) => {
                    Trimmed::Condition(match and {
                        true => left.and(right),
                        false => left.or(right),
                    })
                }
                (Trimmed::False, _) | (_, Trimmed::False) if and => Trimmed::False,
                (Trimmed::True, _) | (_, Trimmed::True) if !and => Trimmed::True,
                (Trimmed::True | Trimmed::False, other)
                | (other, Trimmed::True | Trimmed::False) => other,
            }
        }
        Expr::Not(operand) => match trim(operand, !lets_more) {
            Trimmed::True => Trimmed::False,
            Trimmed::False => Trimmed::True,
            Trimmed::Condition(operand) => Trimmed::Condition(Expr::Not(Box::new(operand))),
        },
        _ => match lets_more {
            true => Trimmed::True,
            false => Trimmed::False,
        },
    }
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

#[cfg(test)]
mod tests {
    use datafusion::prelude::{col, placeholder};

    use super::*;
    use crate::selected;

    fn brush() -> Expr {
        selected().call(vec![placeholder("$brush")])
    }

    fn kept(condition: Expr) -> Trimmed {
        trim(&condition, true)
    }

    #[test]
    fn a_condition_keeps_what_tests_no_selection() {
        let (a, b, c) = (
            col("a").gt(lit(1)),
            col("b").gt(lit(2)),
            col("c").gt(lit(3)),
        );
        let condition = Trimmed::Condition;
        // A condition without a selection stays, and a selection alone lets every row through.
        assert_eq!(kept(a.clone()), condition(a.clone()));
        assert_eq!(kept(brush()), Trimmed::True);
        assert_eq!(kept(a.clone().and(brush())), condition(a.clone()));
        // A selection in an `OR` can let every row through, so the `OR` goes.
        assert_eq!(kept(a.clone().or(brush())), Trimmed::True);
        assert_eq!(
            kept(a.clone().and(b.clone().or(brush()))),
            condition(a.clone())
        );
        // A selection under an `AND` of an `OR` leaves the other side of the `AND`.
        assert_eq!(
            kept(a.clone().and(b.clone().or(c.clone().and(brush())))),
            condition(a.clone().and(b.clone().or(c.clone())))
        );
        // Under a `NOT`, the part with the selection becomes false, so the `NOT` lets more through.
        assert_eq!(kept(Expr::Not(Box::new(brush()))), Trimmed::True);
        assert_eq!(
            kept(Expr::Not(Box::new(a.clone().or(brush())))),
            condition(Expr::Not(Box::new(a.clone())))
        );
        assert_eq!(
            kept(Expr::Not(Box::new(a.clone().and(brush())))),
            Trimmed::True
        );
        assert_eq!(
            kept(Expr::Not(Box::new(Expr::Not(Box::new(
                a.clone().and(brush())
            ))))),
            condition(Expr::Not(Box::new(Expr::Not(Box::new(a.clone())))))
        );
        // A comparison or a call that holds a `selected` call goes whole.
        assert_eq!(kept(brush().eq(lit(true)).and(a.clone())), condition(a));
    }
}
