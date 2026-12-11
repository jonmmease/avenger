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
mod hazards;
mod log;
mod matching;
pub mod reuse;
pub mod small;
pub mod split;

use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};

use datafusion::{
    arrow::array::RecordBatch,
    common::{
        Result,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    },
    datasource::{provider_as_source, source_as_provider},
    logical_expr::{Expr, LogicalPlan, TableScan},
    prelude::SessionContext,
};

use crate::{
    fronts::Sessions,
    reuse::{LiveTable, Reusable},
};

pub use fronts::Fronts;
pub use hazards::{FREQUENT_TYPES, Hazard, HazardKind, hazards};
pub use log::{EventLog, SEQ};
pub use split::{Class, Kind, Param, Reason, reads_events, split};

/// How the plan of a query over the events runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Incrementally: its cost of a frame doesn't grow with the log.
    Streaming,
    /// As its batch plan over the whole log on each frame with events, for the reasons that
    /// [`split`] gives.
    Batch(Vec<Reason>),
}

/// Runs the physical plan of the optimized `plan`.
async fn execute(ctx: &SessionContext, plan: &LogicalPlan) -> Result<Vec<RecordBatch>> {
    let state = ctx.state();
    let physical = state
        .query_planner()
        .create_physical_plan(plan, &state)
        .await?;
    datafusion::physical_plan::collect(physical, state.task_ctx()).await
}

/// An optimized plan of the fronts, over rows that a caller writes into the tables in memory
/// that it scans before each run. A run over at most a batch of rows runs in the session of
/// small plans and reuses the plan's physical plan, whose scans read the tables when they
/// execute. Another run plans at each run.
pub(crate) struct Planned {
    plan: LogicalPlan,
    /// The physical plan in the session of small plans, once a run built it, or `None` when the
    /// plan is not [`reuse::reusable`], scans a table that is not in memory, or fails to plan.
    reusable: OnceLock<Option<Arc<Reusable>>>,
}

impl Planned {
    pub(crate) fn new(plan: LogicalPlan) -> Self {
        Self {
            plan,
            reusable: OnceLock::new(),
        }
    }

    pub(crate) fn plan(&self) -> &LogicalPlan {
        &self.plan
    }

    /// The batches of the plan over `rows` rows, in the session that `sessions` gives for them.
    /// A run plans its own physical plan when another run uses the reusable one.
    pub(crate) async fn execute(
        &self,
        sessions: &Sessions,
        rows: usize,
    ) -> Result<Vec<RecordBatch>> {
        let ctx = sessions.of(rows);
        if sessions.small(rows) {
            if self.reusable.get().is_none() {
                // A plan that fails to build plans at each run, and the fronts report its error.
                let built = match reusable_plan(ctx, &self.plan).await {
                    Ok(built) => built,
                    Err(error) => {
                        sessions.fall_back(&error);
                        None
                    }
                };
                let _ = self.reusable.set(built);
            }
            let using = (self.reusable.get().and_then(Option::as_ref)).and_then(Reusable::take);
            if let Some(using) = using {
                return using.collect(ctx.task_ctx()).await;
            }
        }
        execute(ctx, &self.plan).await
    }
}

/// The reusable physical plan of `plan` in `ctx`, the session of small plans, with a live scan
/// of each table in memory, or `None` when the plan is not [`reuse::reusable`] or scans another
/// table.
async fn reusable_plan(ctx: &SessionContext, plan: &LogicalPlan) -> Result<Option<Arc<Reusable>>> {
    if !reuse::reusable(plan)? {
        return Ok(None);
    }
    let mut other = false;
    let live = (plan.clone())
        .transform_up_with_subqueries(|plan| {
            let LogicalPlan::TableScan(scan) = plan else {
                return Ok(Transformed::no(plan));
            };
            let live = source_as_provider(&scan.source)
                .ok()
                .and_then(|table| LiveTable::of(&table));
            let Some(live) = live else {
                other = true;
                return Ok(Transformed::no(LogicalPlan::TableScan(scan)));
            };
            Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
                source: provider_as_source(Arc::new(live)),
                ..scan
            })))
        })?
        .data;
    if other {
        return Ok(None);
    }
    let state = ctx.state();
    let physical = (state.query_planner())
        .create_physical_plan(&live, &state)
        .await?;
    Ok(Some(Reusable::new(physical)))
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
