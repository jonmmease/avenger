//! One execution per reachable declaration per delivery. Only the optional
//! unread subscription retains output. Edges live for one tick's [`Delivery`].
use crate::{
    EventQueue,
    declaration::{Stream, StreamSource},
    provenance::{Provenance, host_origin_array},
};
use datafusion::{
    arrow::{
        array::{Array, AsArray, FixedSizeBinaryArray, RecordBatch, RecordBatchOptions},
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

mod debounce;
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
                        rows.origins = filter(&rows.origins, mask)?.as_fixed_size_binary().clone();
                    }
                }
            }
        }
        Ok(Some(rows))
    }
}

/// Numbered stream rows paired with their composite `(tick_id, pos)` provenance array.
#[derive(Clone, Debug)]
pub struct StreamBatch {
    pub batch: RecordBatch,
    pub origins: FixedSizeBinaryArray,
}

pub(super) type Rows = StreamBatch;

/// Outcome of stepping one [`Producer`] during a [`Delivery`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// No rows were produced on this tick.
    Idle,
    /// One or more rows were appended to the producer's log.
    Produced,
    /// The producer (or an upstream parent) faulted.
    Faulted,
}

/// A source can lose its machine on failure without advancing its sequence.
pub struct Producer {
    pub spec: Arc<Stream>,
    pub log: EventQueue,
    inputs: Vec<Arc<Producer>>,
    machine: Option<futures::lock::Mutex<Option<recognition::Machine>>>,
    debounce: Option<std::sync::Mutex<debounce::Debouncer>>,
    program: Program,
    merge: Option<merge::Merge>,
    fault: OnceLock<Arc<str>>,
    executions: AtomicU64,
}

impl std::fmt::Debug for Producer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Producer")
            .field("name", &self.spec.name)
            .field("source", &self.spec.source)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
pub struct Producers(HashMap<String, Arc<Producer>>);
impl Producers {
    pub fn resolve(&mut self, spec: &Arc<Stream>) -> Result<Arc<Producer>> {
        if let Some(found) = self.0.get(&spec.name) {
            return Ok(found.clone());
        }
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
        let (inputs, merge, machine, debounce, program) = match spec.source {
            StreamSource::Writable | StreamSource::Changes => {
                if !spec.inputs.is_empty()
                    || !spec.align.is_empty()
                    || spec.recognition.is_some()
                    || spec.debounce.is_some()
                {
                    return plan_err!(
                        "Writable or change stream `{}` cannot have derived inputs or matchers",
                        spec.name
                    );
                }
                (vec![], None, None, None, Program(vec![]))
            }
            StreamSource::Derived => {
                if spec.recognition.is_some() && spec.debounce.is_some() {
                    return plan_err!(
                        "Stream `{}` cannot combine MATCH_RECOGNIZE and STREAM_DEBOUNCE",
                        spec.name
                    );
                }
                let merge = if spec.inputs.len() > 1 {
                    if spec.inputs.len() != spec.align.len() {
                        return plan_err!("Each STREAM_MERGE input needs a projection");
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
                let machine = spec
                    .recognition
                    .as_ref()
                    .map(recognition::Machine::new)
                    .transpose()?
                    .map(|m| futures::lock::Mutex::new(Some(m)));
                let debounce = spec
                    .debounce
                    .as_ref()
                    .map(debounce::Debouncer::new)
                    .transpose()?
                    .map(std::sync::Mutex::new);
                let program = Program::compile(&spec.plan)?;
                (inputs, merge, machine, debounce, program)
            }
        };
        let source = Arc::new(Producer {
            spec: spec.clone(),
            inputs,
            machine,
            debounce,
            program,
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
    pub fn source(&self) -> StreamSource {
        self.spec.source
    }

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

    pub fn has_debounce(&self) -> bool {
        self.debounce.is_some()
    }

    pub fn next_deadline(&self) -> Option<std::time::Duration> {
        self.debounce
            .as_ref()
            .and_then(|d| d.lock().ok()?.next_deadline())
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

    /// Append rows with provenance directly to a writable or `STREAM_CHANGES` stream.
    /// Returns `Ok(None)` without advancing `seq` when `payload` has 0 rows.
    pub fn append_with_provenance(
        &self,
        payload: RecordBatch,
        origins: FixedSizeBinaryArray,
    ) -> Result<Option<StreamBatch>> {
        if self.spec.source == StreamSource::Derived {
            return plan_err!(
                "Cannot append directly to derived stream `{}`",
                self.spec.name
            );
        }
        if payload.num_rows() == 0 {
            return Ok(None);
        }
        let batch = self.log.append_with_provenance(payload, origins.clone())?;
        Ok(Some(StreamBatch { batch, origins }))
    }

    async fn run(
        &self,
        raw: Option<&Rows>,
        results: &HashMap<String, Rows>,
        now: Option<std::time::Duration>,
    ) -> Result<Option<Rows>> {
        if self.spec.source != StreamSource::Derived {
            return Ok(results.get(&self.spec.name).cloned());
        }
        let input = match &self.merge {
            Some(merge) => merge.apply(
                self.inputs
                    .iter()
                    .map(|p| results.get(&p.spec.name).cloned()),
            )?,
            None => match self.inputs.first() {
                None => raw.cloned(),
                Some(parent) => results.get(&parent.spec.name).cloned(),
            },
        };
        let input = if let Some(debounce) = &self.debounce {
            let emitted = {
                let mut state = debounce.lock().expect("debounce lock");
                let has_deadline = state.next_deadline().is_some();
                if input.is_none() && !has_deadline {
                    return Ok(None);
                }
                if input.is_some()
                    || state
                        .next_deadline()
                        .is_some_and(|d| now.is_some_and(|t| d <= t))
                {
                    self.executions.fetch_add(1, Ordering::Relaxed);
                }
                state.step(input, now)?
            };
            let Some(emitted) = emitted else {
                return Ok(None);
            };
            emitted
        } else {
            let Some(input) = input else { return Ok(None) };
            self.executions.fetch_add(1, Ordering::Relaxed);
            if let Some(machine) = &self.machine {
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
            }
        };
        let Some(mut rows) = self.program.apply(input)? else {
            return Ok(None);
        };
        rows.batch = self
            .log
            .append_with_provenance(rows.batch, rows.origins.clone())?;
        Ok(Some(rows))
    }
}

/// Per-tick stream propagation context supporting interleaved host events,
/// writable stream appends (`INSERT INTO`), `STREAM_CHANGES` emissions, and
/// derived stream steps in topological DAG order.
#[derive(Default)]
pub struct Delivery {
    raw: Option<StreamBatch>,
    produced: HashMap<String, StreamBatch>,
    now: Option<std::time::Duration>,
}

impl Delivery {
    pub fn new(raw: Option<StreamBatch>) -> Self {
        Self {
            raw,
            produced: HashMap::new(),
            now: None,
        }
    }

    pub fn with_now(mut self, now: Option<std::time::Duration>) -> Self {
        self.now = now;
        self
    }

    /// Build a [`Delivery`] from numbered host `avenger.events` batches at `tick_id`.
    pub fn from_host_frames(frames: &[RecordBatch], tick_id: i64) -> Result<Self> {
        Self::from_host_frames_at(frames, tick_id, None)
    }

    /// Build a [`Delivery`] from numbered host `avenger.events` batches at `tick_id` and clock `now`.
    pub fn from_host_frames_at(
        frames: &[RecordBatch],
        tick_id: i64,
        now: Option<std::time::Duration>,
    ) -> Result<Self> {
        if frames.iter().all(|frame| frame.num_rows() == 0) {
            return Ok(Self::new(None).with_now(now));
        }
        let non_empty: Vec<&RecordBatch> = frames.iter().filter(|f| f.num_rows() > 0).collect();
        let batch = if non_empty.len() == 1 {
            non_empty[0].clone()
        } else {
            concat_batches(&non_empty[0].schema(), non_empty)?
        };
        let Some(host) = batch.columns().first().and_then(|column| {
            column.as_primitive_opt::<datafusion::arrow::datatypes::Int64Type>()
        }) else {
            return plan_err!("Event delivery requires a numbered input");
        };
        let origins = host_origin_array(tick_id, host);
        Ok(Self::new(Some(StreamBatch { batch, origins })).with_now(now))
    }

    /// Append rows to a writable or `STREAM_CHANGES` stream and expose them to
    /// downstream derived streams in this tick. Returns `true` if rows were appended.
    pub fn append_writable(
        &mut self,
        target: &Arc<Producer>,
        payload: RecordBatch,
        origins: FixedSizeBinaryArray,
    ) -> Result<bool> {
        if let Some(batch) = target.append_with_provenance(payload, origins)? {
            self.produced.insert(target.spec.name.clone(), batch);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Whether `name` has produced rows during this tick.
    pub fn has_produced(&self, name: &str) -> bool {
        self.produced.contains_key(name)
    }

    /// Step one derived producer in topological order.
    pub async fn step(&mut self, source: &Arc<Producer>) -> Result<StepOutcome> {
        if source.spec.source != StreamSource::Derived {
            return Ok(if self.produced.contains_key(&source.spec.name) {
                StepOutcome::Produced
            } else {
                StepOutcome::Idle
            });
        }
        if source.blocked() {
            return Ok(StepOutcome::Faulted);
        }
        if let Some(cause) = source.inputs.iter().find_map(|p| p.fault.get()) {
            let _ = source.fault.set(cause.clone());
            if let Some(m) = &source.machine {
                m.lock().await.take();
            }
            return Ok(StepOutcome::Faulted);
        }
        match source
            .run(self.raw.as_ref(), &self.produced, self.now)
            .await
        {
            Ok(Some(rows)) => {
                self.produced.insert(source.spec.name.clone(), rows);
                Ok(StepOutcome::Produced)
            }
            Ok(None) => Ok(StepOutcome::Idle),
            Err(e) => {
                let message = if let Some(raw) = &self.raw
                    && !raw.origins.is_empty()
                {
                    let first = Provenance::decode(raw.origins.value(0));
                    let last = Provenance::decode(raw.origins.value(raw.origins.len() - 1));
                    format!(
                        "Event stream {} failed on host events {}..={}: {e}",
                        source.spec.name, first.pos, last.pos
                    )
                } else {
                    format!("Stream {} failed: {e}", source.spec.name)
                };
                let _ = source.fault.set(message.into());
                if let Some(m) = &source.machine {
                    m.lock().await.take();
                }
                Ok(StepOutcome::Faulted)
            }
        }
    }
}

/// Run derived sources in topological order for host events at `tick_id`.
/// A failure propagates even through a silent branch. Publish a source only after
/// its entire delivery succeeds.
pub async fn deliver_tick(
    order: &[Arc<Producer>],
    frames: &[RecordBatch],
    tick_id: i64,
) -> Result<bool> {
    if order.is_empty() || frames.iter().all(|frame| frame.num_rows() == 0) {
        return Ok(false);
    }
    let mut delivery = Delivery::from_host_frames(frames, tick_id)?;
    let mut faulted = false;
    for source in order {
        if source.blocked() {
            continue;
        }
        let was_blocked = source.inputs.iter().any(|p| p.fault.get().is_some());
        if delivery.step(source).await? == StepOutcome::Faulted && !was_blocked {
            faulted = true;
        }
    }
    Ok(faulted)
}

/// Convenience wrapper for [`deliver_tick`] at tick 0.
pub async fn deliver(order: &[Arc<Producer>], frames: &[RecordBatch]) -> Result<bool> {
    deliver_tick(order, frames, 0).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ORIGIN, Provenance, origin_array};
    use datafusion::{
        arrow::{
            array::{ArrayRef, Int64Array, StringArray},
            datatypes::{DataType, Field},
        },
        datasource::empty::EmptyTable,
        logical_expr::{LogicalPlanBuilder, col},
    };

    fn numbered(fields: Vec<Field>) -> SchemaRef {
        let mut all = vec![Field::new(crate::SEQ, DataType::Int64, false)];
        all.extend(fields);
        Arc::new(Schema::new(all))
    }

    #[tokio::test]
    async fn writable_stream_interleaves_with_merge_and_origin_reads() {
        let a_schema = numbered(vec![Field::new("v", DataType::Utf8, true)]);
        let b_schema = numbered(vec![Field::new("v", DataType::Utf8, true)]);
        let a_spec = Arc::new(Stream::writable("a", a_schema.clone()));
        let b_spec = Arc::new(Stream::writable("b", b_schema.clone()));

        let align_a = LogicalPlanBuilder::scan(
            "a",
            datafusion::datasource::provider_as_source(Arc::new(EmptyTable::new(a_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("v")])
        .unwrap()
        .build()
        .unwrap();
        let align_b = LogicalPlanBuilder::scan(
            "b",
            datafusion::datasource::provider_as_source(Arc::new(EmptyTable::new(b_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("v")])
        .unwrap()
        .build()
        .unwrap();
        let merged_plan = LogicalPlanBuilder::scan(
            "m",
            datafusion::datasource::provider_as_source(Arc::new(EmptyTable::new(a_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("v")])
        .unwrap()
        .build()
        .unwrap();

        let merged_spec = Arc::new(Stream {
            name: "merged".into(),
            source: StreamSource::Derived,
            inputs: vec![a_spec.clone(), b_spec.clone()],
            align: vec![align_a, align_b],
            plan: merged_plan,
            recognition: None,
            debounce: None,
            schema: a_schema.clone(),
        });

        let mut producers = Producers::default();
        let a = producers.resolve(&a_spec).unwrap();
        let b = producers.resolve(&b_spec).unwrap();
        let merged = producers.resolve(&merged_spec).unwrap();
        let cursor = merged.log.subscribe();

        // 0-row append is a no-op.
        let empty = RecordBatch::new_empty(a.log.input_schema());
        let mut delivery = Delivery::new(None);
        assert!(
            !delivery
                .append_writable(&a, empty, origin_array(std::iter::empty()))
                .unwrap()
        );
        assert_eq!(a.log.position(), 0);
        assert_eq!(delivery.step(&merged).await.unwrap(), StepOutcome::Idle);
        assert_eq!(merged.log.position(), 0);

        // Interleave a (pos 10, 12) and b (pos 10, 11) in tick 5; ties break by arg order (a before b).
        let a_batch = RecordBatch::try_new(
            a.log.input_schema(),
            vec![Arc::new(StringArray::from(vec!["a10", "a12"])) as ArrayRef],
        )
        .unwrap();
        let b_batch = RecordBatch::try_new(
            b.log.input_schema(),
            vec![Arc::new(StringArray::from(vec!["b10", "b11"])) as ArrayRef],
        )
        .unwrap();
        let mut delivery = Delivery::new(None);
        assert!(
            delivery
                .append_writable(
                    &a,
                    a_batch,
                    origin_array([Provenance::new(5, 10), Provenance::new(5, 12)])
                )
                .unwrap()
        );
        assert!(
            delivery
                .append_writable(
                    &b,
                    b_batch,
                    origin_array([Provenance::new(5, 10), Provenance::new(5, 11)])
                )
                .unwrap()
        );
        assert_eq!(delivery.step(&merged).await.unwrap(), StepOutcome::Produced);

        let batches = merged
            .log
            .unread_with_origin(cursor, merged.log.position())
            .unwrap();
        assert_eq!(batches.len(), 1);
        let out = &batches[0];
        assert_eq!(out.schema().field(2).name(), ORIGIN);
        let seqs: Vec<i64> = out
            .column(0)
            .as_primitive::<datafusion::arrow::datatypes::Int64Type>()
            .values()
            .to_vec();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        let vals: Vec<&str> = (0..out.num_rows())
            .map(|i| out.column(1).as_string::<i32>().value(i))
            .collect();
        assert_eq!(vals, vec!["a10", "b10", "b11", "a12"]);
        let origs: Vec<Provenance> = (0..out.num_rows())
            .map(|i| Provenance::decode(out.column(2).as_fixed_size_binary().value(i)))
            .collect();
        assert_eq!(
            origs,
            vec![
                Provenance::new(5, 10),
                Provenance::new(5, 10),
                Provenance::new(5, 11),
                Provenance::new(5, 12),
            ]
        );
    }

    #[tokio::test]
    async fn duplicate_merge_inputs_interleave_by_argument_order() {
        let s_schema = numbered(vec![Field::new("n", DataType::Int64, true)]);
        let s_spec = Arc::new(Stream::writable("s", s_schema.clone()));
        let align = LogicalPlanBuilder::scan(
            "s",
            datafusion::datasource::provider_as_source(Arc::new(EmptyTable::new(s_schema.clone()))),
            None,
        )
        .unwrap()
        .project(vec![col("n")])
        .unwrap()
        .build()
        .unwrap();
        let dup_spec = Arc::new(Stream {
            name: "dup".into(),
            source: StreamSource::Derived,
            inputs: vec![s_spec.clone(), s_spec.clone()],
            align: vec![align.clone(), align],
            plan: LogicalPlanBuilder::scan(
                "d",
                datafusion::datasource::provider_as_source(Arc::new(EmptyTable::new(
                    s_schema.clone(),
                ))),
                None,
            )
            .unwrap()
            .project(vec![col("n")])
            .unwrap()
            .build()
            .unwrap(),
            recognition: None,
            debounce: None,
            schema: s_schema,
        });
        let mut producers = Producers::default();
        let s = producers.resolve(&s_spec).unwrap();
        let dup = producers.resolve(&dup_spec).unwrap();
        let cursor = dup.log.subscribe();

        let batch = RecordBatch::try_new(
            s.log.input_schema(),
            vec![Arc::new(Int64Array::from(vec![10, 20])) as ArrayRef],
        )
        .unwrap();
        let mut delivery = Delivery::new(None);
        delivery
            .append_writable(
                &s,
                batch,
                origin_array([Provenance::new(1, 1), Provenance::new(1, 2)]),
            )
            .unwrap();
        assert_eq!(delivery.step(&dup).await.unwrap(), StepOutcome::Produced);
        let out = &dup.log.unread(cursor, dup.log.position()).unwrap()[0];
        let vals: Vec<i64> = out
            .column(1)
            .as_primitive::<datafusion::arrow::datatypes::Int64Type>()
            .values()
            .to_vec();
        assert_eq!(vals, vec![10, 10, 20, 20]);
    }
}
