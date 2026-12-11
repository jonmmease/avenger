//! Physical plans of small plans that run again: a plan that a caller runs with new rows
//! plans once, and each run resets the state of its operators and executes it again.
//!
//! A [`Reusable`] plan reads its rows when it executes, so its leaves must not hold the rows of
//! the time of planning: a scan of a table in memory is a [`LiveTable`], and a caller replaces
//! its other leaves with its own. The session of small plans ([`crate::small`]) skips both
//! phases of `FilterPushdown`, so no operator of such a plan reads a dynamic filter that another
//! operator fills when it executes.

use std::{
    any::Any,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use datafusion::{
    arrow::{array::RecordBatch, datatypes::SchemaRef},
    catalog::{Session, TableProvider},
    common::{Result, internal_err, tree_node::TreeNodeRecursion},
    datasource::{MemTable, TableType},
    execution::{SendableRecordBatchStream, TaskContext},
    logical_expr::{Expr, LogicalPlan},
    physical_expr::PhysicalExpr,
    physical_plan::{
        DisplayAs, DisplayFormatType, ExecutionPlan, PlanProperties,
        execution_plan::reset_plan_states, stream::RecordBatchStreamAdapter,
    },
};
use futures::{StreamExt, TryStreamExt};

/// The operator at `node` whose physical plan runs once, by its name in a message: a shared
/// input, whose reset gives the rows of an earlier execution again, a pipe `IF`, whose branch
/// the query planner chooses for the values of one run, or a recursive query of DataFusion,
/// which a reset does not reach. `None` for another node.
pub fn single_use(node: &LogicalPlan) -> Option<&'static str> {
    match node {
        LogicalPlan::RecursiveQuery(_) => Some("recursive query"),
        LogicalPlan::Extension(extension) => match extension.node.name() {
            "Shared" => Some("shared input"),
            "If" => Some("pipe IF"),
            _ => None,
        },
        _ => None,
    }
}

/// Whether the physical plan of the optimized `plan` can run again: it holds no operator that
/// [`single_use`] names.
pub fn reusable(plan: &LogicalPlan) -> Result<bool> {
    let mut reusable = true;
    plan.apply_with_subqueries(|plan| {
        reusable &= single_use(plan).is_none();
        Ok(match reusable {
            true => TreeNodeRecursion::Continue,
            false => TreeNodeRecursion::Stop,
        })
    })?;
    Ok(reusable)
}

/// A physical plan that runs again, which one run uses at a time: a run takes it, resets the
/// state of its operators, and collects it.
pub struct Reusable {
    physical: Arc<dyn ExecutionPlan>,
    busy: AtomicBool,
}

impl Reusable {
    pub fn new(physical: Arc<dyn ExecutionPlan>) -> Arc<Self> {
        Arc::new(Self {
            physical,
            busy: AtomicBool::new(false),
        })
    }

    /// Whether a run uses the plan.
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    /// The plan for a run, or `None` when another run uses it.
    pub fn take(self: &Arc<Self>) -> Option<Reusing> {
        let free = (self.busy)
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        free.then(|| Reusing(self.clone()))
    }
}

/// A run's use of a [`Reusable`] plan, which frees the plan when it drops: after the run, an
/// error, or the stop of the run's task.
pub struct Reusing(Arc<Reusable>);

impl Reusing {
    /// The physical plan, as it was planned.
    pub fn physical(&self) -> &Arc<dyn ExecutionPlan> {
        &self.0.physical
    }

    /// The batches of the plan, with the state of its operators reset.
    pub async fn collect(&self, context: Arc<TaskContext>) -> Result<Vec<RecordBatch>> {
        let plan = reset_plan_states(self.0.physical.clone())?;
        datafusion::physical_plan::collect(plan, context).await
    }
}

impl Drop for Reusing {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

/// A table in memory (`MemTable`) whose scan reads the table's rows when it executes, so a
/// [`Reusable`] plan over it reads the rows that the table's writer gave it before each run. Its
/// scan has the partitions and the order of the table's own scan, and no statistics.
#[derive(Debug)]
pub struct LiveTable {
    table: Arc<dyn TableProvider>,
}

impl LiveTable {
    /// The live table of `table`, when it is a table in memory.
    pub fn of(table: &Arc<dyn TableProvider>) -> Option<Self> {
        let memory = (table.as_ref() as &dyn Any).is::<MemTable>();
        memory.then(|| Self {
            table: table.clone(),
        })
    }
}

#[async_trait]
impl TableProvider for LiveTable {
    fn schema(&self) -> SchemaRef {
        self.table.schema()
    }

    fn table_type(&self) -> TableType {
        self.table.table_type()
    }

    /// The scan reads every row of the table, since the table accepts no filter and the limit of
    /// a scan is a hint that the plan's own limit above it enforces.
    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        _filters: &[Expr],
        _limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let scan = self.table.scan(state, projection, &[], None).await?;
        Ok(Arc::new(LiveExec {
            table: self.table.clone(),
            projection: projection.cloned(),
            properties: scan.properties().clone(),
        }))
    }
}

/// The scan of a [`LiveTable`].
#[derive(Debug)]
struct LiveExec {
    table: Arc<dyn TableProvider>,
    projection: Option<Vec<usize>>,
    properties: Arc<PlanProperties>,
}

impl DisplayAs for LiveExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "LiveExec: projection={:?}", self.projection)
    }
}

impl ExecutionPlan for LiveExec {
    fn name(&self) -> &str {
        "LiveExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        Vec::new()
    }

    fn apply_expressions(
        &self,
        _f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }

    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        match children.is_empty() {
            true => Ok(self),
            false => internal_err!("LiveExec has no inputs"),
        }
    }

    fn execute(
        &self,
        partition: usize,
        _context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        let table = self.table.clone();
        let projection = self.projection.clone();
        let rows = futures::stream::once(async move {
            let Some(memory) = (table.as_ref() as &dyn Any).downcast_ref::<MemTable>() else {
                return internal_err!("a live scan reads a table that is not in memory");
            };
            let Some(batches) = memory.batches.get(partition) else {
                return internal_err!("a table in memory has no partition {partition}");
            };
            let batches = batches.read().await.clone();
            let batches = (batches.into_iter())
                .map(|batch| match &projection {
                    Some(projection) => Ok(batch.project(projection)?),
                    None => Ok(batch),
                })
                .collect::<Vec<Result<RecordBatch>>>();
            Ok(futures::stream::iter(batches))
        })
        .try_flatten()
        .boxed();
        Ok(Box::pin(RecordBatchStreamAdapter::new(self.schema(), rows)))
    }
}

#[cfg(test)]
mod tests {
    use crate::small::SKIPPED_RULES;

    /// A reusable plan is planned in the session of small plans, which skips both phases of
    /// `FilterPushdown`, so no operator of the plan reads a dynamic filter that another operator
    /// fills when it executes, and the reset of the plan leaves no such filter of a run before. A
    /// session that runs either phase needs a check of reusable plans for dynamic filters.
    #[test]
    fn the_session_of_reusable_plans_skips_both_phases_of_filter_pushdown() {
        assert!(SKIPPED_RULES.contains(&"FilterPushdown"));
        assert!(SKIPPED_RULES.contains(&"FilterPushdown(Post)"));
    }
}
