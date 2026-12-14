//! The executors of a recursion and of the scan of its work table.

use std::any::Any;
use std::fmt;
use std::sync::{Arc, Mutex};

use datafusion::arrow::array::{ArrayRef, BooleanArray, BooleanBuilder, Int64Array, RecordBatch};
use datafusion::arrow::compute::{cast, filter_record_batch};
use datafusion::arrow::datatypes::SchemaRef;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{Result, exec_err, internal_err};
use datafusion::execution::memory_pool::{MemoryConsumer, MemoryReservation};
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::aggregates::group_values::{GroupValues, new_group_values};
use datafusion::physical_plan::aggregates::order::GroupOrdering;
use datafusion::physical_plan::execution_plan::{Boundedness, EmissionType, reset_plan_states};
use datafusion::physical_plan::memory::MemoryStream;
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, Distribution, ExecutionPlan,
    InputDistributionRequirements, PlanProperties, ReplaceChildrenOptions,
};
use futures::StreamExt;

use crate::{DistinctKey, ITERATION_LIMIT, KeyFor};

/// The properties of a plan of one partition of `schema`, whose rows come as it computes them.
fn properties(schema: SchemaRef) -> Arc<PlanProperties> {
    Arc::new(PlanProperties::new(
        EquivalenceProperties::new(schema),
        Partitioning::UnknownPartitioning(1),
        EmissionType::Incremental,
        Boundedness::Bounded,
    ))
}

// ---------------------------------------------------------------------------------------
// The scan of the work table
// ---------------------------------------------------------------------------------------

/// The rows of the iteration before the one that runs, which the executor of a recursion of
/// `name` gives the scans of its term.
#[derive(Debug)]
struct Rows {
    name: String,
    batches: Mutex<Vec<RecordBatch>>,
}

/// The scan of the work table of a recursion. The executor of the recursion binds the scan to its
/// rows when it runs, through [`ExecutionPlan::with_new_state`]. Each run of the scan reads the
/// rows again, so two scans in one term read the same rows.
#[derive(Debug, Clone)]
pub struct WorkTableExec {
    name: String,
    projection: Option<Vec<usize>>,
    rows: Option<Arc<Rows>>,
    properties: Arc<PlanProperties>,
}

impl WorkTableExec {
    /// The scan of the work table of the recursion `name`, whose rows have the schema `data`, of
    /// the columns of `projection`.
    pub fn try_new(name: String, data: SchemaRef, projection: Option<Vec<usize>>) -> Result<Self> {
        let schema = match &projection {
            Some(projection) => Arc::new(data.project(projection)?),
            None => Arc::clone(&data),
        };
        Ok(Self {
            name,
            projection,
            rows: None,
            properties: properties(schema),
        })
    }
}

impl DisplayAs for WorkTableExec {
    fn fmt_as(&self, _t: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "WorkTableExec: name={}", self.name)
    }
}

impl ExecutionPlan for WorkTableExec {
    fn name(&self) -> &str {
        "WorkTableExec"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![]
    }
    fn apply_expressions(
        &self,
        _f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }
    fn with_new_children(
        self: Arc<Self>,
        _children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(self)
    }
    fn replace_children(
        self: Arc<Self>,
        _children: Vec<Arc<dyn ExecutionPlan>>,
        _options: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(self)
    }
    fn with_new_state(&self, state: Arc<dyn Any + Send + Sync>) -> Option<Arc<dyn ExecutionPlan>> {
        let rows = state.downcast::<Rows>().ok()?;
        if rows.name != self.name {
            return None;
        }
        Some(Arc::new(Self {
            rows: Some(rows),
            ..self.clone()
        }))
    }
    fn execute(
        &self,
        _partition: usize,
        _context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        let Some(rows) = &self.rows else {
            return internal_err!("the scan of the recursion {} runs outside it", self.name);
        };
        let batches = rows
            .batches
            .lock()
            .expect("the rows of a work table")
            .clone();
        let batches = match &self.projection {
            Some(projection) => (batches.iter())
                .map(|batch| batch.project(projection))
                .collect::<Result<Vec<_>, _>>()?,
            None => batches,
        };
        let schema = Arc::clone(self.properties.eq_properties.schema());
        Ok(Box::pin(MemoryStream::try_new(batches, schema, None)?))
    }
}

// ---------------------------------------------------------------------------------------
// The recursion
// ---------------------------------------------------------------------------------------

/// The executor of a recursion. It gives the rows of the base, then runs the term over the rows
/// of the iteration before, until an iteration gives no row, an iteration reaches the upper bound
/// of the depth, or an iteration after [`ITERATION_LIMIT`] gives a row, which is an error. It runs
/// one partition and starts no task.
#[derive(Debug)]
pub struct RecursiveExec {
    name: String,
    base: Arc<dyn ExecutionPlan>,
    term: Arc<dyn ExecutionPlan>,
    distinct: bool,
    pub(crate) key_for: Option<KeyFor>,
    /// The lower and the upper bound of the depth, when the rows go out with their depth.
    depth: Option<(u64, Option<u64>)>,
    /// The schema of the rows of an iteration, which the work table holds.
    data: SchemaRef,
    properties: Arc<PlanProperties>,
}

impl RecursiveExec {
    /// The executor of the recursion `name`, whose rows of an iteration have the schema `data`,
    /// and whose rows go out with the schema `schema`: the columns of `data`, then the depth, if
    /// any.
    pub fn try_new(
        name: String,
        base: Arc<dyn ExecutionPlan>,
        term: Arc<dyn ExecutionPlan>,
        distinct: bool,
        depth: Option<(u64, Option<u64>)>,
        data: SchemaRef,
        schema: SchemaRef,
    ) -> Result<Self> {
        let width = data.fields().len() + usize::from(depth.is_some());
        if schema.fields().len() != width {
            return internal_err!("the schema of the recursion {name} has {width} columns");
        }
        Ok(Self {
            name,
            base,
            term,
            distinct,
            key_for: None,
            depth,
            data,
            properties: properties(schema),
        })
    }
}

impl DisplayAs for RecursiveExec {
    fn fmt_as(&self, _t: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "RecursiveExec: name={}, distinct={}",
            self.name, self.distinct
        )?;
        if let Some((lower, upper)) = self.depth {
            write!(f, ", depth={lower}..")?;
            if let Some(upper) = upper {
                write!(f, "={upper}")?;
            }
        }
        Ok(())
    }
}

impl ExecutionPlan for RecursiveExec {
    fn name(&self) -> &str {
        "RecursiveExec"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.base, &self.term]
    }
    fn apply_expressions(
        &self,
        _f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }
    fn input_distribution_requirements(&self) -> InputDistributionRequirements {
        InputDistributionRequirements::new(vec![
            Distribution::SinglePartition,
            Distribution::SinglePartition,
        ])
    }
    fn benefits_from_input_partitioning(&self) -> Vec<bool> {
        vec![false, false]
    }
    fn maintains_input_order(&self) -> Vec<bool> {
        vec![false, false]
    }
    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let [base, term] = <[Arc<dyn ExecutionPlan>; 2]>::try_from(children)
            .map_err(|_| datafusion::common::internal_datafusion_err!("a base and a term"))?;
        Ok(Arc::new(Self {
            name: self.name.clone(),
            base,
            term,
            distinct: self.distinct,
            key_for: self.key_for,
            depth: self.depth,
            data: Arc::clone(&self.data),
            properties: Arc::clone(&self.properties),
        }))
    }
    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        if partition != 0 {
            return internal_err!("a recursion runs one partition, not {partition}");
        }
        let rows = Arc::new(Rows {
            name: self.name.clone(),
            batches: Mutex::new(Vec::new()),
        });
        let term = bind(Arc::clone(&self.term), &rows)?;
        let base = self.base.execute(0, Arc::clone(&context))?;
        let distinct = match self.distinct {
            true => Some(Distinct::new(
                Arc::clone(&self.data),
                self.key_for,
                &context,
            )?),
            false => None,
        };
        let run = Run {
            name: self.name.clone(),
            data: Arc::clone(&self.data),
            schema: self.schema(),
            depth: self.depth,
            term,
            rows,
            context: Arc::clone(&context),
            stream: Some(base),
            iteration: 0,
            next: Vec::new(),
            reservation: MemoryConsumer::new(format!("RecursiveExec[{}]", self.name))
                .register(context.memory_pool()),
            distinct,
        };
        let stream = futures::stream::unfold(run, |mut run| async move {
            let batch = run.next().await?;
            Some((batch, run))
        });
        Ok(Box::pin(RecordBatchStreamAdapter::new(
            self.schema(),
            stream,
        )))
    }
}

/// `plan` with each scan of the work table of `rows` bound to it. A recursion of the same name
/// inside `plan` hides the name in its term, and its base still reads `rows`.
fn bind(plan: Arc<dyn ExecutionPlan>, rows: &Arc<Rows>) -> Result<Arc<dyn ExecutionPlan>> {
    let state: Arc<dyn Any + Send + Sync> = Arc::clone(rows) as _;
    if let Some(bound) = plan.with_new_state(state) {
        return Ok(bound);
    }
    let children = plan.children();
    if children.is_empty() {
        return Ok(plan);
    }
    let hides = (plan.downcast_ref::<RecursiveExec>()).is_some_and(|inner| inner.name == rows.name);
    let children = (children.into_iter().enumerate())
        .map(|(index, child)| match hides && index == 1 {
            true => Ok(Arc::clone(child)),
            false => bind(Arc::clone(child), rows),
        })
        .collect::<Result<Vec<_>>>()?;
    plan.replace_children(
        children,
        ReplaceChildrenOptions::new(ChildrenPropertiesMode::Keep),
    )
}

/// The state of one run of a recursion.
struct Run {
    name: String,
    data: SchemaRef,
    schema: SchemaRef,
    depth: Option<(u64, Option<u64>)>,
    term: Arc<dyn ExecutionPlan>,
    rows: Arc<Rows>,
    context: Arc<TaskContext>,
    /// The stream of the iteration that runs, or `None` after the last.
    stream: Option<SendableRecordBatchStream>,
    iteration: u64,
    /// The rows of the iteration that runs, for the next.
    next: Vec<RecordBatch>,
    /// The memory of the rows of the iteration before and of the one that runs.
    reservation: MemoryReservation,
    distinct: Option<Distinct>,
}

impl Run {
    /// The next batch that goes out, or `None` after the last.
    async fn next(&mut self) -> Option<Result<RecordBatch>> {
        loop {
            let stream = self.stream.as_mut()?;
            let step = match stream.next().await {
                Some(Ok(batch)) => self.take(batch).map(Some),
                Some(Err(error)) => Err(error),
                None => self.advance().map(|_| None),
            };
            match step {
                Ok(Some(Some(batch))) => return Some(Ok(batch)),
                Ok(_) => continue,
                Err(error) => {
                    self.stream = None;
                    return Some(Err(error));
                }
            }
        }
    }

    /// Takes a batch of the iteration that runs, for the next iteration, and gives the batch that
    /// goes out, if any.
    fn take(&mut self, batch: RecordBatch) -> Result<Option<RecordBatch>> {
        let batch = conform(batch, &self.data)?;
        let batch = match &mut self.distinct {
            Some(distinct) => distinct.new_rows(&batch)?,
            None => batch,
        };
        if batch.num_rows() == 0 {
            return Ok(None);
        }
        // The iteration after the last that the limit allows runs to tell whether the recursion
        // ends there, and fails at its first row.
        if self.iteration > ITERATION_LIMIT {
            return exec_err!(
                "the recursion {} needs more than {ITERATION_LIMIT} iterations, the limit of a recursive query",
                self.name
            );
        }
        self.reservation.try_grow(batch.get_array_memory_size())?;
        self.next.push(batch.clone());
        let Some((lower, _)) = self.depth else {
            return Ok(Some(batch));
        };
        if self.iteration < lower {
            return Ok(None);
        }
        let depth = Int64Array::from_value(self.iteration as i64, batch.num_rows());
        let mut columns = batch.columns().to_vec();
        columns.push(Arc::new(depth) as ArrayRef);
        Ok(Some(RecordBatch::try_new(
            Arc::clone(&self.schema),
            columns,
        )?))
    }

    /// Starts the next iteration, over the rows of the one that ran, or ends the recursion.
    fn advance(&mut self) -> Result<()> {
        let upper = self.depth.and_then(|(_, upper)| upper);
        if self.next.is_empty() || upper == Some(self.iteration) {
            self.stream = None;
            return Ok(());
        }
        self.iteration += 1;
        let rows = std::mem::take(&mut self.next);
        let size: usize = rows.iter().map(RecordBatch::get_array_memory_size).sum();
        *self.rows.batches.lock().expect("the rows of a work table") = rows;
        self.reservation.try_resize(size)?;
        let term = reset_plan_states(Arc::clone(&self.term))?;
        self.stream = Some(term.execute(0, Arc::clone(&self.context))?);
        Ok(())
    }
}

/// `batch` in the schema `data`: its columns cast to the types of `data`, where they differ.
fn conform(batch: RecordBatch, data: &SchemaRef) -> Result<RecordBatch> {
    if batch.num_columns() != data.fields().len() {
        return internal_err!(
            "a batch of a recursion has {} columns, not {}",
            batch.num_columns(),
            data.fields().len()
        );
    }
    let columns = (batch.columns().iter().zip(data.fields()))
        .map(
            |(column, field)| match column.data_type() == field.data_type() {
                true => Ok(Arc::clone(column)),
                false => cast(column, field.data_type()),
            },
        )
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RecordBatch::try_new(Arc::clone(data), columns)?)
}

/// The rows that a recursion with `DISTINCT` has given, as groups of DataFusion's aggregation.
struct Distinct {
    groups: Box<dyn GroupValues>,
    keys: Vec<(usize, DistinctKey)>,
    reservation: MemoryReservation,
    ids: Vec<usize>,
}

impl Distinct {
    fn new(data: SchemaRef, key_for: Option<KeyFor>, context: &TaskContext) -> Result<Self> {
        let mut keys = Vec::new();
        if let Some(key_for) = key_for {
            for (index, field) in data.fields().iter().enumerate() {
                if let Some(key) = key_for(field.data_type()) {
                    keys.push((index, key));
                }
            }
        }
        let schema = if keys.is_empty() {
            data
        } else {
            let mut fields = data.fields().to_vec();
            for (index, key) in &keys {
                fields[*index] = Arc::new(
                    data.field(*index)
                        .clone()
                        .with_data_type(key.data_type.clone()),
                );
            }
            Arc::new(datafusion::arrow::datatypes::Schema::new(fields))
        };
        Ok(Self {
            groups: new_group_values(schema, &GroupOrdering::None)?,
            keys,
            reservation: MemoryConsumer::new("RecursiveExec distinct rows")
                .register(context.memory_pool()),
            ids: Vec::new(),
        })
    }

    /// The rows of `batch` that no batch before it, nor a row before them in it, holds.
    fn new_rows(&mut self, batch: &RecordBatch) -> Result<RecordBatch> {
        let before = self.groups.len();
        self.ids.clear();
        // Only the visited set sees the comparison keys. Filter the
        // original batch so the term and result keep the input values.
        if self.keys.is_empty() {
            self.groups.intern(batch.columns(), &mut self.ids)?;
        } else {
            let mut columns = batch.columns().to_vec();
            for (index, key) in &self.keys {
                columns[*index] = (key.project)(batch.column(*index))?;
            }
            self.groups.intern(&columns, &mut self.ids)?;
        }
        self.reservation.try_resize(self.groups.size())?;
        // The groups take increasing ids, so a row is new when its id is above every id before it.
        let mut mask = BooleanBuilder::with_capacity(self.ids.len());
        let mut seen = before;
        for id in &self.ids {
            mask.append_value(*id >= seen);
            seen = seen.max(*id + 1);
        }
        let mask: BooleanArray = mask.finish();
        Ok(filter_record_batch(batch, &mask)?)
    }
}
