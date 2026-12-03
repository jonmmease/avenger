//! The reads of the built-in table of events, [`super::EVENTS`]: the check of the queries that do
//! not run incrementally.

use std::collections::HashSet;

use datafusion::{
    common::tree_node::TreeNodeRecursion,
    logical_expr::{LogicalPlan, TableScan},
};

use super::{Diagnostic, Pass, Statement, StatementPlan};

impl Pass<'_> {
    /// A warning at each read of the events of a plan of `statements` that doesn't split into
    /// fronts: the plan runs over every event of the log for each frame of events, so its cost
    /// grows with the session. A temporary table is part of the plans of the statements that
    /// read it, so a table whose own query has no front gives no warning.
    pub(super) fn check_event_queries(&mut self, statements: &[Statement]) {
        let Some(events) = self.events.clone() else {
            return;
        };
        let mut warned = HashSet::new();
        for statement in statements {
            let plan = match &statement.plan {
                StatementPlan::Query(plan) | StatementPlan::Variable { plan, .. } => plan,
                StatementPlan::Definition => continue,
            };
            let Err(rejection) = avenger_streaming::split(plan, &events) else {
                continue;
            };
            let mut scans = Vec::new();
            let _ = plan.apply_with_subqueries(|node| {
                if let LogicalPlan::TableScan(TableScan { table_name, .. }) = node {
                    scans.push(table_name.clone());
                }
                Ok(TreeNodeRecursion::Continue)
            });
            for (name, range) in &self.event_reads {
                if scans.contains(name) && warned.insert(*range) {
                    self.warnings.push(Diagnostic::new(
                        *range,
                        format!(
                            "A query of this read of avenger.events does not run incrementally, so it reads every event again at each frame of events: {}",
                            rejection.message
                        ),
                    ));
                }
            }
        }
    }
}
