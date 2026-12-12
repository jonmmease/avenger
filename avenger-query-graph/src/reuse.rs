//! Reused plans: a node's physical plan in the small or reusable session, which each run
//! executes again with its values and its inputs.
//!
//! A reused plan reads each value of a run from a cell, through a call of a function that
//! returns the cell's value, each cut's result from a slot that the run fills, and each table in
//! memory when it executes, so planning it once serves every run of its key.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
};

use crate::replay::Seed;
use async_trait::async_trait;
use avenger_chart_datafusion::random::Random;
use avenger_streaming::reuse::{
    has_dynamic_filter, Cell, CellFunction, LiveTable, Reusable, Reusing,
};
use datafusion::common::config::ConfigOptions;
use datafusion::{
    arrow::{array::RecordBatch, compute::SortOptions, datatypes::SchemaRef},
    catalog::{Session, TableProvider},
    common::{
        internal_err,
        metadata::ScalarAndMetadata,
        project_schema,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        DataFusionError, Result, ScalarValue,
    },
    datasource::{provider_as_source, source_as_provider, TableType},
    execution::{SendableRecordBatchStream, SessionState, TaskContext},
    logical_expr::{
        expr::Placeholder, expr_rewriter::NamePreserver, Expr, Limit, LogicalPlan, TableScan,
    },
    physical_expr::{
        expressions::Column as PhysicalColumn, EquivalenceProperties, PhysicalExpr,
        PhysicalSortExpr,
    },
    physical_plan::{
        execution_plan::{Boundedness, EmissionType},
        memory::MemoryStream,
        DisplayAs, DisplayFormatType, ExecutionPlan, Partitioning, PlanProperties,
    },
};

use crate::{
    cut::{CutSource, Kept},
    prepared::{literal_limits, Prepared, ENTRIES},
    run::fresh,
    store::lock,
};

/// The result of a cut in a reused plan, which a run sets while it executes the plan.
type Slot = Arc<Mutex<Option<Arc<Kept>>>>;

/// Whether the result of a cut is in the order of its rows, and in which order.
type Order = (bool, Vec<(usize, SortOptions)>);

/// What a reused plan depends on beside its prepared plan: whether it runs in the 1-partition
/// small session or the multi-partition reusable session, the values of its limits and offsets,
/// and the order of each result of a cut.
#[derive(Clone, PartialEq)]
struct ReuseKey {
    small: bool,
    limits: Vec<ScalarValue>,
    inputs: Vec<Option<Order>>,
}

/// A physical plan that a node reuses, with its cells by the ids of their placeholders and its
/// slots by the positions of the node's inputs.
struct Reused {
    random: Option<Arc<ConfigOptions>>,
    key: ReuseKey,
    plan: Arc<Reusable>,
    cells: Vec<(String, Cell)>,
    slots: Vec<Slot>,
}

/// The physical plans that a node reuses for one of its prepared plans, the latest used last.
#[derive(Default)]
pub(crate) struct Reuses {
    plans: Mutex<Vec<Reused>>,
}

impl Reuses {
    /// The free plan of `key`, for a run to execute, which becomes the latest used.
    fn take(&self, key: &ReuseKey) -> Found {
        let mut plans = lock(&self.plans);
        let Some(position) = plans.iter().position(|reused| reused.key == *key) else {
            return Found::Missing;
        };
        let Some(using) = plans[position].plan.take() else {
            return Found::Busy;
        };
        let reused = plans.remove(position);
        let usage = Usage::of(&reused, using);
        plans.push(reused);
        Found::Free(usage)
    }

    /// Keep `reused`, a plan that no run uses, for a run to execute, in place of the free plan of
    /// the oldest use when the node keeps [`ENTRIES`] of them. The run executes a plan that it
    /// does not keep, when an overlapping run kept a plan of the same key first or every kept plan
    /// is in use.
    fn keep(&self, reused: Reused) -> Usage {
        let using = reused.plan.take().expect("a new plan that no run uses");
        let usage = Usage::of(&reused, using);
        let mut plans = lock(&self.plans);
        if plans.iter().any(|kept| kept.key == reused.key) {
            return usage;
        }
        if plans.len() == ENTRIES {
            let Some(oldest) = plans.iter().position(|reused| !reused.plan.busy()) else {
                return usage;
            };
            plans.remove(oldest);
        }
        plans.push(reused);
        usage
    }
}

enum Found {
    Free(Usage),
    /// The plan of the key is in a run's use.
    Busy,
    Missing,
}

/// A run's use of a reused plan. When it drops, after the execution, an error, or the stop of
/// the run's task, it empties the plan's slots, and then frees the plan for the next run.
struct Usage {
    random: Option<Arc<ConfigOptions>>,
    cells: Vec<(String, Cell)>,
    slots: Vec<Slot>,
    using: Reusing,
}

impl Usage {
    fn of(reused: &Reused, using: Reusing) -> Self {
        Self {
            random: reused.random.clone(),
            cells: reused.cells.clone(),
            slots: reused.slots.clone(),
            using,
        }
    }

    /// The batches of the plan for `values` and the cuts' `results`.
    async fn execute(
        &self,
        values: &HashMap<String, ScalarAndMetadata>,
        results: &[Option<Arc<Kept>>],
        state: &SessionState,
    ) -> Result<Vec<RecordBatch>> {
        for (id, cell) in &self.cells {
            let Some(value) = values.get(id) else {
                return internal_err!("a run has no value for {id}");
            };
            *lock(cell) = value.value.clone();
        }
        for (slot, result) in self.slots.iter().zip(results) {
            *lock(slot) = result.clone();
        }
        self.using.collect(state.task_ctx()).await
    }
}

impl Drop for Usage {
    fn drop(&mut self) {
        for slot in &self.slots {
            lock(slot).take();
        }
    }
}

/// The batches of `prepared`, the plan of a node that computes in the small session `state`,
/// for the cuts' `results`, and the physical plan that gave them. The node reuses the physical
/// plan of the key of the run, and builds and keeps it when it has none. It plans at each run
/// when its prepared plan is not reusable, when it fell back, or when another run executes the plan
/// of the key.
///
/// A plan that fails to build or to execute where the plan that the run binds does not makes
/// the node fall back: it plans at each run from then on, and the graph reports the error in its
/// fallbacks. An error of the bound plan too is the error of the run, and the node goes on
/// reusing its plans.
pub(crate) async fn reused(
    prepared: Prepared,
    results: &[Option<Arc<Kept>>],
    state: &SessionState,
    small: bool,
    seed: Option<Seed>,
) -> Result<(Arc<dyn ExecutionPlan>, Vec<RecordBatch>)> {
    let entry = &prepared.entry;
    let reuses = &entry.reuses;
    if !entry.reusable || lock(&entry.reuse_fell_back).is_some() {
        return fresh(prepared.bind()?, results, state, seed).await;
    }
    let limits = (entry.limits.iter())
        .map(|id| match prepared.values.get(id) {
            Some(value) => Ok(value.value.clone()),
            None => internal_err!("a run has no value for {id}"),
        })
        .collect::<Result<_>>()?;
    let inputs = (results.iter())
        .map(|kept| (kept.as_ref()).map(|kept| (kept.ordered, kept.ordering.clone())))
        .collect();
    let key = ReuseKey {
        small,
        limits,
        inputs,
    };
    let usage = match reuses.take(&key) {
        Found::Free(usage) => usage,
        Found::Busy => return fresh(prepared.bind()?, results, state, seed).await,
        Found::Missing => match build(&prepared, results, state, key, seed).await {
            Ok(reused) => reuses.keep(reused),
            Err(error) => {
                let computed = fresh(prepared.bind()?, results, state, seed).await?;
                fall_back(&prepared, &error);
                return Ok(computed);
            }
        },
    };
    // The plan is exclusively checked out here, including its captured random stream.
    if let (Some(options), Some(seed)) = (&usage.random, seed) {
        options
            .extensions
            .get::<Random>()
            .expect("seeded plan")
            .reset(seed);
    }
    match usage.execute(&prepared.values, results, state).await {
        Ok(batches) => Ok((usage.using.physical().clone(), batches)),
        Err(error) => {
            drop(usage);
            let computed = fresh(prepared.bind()?, results, state, seed).await?;
            fall_back(&prepared, &error);
            Ok(computed)
        }
    }
}

/// Stop reusing this prepared entry's physical plans, for `error`, and free its cached plans.
/// Other prepared entries of the same node continue reusing their plans.
fn fall_back(prepared: &Prepared, error: &DataFusionError) {
    let mut slot = lock(&prepared.entry.reuse_fell_back);
    if slot.is_none() {
        let message = error.to_string();
        *slot = Some(message.clone());
        lock(&prepared.reuse_fallbacks).push(message);
    }
    lock(&prepared.entry.reuses.plans).clear();
}

/// The physical plan of `prepared` in the small session `state`, with a cell for each
/// placeholder, the values of its limits and offsets as literals, a slot for each cut, and a
/// scan of each table in memory that reads its rows when it executes. `results` are the results
/// of the cuts of the run that builds it, which give the order of each slot.
async fn build(
    prepared: &Prepared,
    results: &[Option<Arc<Kept>>],
    state: &SessionState,
    key: ReuseKey,
    seed: Option<Seed>,
) -> Result<Reused> {
    let values = &prepared.values;
    let slots: Vec<Slot> = results.iter().map(|_| Slot::default()).collect();
    let mut cells: Vec<(String, Cell)> = Vec::new();
    let plan = (prepared.entry.plan.clone())
        .transform_up_with_subqueries(|plan| {
            if let LogicalPlan::Extension(ref extension) = plan {
                if let Some(recursive) = extension
                    .node
                    .as_any()
                    .downcast_ref::<avenger_datafusion_recursive::RecursiveNode>(
                ) {
                    if let Some(depth) = &recursive.depth {
                        let literal = |expr: &Expr| -> Result<Expr> {
                            let expr = expr.clone().transform_up(|expr| match expr {
                                Expr::Placeholder(Placeholder { id, .. }) => {
                                    match values.get(&id) {
                                        Some(value) => {
                                            let (value, metadata) = value.clone().into_inner();
                                            Ok(Transformed::yes(Expr::Literal(value, metadata)))
                                        }
                                        None => internal_err!("a run has no value for {id}"),
                                    }
                                }
                                expr => Ok(Transformed::no(expr)),
                            })?;
                            Ok(expr.data)
                        };
                        let mut updated = recursive.clone();
                        updated.depth = Some(avenger_datafusion_recursive::Depth {
                            column: depth.column.clone(),
                            lower: literal(&depth.lower)?,
                            upper: depth.upper.as_ref().map(literal).transpose()?,
                        });
                        return Ok(Transformed::yes(LogicalPlan::Extension(
                            datafusion::logical_expr::Extension {
                                node: Arc::new(updated),
                            },
                        )));
                    }
                }
            }
            if let LogicalPlan::Limit(limit) = plan {
                let literal = |expr: Option<Box<Expr>>| {
                    expr.map(|expr| {
                        let expr = expr.transform_up(|expr| match expr {
                            Expr::Placeholder(Placeholder { id, .. }) => match values.get(&id) {
                                Some(value) => {
                                    let (value, metadata) = value.clone().into_inner();
                                    Ok(Transformed::yes(Expr::Literal(value, metadata)))
                                }
                                None => internal_err!("a run has no value for {id}"),
                            },
                            expr => Ok(Transformed::no(expr)),
                        })?;
                        Ok::<_, DataFusionError>(Box::new(expr.data))
                    })
                    .transpose()
                };
                let limit = LogicalPlan::Limit(Limit {
                    skip: literal(limit.skip)?,
                    fetch: literal(limit.fetch)?,
                    input: limit.input,
                });
                return Ok(Transformed::yes(literal_limits(limit)?));
            }
            let names = NamePreserver::new(&plan);
            let plan = plan.map_expressions(|expr| {
                let name = names.save(&expr);
                let called = expr.transform_up(|expr| {
                    let Expr::Placeholder(Placeholder { id, .. }) = expr else {
                        return Ok(Transformed::no(expr));
                    };
                    let Some(value) = values.get(&id) else {
                        return internal_err!("a run has no value for {id}");
                    };
                    let cell = match cells.iter().find(|(known, _)| *known == id) {
                        Some((_, cell)) => cell.clone(),
                        None => {
                            let cell = Arc::new(Mutex::new(value.value.clone()));
                            cells.push((id.clone(), cell.clone()));
                            cell
                        }
                    };
                    Ok(Transformed::yes(CellFunction::expr(
                        id,
                        &value.value,
                        value.metadata.as_ref(),
                        cell,
                    )))
                })?;
                Ok(called.update_data(|expr| name.restore(expr)))
            })?;
            plan.transform_data(|plan| {
                let LogicalPlan::TableScan(scan) = plan else {
                    return Ok(Transformed::no(plan));
                };
                let source: Arc<dyn TableProvider> =
                    match scan.source.as_ref().downcast_ref::<CutSource>() {
                        Some(cut) => {
                            let Some(first) = results[cut.input].clone() else {
                                return internal_err!("a cut's scan has no result");
                            };
                            Arc::new(SlotTable {
                                schema: cut.schema.clone(),
                                slot: slots[cut.input].clone(),
                                ordered: first.ordered,
                                ordering: first.ordering.clone(),
                            })
                        }
                        None => {
                            let live = source_as_provider(&scan.source)
                                .ok()
                                .and_then(|table| LiveTable::of(&table));
                            let Some(live) = live else {
                                return Ok(Transformed::no(LogicalPlan::TableScan(scan)));
                            };
                            Arc::new(live)
                        }
                    };
                Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
                    source: provider_as_source(source),
                    ..scan
                })))
            })
        })?
        .data;
    let seeded = seed.map(|seed| crate::replay::seeded(state, seed));
    let state = seeded.as_ref().unwrap_or(state);
    let physical = state
        .query_planner()
        .create_physical_plan(&plan, state)
        .await?;
    if has_dynamic_filter(&physical) {
        return internal_err!("reusable physical plan holds a dynamic filter");
    }
    Ok(Reused {
        random: seeded.map(|state| state.config_options().clone()),
        key,
        plan: Reusable::new(physical),
        cells,
        slots,
    })
}

/// The table of a cut in a reused plan, whose scan reads the result in its slot when it
/// executes. Its scan has one partition, the order of the result of the run that built the
/// plan, and no statistics, since the rows change from one run to the next.
#[derive(Debug)]
struct SlotTable {
    schema: SchemaRef,
    slot: Slot,
    ordered: bool,
    ordering: Vec<(usize, SortOptions)>,
}

#[async_trait]
impl TableProvider for SlotTable {
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn table_type(&self) -> TableType {
        TableType::Temporary
    }

    async fn scan(
        &self,
        _state: &dyn Session,
        projection: Option<&Vec<usize>>,
        _filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let projection: Vec<usize> = match projection {
            Some(projection) => projection.clone(),
            None => (0..self.schema.fields().len()).collect(),
        };
        let projected = project_schema(&self.schema, Some(&projection))?;
        let ordering: Vec<PhysicalSortExpr> = match self.ordered {
            true => (self.ordering.iter())
                .map_while(|(column, options)| {
                    let position = projection.iter().position(|kept| kept == column)?;
                    let field = projected.field(position);
                    Some(PhysicalSortExpr::new(
                        Arc::new(PhysicalColumn::new(field.name(), position)),
                        *options,
                    ))
                })
                .collect(),
            false => Vec::new(),
        };
        let mut equivalences = EquivalenceProperties::new(projected.clone());
        equivalences.add_ordering(ordering);
        let properties = PlanProperties::new(
            equivalences,
            Partitioning::UnknownPartitioning(1),
            EmissionType::Incremental,
            Boundedness::Bounded,
        );
        Ok(Arc::new(SlotExec {
            slot: self.slot.clone(),
            projection,
            projected,
            limit,
            properties: Arc::new(properties),
        }))
    }
}

/// The scan of a [`SlotTable`].
#[derive(Debug)]
struct SlotExec {
    slot: Slot,
    projection: Vec<usize>,
    projected: SchemaRef,
    limit: Option<usize>,
    properties: Arc<PlanProperties>,
}

impl DisplayAs for SlotExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "SlotExec: projection={:?}", self.projection)?;
        match self.limit {
            Some(limit) => write!(f, ", limit={limit}"),
            None => Ok(()),
        }
    }
}

impl ExecutionPlan for SlotExec {
    fn name(&self) -> &str {
        "SlotExec"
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
            false => internal_err!("SlotExec has no inputs"),
        }
    }

    fn execute(
        &self,
        partition: usize,
        _context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        if partition != 0 {
            return internal_err!(
                "SlotExec has one partition, and it has no partition {partition}"
            );
        }
        let Some(kept) = lock(&self.slot).clone() else {
            return internal_err!("a reused plan's slot has no result");
        };
        let mut batches = kept.project(&self.projection, self.projected.clone())?;
        if let Some(mut left) = self.limit {
            batches.retain_mut(|batch| {
                let rows = batch.num_rows().min(left);
                *batch = batch.slice(0, rows);
                left -= rows;
                rows > 0
            });
        }
        Ok(Box::pin(MemoryStream::try_new(
            batches,
            self.projected.clone(),
            None,
        )?))
    }
}
