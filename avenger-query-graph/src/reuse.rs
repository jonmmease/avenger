//! Reused plans: a node's physical plan in the session of small plans, which each run executes
//! again with its values and its inputs.
//!
//! A reused plan reads each value of a run from a cell, through a call of a function that
//! returns the cell's value, each cut's result from a slot that the run fills, and each table in
//! memory when it executes, so planning it once serves every run of its key.

use std::{
    any::Any,
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use datafusion::{
    arrow::{
        array::RecordBatch,
        compute::SortOptions,
        datatypes::{DataType, Field, FieldRef, SchemaRef},
    },
    catalog::{Session, TableProvider},
    common::{
        internal_err,
        metadata::ScalarAndMetadata,
        project_schema,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        DataFusionError, Result, ScalarValue,
    },
    datasource::{provider_as_source, source_as_provider, MemTable, TableType},
    execution::{SendableRecordBatchStream, SessionState, TaskContext},
    logical_expr::{
        expr::{Placeholder, ScalarFunction},
        expr_rewriter::NamePreserver,
        ColumnarValue, Expr, Limit, LogicalPlan, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF,
        ScalarUDFImpl,
        Signature, TableScan, Volatility,
    },
    physical_expr::{
        expressions::Column as PhysicalColumn, EquivalenceProperties, PhysicalExpr,
        PhysicalSortExpr,
    },
    physical_plan::{
        execution_plan::{reset_plan_states, Boundedness, EmissionType},
        memory::MemoryStream,
        stream::RecordBatchStreamAdapter,
        DisplayAs, DisplayFormatType, ExecutionPlan, Partitioning, PlanProperties,
    },
};
use futures::{StreamExt, TryStreamExt};

use crate::{
    cut::{CutSource, Kept},
    prepared::{literal_limits, Prepared, ENTRIES},
    run::fresh,
    store::lock,
};

/// The value of a placeholder in a reused plan, which each run writes before it executes the
/// plan.
type Cell = Arc<Mutex<ScalarValue>>;

/// The result of a cut in a reused plan, which a run sets while it executes the plan.
type Slot = Arc<Mutex<Option<Arc<Kept>>>>;

/// Whether the result of a cut is in the order of its rows, and in which order.
type Order = (bool, Vec<(usize, SortOptions)>);

/// What a reused plan depends on beside its prepared plan: the values of its limits and
/// offsets, and the order of each result of a cut.
#[derive(Clone, PartialEq)]
struct ReuseKey {
    limits: Vec<ScalarValue>,
    inputs: Vec<Option<Order>>,
}

/// A physical plan that a node reuses, with its cells by the ids of their placeholders and its
/// slots by the positions of the node's inputs.
struct Reused {
    key: ReuseKey,
    physical: Arc<dyn ExecutionPlan>,
    cells: Vec<(String, Cell)>,
    slots: Vec<Slot>,
    /// Whether a run executes the plan.
    busy: bool,
}

/// Whether a node can reuse the physical plan of `plan`, its prepared plan. It plans at each run
/// a plan that holds a shared input, whose reset gives the rows of an earlier execution again, a
/// pipe `IF`, whose branch the query planner chooses for the values of one run, or a recursive
/// query of DataFusion, which a reset does not reach.
pub(crate) fn reusable(plan: &LogicalPlan) -> Result<bool> {
    let mut reusable = true;
    plan.apply_with_subqueries(|plan| {
        reusable &= match plan {
            LogicalPlan::RecursiveQuery(_) => false,
            LogicalPlan::Extension(extension) => {
                !matches!(extension.node.name(), "Shared" | "If")
            }
            _ => true,
        };
        Ok(match reusable {
            true => TreeNodeRecursion::Continue,
            false => TreeNodeRecursion::Stop,
        })
    })?;
    Ok(reusable)
}

/// The physical plans that a node reuses for one of its prepared plans, the latest used last.
#[derive(Default)]
pub(crate) struct Reuses {
    plans: Mutex<Vec<Reused>>,
}

impl Reuses {
    /// The free plan of `key`, for a run to execute, which becomes the latest used.
    fn take(self: &Arc<Self>, key: &ReuseKey) -> Found {
        let mut plans = lock(&self.plans);
        let Some(position) = plans.iter().position(|reused| reused.key == *key) else {
            return Found::Missing;
        };
        if plans[position].busy {
            return Found::Busy;
        }
        let mut reused = plans.remove(position);
        reused.busy = true;
        let usage = self.usage(&reused);
        plans.push(reused);
        Found::Free(usage)
    }

    /// Keep `reused`, which a run executes, in place of the free plan of the oldest use when the
    /// node keeps [`ENTRIES`] of them. The run executes a plan that it does not keep, when an
    /// overlapping run kept a plan of the same key first or every kept plan is in use.
    fn keep(self: &Arc<Self>, reused: Reused) -> Usage {
        let usage = self.usage(&reused);
        let mut plans = lock(&self.plans);
        if plans.iter().any(|kept| kept.key == reused.key) {
            return usage;
        }
        if plans.len() == ENTRIES {
            let Some(oldest) = plans.iter().position(|plan| !plan.busy) else {
                return usage;
            };
            plans.remove(oldest);
        }
        plans.push(reused);
        usage
    }

    fn usage(self: &Arc<Self>, reused: &Reused) -> Usage {
        Usage {
            reuses: self.clone(),
            physical: reused.physical.clone(),
            cells: reused.cells.clone(),
            slots: reused.slots.clone(),
        }
    }
}

enum Found {
    Free(Usage),
    /// The plan of the key is in a run's use.
    Busy,
    Missing,
}

/// A run's use of a reused plan. When it drops, after the execution, an error, or the stop of
/// the run's task, it empties the plan's slots and frees the plan for the next run.
struct Usage {
    reuses: Arc<Reuses>,
    physical: Arc<dyn ExecutionPlan>,
    cells: Vec<(String, Cell)>,
    slots: Vec<Slot>,
}

impl Usage {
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
        let plan = reset_plan_states(self.physical.clone())?;
        datafusion::physical_plan::collect(plan, state.task_ctx()).await
    }
}

impl Drop for Usage {
    fn drop(&mut self) {
        for slot in &self.slots {
            lock(slot).take();
        }
        let mut plans = lock(&self.reuses.plans);
        let reused =
            (plans.iter_mut()).find(|reused| Arc::ptr_eq(&reused.physical, &self.physical));
        if let Some(reused) = reused {
            reused.busy = false;
        }
    }
}

/// The batches of `prepared`, the plan of a node that computes in the small session `state`,
/// for the cuts' `results`, and the physical plan that gave them. The node reuses the physical
/// plan of the key of the run, and builds and keeps it when it has none. It plans at each run
/// when its prepared plan is refused, when it fell back, or when another run executes the plan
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
) -> Result<(Arc<dyn ExecutionPlan>, Vec<RecordBatch>)> {
    let entry = &prepared.entry;
    let reuses = &entry.reuses;
    if !entry.reusable || lock(&prepared.reuse_fell_back).is_some() {
        return fresh(prepared.bind()?, results, state).await;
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
    let key = ReuseKey { limits, inputs };
    let usage = match reuses.take(&key) {
        Found::Free(usage) => usage,
        Found::Busy => return fresh(prepared.bind()?, results, state).await,
        Found::Missing => match build(&prepared, results, state, key).await {
            Ok(reused) => reuses.keep(reused),
            Err(error) => {
                let computed = fresh(prepared.bind()?, results, state).await?;
                fall_back(&prepared, &error);
                return Ok(computed);
            }
        },
    };
    match usage.execute(&prepared.values, results, state).await {
        Ok(batches) => Ok((usage.physical.clone(), batches)),
        Err(error) => {
            drop(usage);
            let computed = fresh(prepared.bind()?, results, state).await?;
            fall_back(&prepared, &error);
            Ok(computed)
        }
    }
}

/// Stop reusing the node's physical plans, for `error`, and free those of each of its prepared
/// plans.
fn fall_back(prepared: &Prepared, error: &DataFusionError) {
    lock(&prepared.reuse_fell_back).get_or_insert_with(|| error.to_string());
    lock(&prepared.entry.reuses.plans).clear();
    for entry in lock(&prepared.entries).iter() {
        lock(&entry.reuses.plans).clear();
    }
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
) -> Result<Reused> {
    let values = &prepared.values;
    let slots: Vec<Slot> = results.iter().map(|_| Slot::default()).collect();
    let mut cells: Vec<(String, Cell)> = Vec::new();
    let plan = (prepared.entry.plan.clone())
        .transform_up_with_subqueries(|plan| {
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
                    // The field of the value, as a literal of the value has it.
                    let field = Field::new(&id, value.value.data_type(), true);
                    let field = match &value.metadata {
                        Some(metadata) => metadata.add_to_field(field),
                        None => field,
                    };
                    let function = ScalarUDF::new_from_impl(CellFunction {
                        name: id,
                        field: Arc::new(field),
                        cell,
                        signature: Signature::nullary(Volatility::Stable),
                    });
                    Ok(Transformed::yes(Expr::ScalarFunction(
                        ScalarFunction::new_udf(Arc::new(function), vec![]),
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
                        None => match source_as_provider(&scan.source) {
                            Ok(table) if (table.as_ref() as &dyn Any).is::<MemTable>() => {
                                Arc::new(LiveTable { table })
                            }
                            _ => return Ok(Transformed::no(LogicalPlan::TableScan(scan))),
                        },
                    };
                Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
                    source: provider_as_source(source),
                    ..scan
                })))
            })
        })?
        .data;
    let physical = state
        .query_planner()
        .create_physical_plan(&plan, state)
        .await?;
    Ok(Reused {
        key,
        physical,
        cells,
        slots,
        busy: true,
    })
}

/// A function without arguments that returns the value of its cell, with the field and the
/// metadata of the value of the run that built the plan. Its volatility is stable,
/// so the optimizer, which folds only immutable functions, keeps its calls, and no simplifier
/// runs on the physical plan, so each execution of the plan reads the cell again.
#[derive(Debug)]
struct CellFunction {
    name: String,
    field: FieldRef,
    cell: Cell,
    signature: Signature,
}

impl PartialEq for CellFunction {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && Arc::ptr_eq(&self.cell, &other.cell)
    }
}

impl Eq for CellFunction {}

impl std::hash::Hash for CellFunction {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl ScalarUDFImpl for CellFunction {
    fn name(&self) -> &str {
        &self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(self.field.data_type().clone())
    }

    fn return_field_from_args(&self, _: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(self.field.clone())
    }

    fn invoke_with_args(&self, _: ScalarFunctionArgs) -> Result<ColumnarValue> {
        Ok(ColumnarValue::Scalar(lock(&self.cell).clone()))
    }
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

/// A table in memory in a reused plan, whose scan reads the table's rows when it executes,
/// since the table's writer replaces them between runs. Its scan has the partitions and the
/// order of the table's own scan, and no statistics.
#[derive(Debug)]
struct LiveTable {
    table: Arc<dyn TableProvider>,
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
    use avenger_streaming::small::SKIPPED_RULES;

    /// A reused plan is planned in the session of small plans, which skips both phases of
    /// `FilterPushdown`, so no operator of a reused plan reads a dynamic filter that another
    /// operator fills when it executes, and the reset of the plan leaves no such filter of a run
    /// before. A session that runs either phase needs a check of reused plans for dynamic filters.
    #[test]
    fn the_session_of_reused_plans_skips_both_phases_of_filter_pushdown() {
        assert!(SKIPPED_RULES.contains(&"FilterPushdown"));
        assert!(SKIPPED_RULES.contains(&"FilterPushdown(Post)"));
    }
}
