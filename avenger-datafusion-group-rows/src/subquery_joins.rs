//! The rule that joins the uncorrelated scalar subqueries of the plans of a [`GroupRowsNode`]'s
//! subqueries that read one of its leaves.
//!
//! DataFusion runs an uncorrelated scalar subquery once, before the plan that holds it, so a
//! subquery that reads a leaf would run before the node fills the leaf with the rows of a group, as
//! the extent of a `bin` without a partition does. The rule rewrites those subqueries to left joins
//! with DataFusion's `ScalarSubqueryToJoin`, as DataFusion does without its physical scalar
//! subqueries, so they run again for each group. Only a subquery of an aggregate without keys,
//! which gives one row, becomes a join, since the left join of a subquery of several rows would
//! repeat the rows where the scalar subquery fails.

use std::sync::Arc;

use datafusion::common::Result;
use datafusion::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion};
use datafusion::logical_expr::{Expr, Extension, LogicalPlan, UserDefinedLogicalNodeCore};
use datafusion::optimizer::scalar_subquery_to_join::ScalarSubqueryToJoin;
use datafusion::optimizer::{ApplyOrder, OptimizerConfig, OptimizerContext, OptimizerRule};

use crate::GroupRowsNode;

/// Joins each uncorrelated scalar subquery that reads a leaf of a [`GroupRowsNode`] in the plans
/// of its subqueries.
#[derive(Debug, Default)]
pub struct LeafSubqueryJoins;

impl OptimizerRule for LeafSubqueryJoins {
    fn name(&self) -> &str {
        "group_rows_leaf_subquery_joins"
    }

    fn supports_rewrite(&self) -> bool {
        true
    }

    fn apply_order(&self) -> Option<ApplyOrder> {
        Some(ApplyOrder::BottomUp)
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        let LogicalPlan::Extension(Extension { node }) = &plan else {
            return Ok(Transformed::no(plan));
        };
        let Some(group) = node.as_any().downcast_ref::<GroupRowsNode>() else {
            return Ok(Transformed::no(plan));
        };
        let leaves: Vec<&str> = std::iter::once(group.keys_leaf.as_str())
            .chain(
                group
                    .subqueries
                    .iter()
                    .map(|subquery| subquery.leaf.as_str()),
            )
            .collect();
        // The context has an alias generator of its own, whose aliases could repeat those of an
        // earlier rewrite of one plan. A rewritten plan holds no subquery that reads a leaf, so the
        // rule rewrites each plan once.
        let mut options = config.options().as_ref().clone();
        options
            .optimizer
            .enable_physical_uncorrelated_scalar_subquery = false;
        let context = OptimizerContext::new_with_config_options(Arc::new(options));
        let rule = ScalarSubqueryToJoin::new();
        let mut changed = false;
        let mut plans = Vec::with_capacity(group.subqueries.len());
        for subquery in &group.subqueries {
            let rewritten =
                subquery
                    .plan
                    .clone()
                    .transform_up(|plan| match reads_leaf(&plan, &leaves)? {
                        true => rule.rewrite(plan, &context),
                        false => Ok(Transformed::no(plan)),
                    })?;
            changed |= rewritten.transformed;
            plans.push(rewritten.data);
        }
        if !changed {
            return Ok(Transformed::no(plan));
        }
        let inputs = std::iter::once(group.input.clone()).chain(plans).collect();
        let node = group.with_exprs_and_inputs(group.expressions(), inputs)?;
        Ok(Transformed::yes(LogicalPlan::Extension(Extension {
            node: Arc::new(node),
        })))
    }
}

/// Whether an expression of `plan` holds an uncorrelated scalar subquery of an aggregate without
/// keys that scans one of `leaves`.
fn reads_leaf(plan: &LogicalPlan, leaves: &[&str]) -> Result<bool> {
    let mut found = false;
    for expr in plan.expressions() {
        expr.apply(|expr| {
            let Expr::ScalarSubquery(subquery) = expr else {
                return Ok(TreeNodeRecursion::Continue);
            };
            if subquery.outer_ref_columns.is_empty()
                && one_row(&subquery.subquery)
                && scans_leaf(&subquery.subquery, leaves)?
            {
                found = true;
                return Ok(TreeNodeRecursion::Stop);
            }
            Ok(TreeNodeRecursion::Jump)
        })?;
        if found {
            break;
        }
    }
    Ok(found)
}

/// Whether `plan` gives one row: an aggregate without keys, under projections and aliases.
fn one_row(plan: &LogicalPlan) -> bool {
    match plan {
        LogicalPlan::Projection(projection) => one_row(&projection.input),
        LogicalPlan::SubqueryAlias(alias) => one_row(&alias.input),
        LogicalPlan::Aggregate(aggregate) => aggregate.group_expr.is_empty(),
        _ => false,
    }
}

/// Whether `plan` scans one of `leaves`.
fn scans_leaf(plan: &LogicalPlan, leaves: &[&str]) -> Result<bool> {
    plan.exists(|plan| {
        Ok(matches!(plan, LogicalPlan::TableScan(scan)
            if leaves.contains(&scan.table_name.table())))
    })
}
