//! DEFINE runs once per surviving row. Only finalized rows enter the
//! reusable, single-partition aggregate plan for MEASURES.
use super::{Program, Rows};
use crate::{
    declaration::Recognition,
    reuse::{BatchSlot, BatchSlotTable, Reusable},
};
use avenger_datafusion_transforms::match_recognize::resume::Resume;
use datafusion::{
    arrow::{
        array::{
            Array, ArrayRef, AsArray, Int64Array, RecordBatch, StringArray, UInt32Array,
            new_null_array,
        },
        compute::{concat, concat_batches, sort_to_indices, take, take_record_batch},
        datatypes::{Int64Type, SchemaRef},
    },
    common::{
        DataFusionError, Result, exec_err,
        tree_node::{Transformed, TreeNode},
    },
    datasource::provider_as_source,
    execution::SessionState,
    logical_expr::LogicalPlan,
    prelude::SessionContext,
};
use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock},
};

pub(super) struct Machine {
    pre: Program,
    flags: Program,
    schema: SchemaRef,
    previous: Vec<(usize, ArrayRef)>,
    names: Vec<String>,
    output: Output,
}
enum Output {
    Completed(Box<Completed>),
    Live {
        state: avenger_datafusion_transforms::match_recognize::live::Live,
        classifier: Option<String>,
    },
}
struct Completed {
    matcher: Resume,
    retained: VecDeque<RecordBatch>,
    bytes: usize,
    measures: Measures,
}

fn input_schema(plan: &LogicalPlan) -> SchemaRef {
    let mut node = plan;
    while let [input] = node.inputs().as_slice() {
        node = input;
    }
    Arc::new(node.schema().as_arrow().clone())
}

impl Machine {
    pub(super) fn new(spec: &Recognition) -> Result<Self> {
        if spec
            .previous
            .iter()
            .any(|&i| i >= spec.input.schema().fields().len())
        {
            return datafusion::common::plan_err!("PREV refers to a missing stream column");
        }
        let previous = spec
            .previous
            .iter()
            .map(|&i| {
                (
                    i,
                    new_null_array(spec.input.schema().field(i).data_type(), 1),
                )
            })
            .collect();
        Ok(Self {
            pre: Program::compile(&spec.input)?,
            flags: Program::compile(&spec.defined)?,
            schema: input_schema(&spec.defined),
            previous,
            names: spec.names.clone(),
            output: match &spec.output {
                crate::declaration::MatchOutput::Completed(plan) => {
                    Output::Completed(Box::new(Completed {
                        matcher: Resume::new(&spec.pattern).map_err(DataFusionError::Plan)?,
                        retained: VecDeque::new(),
                        bytes: 0,
                        measures: Measures::new(plan)?,
                    }))
                }
                crate::declaration::MatchOutput::Live { classifier } => Output::Live {
                    state: avenger_datafusion_transforms::match_recognize::live::Live::new(
                        &spec.pattern,
                    )
                    .map_err(DataFusionError::Plan)?,
                    classifier: classifier.clone(),
                },
            },
        })
    }

    fn conditions(&mut self, rows: &Rows) -> Result<RecordBatch> {
        let n = rows.batch.num_rows();
        let mut columns = rows.batch.columns().to_vec();
        for (index, last) in &mut self.previous {
            let current = rows.batch.column(*index);
            let shifted = concat(&[last.as_ref(), current.slice(0, n - 1).as_ref()])?;
            *last = take(current, &UInt32Array::from(vec![(n - 1) as u32]), None)?;
            columns.push(shifted);
        }
        let input = Rows {
            batch: RecordBatch::try_new(self.schema.clone(), columns)?,
            host: rows.host.clone(),
        };
        match self.flags.apply(input)? {
            Some(flags) if flags.batch.num_rows() == n => Ok(flags.batch),
            _ => exec_err!("DEFINE must preserve all stream rows"),
        }
    }

    pub(super) async fn apply(&mut self, input: Rows) -> Result<Option<Rows>> {
        let Some(rows) = self.pre.apply(input)? else {
            return Ok(None);
        };
        let flags = self.conditions(&rows)?;
        match &mut self.output {
            Output::Completed(m) => m.apply(rows, flags, &self.names).await,
            Output::Live { state, classifier } => {
                let mut kept = vec![];
                let mut labels = vec![];
                for i in 0..rows.batch.num_rows() {
                    if let Some(v) = state.feed(|v| {
                        flags.column(v).is_valid(i) && flags.column(v).as_boolean().value(i)
                    }) {
                        kept.push(i as u32);
                        if classifier.is_some() {
                            labels.push(self.names[v].as_str());
                        }
                    }
                }
                if kept.is_empty() {
                    return Ok(None);
                }
                let indices = UInt32Array::from(kept);
                let host = take(&rows.host, &indices, None)?
                    .as_primitive::<Int64Type>()
                    .clone();
                let mut batch = take_record_batch(&rows.batch, &indices)?;
                if let Some(name) = classifier {
                    use datafusion::arrow::datatypes::{DataType, Field, Schema};
                    let mut fields = batch.schema().fields().to_vec();
                    fields.push(Arc::new(Field::new(name.as_str(), DataType::Utf8, false)));
                    let mut columns = batch.columns().to_vec();
                    columns.push(Arc::new(StringArray::from(labels)));
                    batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), columns)?;
                }
                Ok(Some(Rows { batch, host }))
            }
        }
    }
}
impl Completed {
    async fn apply(
        &mut self,
        rows: Rows,
        flags: RecordBatch,
        names: &[String],
    ) -> Result<Option<Rows>> {
        const BUDGET: usize = 256 * 1024 * 1024;
        let mut matches = vec![];
        let mut hosts = vec![];
        let base = self.matcher.start();
        let n = rows.batch.num_rows();
        for i in 0..n {
            let meets = flags
                .columns()
                .iter()
                .map(|c| c.is_valid(i) && c.as_boolean().value(i))
                .collect();
            self.matcher
                .feed(meets, &mut matches, BUDGET)
                .map_err(|message| DataFusionError::Execution(message.into()))?;
            hosts.resize(matches.len(), rows.host.value(i));
        }
        self.bytes += rows.batch.get_array_memory_size();
        self.retained.push_back(rows.batch);
        let mut settled = self.matcher.start() - base;
        let mut pieces = vec![];
        while settled > 0 {
            let batch = self
                .retained
                .pop_front()
                .expect("one payload per eligible row");
            self.bytes -= batch.get_array_memory_size();
            let consumed = settled.min(batch.num_rows());
            if !matches.is_empty() {
                pieces.push(batch.slice(0, consumed))
            }
            if consumed < batch.num_rows() {
                // Slices keep all of the input buffers alive. Copy a short
                // tail so a pending press need not retain a whole delivery.
                let remaining = batch.num_rows() - consumed;
                let rest = if remaining < consumed {
                    take_record_batch(
                        &batch,
                        &UInt32Array::from_iter_values(consumed as u32..batch.num_rows() as u32),
                    )?
                } else {
                    batch.slice(consumed, remaining)
                };
                self.bytes += rest.get_array_memory_size();
                self.retained.push_front(rest)
            }
            settled -= consumed;
        }
        if self.bytes + self.matcher.retained_bytes() > BUDGET {
            return exec_err!("Unsettled stream matches exceeded their memory budget");
        }
        if matches.is_empty() {
            return Ok(None);
        }
        let payload = concat_batches(&pieces[0].schema(), &pieces)?;
        let mut indices = vec![];
        let mut positions = vec![];
        let mut numbers = vec![];
        let mut classes = vec![];
        for m in matches {
            for (j, label) in m.variables.into_iter().enumerate() {
                let row = m.start + j;
                indices.push((row - base) as u32);
                positions.push((row + 1) as i64);
                numbers.push(m.number as i64);
                classes.push(names[label].as_str());
            }
        }
        let mut columns = take_record_batch(&payload, &UInt32Array::from(indices))?
            .columns()
            .to_vec();
        columns.push(Arc::new(Int64Array::from(positions)));
        columns.push(Arc::new(Int64Array::from(numbers)));
        columns.push(Arc::new(StringArray::from(classes)));
        let batch = self.measures.run(columns).await?;
        if batch.num_rows() != hosts.len() {
            return exec_err!("Expected one row per settled match");
        }
        Ok(Some(Rows {
            batch,
            host: Int64Array::from(hosts),
        }))
    }
}

struct Measures {
    slot: BatchSlot,
    schema: SchemaRef,
    plan: LogicalPlan,
    physical: Option<Arc<Reusable>>,
}
struct Clear(BatchSlot);
impl Drop for Clear {
    fn drop(&mut self) {
        self.0.lock().unwrap().clear()
    }
}

impl Measures {
    fn new(plan: &LogicalPlan) -> Result<Self> {
        let slot = BatchSlot::default();
        let schema = input_schema(plan);
        let table = Arc::new(BatchSlotTable::new(schema.clone(), slot.clone()));
        let plan = plan
            .clone()
            .transform_up(|node| match node {
                LogicalPlan::TableScan(mut scan) => {
                    scan.source = provider_as_source(table.clone());
                    Ok(Transformed::yes(LogicalPlan::TableScan(scan)))
                }
                _ => Ok(Transformed::no(node)),
            })?
            .data;
        if !plan.schema().fields().last().is_some_and(|f| {
            f.data_type() == &datafusion::arrow::datatypes::DataType::Int64 && !f.is_nullable()
        }) {
            return datafusion::common::plan_err!(
                "Completed stream measures require a non-null INT64 match ordinal"
            );
        }
        Ok(Self {
            slot,
            schema,
            plan,
            physical: None,
        })
    }
    async fn run(&mut self, columns: Vec<ArrayRef>) -> Result<RecordBatch> {
        // Only the immutable planning configuration is shared. The input slot,
        // physical plan and its lease belong to this matcher.
        static STATE: LazyLock<SessionState> =
            LazyLock::new(|| crate::small::small_state(&SessionContext::new().state()));
        let batch = RecordBatch::try_new(self.schema.clone(), columns)?;
        let _clear = Clear(self.slot.clone());
        self.slot.lock().unwrap().push(batch);
        if self.physical.is_none() {
            self.physical = Some(Reusable::new(STATE.create_physical_plan(&self.plan).await?));
        }
        let lease = self
            .physical
            .as_ref()
            .unwrap()
            .take()
            .expect("a machine has exclusive access");
        let result = lease.collect(STATE.task_ctx()).await?;
        let all = concat_batches(&lease.physical().schema(), &result)?;
        let last = all.num_columns() - 1;
        let ordinals = all.column(last).as_primitive::<Int64Type>();
        let order = sort_to_indices(ordinals, None, None)?;
        Ok(take_record_batch(
            &all.project(&(0..last).collect::<Vec<_>>())?,
            &order,
        )?)
    }
}

#[derive(Clone)]
pub(super) struct Checkpoint {
    previous: Vec<(usize, ArrayRef)>,
    pending: Pending,
}
#[derive(Clone)]
enum Pending {
    Live(avenger_datafusion_transforms::match_recognize::live::Live),
    Completed(Resume, VecDeque<RecordBatch>),
}
impl Machine {
    pub(super) fn checkpoint(&self) -> Checkpoint {
        let pending = match &self.output {
            Output::Live { state, .. } => Pending::Live(state.clone()),
            Output::Completed(m) => Pending::Completed(m.matcher.clone(), m.retained.clone()),
        };
        Checkpoint {
            previous: self.previous.clone(),
            pending,
        }
    }
    pub(super) fn restore(&mut self, state: &Checkpoint) {
        self.previous = state.previous.clone();
        match (&mut self.output, &state.pending) {
            (Output::Live { state, .. }, Pending::Live(old)) => *state = old.clone(),
            (Output::Completed(m), Pending::Completed(old, rows)) => {
                m.matcher = old.clone();
                m.retained = rows.clone();
                m.bytes = rows.iter().map(RecordBatch::get_array_memory_size).sum();
            }
            _ => unreachable!("reload verified the recognition mode"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::logical_expr::{LogicalPlanBuilder, lit};

    #[test]
    fn invalid_measure_ordinals_are_rejected_before_running_the_plan() {
        for columns in [
            vec![],
            vec![lit("text")],
            vec![lit(datafusion::scalar::ScalarValue::Int64(None))],
        ] {
            let plan = LogicalPlanBuilder::empty(false)
                .project(columns)
                .unwrap()
                .build()
                .unwrap();
            assert!(Measures::new(&plan).is_err());
        }
    }
}
