//! DataFusion's pushdown of filters, which keeps a predicate that names no column above an
//! extension node.

use std::sync::Arc;

use datafusion::common::Result;
use datafusion::common::tree_node::Transformed;
use datafusion::logical_expr::utils::{conjunction, split_conjunction_owned};
use datafusion::logical_expr::{Expr, Filter, LogicalPlan};
use datafusion::optimizer::push_down_filter::PushDownFilter;
use datafusion::optimizer::{ApplyOrder, OptimizerConfig, OptimizerRule};

/// DataFusion's `push_down_filter`, except that a predicate that names no column stays above an
/// extension node with inputs.
///
/// DataFusion pushes a filter into each input of an extension node unless the predicate names a
/// column that the node's `prevent_predicate_push_down_columns` lists, so a predicate that names
/// no column always goes in. Above a [`SharedNode`](crate::SharedNode), such as `random() < 0.5`
/// or a placeholder over one reader, it changes the input of one reference, and every reference
/// reads one input. Above a recursion, a volatile one filters the rows of each iteration before
/// they go to the next. A filter above a node gives the rows of the node, so keeping it there is
/// never wrong.
///
/// Put it in the place of DataFusion's `push_down_filter`.
#[derive(Debug, Default)]
pub struct GuardedPushDownFilter {
    inner: PushDownFilter,
}

impl OptimizerRule for GuardedPushDownFilter {
    fn name(&self) -> &str {
        "guarded_push_down_filter"
    }

    fn apply_order(&self) -> Option<ApplyOrder> {
        self.inner.apply_order()
    }

    fn supports_rewrite(&self) -> bool {
        true
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        // DataFusion's rule merges a stack of filters and pushes the merged filter on its own, so
        // the stack is read here as one filter.
        let Some((predicates, node)) = filters_over_extension(&plan) else {
            return self.inner.rewrite(plan, config);
        };
        let (kept, pushed): (Vec<Expr>, Vec<Expr>) =
            (predicates.into_iter()).partition(|predicate| predicate.column_refs().is_empty());
        if kept.is_empty() {
            return self.inner.rewrite(plan, config);
        }
        let below = match conjunction(pushed) {
            Some(predicate) => {
                let filter = Filter::try_new(predicate, Arc::new(node.clone()))?;
                (self.inner.rewrite(LogicalPlan::Filter(filter), config)?).data
            }
            None => node.clone(),
        };
        // One filter above the node, as the next pass finds it, so the passes settle.
        let rewritten = match below {
            LogicalPlan::Filter(filter) if *filter.input == node => {
                let predicates = split_conjunction_owned(filter.predicate).into_iter();
                let predicate = conjunction(predicates.chain(kept)).expect("a predicate");
                LogicalPlan::Filter(Filter::try_new(predicate, filter.input)?)
            }
            below => {
                let predicate = conjunction(kept).expect("a kept predicate");
                LogicalPlan::Filter(Filter::try_new(predicate, Arc::new(below))?)
            }
        };
        Ok(match rewritten == plan {
            true => Transformed::no(plan),
            false => Transformed::yes(rewritten),
        })
    }
}

/// The predicates of a stack of filters directly above an extension node with inputs, those of
/// the lower filters first, and the node.
fn filters_over_extension(plan: &LogicalPlan) -> Option<(Vec<Expr>, LogicalPlan)> {
    let mut filters = Vec::new();
    let mut at = plan;
    while let LogicalPlan::Filter(filter) = at {
        filters.push(filter.predicate.clone());
        at = &filter.input;
    }
    match at {
        LogicalPlan::Extension(extension) if !filters.is_empty() => {
            if extension.node.inputs().is_empty() {
                return None;
            }
            let predicates = (filters.into_iter().rev())
                .flat_map(split_conjunction_owned)
                .collect();
            Some((predicates, at.clone()))
        }
        _ => None,
    }
}
