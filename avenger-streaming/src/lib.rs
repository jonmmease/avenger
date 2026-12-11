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
    sync::{Arc, Mutex},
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

pub use fronts::{Fallbacks, Fronts};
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

/// Lifecycle of a [`Planned`]'s reusable physical plan.
enum ReuseState {
    Unbuilt,
    Built(Arc<Reusable>),
    /// Reuse was disabled after a build skip, build failure, or runtime execution fallback.
    Disabled,
}

/// An optimized plan of the fronts, over rows that a caller writes into the tables in memory
/// that it scans before each run. A run over at most a batch of rows runs in the session of
/// small plans and reuses the plan's physical plan, whose scans read the tables when they
/// execute. Another run plans at each run.
pub(crate) struct Planned {
    plan: LogicalPlan,
    reusable: Mutex<ReuseState>,
}

impl Planned {
    pub(crate) fn new(plan: LogicalPlan) -> Self {
        Self {
            plan,
            reusable: Mutex::new(ReuseState::Unbuilt),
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
            let current = {
                let state = self.reusable.lock().unwrap_or_else(|p| p.into_inner());
                match &*state {
                    ReuseState::Unbuilt => None,
                    ReuseState::Built(plan) => Some(Some(plan.clone())),
                    ReuseState::Disabled => Some(None),
                }
            };
            let built = match current {
                Some(existing) => existing,
                None => match reusable_plan(ctx, &self.plan).await {
                    Ok(Ok(plan)) => {
                        let mut state = self.reusable.lock().unwrap_or_else(|p| p.into_inner());
                        match &*state {
                            ReuseState::Unbuilt => {
                                *state = ReuseState::Built(plan.clone());
                                Some(plan)
                            }
                            ReuseState::Built(existing) => Some(existing.clone()),
                            ReuseState::Disabled => None,
                        }
                    }
                    Ok(Err(reason)) => {
                        let batches = execute(ctx, &self.plan).await?;
                        let mut state = self.reusable.lock().unwrap_or_else(|p| p.into_inner());
                        if !matches!(*state, ReuseState::Disabled) {
                            *state = ReuseState::Disabled;
                            sessions.fall_back_message(reason);
                        }
                        return Ok(batches);
                    }
                    Err(error) => {
                        let batches = execute(ctx, &self.plan).await?;
                        let mut state = self.reusable.lock().unwrap_or_else(|p| p.into_inner());
                        if !matches!(*state, ReuseState::Disabled) {
                            *state = ReuseState::Disabled;
                            sessions.fall_back(&error);
                        }
                        return Ok(batches);
                    }
                },
            };
            if let Some(using) = built.as_ref().and_then(Reusable::take) {
                return match using.collect(ctx.task_ctx()).await {
                    Ok(batches) => Ok(batches),
                    Err(error) => {
                        drop(using);
                        let batches = execute(ctx, &self.plan).await?;
                        let mut state = self.reusable.lock().unwrap_or_else(|p| p.into_inner());
                        if !matches!(*state, ReuseState::Disabled) {
                            *state = ReuseState::Disabled;
                            sessions.fall_back(&error);
                        }
                        Ok(batches)
                    }
                };
            }
        }
        execute(ctx, &self.plan).await
    }
}

/// The reusable physical plan of `plan` in `ctx`, the session of small plans, with a live scan
/// of each table in memory, or `Ok(Err(reason))` when the plan is not [`reuse::reusable`] or
/// scans a non-memory table.
async fn reusable_plan(
    ctx: &SessionContext,
    plan: &LogicalPlan,
) -> Result<std::result::Result<Arc<Reusable>, String>> {
    let mut single = None;
    plan.apply_with_subqueries(|node| {
        if let Some(operator) = reuse::single_use(node) {
            single = Some(operator);
            return Ok(TreeNodeRecursion::Stop);
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    if let Some(operator) = single {
        return Ok(Err(format!(
            "reusable front plan holds single-use operator: {operator}"
        )));
    }
    let mut other: Option<String> = None;
    let live = (plan.clone())
        .transform_up_with_subqueries(|plan| {
            let LogicalPlan::TableScan(scan) = plan else {
                return Ok(Transformed::no(plan));
            };
            let live = source_as_provider(&scan.source)
                .ok()
                .and_then(|table| LiveTable::of(&table));
            let Some(live) = live else {
                if other.is_none() {
                    other = Some(scan.table_name.to_string());
                }
                return Ok(Transformed::no(LogicalPlan::TableScan(scan)));
            };
            Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
                source: provider_as_source(Arc::new(live)),
                ..scan
            })))
        })?
        .data;
    if let Some(table) = other {
        return Ok(Err(format!(
            "reusable front plan scans non-memory table `{table}`"
        )));
    }
    let state = ctx.state();
    let physical = (state.query_planner())
        .create_physical_plan(&live, &state)
        .await?;
    Ok(Ok(Reusable::new(physical)))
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

#[cfg(test)]
mod tests {
    use std::{
        fmt,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use async_trait::async_trait;
    use datafusion::{
        arrow::{
            array::{Int64Array, RecordBatch},
            datatypes::{DataType, Field, Schema, SchemaRef},
        },
        catalog::{Session, TableProvider},
        common::{DataFusionError, Result, tree_node::TreeNodeRecursion},
        datasource::{MemTable, TableType, provider_as_source},
        execution::{SendableRecordBatchStream, TaskContext},
        logical_expr::{Expr, LogicalPlanBuilder},
        physical_expr::PhysicalExpr,
        physical_plan::{
            DisplayAs, DisplayFormatType, ExecutionPlan, PlanProperties, memory::MemoryStream,
            stream::RecordBatchStreamAdapter,
        },
        prelude::SessionContext,
    };

    use super::*;
    use crate::small::small_state;

    fn test_sessions() -> Sessions {
        let ctx = SessionContext::new();
        let mut state = ctx.state();
        state.config_mut().options_mut().execution.target_partitions = 1;
        Sessions::new(state)
    }

    #[derive(Debug)]
    struct NonMemoryTable(MemTable);

    #[async_trait]
    impl TableProvider for NonMemoryTable {
        fn schema(&self) -> SchemaRef {
            self.0.schema()
        }
        fn table_type(&self) -> TableType {
            TableType::Base
        }
        async fn scan(
            &self,
            state: &dyn Session,
            projection: Option<&Vec<usize>>,
            filters: &[Expr],
            limit: Option<usize>,
        ) -> Result<Arc<dyn ExecutionPlan>> {
            self.0.scan(state, projection, filters, limit).await
        }
    }

    /// Fails when executed the first time (simulating a reusable-plan runtime failure), then
    /// succeeds when executed via a fresh plan.
    #[derive(Debug)]
    struct FailOnceExec {
        schema: SchemaRef,
        properties: Arc<PlanProperties>,
        calls: Arc<AtomicUsize>,
    }

    impl DisplayAs for FailOnceExec {
        fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("FailOnceExec")
        }
    }

    impl ExecutionPlan for FailOnceExec {
        fn name(&self) -> &str {
            "FailOnceExec"
        }
        fn properties(&self) -> &Arc<PlanProperties> {
            &self.properties
        }
        fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
            vec![]
        }
        fn apply_expressions(
            &self,
            _: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
        ) -> Result<TreeNodeRecursion> {
            Ok(TreeNodeRecursion::Continue)
        }
        fn with_new_children(
            self: Arc<Self>,
            _: Vec<Arc<dyn ExecutionPlan>>,
        ) -> Result<Arc<dyn ExecutionPlan>> {
            Ok(self)
        }
        fn execute(
            &self,
            _partition: usize,
            _context: Arc<TaskContext>,
        ) -> Result<SendableRecordBatchStream> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                let err = futures::stream::once(async {
                    Err(DataFusionError::Execution(
                        "simulated reusable failure".into(),
                    ))
                });
                return Ok(Box::pin(RecordBatchStreamAdapter::new(
                    self.schema.clone(),
                    err,
                )));
            }
            let batch = RecordBatch::try_new(
                self.schema.clone(),
                vec![Arc::new(Int64Array::from(vec![42]))],
            )?;
            Ok(Box::pin(MemoryStream::try_new(
                vec![batch],
                self.schema.clone(),
                None,
            )?))
        }
    }

    #[tokio::test]
    async fn planned_execute_records_non_memory_table_skip_once() {
        let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
        let batch =
            RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![1, 2]))])
                .unwrap();
        let table = NonMemoryTable(MemTable::try_new(schema, vec![vec![batch]]).unwrap());
        let plan = LogicalPlanBuilder::scan("ext", provider_as_source(Arc::new(table)), None)
            .unwrap()
            .build()
            .unwrap();
        let sessions = test_sessions();
        let planned = Planned::new(plan);

        for _ in 0..3 {
            let batches = planned.execute(&sessions, 2).await.unwrap();
            assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 2);
        }
        let fallbacks = sessions.fallbacks();
        assert_eq!(fallbacks.len(), 1, "{fallbacks:?}");
        assert!(fallbacks[0].contains("non-memory table"), "{fallbacks:?}");
    }

    #[tokio::test]
    async fn planned_execute_falls_back_on_reusable_runtime_error() {
        let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
        let batch =
            RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![42]))])
                .unwrap();
        let mem = Arc::new(MemTable::try_new(schema.clone(), vec![vec![batch]]).unwrap());
        let plan = LogicalPlanBuilder::scan("m", provider_as_source(mem), None)
            .unwrap()
            .build()
            .unwrap();
        let sessions = test_sessions();
        let props = sessions
            .of(1)
            .state()
            .create_physical_plan(&plan)
            .await
            .unwrap()
            .properties()
            .clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let failing = Arc::new(FailOnceExec {
            schema,
            properties: props,
            calls: calls.clone(),
        });
        let planned = Planned {
            plan,
            reusable: Mutex::new(ReuseState::Built(Reusable::new(failing))),
        };

        // First call fails in Reusable::collect, falls back to fresh execute, and records once.
        let batches = planned.execute(&sessions, 1).await.unwrap();
        assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Subsequent calls bypass the disabled reusable plan and do not duplicate the fallback.
        let batches = planned.execute(&sessions, 1).await.unwrap();
        assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let fallbacks = sessions.fallbacks();
        assert_eq!(fallbacks.len(), 1, "{fallbacks:?}");
        assert!(
            fallbacks[0].contains("simulated reusable failure"),
            "{fallbacks:?}"
        );
    }

    // Ensure small_state import is exercised when constructing test_sessions.
    #[test]
    fn small_state_helper_available() {
        let ctx = SessionContext::new();
        let _ = small_state(&ctx.state());
    }
}
