//! Queries over the events of a chart, which run frame by frame.
//!
//! An [`EventLog`] holds a chart's events in the order of arrival, numbered in the column `seq`,
//! and is the table of events of a catalog. [`split`] splits the plan of a query over that table,
//! and [`Fronts`] runs the fronts of one plan: each frame's events pass through the stages of each
//! read of the events once, and the rows that they keep update its front, whose output is a table
//! that the rest of the plan reads. The plans over one log whose fronts are equal share the run
//! of the front, which reads each event once. The fronts take rows that only grow, so none needs
//! a retraction:
//!
//! - an `AGGREGATE` keeps DataFusion's accumulators of each group, which only add rows;
//! - an `ORDER BY ... LIMIT` keeps the first rows of its order, at most its skip and its fetch;
//! - a `MATCH_RECOGNIZE` keeps each partition's rows after its settled frontier.
//!
//! A plan that doesn't split is its own rest over the table of the log. A caller runs the rest
//! where it runs its other plans, as a chart graph of avenger-query-graph does: after the fronts
//! applied the log's events, the rest gives the rows of the batch plan over every event so far.

pub mod chain;
mod front;
mod fronts;
mod log;
mod matching;
pub mod small;
pub mod split;

use std::collections::BTreeSet;

use datafusion::{
    arrow::array::RecordBatch,
    common::{
        Result,
        tree_node::{TreeNode, TreeNodeRecursion},
    },
    logical_expr::{Expr, LogicalPlan},
    prelude::SessionContext,
};

pub use fronts::Fronts;
pub use log::{EventLog, SEQ};
pub use split::{Rejection, reads_events, split};

/// How the plan of a query over the events runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Incrementally: its cost of a frame doesn't grow with the log.
    Streaming,
    /// As its batch plan over the whole log on each frame with events, for the reason that the
    /// rejection gives.
    Batch(Rejection),
}

/// Runs the physical plan of the optimized `plan`.
pub(crate) async fn execute(ctx: &SessionContext, plan: &LogicalPlan) -> Result<Vec<RecordBatch>> {
    let state = ctx.state();
    let physical = state
        .query_planner()
        .create_physical_plan(plan, &state)
        .await?;
    datafusion::physical_plan::collect(physical, state.task_ctx()).await
}

/// The names of the parameters that `plan` reads, in its subqueries too, without `$`.
pub(crate) fn param_names(plan: &LogicalPlan) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let _ = plan.apply_with_subqueries(|node| {
        let _ = node.apply_expressions(|expr| {
            expr_param_names(expr, &mut names);
            Ok(TreeNodeRecursion::Continue)
        });
        Ok(TreeNodeRecursion::Continue)
    });
    names
}

/// Adds the names of the parameters that `expr` reads, without `$`, to `names`.
pub(crate) fn expr_param_names(expr: &Expr, names: &mut BTreeSet<String>) {
    let _ = expr.apply(|e| {
        if let Expr::Placeholder(placeholder) = e {
            names.insert(placeholder.id.trim_start_matches('$').to_string());
        }
        Ok(TreeNodeRecursion::Continue)
    });
}
