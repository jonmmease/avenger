//! The executors of the subqueries over the rows of each group and of the scan of a leaf.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use datafusion::arrow::array::{
    ArrayRef, RecordBatch, RecordBatchOptions, UInt32Array, new_empty_array,
};
use datafusion::arrow::compute::{cast, concat_batches, take};
use datafusion::arrow::datatypes::{DataType, SchemaRef};
use datafusion::arrow::row::{OwnedRow, RowConverter, SortField};
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::common::{Result, ScalarValue, exec_err, internal_datafusion_err, internal_err};
use datafusion::execution::memory_pool::MemoryConsumer;
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::physical_expr::{EquivalenceProperties, Partitioning, PhysicalExpr};
use datafusion::physical_plan::execution_plan::{Boundedness, EmissionType, reset_plan_states};
use datafusion::physical_plan::memory::MemoryStream;
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    ChildrenPropertiesMode, DisplayAs, DisplayFormatType, Distribution, ExecutionPlan,
    InputDistributionRequirements, PlanProperties, ReplaceChildrenOptions,
};
use futures::StreamExt;

use crate::{MORE_THAN_ONE_ELEMENT, SubqueryKind};

// ---------------------------------------------------------------------------------------
// The scan of a leaf
// ---------------------------------------------------------------------------------------

/// The rows of a leaf for the group that runs, which the executor of the node gives the scans of
/// its subqueries.
#[derive(Debug)]
struct LeafRows {
    name: String,
    batches: Mutex<Vec<RecordBatch>>,
}

impl LeafRows {
    fn new(name: &str) -> Arc<LeafRows> {
        Arc::new(LeafRows {
            name: name.to_string(),
            batches: Mutex::new(Vec::new()),
        })
    }

    fn set(&self, batch: RecordBatch) {
        *self.batches.lock().expect("the rows of a leaf") = vec![batch];
    }
}

/// The scan of a leaf of GROUP ROWS. The executor of the node binds the scan to its rows when it
/// runs, through [`ExecutionPlan::with_new_state`]. Each run of the scan reads the rows again, so
/// two scans in one subquery read the same rows.
#[derive(Debug, Clone)]
pub struct LeafExec {
    name: String,
    projection: Option<Vec<usize>>,
    rows: Option<Arc<LeafRows>>,
    properties: Arc<PlanProperties>,
}

impl LeafExec {
    /// The scan of the leaf `name`, whose rows have the schema `data`, of the columns of
    /// `projection`.
    pub fn try_new(name: String, data: SchemaRef, projection: Option<Vec<usize>>) -> Result<Self> {
        let schema = match &projection {
            Some(projection) => Arc::new(data.project(projection)?),
            None => Arc::clone(&data),
        };
        Ok(Self {
            name,
            projection,
            rows: None,
            properties: Arc::new(PlanProperties::new(
                EquivalenceProperties::new(schema),
                Partitioning::UnknownPartitioning(1),
                EmissionType::Incremental,
                Boundedness::Bounded,
            )),
        })
    }
}

impl DisplayAs for LeafExec {
    fn fmt_as(&self, _t: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "LeafExec: name={}", self.name)
    }
}

impl ExecutionPlan for LeafExec {
    fn name(&self) -> &str {
        "LeafExec"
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
        let rows = state.downcast::<LeafRows>().ok()?;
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
            return internal_err!("the scan of the leaf {} runs outside GROUP ROWS", self.name);
        };
        let batches = rows.batches.lock().expect("the rows of a leaf").clone();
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
// The subqueries over the rows of each group
// ---------------------------------------------------------------------------------------

/// A subquery of a [`GroupRowsExec`]: the name of its column, its kind, its plan, and its leaf,
/// whose columns `columns` computes over the input of the node, in the schema `data`.
#[derive(Debug, Clone)]
pub struct SubqueryExec {
    pub name: String,
    pub kind: SubqueryKind,
    pub leaf: String,
    pub columns: Vec<Arc<dyn PhysicalExpr>>,
    pub data: SchemaRef,
    pub plan: Arc<dyn ExecutionPlan>,
}

/// The executor of the subqueries over the rows of each group. Each partition reads one partition
/// of its input, partitioned by the keys, into memory, splits its rows by the keys, and for each
/// group, in the order in which the groups first occur, fills the leaves, resets the plan of each
/// subquery, and runs it. Without keys, it runs one partition, of one group. It starts no task.
#[derive(Debug)]
pub struct GroupRowsExec {
    input: Arc<dyn ExecutionPlan>,
    keys: Vec<Arc<dyn PhysicalExpr>>,
    keys_leaf: String,
    keys_data: SchemaRef,
    subqueries: Vec<SubqueryExec>,
    properties: Arc<PlanProperties>,
}

impl GroupRowsExec {
    /// The executor of `subqueries` over the groups of `input` by `keys`, whose keys leaf
    /// `keys_leaf` has the schema `keys_data`, and whose rows have the schema `schema`: the keys,
    /// then one column for each subquery.
    pub fn try_new(
        input: Arc<dyn ExecutionPlan>,
        keys: Vec<Arc<dyn PhysicalExpr>>,
        keys_leaf: String,
        keys_data: SchemaRef,
        subqueries: Vec<SubqueryExec>,
        schema: SchemaRef,
    ) -> Result<Self> {
        let width = keys.len() + subqueries.len();
        if schema.fields().len() != width {
            return internal_err!("the schema of GROUP ROWS has {width} columns");
        }
        let partitions = match keys.is_empty() {
            true => 1,
            false => input.properties().output_partitioning().partition_count(),
        };
        let properties = Arc::new(PlanProperties::new(
            EquivalenceProperties::new(schema),
            Partitioning::UnknownPartitioning(partitions),
            EmissionType::Final,
            input.properties().boundedness,
        ));
        Ok(Self {
            input,
            keys,
            keys_leaf,
            keys_data,
            subqueries,
            properties,
        })
    }
}

impl DisplayAs for GroupRowsExec {
    fn fmt_as(&self, _t: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        let keys: Vec<String> = self.keys.iter().map(ToString::to_string).collect();
        write!(f, "GroupRowsExec: keys=[{}]", keys.join(", "))?;
        for subquery in &self.subqueries {
            write!(f, ", {}={}", subquery.name, subquery.kind)?;
        }
        Ok(())
    }
}

impl ExecutionPlan for GroupRowsExec {
    fn name(&self) -> &str {
        "GroupRowsExec"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }
    /// The input, then the plan of each subquery.
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        std::iter::once(&self.input)
            .chain(self.subqueries.iter().map(|subquery| &subquery.plan))
            .collect()
    }
    fn apply_expressions(
        &self,
        f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        let columns = (self.subqueries.iter()).flat_map(|subquery| &subquery.columns);
        for expr in self.keys.iter().chain(columns) {
            if f(expr)? == TreeNodeRecursion::Stop {
                return Ok(TreeNodeRecursion::Stop);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    }
    /// The input partitioned by the keys, or in one partition without keys, and each subquery in
    /// one partition.
    fn input_distribution_requirements(&self) -> InputDistributionRequirements {
        let input = match self.keys.is_empty() {
            true => Distribution::SinglePartition,
            false => Distribution::KeyPartitioned(self.keys.clone()),
        };
        let subqueries = self
            .subqueries
            .iter()
            .map(|_| Distribution::SinglePartition);
        InputDistributionRequirements::new(std::iter::once(input).chain(subqueries).collect())
    }
    fn benefits_from_input_partitioning(&self) -> Vec<bool> {
        std::iter::once(!self.keys.is_empty())
            .chain(self.subqueries.iter().map(|_| false))
            .collect()
    }
    fn maintains_input_order(&self) -> Vec<bool> {
        vec![false; 1 + self.subqueries.len()]
    }
    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.replace_children(
            children,
            ReplaceChildrenOptions::new(ChildrenPropertiesMode::Recompute),
        )
    }
    fn replace_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
        _options: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        if children.len() != 1 + self.subqueries.len() {
            return internal_err!("GROUP ROWS has an input and a plan of each subquery");
        }
        let mut children = children.into_iter();
        let input = children.next().expect("the input of GROUP ROWS");
        let subqueries = (self.subqueries.iter().zip(children))
            .map(|(subquery, plan)| SubqueryExec {
                plan,
                ..subquery.clone()
            })
            .collect();
        Ok(Arc::new(Self::try_new(
            input,
            self.keys.clone(),
            self.keys_leaf.clone(),
            Arc::clone(&self.keys_data),
            subqueries,
            self.schema(),
        )?))
    }
    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        if self.keys.is_empty() && partition != 0 {
            return internal_err!("GROUP ROWS without keys runs one partition, not {partition}");
        }
        // Each run binds the scans of the leaves of its subqueries to rows of its own.
        let keys_rows = LeafRows::new(&self.keys_leaf);
        let runs = (self.subqueries.iter())
            .map(|subquery| {
                let rows = LeafRows::new(&subquery.leaf);
                let plan = bind(Arc::clone(&subquery.plan), &[&rows, &keys_rows])?;
                Ok(Run {
                    subquery: subquery.clone(),
                    rows,
                    plan,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let groups = Groups {
            keys: self.keys.clone(),
            keys_data: Arc::clone(&self.keys_data),
            keys_rows,
            runs,
            schema: self.schema(),
            context: Arc::clone(&context),
        };
        let reservation = MemoryConsumer::new(format!("GroupRowsExec[{partition}]"))
            .register(context.memory_pool());
        let mut input = self.input.execute(partition, context)?;
        let input_schema = self.input.schema();
        let stream = futures::stream::once(async move {
            let mut batches = Vec::new();
            while let Some(batch) = input.next().await {
                let batch = batch?;
                reservation.try_grow(batch.get_array_memory_size())?;
                batches.push(batch);
            }
            let input = concat_batches(&input_schema, &batches)?;
            drop(batches);
            let result = groups.run(&input).await;
            drop(reservation);
            result
        });
        Ok(Box::pin(RecordBatchStreamAdapter::new(
            self.schema(),
            stream,
        )))
    }
}

/// `plan` with each scan of the leaf of each of `rows` bound to it.
fn bind(plan: Arc<dyn ExecutionPlan>, rows: &[&Arc<LeafRows>]) -> Result<Arc<dyn ExecutionPlan>> {
    for rows in rows {
        let state: Arc<dyn Any + Send + Sync> = Arc::clone(rows) as _;
        if let Some(bound) = plan.with_new_state(state) {
            return Ok(bound);
        }
    }
    let children = plan.children();
    if children.is_empty() {
        return Ok(plan);
    }
    let children = (children.into_iter())
        .map(|child| bind(Arc::clone(child), rows))
        .collect::<Result<Vec<_>>>()?;
    plan.replace_children(
        children,
        ReplaceChildrenOptions::new(ChildrenPropertiesMode::Keep),
    )
}

/// A subquery of one run, with the rows of its leaf and its plan bound to them.
struct Run {
    subquery: SubqueryExec,
    rows: Arc<LeafRows>,
    plan: Arc<dyn ExecutionPlan>,
}

/// The state of one partition of a run of the node.
struct Groups {
    keys: Vec<Arc<dyn PhysicalExpr>>,
    keys_data: SchemaRef,
    keys_rows: Arc<LeafRows>,
    runs: Vec<Run>,
    schema: SchemaRef,
    context: Arc<TaskContext>,
}

impl Groups {
    /// The rows of the groups of `input`: the keys of each group, then the value of each subquery.
    async fn run(&self, input: &RecordBatch) -> Result<RecordBatch> {
        let keys = evaluate(&self.keys, input)?;
        let groups = match keys.is_empty() {
            true => vec![(0..input.num_rows() as u32).collect()],
            false => split(&keys)?,
        };
        let keys_batch = conform(keys.clone(), &self.keys_data, input.num_rows())?;
        let leaves = (self.runs.iter())
            .map(|run| {
                let columns = evaluate(&run.subquery.columns, input)?;
                conform(columns, &run.subquery.data, input.num_rows())
            })
            .collect::<Result<Vec<_>>>()?;
        let mut firsts = Vec::with_capacity(groups.len());
        let mut values = vec![Vec::with_capacity(groups.len()); self.runs.len()];
        for group in groups.iter() {
            let indices = UInt32Array::from(group.clone());
            // The keys leaf holds one row of the group's keys, and one row of no column without
            // keys.
            let first = group.first().copied().unwrap_or_default();
            firsts.push(first);
            self.keys_rows.set(match keys.is_empty() {
                true => conform(Vec::new(), &self.keys_data, 1)?,
                false => take_rows(&keys_batch, &UInt32Array::from(vec![first]))?,
            });
            for (run, leaf) in self.runs.iter().zip(&leaves) {
                run.rows.set(take_rows(leaf, &indices)?);
            }
            for (index, (run, values)) in self.runs.iter().zip(&mut values).enumerate() {
                let field = self.schema.field(self.keys.len() + index).data_type();
                values.push(self.value(run, field).await?);
            }
        }
        let firsts = UInt32Array::from(firsts);
        let mut columns = (keys.iter())
            .map(|key| Ok(take(key, &firsts, None)?))
            .collect::<Result<Vec<ArrayRef>>>()?;
        for (index, values) in values.into_iter().enumerate() {
            let field = self.schema.field(self.keys.len() + index);
            columns.push(match values.is_empty() {
                true => new_empty_array(field.data_type()),
                false => ScalarValue::iter_to_array(values)?,
            });
        }
        let options = RecordBatchOptions::new().with_row_count(Some(groups.len()));
        Ok(RecordBatch::try_new_with_options(
            Arc::clone(&self.schema),
            columns,
            &options,
        )?)
    }

    /// The value of the subquery of `run` over the rows of the group that its leaves hold, of
    /// the type `data_type`.
    async fn value(&self, run: &Run, data_type: &DataType) -> Result<ScalarValue> {
        let plan = reset_plan_states(Arc::clone(&run.plan))?;
        let mut stream = plan.execute(0, Arc::clone(&self.context))?;
        match run.subquery.kind {
            SubqueryKind::Exists => {
                while let Some(batch) = stream.next().await {
                    if batch?.num_rows() > 0 {
                        return Ok(ScalarValue::Boolean(Some(true)));
                    }
                }
                Ok(ScalarValue::Boolean(Some(false)))
            }
            SubqueryKind::Scalar => {
                let mut value = None;
                while let Some(batch) = stream.next().await {
                    let batch = batch?;
                    for row in 0..batch.num_rows() {
                        if value.is_some() {
                            return exec_err!("{MORE_THAN_ONE_ELEMENT}");
                        }
                        value = Some(avenger_datafusion_shared::scalar_from_array(
                            batch.column(0).as_ref(),
                            row,
                        )?);
                    }
                }
                match value {
                    Some(value) if value.data_type() == *data_type => Ok(value),
                    Some(value) => value.cast_to(data_type),
                    None => ScalarValue::try_new_null(data_type),
                }
            }
        }
    }
}

/// The rows of `batch` at `indices`, of any number of columns, none too.
fn take_rows(batch: &RecordBatch, indices: &UInt32Array) -> Result<RecordBatch> {
    let columns = (batch.columns().iter())
        .map(|column| take(column, indices, None))
        .collect::<Result<Vec<_>, _>>()?;
    let options = RecordBatchOptions::new().with_row_count(Some(indices.len()));
    Ok(RecordBatch::try_new_with_options(
        batch.schema(),
        columns,
        &options,
    )?)
}

/// The values of `exprs` over the rows of `input`.
fn evaluate(exprs: &[Arc<dyn PhysicalExpr>], input: &RecordBatch) -> Result<Vec<ArrayRef>> {
    (exprs.iter())
        .map(|expr| expr.evaluate(input)?.into_array(input.num_rows()))
        .collect()
}

/// The indices of the rows of each value of `keys`, in the order in which the values first occur,
/// with `NULL` values equal.
fn split(keys: &[ArrayRef]) -> Result<Vec<Vec<u32>>> {
    let converter = RowConverter::new(
        (keys.iter())
            .map(|key| SortField::new(key.data_type().clone()))
            .collect(),
    )?;
    let rows = converter.convert_columns(keys)?;
    let mut index: HashMap<OwnedRow, usize> = HashMap::new();
    let mut groups: Vec<Vec<u32>> = Vec::new();
    for (row, value) in rows.iter().enumerate() {
        let group = *index.entry(value.owned()).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[group].push(row as u32);
    }
    Ok(groups)
}

/// The batch of `columns` in the schema `data`, each column cast to the type of its field where
/// they differ, with `rows` rows.
fn conform(columns: Vec<ArrayRef>, data: &SchemaRef, rows: usize) -> Result<RecordBatch> {
    if columns.len() != data.fields().len() {
        return Err(internal_datafusion_err!(
            "a leaf of GROUP ROWS has {} columns, not {}",
            columns.len(),
            data.fields().len()
        ));
    }
    let columns = (columns.iter().zip(data.fields()))
        .map(
            |(column, field)| match column.data_type() == field.data_type() {
                true => Ok(Arc::clone(column)),
                false => cast(column, field.data_type()),
            },
        )
        .collect::<Result<Vec<_>, _>>()?;
    let options = RecordBatchOptions::new().with_row_count(Some(rows));
    Ok(RecordBatch::try_new_with_options(
        Arc::clone(data),
        columns,
        &options,
    )?)
}
