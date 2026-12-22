//! One execution per reachable declaration per delivery. Only the optional
//! unread subscription retains output. Edges live for one call to deliver.
use crate::{EventQueue, declaration::Stream};
use datafusion::{
    arrow::{
        array::{AsArray, Int64Array, RecordBatch, RecordBatchOptions},
        compute::{concat_batches, filter, filter_record_batch},
        datatypes::{Schema, SchemaRef},
    },
    common::{Result, plan_err},
    execution::context::ExecutionProps,
    logical_expr::{LogicalPlan, physical_planning_context::PhysicalPlanningContext},
    physical_expr::{PhysicalExpr, create_physical_expr},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

mod merge;
mod partitions;
mod recognition;

pub use partitions::{DEFAULT_MAX_PARTITIONS, partition_key_converter};

pub(super) type Scalar = Arc<dyn PhysicalExpr>;
enum Stage {
    Filter(Scalar),
    Map(SchemaRef, Vec<Scalar>),
}

pub(super) fn compile_scalar(
    expr: &datafusion::logical_expr::Expr,
    schema: &datafusion::common::DFSchemaRef,
) -> Result<Scalar> {
    use datafusion::optimizer::simplify_expressions::{ExprSimplifier, SimplifyContext};
    let props = ExecutionProps::new();
    let context = PhysicalPlanningContext::default();
    // Functions such as COALESCE lower to CASE during scalar
    // simplification. The producer bypasses the relational optimizer.
    let simplify = ExprSimplifier::new(
        SimplifyContext::builder()
            .with_schema(schema.clone())
            .build(),
    );
    let expr = simplify.simplify(simplify.coerce(expr.clone(), schema)?)?;
    create_physical_expr(&expr, schema, &props, &context)
}

pub(super) struct Program(Vec<Stage>);
impl Program {
    fn compile(plan: &LogicalPlan) -> Result<Self> {
        let mut stages = vec![];
        let mut cursor = plan;
        loop {
            match cursor {
                LogicalPlan::TableScan(_) | LogicalPlan::EmptyRelation(_) => break,
                LogicalPlan::Projection(p) => {
                    let exprs = p
                        .expr
                        .iter()
                        .map(|e| compile_scalar(e, p.input.schema()))
                        .collect::<Result<_>>()?;
                    stages.push(Stage::Map(Arc::new(p.schema.as_arrow().clone()), exprs));
                    cursor = &p.input;
                }
                LogicalPlan::Filter(f) => {
                    stages.push(Stage::Filter(compile_scalar(
                        &f.predicate,
                        f.input.schema(),
                    )?));
                    cursor = &f.input;
                }
                _ => return plan_err!("Invalid event stream operation: {}", cursor.display()),
            }
        }
        stages.reverse();
        Ok(Self(stages))
    }

    pub(super) fn compile_projections(plan: &LogicalPlan, context: &str) -> Result<Self> {
        let mut stages = vec![];
        let mut cursor = plan;
        loop {
            match cursor {
                LogicalPlan::TableScan(_) | LogicalPlan::EmptyRelation(_) => break,
                LogicalPlan::Projection(p) => {
                    let exprs = p
                        .expr
                        .iter()
                        .map(|e| compile_scalar(e, p.input.schema()))
                        .collect::<Result<_>>()?;
                    stages.push(Stage::Map(Arc::new(p.schema.as_arrow().clone()), exprs));
                    cursor = &p.input;
                }
                _ => {
                    return plan_err!(
                        "{context} allow projections only, found: {}",
                        cursor.display()
                    );
                }
            }
        }
        stages.reverse();
        Ok(Self(stages))
    }

    pub(super) fn compile_above_aggregate(
        plan: &LogicalPlan,
    ) -> Result<(Self, &datafusion::logical_expr::Aggregate)> {
        let mut stages = vec![];
        let mut cursor = plan;
        let aggregate = loop {
            match cursor {
                LogicalPlan::Aggregate(agg) => break agg,
                LogicalPlan::Projection(p) => {
                    let exprs = p
                        .expr
                        .iter()
                        .map(|e| compile_scalar(e, p.input.schema()))
                        .collect::<Result<_>>()?;
                    stages.push(Stage::Map(Arc::new(p.schema.as_arrow().clone()), exprs));
                    cursor = &p.input;
                }
                _ => {
                    return plan_err!(
                        "Live stream measures require projections over one aggregate, found: {}",
                        cursor.display()
                    );
                }
            }
        };
        stages.reverse();
        Ok((Self(stages), aggregate))
    }
    fn apply(&self, mut rows: Rows) -> Result<Option<Rows>> {
        if rows.batch.num_rows() == 0 {
            return Ok(None);
        }
        for stage in &self.0 {
            let n = rows.batch.num_rows();
            match stage {
                Stage::Map(schema, exprs) => {
                    let arrays = exprs
                        .iter()
                        .map(|e| e.evaluate(&rows.batch)?.into_array(n))
                        .collect::<Result<_>>()?;
                    rows.batch = RecordBatch::try_new_with_options(
                        schema.clone(),
                        arrays,
                        &RecordBatchOptions::new().with_row_count(Some(n)),
                    )?;
                }
                Stage::Filter(expr) => {
                    let mask = expr.evaluate(&rows.batch)?.into_array(n)?;
                    let mask = mask.as_boolean();
                    if mask.true_count() == 0 {
                        return Ok(None);
                    }
                    if mask.true_count() != n {
                        rows.batch = filter_record_batch(&rows.batch, mask)?;
                        rows.host = filter(&rows.host, mask)?
                            .as_primitive::<datafusion::arrow::datatypes::Int64Type>()
                            .clone();
                    }
                }
            }
        }
        Ok(Some(rows))
    }
}

#[derive(Clone, Debug)]
struct Rows {
    batch: RecordBatch,
    host: Int64Array,
}

/// A source can lose its machine on failure without advancing its sequence.
pub struct Producer {
    pub spec: Arc<Stream>,
    pub log: EventQueue,
    inputs: Vec<Arc<Producer>>,
    machine: Option<futures::lock::Mutex<Option<recognition::Machine>>>,
    program: Program,
    merge: Option<merge::Merge>,
    fault: OnceLock<Arc<str>>,
    executions: AtomicU64,
}

#[derive(Default)]
pub struct Producers(HashMap<String, Arc<Producer>>);
impl Producers {
    pub fn resolve(&mut self, spec: &Arc<Stream>) -> Result<Arc<Producer>> {
        if let Some(found) = self.0.get(&spec.name) {
            return Ok(found.clone());
        }
        let merge = if spec.inputs.len() > 1 {
            if spec.inputs.len() != spec.align.len() {
                return plan_err!("Each MERGE_EVENTS input needs a projection");
            }
            Some(merge::Merge::new(
                spec.recognition.as_ref().map_or(&spec.plan, |m| &m.input),
                &spec.align,
            )?)
        } else {
            None
        };
        let inputs = spec
            .inputs
            .iter()
            .map(|p| self.resolve(p))
            .collect::<Result<_>>()?;
        let Some((seq, fields)) = spec.schema.fields().split_first() else {
            return plan_err!("A stream requires a seq column");
        };
        if seq.name() != crate::SEQ
            || seq.data_type() != &datafusion::arrow::datatypes::DataType::Int64
            || seq.is_nullable()
        {
            return plan_err!("A stream must begin with a non-null INT64 seq");
        }
        let payload = Schema::new(fields.to_vec());
        let source = Arc::new(Producer {
            spec: spec.clone(),
            inputs,
            machine: spec
                .recognition
                .as_ref()
                .map(recognition::Machine::new)
                .transpose()?
                .map(|m| futures::lock::Mutex::new(Some(m))),
            program: Program::compile(&spec.plan)?,
            merge,
            log: EventQueue::new(Arc::new(payload))?,
            fault: OnceLock::new(),
            executions: AtomicU64::new(0),
        });
        self.0.insert(spec.name.clone(), source.clone());
        Ok(source)
    }
}

/// The merge numbers its inputs before filtering. Both that number and the
/// final output `seq` can appear in tables kept across edits.
#[derive(Clone, Copy, Debug)]
pub struct Sequences {
    output: i64,
    next_merged: Option<i64>,
}

impl Producer {
    pub fn sequences(&self) -> Sequences {
        Sequences {
            output: self.log.position(),
            next_merged: self.merge.as_ref().map(merge::Merge::next_seq),
        }
    }

    pub fn resume_at(&self, sequences: Sequences) {
        self.log.resume_at(sequences.output);
        if let (Some(merge), Some(next)) = (&self.merge, sequences.next_merged) {
            merge.set_next_seq(next);
        }
    }

    pub fn inputs(&self) -> &[Arc<Producer>] {
        &self.inputs
    }

    pub fn blocked(&self) -> bool {
        self.fault.get().is_some()
    }
    pub fn fault(&self) -> Option<&str> {
        self.fault.get().map(|f| f.as_ref())
    }
    pub fn executions(&self) -> u64 {
        self.executions.load(Ordering::Relaxed)
    }
    pub fn register(self: &Arc<Self>, order: &mut Vec<Arc<Self>>) {
        if order.iter().any(|s| Arc::ptr_eq(s, self)) {
            return;
        }
        for parent in &self.inputs {
            parent.register(order)
        }
        order.push(self.clone());
    }

    async fn run(&self, raw: &Rows, results: &HashMap<&str, Rows>) -> Result<Option<Rows>> {
        let input = match &self.merge {
            Some(merge) => merge.apply(
                self.inputs
                    .iter()
                    .map(|p| results.get(p.spec.name.as_str()).cloned()),
            )?,
            None => match self.inputs.first() {
                None => Some(raw.clone()),
                Some(parent) => results.get(parent.spec.name.as_str()).cloned(),
            },
        };
        let Some(input) = input else { return Ok(None) };
        self.executions.fetch_add(1, Ordering::Relaxed);
        let input = if let Some(machine) = &self.machine {
            let mut state = machine.lock().await;
            let Some(output) = state
                .as_mut()
                .expect("a healthy matcher")
                .apply(input)
                .await?
            else {
                return Ok(None);
            };
            output
        } else {
            input
        };
        let Some(mut rows) = self.program.apply(input)? else {
            return Ok(None);
        };
        rows.batch = self.log.append_numbered(rows.batch)?;
        Ok(Some(rows))
    }
}

/// Run sources in topological order. A failure propagates even through a
/// silent branch. Publish a source only after its entire delivery succeeds.
pub async fn deliver(order: &[Arc<Producer>], frames: &[RecordBatch]) -> Result<bool> {
    if order.is_empty() || frames.iter().all(|frame| frame.num_rows() == 0) {
        return Ok(false);
    }
    let batch = if frames.len() == 1 {
        frames[0].clone()
    } else {
        concat_batches(&frames[0].schema(), frames)?
    };
    let Some(host) = batch
        .columns()
        .first()
        .and_then(|column| column.as_primitive_opt::<datafusion::arrow::datatypes::Int64Type>())
        .cloned()
    else {
        return plan_err!("Event delivery requires a numbered input");
    };
    let raw = Rows { batch, host };
    let mut results = HashMap::with_capacity(order.len());
    let mut changed = false;
    for source in order {
        if source.blocked() {
            continue;
        }
        if let Some(cause) = source.inputs.iter().find_map(|p| p.fault.get()) {
            let _ = source.fault.set(cause.clone());
            if let Some(m) = &source.machine {
                m.lock().await.take();
            }
            continue;
        }
        match source.run(&raw, &results).await {
            Ok(Some(rows)) => {
                results.insert(source.spec.name.as_str(), rows);
            }
            Ok(None) => (),
            Err(e) => {
                let message = format!(
                    "Event stream {} failed on host events {}..={}: {e}",
                    source.spec.name,
                    raw.host.value(0),
                    raw.host.value(raw.host.len() - 1)
                );
                let _ = source.fault.set(message.into());
                if let Some(m) = &source.machine {
                    m.lock().await.take();
                }
                changed = true;
            }
        }
    }
    Ok(changed)
}
