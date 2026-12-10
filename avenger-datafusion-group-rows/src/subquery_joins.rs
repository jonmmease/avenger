//! The rule that joins the uncorrelated scalar subqueries of the plans of a [`GroupRowsNode`]'s
//! subqueries that read one of its leaves.
//!
//! DataFusion runs an uncorrelated scalar subquery once, before the plan that holds it, so a
//! subquery that reads a leaf would run before the node fills the leaf with the rows of a group, as
//! the extent of a `bin` without a partition does. The rule rewrites those subqueries to left joins
//! with DataFusion's `ScalarSubqueryToJoin`, as DataFusion does without its physical scalar
//! subqueries, so they run again for each group. Only a subquery that produces at most one row
//! becomes a join, since a left join of a subquery of several rows would repeat the rows where the
//! scalar subquery fails.

use std::sync::Arc;

use datafusion::common::alias::AliasGenerator;
use datafusion::common::config::ConfigOptions;
use datafusion::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion};
use datafusion::common::{Result, ScalarValue};
use datafusion::execution::FunctionRegistry;
use datafusion::logical_expr::expr::Placeholder;
use datafusion::logical_expr::{
    Expr, Extension, LogicalPlan, LogicalPlanBuilder, Subquery, UserDefinedLogicalNodeCore,
};
use datafusion::optimizer::scalar_subquery_to_join::ScalarSubqueryToJoin;
use datafusion::optimizer::{ApplyOrder, OptimizerConfig, OptimizerRule};

use crate::{GroupRowsNode, reads_leaf as plan_reads_leaf};

/// Joins each uncorrelated scalar subquery that reads a leaf of a [`GroupRowsNode`] in the plans
/// of its subqueries.
#[derive(Debug, Default)]
pub struct LeafSubqueryJoins;

/// An [`OptimizerConfig`] wrapping `inner` with `enable_physical_uncorrelated_scalar_subquery`
/// disabled while sharing `inner`'s [`AliasGenerator`] so rewritten subqueries do not collide with
/// aliases already allocated for the same plan.
struct JoinSubqueries<'a> {
    inner: &'a dyn OptimizerConfig,
    options: Arc<ConfigOptions>,
}

impl OptimizerConfig for JoinSubqueries<'_> {
    fn query_execution_start_time(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.inner.query_execution_start_time()
    }

    fn alias_generator(&self) -> &Arc<AliasGenerator> {
        self.inner.alias_generator()
    }

    fn options(&self) -> Arc<ConfigOptions> {
        Arc::clone(&self.options)
    }

    fn function_registry(&self) -> Option<&dyn FunctionRegistry> {
        self.inner.function_registry()
    }
}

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
        let mut options = config.options().as_ref().clone();
        options
            .optimizer
            .enable_physical_uncorrelated_scalar_subquery = false;
        let join_config = JoinSubqueries {
            inner: config,
            options: Arc::new(options),
        };
        let rule = ScalarSubqueryToJoin::new();
        let mut changed = false;
        let mut plans = Vec::with_capacity(group.subqueries.len());
        for subquery in &group.subqueries {
            let rewritten = subquery.plan.clone().transform_up_with_subqueries(|plan| {
                rewrite_node(plan, &leaves, &rule, &join_config)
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

/// Prefix for temporary placeholders masking sibling non-leaf scalar subqueries while
/// `ScalarSubqueryToJoin` rewrites leaf-reading ones on the same node.
const MASK_PREFIX: &str = "$__group_rows_sq_";

/// Rewrites leaf-reading uncorrelated scalar subqueries on a single `Filter` or `Projection` node,
/// masking sibling uncorrelated scalar subqueries that do not read a leaf (or may produce more than
/// one row) so `ScalarSubqueryToJoin` neither converts them to joins nor bails out on them.
fn rewrite_node(
    plan: LogicalPlan,
    leaves: &[&str],
    rule: &ScalarSubqueryToJoin,
    config: &dyn OptimizerConfig,
) -> Result<Transformed<LogicalPlan>> {
    if !matches!(plan, LogicalPlan::Filter(_) | LogicalPlan::Projection(_)) {
        return Ok(Transformed::no(plan));
    }
    if !has_leaf_scalar_subquery(&plan, leaves)? {
        return Ok(Transformed::no(plan));
    }
    // Preserve original projection output names in case masking changes an expression's schema_name
    // and ScalarSubqueryToJoin adds an alias using the masked name.
    let orig_proj_names: Option<Vec<String>> = match &plan {
        LogicalPlan::Projection(p) => {
            Some(p.expr.iter().map(|e| e.schema_name().to_string()).collect())
        }
        _ => None,
    };
    let mut masked: Vec<Subquery> = Vec::new();
    let masked_plan = plan
        .map_expressions(|expr| {
            expr.transform_down(|expr| match expr {
                Expr::ScalarSubquery(subquery) => {
                    if should_join(&subquery, leaves)? {
                        Ok(Transformed::new(
                            Expr::ScalarSubquery(subquery),
                            false,
                            TreeNodeRecursion::Jump,
                        ))
                    } else if subquery.outer_ref_columns.is_empty() {
                        let id = format!("{MASK_PREFIX}{}", masked.len());
                        masked.push(subquery);
                        Ok(Transformed::new(
                            Expr::Placeholder(Placeholder::new_with_field(id, None)),
                            true,
                            TreeNodeRecursion::Jump,
                        ))
                    } else {
                        Ok(Transformed::new(
                            Expr::ScalarSubquery(subquery),
                            false,
                            TreeNodeRecursion::Jump,
                        ))
                    }
                }
                other => Ok(Transformed::no(other)),
            })
        })?
        .data;

    let rewritten = rule.rewrite(masked_plan, config)?;
    if !rewritten.transformed {
        return Ok(Transformed::no(unmask_plan(
            rewritten.data,
            &masked,
            orig_proj_names.as_deref(),
        )?));
    }
    Ok(Transformed::yes(unmask_plan(
        rewritten.data,
        &masked,
        orig_proj_names.as_deref(),
    )?))
}

fn unmask_plan(
    plan: LogicalPlan,
    masked: &[Subquery],
    orig_proj_names: Option<&[String]>,
) -> Result<LogicalPlan> {
    if masked.is_empty() {
        return Ok(plan);
    }
    let plan = plan
        .transform_up(|node| {
            node.map_expressions(|expr| {
                expr.transform_up(|expr| match expr {
                    Expr::Placeholder(p) if p.id.starts_with(MASK_PREFIX) => {
                        let idx: usize = p.id[MASK_PREFIX.len()..].parse().expect("mask index");
                        Ok(Transformed::yes(Expr::ScalarSubquery(masked[idx].clone())))
                    }
                    other => Ok(Transformed::no(other)),
                })
            })
        })?
        .data;
    if let (Some(orig_names), LogicalPlan::Projection(p)) = (orig_proj_names, &plan) {
        let mut changed = false;
        let mut exprs = Vec::with_capacity(p.expr.len());
        for (expr, orig_name) in p.expr.iter().zip(orig_names) {
            if let Expr::Alias(alias) = expr
                && alias.name.contains(MASK_PREFIX)
            {
                changed = true;
                exprs.push(alias.expr.as_ref().clone().alias(orig_name.clone()));
            } else {
                exprs.push(expr.clone());
            }
        }
        if changed {
            return LogicalPlanBuilder::from(p.input.as_ref().clone())
                .project(exprs)?
                .build();
        }
    }
    Ok(plan)
}

/// Whether `subquery` is an uncorrelated scalar subquery producing at most one row that reads one
/// of `leaves`.
fn should_join(subquery: &Subquery, leaves: &[&str]) -> Result<bool> {
    Ok(subquery.outer_ref_columns.is_empty()
        && one_row(&subquery.subquery)
        && plan_reads_leaf(&subquery.subquery, leaves)?)
}

/// Whether an expression of `plan` holds a scalar subquery that [`should_join`] matches.
fn has_leaf_scalar_subquery(plan: &LogicalPlan, leaves: &[&str]) -> Result<bool> {
    let mut found = false;
    for expr in plan.expressions() {
        expr.apply(|expr| {
            let Expr::ScalarSubquery(subquery) = expr else {
                return Ok(TreeNodeRecursion::Continue);
            };
            if should_join(subquery, leaves)? {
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

/// Whether `plan` produces at most one row.
fn one_row(plan: &LogicalPlan) -> bool {
    match plan {
        LogicalPlan::Projection(projection) => one_row(&projection.input),
        LogicalPlan::SubqueryAlias(alias) => one_row(&alias.input),
        LogicalPlan::Filter(filter) => one_row(&filter.input),
        LogicalPlan::Aggregate(aggregate) => aggregate.group_expr.is_empty(),
        LogicalPlan::Limit(limit) => fetch_at_most_one(limit.fetch.as_deref()),
        LogicalPlan::Values(values) => values.values.len() <= 1,
        LogicalPlan::EmptyRelation(_) => true,
        _ => false,
    }
}

fn fetch_at_most_one(fetch: Option<&Expr>) -> bool {
    match fetch {
        Some(Expr::Literal(ScalarValue::Int64(Some(n)), _)) => *n <= 1,
        Some(Expr::Literal(ScalarValue::Int32(Some(n)), _)) => *n <= 1,
        Some(Expr::Literal(ScalarValue::UInt64(Some(n)), _)) => *n <= 1,
        Some(Expr::Literal(ScalarValue::UInt32(Some(n)), _)) => *n <= 1,
        _ => false,
    }
}
