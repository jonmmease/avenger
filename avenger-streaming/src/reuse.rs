//! Physical plans that run again: a plan that a caller runs with new rows or new scalar
//! parameters plans once, and each run resets the state of its operators and executes it again.
//!
//! A [`Reusable`] plan reads its rows when it executes, so its leaves must not hold the rows of
//! the time of planning: a scan of a table in memory is a [`LiveTable`], a single-input batch
//! feed is a [`BatchSlotTable`], and a scalar parameter is read through [`CellFunction`]. Both
//! [`crate::small::small_state`] and [`crate::small::reusable_state`] skip both phases of
//! `FilterPushdown`, and [`has_dynamic_filter`] verifies before caching that no operator holds a
//! dynamic filter populated by an earlier run.

use std::{
    any::Any,
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use datafusion::{
    arrow::{
        array::RecordBatch,
        datatypes::{DataType, Field, FieldRef, SchemaRef},
    },
    catalog::{Session, TableProvider},
    common::{
        Result, ScalarValue, internal_err,
        metadata::FieldMetadata,
        project_schema,
        tree_node::{TreeNode, TreeNodeRecursion},
    },
    datasource::{MemTable, TableType},
    execution::{SendableRecordBatchStream, TaskContext},
    logical_expr::{
        ColumnarValue, Expr, LogicalPlan, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF,
        ScalarUDFImpl, Signature, Volatility, expr::ScalarFunction,
    },
    physical_expr::{EquivalenceProperties, PhysicalExpr, expressions::DynamicFilterPhysicalExpr},
    physical_plan::{
        DisplayAs, DisplayFormatType, ExecutionPlan, Partitioning, PlanProperties,
        execution_plan::{Boundedness, EmissionType, reset_plan_states},
        memory::MemoryStream,
        stream::RecordBatchStreamAdapter,
    },
};
use futures::{StreamExt, TryStreamExt};

/// Whether any consumer operator in `plan` holds a pushed `DynamicFilterPhysicalExpr`, which
/// could retain stale filter bounds from a prior run after `reset_plan_states`.
///
/// DataFusion's producer operators (`SortExec`, `HashJoinExec`, `AggregateExec`) construct an
/// internal `DynamicFilterPhysicalExpr` and report it via
/// [`ExecutionPlan::dynamic_expressions_produced`]. Without `FilterPushdown`, no consumer operator
/// ever reads that expression and `reset_state()` resets the producer cleanly. A dynamic filter is
/// unsafe across reuse only when an operator holds a `DynamicFilterPhysicalExpr` that it does not
/// itself produce (i.e. a pushed consumer such as `FilterExec` or `DataSourceExec`).
pub fn has_dynamic_filter(plan: &Arc<dyn ExecutionPlan>) -> bool {
    let mut consumed = false;
    let _ = TreeNode::apply(plan, |node| {
        let produced: Vec<usize> = node
            .dynamic_expressions_produced()
            .into_iter()
            .filter_map(|e| {
                (e.as_ref() as &dyn Any)
                    .downcast_ref::<DynamicFilterPhysicalExpr>()
                    .map(|df| df as *const DynamicFilterPhysicalExpr as usize)
            })
            .collect();
        let _ = node.apply_expressions(&mut |expr| {
            let _ = TreeNode::apply(expr, |e| {
                if let Some(df) =
                    (e.as_ref() as &dyn Any).downcast_ref::<DynamicFilterPhysicalExpr>()
                {
                    let ptr = df as *const DynamicFilterPhysicalExpr as usize;
                    if !produced.contains(&ptr) {
                        consumed = true;
                        return Ok(TreeNodeRecursion::Stop);
                    }
                }
                Ok(TreeNodeRecursion::Continue)
            });
            Ok(match consumed {
                true => TreeNodeRecursion::Stop,
                false => TreeNodeRecursion::Continue,
            })
        });
        Ok(match consumed {
            true => TreeNodeRecursion::Stop,
            false => TreeNodeRecursion::Continue,
        })
    });
    consumed
}

/// The value of a placeholder in a reused plan, which each run writes before it executes the
/// plan.
pub type Cell = Arc<Mutex<ScalarValue>>;

/// A function without arguments that returns the value of its [`Cell`], with the field and the
/// metadata of the value of the run that built the plan. Its volatility is stable, so the
/// optimizer, which folds only immutable functions, keeps its calls, and no simplifier runs on
/// the physical plan, so each execution of the plan reads the cell again.
#[derive(Debug)]
pub struct CellFunction {
    name: String,
    field: FieldRef,
    cell: Cell,
    signature: Signature,
}

impl CellFunction {
    /// Builds a `ScalarFunction` expression that reads `cell` with the type and optional
    /// metadata of `value`.
    pub fn expr(
        name: String,
        value: &ScalarValue,
        metadata: Option<&FieldMetadata>,
        cell: Cell,
    ) -> Expr {
        let field = Field::new(&name, value.data_type(), true);
        let field = match metadata {
            Some(metadata) => metadata.add_to_field(field),
            None => field,
        };
        let function = ScalarUDF::new_from_impl(Self {
            name,
            field: Arc::new(field),
            cell,
            signature: Signature::nullary(Volatility::Stable),
        });
        Expr::ScalarFunction(ScalarFunction::new_udf(Arc::new(function), vec![]))
    }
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
        let value = self
            .cell
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        Ok(ColumnarValue::Scalar(value))
    }
}

/// The input batches of a [`BatchSlotTable`], which a caller sets while executing a reusable
/// plan and clears when done.
pub type BatchSlot = Arc<Mutex<Vec<RecordBatch>>>;

/// A single-partition table whose scan reads the batches currently in its [`BatchSlot`].
/// Used by parameterized streaming templates so a cached physical plan can execute against any
/// frame batch without binding to a per-run `MemTable`.
#[derive(Debug)]
pub struct BatchSlotTable {
    schema: SchemaRef,
    slot: BatchSlot,
}

impl BatchSlotTable {
    pub fn new(schema: SchemaRef, slot: BatchSlot) -> Self {
        Self { schema, slot }
    }

    /// The row count of the current binding, for choosing a physical plan.
    pub fn row_count(&self) -> usize {
        self.slot
            .lock()
            .unwrap()
            .iter()
            .map(RecordBatch::num_rows)
            .sum()
    }

    pub fn schema_ref(&self) -> &SchemaRef {
        &self.schema
    }
}

#[async_trait]
impl TableProvider for BatchSlotTable {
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
        let projected = project_schema(&self.schema, projection)?;
        let properties = PlanProperties::new(
            EquivalenceProperties::new(projected.clone()),
            Partitioning::UnknownPartitioning(1),
            EmissionType::Incremental,
            Boundedness::Bounded,
        );
        Ok(Arc::new(BatchSlotExec {
            slot: self.slot.clone(),
            projection: projection.cloned(),
            projected,
            limit,
            properties: Arc::new(properties),
        }))
    }
}

#[derive(Debug)]
struct BatchSlotExec {
    slot: BatchSlot,
    projection: Option<Vec<usize>>,
    projected: SchemaRef,
    limit: Option<usize>,
    properties: Arc<PlanProperties>,
}

impl DisplayAs for BatchSlotExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "BatchSlotExec: projection={:?}", self.projection)?;
        if let Some(limit) = self.limit {
            write!(f, ", limit={limit}")?;
        }
        Ok(())
    }
}

impl ExecutionPlan for BatchSlotExec {
    fn name(&self) -> &str {
        "BatchSlotExec"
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
            false => internal_err!("BatchSlotExec has no inputs"),
        }
    }

    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        if partition != 0 {
            return internal_err!(
                "BatchSlotExec has one partition, and it has no partition {partition}"
            );
        }
        let raw = self
            .slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let mut batches = Vec::with_capacity(raw.len());
        let mut left = self.limit;
        for batch in raw {
            let batch = match &self.projection {
                Some(projection) => batch.project(projection)?,
                None => batch,
            };
            if let Some(rem) = left.as_mut() {
                if *rem == 0 {
                    break;
                }
                let take = batch.num_rows().min(*rem);
                *rem -= take;
                if take > 0 {
                    batches.push(batch.slice(0, take));
                }
            } else {
                batches.push(batch);
            }
        }
        Ok(Box::pin(MemoryStream::try_new(
            sliced(batches, context.session_config().batch_size()),
            self.projected.clone(),
            None,
        )?))
    }
}

/// `batches` with each batch of more than `size` rows as slices of at most `size` rows, in the
/// order of the rows. A repartition gives whole batches to its partitions, so a scan of rows in
/// memory emits batches of the session's size for the partitions to share. A slice copies no
/// rows.
pub fn sliced(batches: Vec<RecordBatch>, size: usize) -> Vec<RecordBatch> {
    let size = size.max(1);
    if batches.iter().all(|batch| batch.num_rows() <= size) {
        return batches;
    }
    let mut out = Vec::new();
    for batch in batches {
        let rows = batch.num_rows();
        if rows <= size {
            out.push(batch);
            continue;
        }
        out.extend(
            (0..rows)
                .step_by(size)
                .map(|at| batch.slice(at, size.min(rows - at))),
        );
    }
    out
}

/// The operator at `node` whose physical plan runs once, by its name in a message: a pipe `CASE`,
/// whose branch the query planner chooses for the values of one run, or a recursive query of
/// DataFusion, which a reset does not reach. `None` for another node.
pub fn single_use(node: &LogicalPlan) -> Option<&'static str> {
    match node {
        LogicalPlan::RecursiveQuery(_) => Some("recursive query"),
        LogicalPlan::Extension(extension) => match extension.node.name() {
            "If" => Some("pipe CASE"),
            avenger_datafusion_shared::EXTERNAL_TABLE => Some("external table function"),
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

    /// The batches of the plan, with the state of its operators and any shared inputs reset.
    pub async fn collect(&self, context: Arc<TaskContext>) -> Result<Vec<RecordBatch>> {
        let plan = reset_plan_states(self.0.physical.clone())?;
        avenger_datafusion_shared::reset_shared_states(&plan).await?;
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

    /// The scan reads every row of the table up to `limit`, since the table accepts no filter.
    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        _filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let scan = self.table.scan(state, projection, &[], None).await?;
        Ok(Arc::new(LiveExec {
            table: self.table.clone(),
            projection: projection.cloned(),
            limit,
            properties: scan.properties().clone(),
        }))
    }
}

/// The scan of a [`LiveTable`].
#[derive(Debug)]
struct LiveExec {
    table: Arc<dyn TableProvider>,
    projection: Option<Vec<usize>>,
    limit: Option<usize>,
    properties: Arc<PlanProperties>,
}

impl DisplayAs for LiveExec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "LiveExec: projection={:?}", self.projection)?;
        if let Some(limit) = self.limit {
            write!(f, ", limit={limit}")?;
        }
        Ok(())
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
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        let size = context.session_config().batch_size();
        let table = self.table.clone();
        let projection = self.projection.clone();
        let limit = self.limit;
        let rows = futures::stream::once(async move {
            let Some(memory) = (table.as_ref() as &dyn Any).downcast_ref::<MemTable>() else {
                return internal_err!("a live scan reads a table that is not in memory");
            };
            let Some(batches) = memory.batches.get(partition) else {
                return internal_err!("a table in memory has no partition {partition}");
            };
            let batches = batches.read().await.clone();
            let mut left = limit;
            let mut out = Vec::with_capacity(batches.len());
            for batch in batches {
                let batch = match &projection {
                    Some(projection) => batch.project(projection)?,
                    None => batch,
                };
                if let Some(rem) = left.as_mut() {
                    if *rem == 0 {
                        break;
                    }
                    let take = batch.num_rows().min(*rem);
                    *rem -= take;
                    if take > 0 {
                        out.push(batch.slice(0, take));
                    }
                } else {
                    out.push(batch);
                }
            }
            Ok(futures::stream::iter(sliced(out, size).into_iter().map(Ok)))
        })
        .try_flatten()
        .boxed();
        Ok(Box::pin(RecordBatchStreamAdapter::new(self.schema(), rows)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use datafusion::{
        arrow::{
            array::{Int64Array, RecordBatch},
            datatypes::{DataType, Field, Schema},
        },
        datasource::MemTable,
        physical_expr::expressions::{DynamicFilterPhysicalExpr, lit},
        physical_plan::filter::FilterExec,
        prelude::SessionContext,
    };

    use super::{has_dynamic_filter, sliced};
    use crate::small::{DYNAMIC_FILTER_RULES, SKIPPED_RULES, reusable_state};

    /// Both the session of small plans and the session of reusable plans skip both phases of
    /// `FilterPushdown`, so no operator of a reused plan reads a dynamic filter that another
    /// operator fills when it executes.
    #[test]
    fn the_session_of_reusable_plans_skips_both_phases_of_filter_pushdown() {
        for rule in DYNAMIC_FILTER_RULES {
            assert!(SKIPPED_RULES.contains(&rule), "{rule}");
        }
        assert!(DYNAMIC_FILTER_RULES.contains(&"FilterPushdown"));
        assert!(DYNAMIC_FILTER_RULES.contains(&"FilterPushdown(Post)"));
    }

    /// A batch of more rows than the size comes out as slices of the size in the order of its
    /// rows, and a batch within the size as it is.
    #[test]
    fn sliced_cuts_only_the_batches_over_the_size() {
        let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
        let batch = |values: std::ops::Range<i64>| {
            let values = Arc::new(Int64Array::from_iter_values(values));
            RecordBatch::try_new(schema.clone(), vec![values]).unwrap()
        };
        let out = sliced(vec![batch(0..7), batch(7..9), batch(9..9)], 3);
        let rows = (out.iter().map(RecordBatch::num_rows)).collect::<Vec<_>>();
        assert_eq!(rows, [3, 3, 1, 2, 0]);
        let values = out.iter().flat_map(|batch| {
            let column = batch.column(0).as_any().downcast_ref::<Int64Array>();
            column.unwrap().values().to_vec()
        });
        assert_eq!(values.collect::<Vec<_>>(), (0..9).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn has_dynamic_filter_allows_unpushed_producers_and_rejects_pushed_consumers() {
        use datafusion::{
            datasource::provider_as_source,
            logical_expr::{LogicalPlanBuilder, col},
        };

        let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(Int64Array::from(vec![3, 1, 2]))],
        )
        .unwrap();
        let table = Arc::new(MemTable::try_new(schema, vec![vec![batch]]).unwrap());
        let plan = LogicalPlanBuilder::scan("t", provider_as_source(table), None)
            .unwrap()
            .sort([col("x").sort(false, true)])
            .unwrap()
            .limit(0, Some(1))
            .unwrap()
            .build()
            .unwrap();
        let ctx = SessionContext::new();
        let reusable = reusable_state(&ctx.state());
        let topk = reusable.create_physical_plan(&plan).await.unwrap();
        assert!(!has_dynamic_filter(&topk));

        // Wrap a scan in a `FilterExec` holding a `DynamicFilterPhysicalExpr` (simulating a
        // pushed consumer).
        let dyn_filter: Arc<dyn datafusion::physical_expr::PhysicalExpr> =
            Arc::new(DynamicFilterPhysicalExpr::new(vec![], lit(true)));
        let pushed: Arc<dyn datafusion::physical_plan::ExecutionPlan> =
            Arc::new(FilterExec::try_new(dyn_filter, topk).unwrap());
        assert!(has_dynamic_filter(&pushed));
    }
}
