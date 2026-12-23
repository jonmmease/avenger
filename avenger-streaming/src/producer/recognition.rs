//! DEFINE runs once per surviving row. Completed matches run through a
//! reusable single-partition aggregate plan; live matches step constant-state
//! accumulators per kept row.
use super::{
    Program, Rows, Scalar, compile_scalar,
    partitions::{DEFAULT_MAX_PARTITIONS, PartitionTable, partition_key_converter},
};
use crate::{
    declaration::Recognition,
    provenance::origin_array_from_bytes,
    reuse::{BatchSlot, BatchSlotTable, Reusable},
};
use avenger_datafusion_transforms::match_recognize::{
    Match,
    live::{Live, LiveProgram, LiveScratch, LiveState},
    resume::{Resume, ResumeProgram},
};
use datafusion::{
    arrow::{
        array::{
            Array, ArrayRef, AsArray, FixedSizeBinaryArray, Int64Array, RecordBatch,
            RecordBatchOptions, StringArray, UInt32Array, new_null_array,
        },
        compute::{SortOptions, concat, concat_batches, sort_to_indices, take, take_record_batch},
        datatypes::{DataType, Int64Type, Schema, SchemaRef},
        row::RowConverter,
    },
    common::{
        DataFusionError, Result, ScalarValue, exec_err, plan_err,
        tree_node::{Transformed, TreeNode},
    },
    datasource::provider_as_source,
    execution::SessionState,
    logical_expr::{Accumulator, Expr, LogicalPlan, expr::NullTreatment},
    physical_expr::{
        PhysicalSortExpr,
        aggregate::{AggregateExprBuilder, AggregateFunctionExpr},
    },
    prelude::SessionContext,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock},
};

const BUDGET: usize = 256 * 1024 * 1024;

pub(super) struct Machine {
    pre: Program,
    mode: MachineMode,
}

enum MachineMode {
    Single(SingleMachine),
    Partitioned(Box<PartitionedMachine>),
}

struct SingleMachine {
    flags: Program,
    schema: SchemaRef,
    history: Vec<(usize, ArrayRef)>,
    previous: Vec<(usize, usize)>,
    names: Vec<String>,
    output: Output,
}

enum Output {
    Completed(Box<Completed>),
    Live(Box<LiveOutput>),
}

struct LiveOutput {
    state: Live,
    rows_fed: i64,
    match_number: i64,
    measures: Option<LiveMeasures>,
    accumulators: Option<Vec<Box<dyn Accumulator>>>,
}

struct LiveAggregate {
    expr: Arc<AggregateFunctionExpr>,
    filter: Option<Scalar>,
}

struct LiveMeasures {
    input_schema: SchemaRef,
    pre: Program,
    groups: Vec<Scalar>,
    aggregates: Vec<LiveAggregate>,
    agg_schema: SchemaRef,
    post: Program,
}

struct PreparedLiveMeasures {
    num_rows: usize,
    group_cols: Vec<ArrayRef>,
    all_inputs: Vec<Vec<ArrayRef>>,
    filters: Vec<Option<ArrayRef>>,
}

struct Completed {
    matcher: Resume,
    retained: VecDeque<RecordBatch>,
    bytes: usize,
    measures: Measures,
}

struct PrevSpec {
    /// Distinct tracked input columns: `(input_col_index, data_type, max_offset)`.
    tracked: Vec<(usize, DataType, usize)>,
    /// For each extra `PREV` column in `defined`: `(tracked_slot, offset)`.
    previous: Vec<(usize, usize)>,
}

impl PrevSpec {
    fn from_spec(spec: &Recognition) -> Result<Self> {
        use crate::declaration::MAX_PREV_OFFSET;
        let schema = spec.input.schema();
        let num_fields = schema.fields().len();
        let mut tracked: Vec<(usize, DataType, usize)> = vec![];
        let mut previous = Vec::with_capacity(spec.previous.len());
        for &(col, offset) in &spec.previous {
            if col >= num_fields {
                return plan_err!("PREV refers to a missing stream column");
            }
            if !(1..=MAX_PREV_OFFSET).contains(&offset) {
                return plan_err!(
                    "PREV offset in an event stream must be from 1 to {MAX_PREV_OFFSET}"
                );
            }
            let slot = if let Some(slot) = tracked.iter().position(|(c, _, _)| *c == col) {
                tracked[slot].2 = tracked[slot].2.max(offset);
                slot
            } else {
                tracked.push((col, schema.field(col).data_type().clone(), offset));
                tracked.len() - 1
            };
            previous.push((slot, offset));
        }
        Ok(Self { tracked, previous })
    }

    fn make_empty_history(&self) -> Vec<ArrayRef> {
        self.tracked
            .iter()
            .map(|(_, dt, max_off)| new_null_array(dt, *max_off))
            .collect()
    }
}

struct PartitionedMachine {
    partition: Program,
    converter: RowConverter,
    flags: Program,
    defined_schema: SchemaRef,
    prev: PrevSpec,
    names: Vec<String>,
    output: PartitionedOutput,
}

enum PartitionedOutput {
    Live(Box<PartitionedLive>),
    Completed(Box<PartitionedCompleted>),
}

impl PartitionedOutput {
    fn len(&self) -> usize {
        match self {
            Self::Live(l) => l.table.len(),
            Self::Completed(c) => c.table.len(),
        }
    }

    fn max_partitions(&self) -> usize {
        match self {
            Self::Live(l) => l.table.max_partitions(),
            Self::Completed(c) => c.table.max_partitions(),
        }
    }

    fn contains_key(&self, key: &[u8]) -> bool {
        match self {
            Self::Live(l) => l.table.contains_key(key),
            Self::Completed(c) => c.table.contains_key(key),
        }
    }

    fn slot_index(&self, key: &[u8]) -> Option<usize> {
        match self {
            Self::Live(l) => l.table.slot_index(key),
            Self::Completed(c) => c.table.slot_index(key),
        }
    }

    fn prev_history_by_slot(&self, slot: usize) -> &[ArrayRef] {
        match self {
            Self::Live(l) => &l.table.slot(slot).prev_history,
            Self::Completed(c) => &c.table.slot(slot).prev_history,
        }
    }

    fn prev_history_by_key(&self, key: &[u8]) -> Option<&[ArrayRef]> {
        self.slot_index(key).map(|s| self.prev_history_by_slot(s))
    }

    fn prev_history_mut_by_key(&mut self, key: &[u8]) -> Option<&mut Vec<ArrayRef>> {
        match self {
            Self::Live(l) => l
                .table
                .slot_index(key)
                .map(|s| &mut l.table.slot_mut(s).prev_history),
            Self::Completed(c) => c
                .table
                .slot_index(key)
                .map(|s| &mut c.table.slot_mut(s).prev_history),
        }
    }
}

struct LivePartState {
    state: LiveState,
    rows_fed: i64,
    match_number: i64,
    accumulators: Option<Vec<Box<dyn Accumulator>>>,
    prev_history: Vec<ArrayRef>,
}

impl LivePartState {
    fn new(prev: &PrevSpec) -> Self {
        Self {
            state: LiveState::default(),
            rows_fed: 0,
            match_number: 0,
            accumulators: None,
            prev_history: prev.make_empty_history(),
        }
    }

    fn is_idle(&self) -> bool {
        self.state.is_idle()
    }
}

struct PartitionedLive {
    program: LiveProgram,
    scratch: LiveScratch,
    measures: Option<LiveMeasures>,
    table: PartitionTable<LivePartState>,
}

struct CompletedPartState {
    matcher: Resume,
    retained: VecDeque<RecordBatch>,
    bytes: usize,
    prev_history: Vec<ArrayRef>,
    /// Delivery-local touch epoch index, cleared before `apply_rows` returns.
    active_touch: Option<usize>,
}

impl CompletedPartState {
    fn new(program: &ResumeProgram, prev: &PrevSpec) -> Self {
        Self {
            matcher: Resume::from_program(program.clone()),
            retained: VecDeque::new(),
            bytes: 0,
            prev_history: prev.make_empty_history(),
            active_touch: None,
        }
    }

    fn is_idle(&self) -> bool {
        self.matcher.is_idle()
    }
}

struct PartitionedCompleted {
    program: ResumeProgram,
    measures: Measures,
    table: PartitionTable<CompletedPartState>,
    total_bytes: usize,
    budget: usize,
}

fn is_nested_type(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Struct(_)
            | DataType::List(_)
            | DataType::LargeList(_)
            | DataType::FixedSizeList(_, _)
            | DataType::ListView(_)
            | DataType::LargeListView(_)
            | DataType::Map(_, _)
    )
}

fn row_slice(col: &ArrayRef, row: usize) -> Result<ArrayRef> {
    if is_nested_type(col.data_type()) {
        let taken = take(col, &UInt32Array::from(vec![row as u32]), None)?;
        gc_views(taken)
    } else {
        Ok(col.slice(row, 1))
    }
}

fn has_view_type(data_type: &DataType) -> bool {
    match data_type {
        DataType::Utf8View | DataType::BinaryView => true,
        DataType::List(f)
        | DataType::LargeList(f)
        | DataType::FixedSizeList(f, _)
        | DataType::ListView(f)
        | DataType::LargeListView(f)
        | DataType::Map(f, _) => has_view_type(f.data_type()),
        DataType::Struct(fields) => fields.iter().any(|f| has_view_type(f.data_type())),
        _ => false,
    }
}

/// Compacts `Utf8View` / `BinaryView` buffers so retained history and unsettled rows
/// do not accumulate or pin out-of-line buffers from earlier deliveries.
fn gc_views(array: ArrayRef) -> Result<ArrayRef> {
    use datafusion::arrow::array::{
        FixedSizeListArray, GenericListArray, GenericListViewArray, MapArray, StructArray,
    };
    if !has_view_type(array.data_type()) {
        return Ok(array);
    }
    match array.data_type() {
        DataType::Utf8View => Ok(Arc::new(array.as_string_view().gc())),
        DataType::BinaryView => Ok(Arc::new(array.as_binary_view().gc())),
        DataType::Struct(_) => {
            let s = array.as_struct();
            let cols = s
                .columns()
                .iter()
                .cloned()
                .map(gc_views)
                .collect::<Result<Vec<_>>>()?;
            Ok(Arc::new(StructArray::try_new(
                s.fields().clone(),
                cols,
                s.nulls().cloned(),
            )?))
        }
        DataType::List(field) => {
            let l = array.as_list::<i32>();
            let values = gc_views(l.values().clone())?;
            Ok(Arc::new(GenericListArray::<i32>::try_new(
                field.clone(),
                l.offsets().clone(),
                values,
                l.nulls().cloned(),
            )?))
        }
        DataType::LargeList(field) => {
            let l = array.as_list::<i64>();
            let values = gc_views(l.values().clone())?;
            Ok(Arc::new(GenericListArray::<i64>::try_new(
                field.clone(),
                l.offsets().clone(),
                values,
                l.nulls().cloned(),
            )?))
        }
        DataType::FixedSizeList(field, size) => {
            let l = array.as_fixed_size_list();
            let values = gc_views(l.values().clone())?;
            Ok(Arc::new(FixedSizeListArray::try_new(
                field.clone(),
                *size,
                values,
                l.nulls().cloned(),
            )?))
        }
        DataType::ListView(field) => {
            let l = array.as_list_view::<i32>();
            let values = gc_views(l.values().clone())?;
            Ok(Arc::new(GenericListViewArray::<i32>::try_new(
                field.clone(),
                l.offsets().clone(),
                l.sizes().clone(),
                values,
                l.nulls().cloned(),
            )?))
        }
        DataType::LargeListView(field) => {
            let l = array.as_list_view::<i64>();
            let values = gc_views(l.values().clone())?;
            Ok(Arc::new(GenericListViewArray::<i64>::try_new(
                field.clone(),
                l.offsets().clone(),
                l.sizes().clone(),
                values,
                l.nulls().cloned(),
            )?))
        }
        DataType::Map(field, ordered) => {
            let m = array.as_map();
            let entries = gc_views(Arc::new(m.entries().clone()))?;
            Ok(Arc::new(MapArray::try_new(
                field.clone(),
                m.offsets().clone(),
                entries.as_struct().clone(),
                m.nulls().cloned(),
                *ordered,
            )?))
        }
        _ => Ok(array),
    }
}

fn compact_batch(batch: &RecordBatch) -> Result<RecordBatch> {
    let cols = batch
        .columns()
        .iter()
        .cloned()
        .map(gc_views)
        .collect::<Result<Vec<_>>>()?;
    Ok(RecordBatch::try_new_with_options(
        batch.schema(),
        cols,
        &RecordBatchOptions::new().with_row_count(Some(batch.num_rows())),
    )?)
}

fn input_schema(plan: &LogicalPlan) -> SchemaRef {
    let mut node = plan;
    while let [input] = node.inputs().as_slice() {
        node = input;
    }
    Arc::new(node.schema().as_arrow().clone())
}

fn fields_compatible(scan_schema: &Schema, src_schema: &Schema) -> bool {
    let scan_fields = scan_schema.fields();
    let src_fields = src_schema.fields();
    scan_fields.len() == src_fields.len()
        && scan_fields
            .iter()
            .zip(src_fields.iter())
            .all(|(s, i)| s.data_type() == i.data_type() && (s.is_nullable() || !i.is_nullable()))
}

impl Machine {
    pub(super) fn new(spec: &Recognition) -> Result<Self> {
        Self::new_with_limits(spec, DEFAULT_MAX_PARTITIONS, BUDGET)
    }

    fn new_with_limits(spec: &Recognition, max_partitions: usize, budget: usize) -> Result<Self> {
        let pre = Program::compile(&spec.input)?;
        let prev = PrevSpec::from_spec(spec)?;
        let payload_schema = spec.input.schema().as_arrow();
        let mode = match &spec.partition {
            None => {
                let history = prev
                    .tracked
                    .iter()
                    .map(|(col, dt, max_off)| (*col, new_null_array(dt, *max_off)))
                    .collect();
                MachineMode::Single(SingleMachine {
                    flags: Program::compile(&spec.defined)?,
                    schema: input_schema(&spec.defined),
                    history,
                    previous: prev.previous,
                    names: spec.names.clone(),
                    output: match &spec.output {
                        crate::declaration::MatchOutput::Completed(plan) => {
                            Output::Completed(Box::new(Completed {
                                matcher: Resume::new(&spec.pattern)
                                    .map_err(DataFusionError::Plan)?,
                                retained: VecDeque::new(),
                                bytes: 0,
                                measures: Measures::new(plan, Some((payload_schema, None)))?,
                            }))
                        }
                        crate::declaration::MatchOutput::Live(plan) => {
                            let measures = plan
                                .as_ref()
                                .map(|p| LiveMeasures::new(p, payload_schema))
                                .transpose()?;
                            let accumulators = measures
                                .as_ref()
                                .filter(|m| m.has_aggregates())
                                .map(|m| m.create_accumulators())
                                .transpose()?;
                            Output::Live(Box::new(LiveOutput {
                                state: Live::new(&spec.pattern)
                                    .map_err(|e| DataFusionError::Plan(e.to_string()))?,
                                rows_fed: 0,
                                match_number: 0,
                                measures,
                                accumulators,
                            }))
                        }
                    },
                })
            }
            Some(part_plan) => {
                let part_in_schema = input_schema(part_plan);
                if !fields_compatible(&part_in_schema, payload_schema) {
                    return plan_err!(
                        "Stream PARTITION BY input schema disagrees with matcher input"
                    );
                }
                let partition =
                    Program::compile_projections(part_plan, "Stream PARTITION BY expressions")?;
                let part_out_schema = part_plan.schema().as_arrow();
                let converter = partition_key_converter(part_out_schema)?;
                let output = match &spec.output {
                    crate::declaration::MatchOutput::Live(plan) => {
                        let program = LiveProgram::new(&spec.pattern)
                            .map_err(|e| DataFusionError::Plan(e.to_string()))?;
                        let scratch = program.scratch();
                        let measures = plan
                            .as_ref()
                            .map(|p| LiveMeasures::new(p, payload_schema))
                            .transpose()?;
                        PartitionedOutput::Live(Box::new(PartitionedLive {
                            program,
                            scratch,
                            measures,
                            table: PartitionTable::new(max_partitions)?,
                        }))
                    }
                    crate::declaration::MatchOutput::Completed(plan) => {
                        let program =
                            ResumeProgram::compile(&spec.pattern).map_err(DataFusionError::Plan)?;
                        PartitionedOutput::Completed(Box::new(PartitionedCompleted {
                            program,
                            measures: Measures::new(
                                plan,
                                Some((payload_schema, Some(part_out_schema))),
                            )?,
                            table: PartitionTable::new(max_partitions)?,
                            total_bytes: 0,
                            budget,
                        }))
                    }
                };
                MachineMode::Partitioned(Box::new(PartitionedMachine {
                    partition,
                    converter,
                    flags: Program::compile(&spec.defined)?,
                    defined_schema: input_schema(&spec.defined),
                    prev,
                    names: spec.names.clone(),
                    output,
                }))
            }
        };
        Ok(Self { pre, mode })
    }

    pub(super) async fn apply(&mut self, input: Rows) -> Result<Option<Rows>> {
        let Some(rows) = self.pre.apply(input)? else {
            return Ok(None);
        };
        match &mut self.mode {
            MachineMode::Single(single) => single.apply(rows).await,
            MachineMode::Partitioned(part) => part.apply(rows).await,
        }
    }
}

impl SingleMachine {
    fn conditions(&mut self, rows: &Rows) -> Result<RecordBatch> {
        let n = rows.batch.num_rows();
        let mut columns = rows.batch.columns().to_vec();
        for &(slot, offset) in &self.previous {
            let (col_index, history) = &self.history[slot];
            let current = rows.batch.column(*col_index);
            let max_offset = history.len();
            let shifted = if n >= offset {
                concat(&[
                    history.slice(max_offset - offset, offset).as_ref(),
                    current.slice(0, n - offset).as_ref(),
                ])?
            } else {
                history.slice(max_offset - offset, n)
            };
            columns.push(shifted);
        }
        for (col_index, history) in &mut self.history {
            let current = rows.batch.column(*col_index);
            let max_offset = history.len();
            let updated = if n >= max_offset {
                let indices = UInt32Array::from_iter_values((n - max_offset) as u32..n as u32);
                take(current, &indices, None)?
            } else {
                concat(&[history.slice(n, max_offset - n).as_ref(), current.as_ref()])?
            };
            *history = gc_views(updated)?;
        }
        let input = Rows {
            batch: RecordBatch::try_new(self.schema.clone(), columns)?,
            origins: rows.origins.clone(),
        };
        match self.flags.apply(input)? {
            Some(flags) if flags.batch.num_rows() == n => Ok(flags.batch),
            _ => exec_err!("DEFINE must preserve all stream rows"),
        }
    }

    async fn apply(&mut self, rows: Rows) -> Result<Option<Rows>> {
        let flags = self.conditions(&rows)?;
        match &mut self.output {
            Output::Completed(m) => m.apply(rows, flags, &self.names).await,
            Output::Live(live) => live.apply(rows, flags, &self.names),
        }
    }
}

impl PartitionedMachine {
    async fn apply(&mut self, rows: Rows) -> Result<Option<Rows>> {
        let n = rows.batch.num_rows();
        let Some(part_rows) = self.partition.apply(rows.clone())? else {
            return exec_err!("Stream PARTITION BY must preserve all stream rows");
        };
        if part_rows.batch.num_rows() != n {
            return exec_err!("Stream PARTITION BY must preserve all stream rows");
        }
        let key_rows = self.converter.convert_columns(part_rows.batch.columns())?;

        if self.prev.previous.is_empty() {
            let flags = match self.flags.apply(rows.clone())? {
                Some(flags) if flags.batch.num_rows() == n => flags.batch,
                _ => return exec_err!("DEFINE must preserve all stream rows"),
            };
            let keys: Vec<&[u8]> = (0..n).map(|i| key_rows.row(i).data()).collect();
            return match &mut self.output {
                PartitionedOutput::Live(live) => {
                    live.apply_rows(&rows, &keys, &flags, &self.names, &self.prev)
                }
                PartitionedOutput::Completed(comp) => {
                    comp.apply_rows(
                        &rows,
                        &part_rows.batch,
                        &keys,
                        &flags,
                        &self.names,
                        &self.prev,
                    )
                    .await
                }
            };
        }

        // Count distinct new keys absent from the table to decide whether eviction can occur.
        let mut distinct_new: HashSet<&[u8]> = HashSet::new();
        for i in 0..n {
            let k = key_rows.row(i).data();
            if !self.output.contains_key(k) {
                distinct_new.insert(k);
            }
        }

        if self.output.len() + distinct_new.len() <= self.output.max_partitions() {
            // Vectorized fast path: no eviction can occur during this delivery.
            let mut key_to_group: HashMap<&[u8], usize> = HashMap::new();
            let mut group_keys: Vec<&[u8]> = Vec::new();
            let mut group_rows: Vec<Vec<usize>> = Vec::new();
            let mut existing_slots: Vec<Option<usize>> = Vec::new();
            let keys: Vec<&[u8]> = (0..n).map(|i| key_rows.row(i).data()).collect();
            for (i, &k) in keys.iter().enumerate() {
                let g = *key_to_group.entry(k).or_insert_with(|| {
                    let g = group_rows.len();
                    group_keys.push(k);
                    group_rows.push(Vec::new());
                    existing_slots.push(self.output.slot_index(k));
                    g
                });
                group_rows[g].push(i);
            }

            let mut shifted_cols: Vec<Option<ArrayRef>> = vec![None; self.prev.previous.len()];
            for (t, &(col_index, ref dt, max_off)) in self.prev.tracked.iter().enumerate() {
                let current = rows.batch.column(col_index);
                let mut pool_refs: Vec<&dyn Array> = vec![current.as_ref()];
                let mut cursor = n;
                let mut hist_base = vec![0usize; group_rows.len()];
                let mut needs_nulls = false;
                for (g, slot_opt) in existing_slots.iter().enumerate() {
                    if let Some(slot_id) = slot_opt {
                        hist_base[g] = cursor;
                        pool_refs.push(self.output.prev_history_by_slot(*slot_id)[t].as_ref());
                        cursor += max_off;
                    } else {
                        needs_nulls = true;
                    }
                }
                let nulls = needs_nulls.then(|| new_null_array(dt, max_off));
                if let Some(ref null_arr) = nulls {
                    let nulls_base = cursor;
                    pool_refs.push(null_arr.as_ref());
                    for (g, slot_opt) in existing_slots.iter().enumerate() {
                        if slot_opt.is_none() {
                            hist_base[g] = nulls_base;
                        }
                    }
                }
                let pool = concat(&pool_refs)?;
                for (prev_idx, &(tracked_slot, offset)) in self.prev.previous.iter().enumerate() {
                    if tracked_slot != t {
                        continue;
                    }
                    let mut indices = vec![0u32; n];
                    for (g, rows_g) in group_rows.iter().enumerate() {
                        for (pos, &row_idx) in rows_g.iter().enumerate() {
                            indices[row_idx] = if pos >= offset {
                                rows_g[pos - offset] as u32
                            } else {
                                (hist_base[g] + (max_off - offset) + pos) as u32
                            };
                        }
                    }
                    shifted_cols[prev_idx] = Some(take(&pool, &UInt32Array::from(indices), None)?);
                }
            }

            let mut def_cols = rows.batch.columns().to_vec();
            for col in shifted_cols {
                def_cols.push(col.expect("every previous column populated"));
            }
            let def_input = Rows {
                batch: RecordBatch::try_new(self.defined_schema.clone(), def_cols)?,
                origins: rows.origins.clone(),
            };
            let flags = match self.flags.apply(def_input)? {
                Some(flags) if flags.batch.num_rows() == n => flags.batch,
                _ => return exec_err!("DEFINE must preserve all stream rows"),
            };

            let out = match &mut self.output {
                PartitionedOutput::Live(live) => {
                    live.apply_rows(&rows, &keys, &flags, &self.names, &self.prev)?
                }
                PartitionedOutput::Completed(comp) => {
                    comp.apply_rows(
                        &rows,
                        &part_rows.batch,
                        &keys,
                        &flags,
                        &self.names,
                        &self.prev,
                    )
                    .await?
                }
            };

            // Update each touched partition's carried PREV history (no eviction occurred).
            for (g, rows_g) in group_rows.iter().enumerate() {
                let hist = self
                    .output
                    .prev_history_mut_by_key(group_keys[g])
                    .expect("no eviction in vectorized PREV path");
                let m = rows_g.len();
                for (t, &(col_index, _, max_off)) in self.prev.tracked.iter().enumerate() {
                    let current = rows.batch.column(col_index);
                    let updated = if m >= max_off {
                        let idx = UInt32Array::from_iter_values(
                            rows_g[m - max_off..].iter().map(|&r| r as u32),
                        );
                        take(current, &idx, None)?
                    } else {
                        let idx = UInt32Array::from_iter_values(rows_g.iter().map(|&r| r as u32));
                        let tail = take(current, &idx, None)?;
                        concat(&[hist[t].slice(m, max_off - m).as_ref(), tail.as_ref()])?
                    };
                    hist[t] = gc_views(updated)?;
                }
            }

            return Ok(out);
        }

        // Row-by-row fallback when eviction may happen mid-batch while PREV is active,
        // preserving exact chunking invariance with single-row deliveries.
        let mut out_batches: Vec<RecordBatch> = Vec::new();
        let mut out_origins: Vec<FixedSizeBinaryArray> = Vec::new();
        for i in 0..n {
            let key = key_rows.row(i);
            let key_bytes = key.as_ref();
            let row_i = Rows {
                batch: rows.batch.slice(i, 1),
                origins: rows.origins.slice(i, 1),
            };
            let mut def_cols = row_i.batch.columns().to_vec();
            let existing_hist = self.output.prev_history_by_key(key_bytes);
            for &(tracked_slot, offset) in &self.prev.previous {
                let (_, ref dt, max_off) = self.prev.tracked[tracked_slot];
                let shifted = match existing_hist {
                    Some(hist) => hist[tracked_slot].slice(max_off - offset, 1),
                    None => new_null_array(dt, 1),
                };
                def_cols.push(shifted);
            }
            let def_input = Rows {
                batch: RecordBatch::try_new(self.defined_schema.clone(), def_cols)?,
                origins: row_i.origins.clone(),
            };
            let flags = match self.flags.apply(def_input)? {
                Some(flags) if flags.batch.num_rows() == 1 => flags.batch,
                _ => return exec_err!("DEFINE must preserve all stream rows"),
            };
            let one_key = [key_bytes];
            let emitted = match &mut self.output {
                PartitionedOutput::Live(live) => {
                    live.apply_rows(&row_i, &one_key, &flags, &self.names, &self.prev)?
                }
                PartitionedOutput::Completed(comp) => {
                    let part_i = part_rows.batch.slice(i, 1);
                    comp.apply_rows(&row_i, &part_i, &one_key, &flags, &self.names, &self.prev)
                        .await?
                }
            };
            // Update this row's partition PREV history using `take` + `gc_views` so
            // even `max_offset == 1` never pins the delivery batch buffers.
            let hist = self
                .output
                .prev_history_mut_by_key(key_bytes)
                .expect("just-routed key present in table");
            let one_idx = UInt32Array::from(vec![i as u32]);
            for (t, &(col_index, _, max_off)) in self.prev.tracked.iter().enumerate() {
                let one_val = take(rows.batch.column(col_index), &one_idx, None)?;
                let updated = if max_off == 1 {
                    one_val
                } else {
                    concat(&[hist[t].slice(1, max_off - 1).as_ref(), one_val.as_ref()])?
                };
                hist[t] = gc_views(updated)?;
            }
            if let Some(emitted) = emitted {
                out_batches.push(emitted.batch);
                out_origins.push(emitted.origins);
            }
        }
        if out_batches.is_empty() {
            return Ok(None);
        }
        if out_batches.len() == 1 {
            return Ok(Some(Rows {
                batch: out_batches.pop().unwrap(),
                origins: out_origins.pop().unwrap(),
            }));
        }
        let batch = concat_batches(&out_batches[0].schema(), &out_batches)?;
        let origin_refs: Vec<&dyn Array> = out_origins.iter().map(|h| h as &dyn Array).collect();
        let origins = concat(&origin_refs)?.as_fixed_size_binary().clone();
        Ok(Some(Rows { batch, origins }))
    }
}

impl LiveOutput {
    fn apply(&mut self, rows: Rows, flags: RecordBatch, names: &[String]) -> Result<Option<Rows>> {
        let mut kept = vec![];
        let mut positions = vec![];
        let mut numbers = vec![];
        let mut labels = vec![];
        let mut started = vec![];
        let track = self.measures.is_some();
        for i in 0..rows.batch.num_rows() {
            self.rows_fed += 1;
            if let Some((v, is_start)) = self
                .state
                .feed(|v| flags.column(v).is_valid(i) && flags.column(v).as_boolean().value(i))
            {
                if is_start {
                    self.match_number += 1;
                }
                kept.push(i as u32);
                if track {
                    positions.push(self.rows_fed);
                    numbers.push(self.match_number);
                    labels.push(names[v].as_str());
                    started.push(is_start);
                }
            }
        }
        if kept.is_empty() {
            return Ok(None);
        }
        let indices = UInt32Array::from(kept);
        let origins = take(&rows.origins, &indices, None)?
            .as_fixed_size_binary()
            .clone();
        let mut batch = take_record_batch(&rows.batch, &indices)?;
        if let Some(measures) = &self.measures {
            let mut prepared = measures.prepare(&batch, &origins, positions, numbers, labels)?;
            if measures.has_aggregates() {
                let mut out_scalars: Vec<Vec<ScalarValue>> = (0..measures.aggregates.len())
                    .map(|_| Vec::with_capacity(prepared.num_rows))
                    .collect();
                for (r, &is_start) in started.iter().enumerate() {
                    measures.step_row(
                        &prepared,
                        r,
                        is_start,
                        &mut self.accumulators,
                        &mut out_scalars,
                    )?;
                }
                for scalars in out_scalars {
                    prepared
                        .group_cols
                        .push(ScalarValue::iter_to_array(scalars)?);
                }
            }
            batch = measures.finish(&batch, &origins, prepared.num_rows, prepared.group_cols)?;
        }
        Ok(Some(Rows { batch, origins }))
    }
}

impl PartitionedLive {
    fn apply_rows(
        &mut self,
        rows: &Rows,
        keys: &[&[u8]],
        flags: &RecordBatch,
        names: &[String],
        prev_spec: &PrevSpec,
    ) -> Result<Option<Rows>> {
        let mut kept = vec![];
        let mut kept_slots = vec![];
        let mut positions = vec![];
        let mut numbers = vec![];
        let mut labels = vec![];
        let mut started = vec![];
        let mut touched_slots = Vec::with_capacity(keys.len());
        let track = self.measures.is_some();

        for (i, &key) in keys.iter().enumerate() {
            let slot_id = self.table.get_or_insert(
                key,
                true,
                || LivePartState::new(prev_spec),
                LivePartState::is_idle,
                |_victim, state| {
                    // Do not clear `state.accumulators` here: an earlier kept row in this
                    // same delivery may still read its pre-eviction accumulator state before
                    // any new key reusing this slot runs with `is_start == true`.
                    state.state.reset();
                    state.rows_fed = 0;
                    state.match_number = 0;
                    state.prev_history = prev_spec.make_empty_history();
                },
            )?;
            touched_slots.push(slot_id);
            let part = self.table.slot_mut(slot_id);
            part.rows_fed += 1;
            if let Some((v, is_start)) =
                self.program.feed(&mut part.state, &mut self.scratch, |v| {
                    flags.column(v).is_valid(i) && flags.column(v).as_boolean().value(i)
                })
            {
                if is_start {
                    part.match_number += 1;
                }
                kept.push(i as u32);
                if track {
                    kept_slots.push(slot_id);
                    positions.push(part.rows_fed);
                    numbers.push(part.match_number);
                    labels.push(names[v].as_str());
                    started.push(is_start);
                }
            }
        }

        if kept.is_empty() {
            for s in touched_slots {
                if self.table.slot(s).is_idle() {
                    self.table.slot_mut(s).accumulators = None;
                }
            }
            return Ok(None);
        }

        let indices = UInt32Array::from(kept);
        let origins = take(&rows.origins, &indices, None)?
            .as_fixed_size_binary()
            .clone();
        let mut batch = take_record_batch(&rows.batch, &indices)?;
        if let Some(measures) = &self.measures {
            let mut prepared = measures.prepare(&batch, &origins, positions, numbers, labels)?;
            if measures.has_aggregates() {
                let mut out_scalars: Vec<Vec<ScalarValue>> = (0..measures.aggregates.len())
                    .map(|_| Vec::with_capacity(prepared.num_rows))
                    .collect();
                for (r, (&is_start, &slot_id)) in started.iter().zip(kept_slots.iter()).enumerate()
                {
                    let slot = self.table.slot_mut(slot_id);
                    measures.step_row(
                        &prepared,
                        r,
                        is_start,
                        &mut slot.accumulators,
                        &mut out_scalars,
                    )?;
                }
                for scalars in out_scalars {
                    prepared
                        .group_cols
                        .push(ScalarValue::iter_to_array(scalars)?);
                }
            }
            batch = measures.finish(&batch, &origins, prepared.num_rows, prepared.group_cols)?;
        }
        for s in touched_slots {
            if self.table.slot(s).is_idle() {
                self.table.slot_mut(s).accumulators = None;
            }
        }
        Ok(Some(Rows { batch, origins }))
    }
}

impl LiveMeasures {
    fn new(plan: &LogicalPlan, payload_schema: &Schema) -> Result<Self> {
        use datafusion::{
            logical_expr::ExprSchemable,
            optimizer::analyzer::{AnalyzerRule, type_coercion::TypeCoercion},
        };
        // Validate pre-coercion aggregate filters are Boolean before TypeCoercion can cast them.
        {
            let (_, raw_agg) = Program::compile_above_aggregate(plan)?;
            let raw_in = raw_agg.input.schema();
            for expr in &raw_agg.aggr_expr {
                let mut inner = expr;
                while let Expr::Alias(a) = inner {
                    inner = &a.expr;
                }
                if let Expr::AggregateFunction(af) = inner
                    && let Some(filter) = &af.params.filter
                    && filter.get_type(raw_in)? != DataType::Boolean
                {
                    return plan_err!("Live stream measure filter must be BOOLEAN");
                }
            }
        }
        let plan = TypeCoercion::new().analyze(plan.clone(), &Default::default())?;
        let (post, agg) = Program::compile_above_aggregate(&plan)?;
        let pre = Program::compile_projections(&agg.input, "Live stream measure inputs")?;
        let input_schema = input_schema(&agg.input);
        let in_fields = input_schema.fields();
        let payload_fields = payload_schema.fields();
        if in_fields.len() != payload_fields.len() + 3
            || in_fields
                .iter()
                .zip(payload_fields.iter())
                .any(|(a, b)| a.data_type() != b.data_type())
            || in_fields[payload_fields.len()].data_type() != &DataType::Int64
            || in_fields[payload_fields.len()].is_nullable()
            || in_fields[payload_fields.len() + 1].data_type() != &DataType::Int64
            || in_fields[payload_fields.len() + 1].is_nullable()
            || in_fields[payload_fields.len() + 2].data_type() != &DataType::Utf8
            || in_fields[payload_fields.len() + 2].is_nullable()
        {
            return plan_err!("Live stream measure input schema disagrees with matcher input");
        }
        let agg_in_df = agg.input.schema();
        let agg_in_arrow = Arc::new(agg_in_df.as_arrow().clone());
        let groups = agg
            .group_expr
            .iter()
            .map(|e| compile_scalar(e, agg_in_df))
            .collect::<Result<Vec<_>>>()?;
        let mut aggregates = Vec::with_capacity(agg.aggr_expr.len());
        for expr in &agg.aggr_expr {
            let mut inner = expr;
            while let Expr::Alias(a) = inner {
                inner = &a.expr;
            }
            let Expr::AggregateFunction(af) = inner else {
                return plan_err!(
                    "Live stream measures require aggregate expressions, found {expr}"
                );
            };
            let name = af.func.name().to_ascii_lowercase();
            let allowed_name = matches!(
                name.as_str(),
                "first_value"
                    | "last_value"
                    | "min"
                    | "max"
                    | "count"
                    | "sum"
                    | "avg"
                    | "first"
                    | "last"
            );
            let ordered_ok = matches!(
                name.as_str(),
                "first_value" | "last_value" | "first" | "last"
            ) || (af.params.order_by.is_empty()
                && af.params.null_treatment.is_none());
            if !allowed_name || af.params.distinct || !ordered_ok {
                return plan_err!(
                    "Disallowed aggregate or modifier in live stream measures: {expr}"
                );
            }
            let args = af
                .params
                .args
                .iter()
                .map(|a| compile_scalar(a, agg_in_df))
                .collect::<Result<Vec<_>>>()?;
            let order_bys = af
                .params
                .order_by
                .iter()
                .map(|s| {
                    Ok(PhysicalSortExpr::new(
                        compile_scalar(&s.expr, agg_in_df)?,
                        SortOptions {
                            descending: !s.asc,
                            nulls_first: s.nulls_first,
                        },
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            let filter = af
                .params
                .filter
                .as_ref()
                .map(|f| compile_scalar(f, agg_in_df))
                .transpose()?;
            if let Some(f) = &filter
                && f.data_type(&agg_in_arrow)? != DataType::Boolean
            {
                return plan_err!("Live stream measure filter must be BOOLEAN");
            }
            let physical = Arc::new(
                AggregateExprBuilder::new(af.func.clone(), args)
                    .schema(agg_in_arrow.clone())
                    .alias(expr.schema_name().to_string())
                    .with_ignore_nulls(matches!(
                        af.params.null_treatment,
                        Some(NullTreatment::IgnoreNulls)
                    ))
                    .order_by(order_bys)
                    .build()?,
            );
            // Validate accumulator construction eagerly at compile time.
            let _ = physical.create_accumulator()?;
            aggregates.push(LiveAggregate {
                expr: physical,
                filter,
            });
        }
        let agg_schema = Arc::new(agg.schema.as_arrow().clone());
        if agg_schema.fields().len() != groups.len() + aggregates.len() {
            return plan_err!("Live stream aggregate schema disagrees with its expressions");
        }
        Ok(Self {
            input_schema,
            pre,
            groups,
            aggregates,
            agg_schema,
            post,
        })
    }

    fn has_aggregates(&self) -> bool {
        !self.aggregates.is_empty()
    }

    fn create_accumulators(&self) -> Result<Vec<Box<dyn Accumulator>>> {
        self.aggregates
            .iter()
            .map(|a| a.expr.create_accumulator())
            .collect()
    }

    fn prepare(
        &self,
        kept_payload: &RecordBatch,
        origins: &FixedSizeBinaryArray,
        positions: Vec<i64>,
        numbers: Vec<i64>,
        labels: Vec<&str>,
    ) -> Result<PreparedLiveMeasures> {
        let mut pre_cols = kept_payload.columns().to_vec();
        pre_cols.push(Arc::new(Int64Array::from(positions)));
        pre_cols.push(Arc::new(Int64Array::from(numbers)));
        pre_cols.push(Arc::new(StringArray::from(labels)));
        let pre_rows = Rows {
            batch: RecordBatch::try_new(self.input_schema.clone(), pre_cols)?,
            origins: origins.clone(),
        };
        let Some(pre_rows) = self.pre.apply(pre_rows)? else {
            return exec_err!("Live stream measures must preserve all kept rows");
        };
        let m = pre_rows.batch.num_rows();
        if m != kept_payload.num_rows() {
            return exec_err!("Live stream measures must preserve all kept rows");
        }
        let mut group_cols = Vec::with_capacity(self.groups.len() + self.aggregates.len());
        for g in &self.groups {
            group_cols.push(g.evaluate(&pre_rows.batch)?.into_array(m)?);
        }
        let mut all_inputs = Vec::with_capacity(self.aggregates.len());
        let mut filters = Vec::with_capacity(self.aggregates.len());
        for a in &self.aggregates {
            let mut inputs =
                Vec::with_capacity(a.expr.expressions().len() + a.expr.order_bys().len());
            for e in a.expr.expressions() {
                inputs.push(e.evaluate(&pre_rows.batch)?.into_array(m)?);
            }
            for s in a.expr.order_bys() {
                inputs.push(s.expr.evaluate(&pre_rows.batch)?.into_array(m)?);
            }
            all_inputs.push(inputs);
            let filter = a
                .filter
                .as_ref()
                .map(|f| f.evaluate(&pre_rows.batch)?.into_array(m))
                .transpose()?;
            filters.push(filter);
        }
        Ok(PreparedLiveMeasures {
            num_rows: m,
            group_cols,
            all_inputs,
            filters,
        })
    }

    fn step_row(
        &self,
        prepared: &PreparedLiveMeasures,
        r: usize,
        is_start: bool,
        slot_accs: &mut Option<Vec<Box<dyn Accumulator>>>,
        out_scalars: &mut [Vec<ScalarValue>],
    ) -> Result<()> {
        if is_start || slot_accs.is_none() {
            *slot_accs = Some(self.create_accumulators()?);
        }
        let accs = slot_accs.as_mut().expect("accumulators initialized");
        for k in 0..self.aggregates.len() {
            let pass = prepared.filters[k].as_ref().is_none_or(|f| {
                let mask = f.as_boolean();
                mask.is_valid(r) && mask.value(r)
            });
            if pass {
                let slices: Vec<ArrayRef> = prepared.all_inputs[k]
                    .iter()
                    .map(|col| row_slice(col, r))
                    .collect::<Result<_>>()?;
                accs[k].update_batch(&slices)?;
            }
            out_scalars[k].push(accs[k].evaluate()?);
        }
        Ok(())
    }

    fn finish(
        &self,
        kept_payload: &RecordBatch,
        origins: &FixedSizeBinaryArray,
        m: usize,
        agg_cols: Vec<ArrayRef>,
    ) -> Result<RecordBatch> {
        let agg_batch = RecordBatch::try_new_with_options(
            self.agg_schema.clone(),
            agg_cols,
            &RecordBatchOptions::new().with_row_count(Some(m)),
        )?;
        let Some(post_rows) = self.post.apply(Rows {
            batch: agg_batch,
            origins: origins.clone(),
        })?
        else {
            return exec_err!("Live stream measures must preserve all kept rows");
        };
        let mut fields = kept_payload.schema().fields().to_vec();
        fields.extend(post_rows.batch.schema().fields().iter().cloned());
        let mut columns = kept_payload.columns().to_vec();
        columns.extend(post_rows.batch.columns().iter().cloned());
        Ok(RecordBatch::try_new_with_options(
            Arc::new(Schema::new(fields)),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(m)),
        )?)
    }
}

impl Completed {
    async fn apply(
        &mut self,
        rows: Rows,
        flags: RecordBatch,
        names: &[String],
    ) -> Result<Option<Rows>> {
        let mut matches = vec![];
        let mut origins: Vec<[u8; 16]> = vec![];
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
            let origin: [u8; 16] = rows
                .origins
                .value(i)
                .try_into()
                .expect("16-byte provenance");
            origins.resize(matches.len(), origin);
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
        if batch.num_rows() != origins.len() {
            return exec_err!("Expected one row per settled match");
        }
        Ok(Some(Rows {
            batch,
            origins: origin_array_from_bytes(origins),
        }))
    }
}

impl PartitionedCompleted {
    async fn apply_rows(
        &mut self,
        rows: &Rows,
        part_batch: &RecordBatch,
        keys: &[&[u8]],
        flags: &RecordBatch,
        names: &[String],
        prev_spec: &PrevSpec,
    ) -> Result<Option<Rows>> {
        struct Touched {
            slot: Option<usize>,
            base: usize,
            detached_retained: VecDeque<RecordBatch>,
            batch_indices: Vec<u32>,
        }
        struct SettledMatch {
            touch_id: usize,
            matched: Match,
            origin: [u8; 16],
            settlement: i64,
        }

        let n = rows.batch.num_rows();
        let mut dk_fields = rows.batch.schema().fields().to_vec();
        dk_fields.extend(part_batch.schema().fields().iter().cloned());
        let mut dk_cols = rows.batch.columns().to_vec();
        dk_cols.extend(part_batch.columns().iter().cloned());
        let delivery_with_keys = RecordBatch::try_new_with_options(
            Arc::new(Schema::new(dk_fields)),
            dk_cols,
            &RecordBatchOptions::new().with_row_count(Some(n)),
        )?;

        let mut touched: Vec<Touched> = Vec::new();
        let mut settled_matches: Vec<SettledMatch> = Vec::new();
        let mut next_settlement: i64 = 0;
        let mut part_matches: Vec<Match> = Vec::new();

        let feed_res: Result<()> = (|| {
            for (i, &key) in keys.iter().enumerate() {
                let program = &self.program;
                let total_bytes = &mut self.total_bytes;
                let slot_id = self.table.get_or_insert(
                    key,
                    false,
                    || CompletedPartState::new(program, prev_spec),
                    CompletedPartState::is_idle,
                    |_victim_idx, victim| {
                        *total_bytes = total_bytes
                            .saturating_sub(victim.bytes + victim.matcher.retained_bytes());
                        if let Some(tid) = victim.active_touch.take() {
                            touched[tid].detached_retained = std::mem::take(&mut victim.retained);
                            touched[tid].slot = None;
                        } else {
                            victim.retained.clear();
                        }
                        victim.bytes = 0;
                        victim.matcher = Resume::from_program(program.clone());
                        victim.prev_history = prev_spec.make_empty_history();
                        *total_bytes += victim.matcher.retained_bytes();
                    },
                )?;
                let slot = self.table.slot_mut(slot_id);
                let tid = match slot.active_touch {
                    Some(tid) => tid,
                    None => {
                        let tid = touched.len();
                        touched.push(Touched {
                            slot: Some(slot_id),
                            base: slot.matcher.start(),
                            detached_retained: VecDeque::new(),
                            batch_indices: Vec::new(),
                        });
                        slot.active_touch = Some(tid);
                        tid
                    }
                };
                touched[tid].batch_indices.push(i as u32);

                let meets = flags
                    .columns()
                    .iter()
                    .map(|c| c.is_valid(i) && c.as_boolean().value(i))
                    .collect();
                let before_matcher = slot.matcher.retained_bytes();
                let other = self.total_bytes.saturating_sub(before_matcher);
                if other > self.budget {
                    return exec_err!("Unsettled stream matches exceeded their memory budget");
                }
                part_matches.clear();
                slot.matcher
                    .feed(meets, &mut part_matches, self.budget - other)
                    .map_err(|message| DataFusionError::Execution(message.into()))?;
                self.total_bytes = other + slot.matcher.retained_bytes();
                let origin: [u8; 16] = rows
                    .origins
                    .value(i)
                    .try_into()
                    .expect("16-byte provenance");
                for m in part_matches.drain(..) {
                    let settlement = next_settlement;
                    next_settlement += 1;
                    settled_matches.push(SettledMatch {
                        touch_id: tid,
                        matched: m,
                        origin,
                        settlement,
                    });
                }
            }
            Ok(())
        })();
        if let Err(err) = feed_res {
            for t in touched {
                if let Some(slot_id) = t.slot {
                    self.table.slot_mut(slot_id).active_touch = None;
                }
            }
            return Err(err);
        }

        let mut needs_payload = vec![false; touched.len()];
        for sm in &settled_matches {
            needs_payload[sm.touch_id] = true;
        }

        let mut tid_bases = Vec::with_capacity(touched.len());
        let mut combined_pieces: Vec<RecordBatch> = Vec::new();
        let mut tid_offsets: Vec<usize> = vec![0; touched.len()];
        let mut combined_cursor = 0usize;

        for (tid, t) in touched.into_iter().enumerate() {
            tid_bases.push(t.base);
            let need = needs_payload[tid];
            if let Some(slot_id) = t.slot {
                let slot = self.table.slot_mut(slot_id);
                slot.active_touch = None;
                let mut rem = slot.matcher.start() - t.base;
                let mut pieces: Vec<RecordBatch> = Vec::new();
                while rem > 0 && !slot.retained.is_empty() {
                    let batch = slot.retained.pop_front().expect("non-empty retained");
                    let sz = batch.get_array_memory_size();
                    slot.bytes -= sz;
                    self.total_bytes -= sz;
                    let consumed = rem.min(batch.num_rows());
                    if need {
                        pieces.push(batch.slice(0, consumed));
                    }
                    if consumed < batch.num_rows() {
                        let remaining = batch.num_rows() - consumed;
                        let rest = if remaining < consumed {
                            compact_batch(&take_record_batch(
                                &batch,
                                &UInt32Array::from_iter_values(
                                    consumed as u32..batch.num_rows() as u32,
                                ),
                            )?)?
                        } else {
                            batch.slice(consumed, remaining)
                        };
                        let rsz = rest.get_array_memory_size();
                        slot.bytes += rsz;
                        self.total_bytes += rsz;
                        slot.retained.push_front(rest);
                    }
                    rem -= consumed;
                }
                debug_assert!(rem <= t.batch_indices.len());
                if rem > 0 && need {
                    let idx = UInt32Array::from_iter_values(t.batch_indices[..rem].iter().copied());
                    pieces.push(take_record_batch(&delivery_with_keys, &idx)?);
                }
                if rem < t.batch_indices.len() {
                    let idx = UInt32Array::from_iter_values(t.batch_indices[rem..].iter().copied());
                    let tail = compact_batch(&take_record_batch(&delivery_with_keys, &idx)?)?;
                    let tsz = tail.get_array_memory_size();
                    slot.bytes += tsz;
                    self.total_bytes += tsz;
                    slot.retained.push_back(tail);
                }
                if need && !pieces.is_empty() {
                    tid_offsets[tid] = combined_cursor;
                    for p in pieces {
                        combined_cursor += p.num_rows();
                        combined_pieces.push(p);
                    }
                }
            } else if need {
                tid_offsets[tid] = combined_cursor;
                for p in t.detached_retained {
                    combined_cursor += p.num_rows();
                    combined_pieces.push(p);
                }
                if !t.batch_indices.is_empty() {
                    let idx = UInt32Array::from(t.batch_indices);
                    let batch = take_record_batch(&delivery_with_keys, &idx)?;
                    combined_cursor += batch.num_rows();
                    combined_pieces.push(batch);
                }
            }
        }

        if self.total_bytes > self.budget {
            return exec_err!("Unsettled stream matches exceeded their memory budget");
        }
        if settled_matches.is_empty() {
            return Ok(None);
        }

        let combined_payload = concat_batches(&delivery_with_keys.schema(), &combined_pieces)?;
        let mut indices = vec![];
        let mut positions = vec![];
        let mut numbers = vec![];
        let mut classes = vec![];
        let mut settlements = vec![];
        let mut origins: Vec<[u8; 16]> = Vec::with_capacity(settled_matches.len());
        for sm in settled_matches {
            let payload_base = tid_offsets[sm.touch_id];
            let t_base = tid_bases[sm.touch_id];
            for (j, label) in sm.matched.variables.into_iter().enumerate() {
                let row = sm.matched.start + j;
                indices.push((payload_base + (row - t_base)) as u32);
                positions.push((row + 1) as i64);
                numbers.push(sm.matched.number as i64);
                classes.push(names[label].as_str());
                settlements.push(sm.settlement);
            }
            origins.push(sm.origin);
        }
        let mut columns = take_record_batch(&combined_payload, &UInt32Array::from(indices))?
            .columns()
            .to_vec();
        columns.push(Arc::new(Int64Array::from(positions)));
        columns.push(Arc::new(Int64Array::from(numbers)));
        columns.push(Arc::new(StringArray::from(classes)));
        columns.push(Arc::new(Int64Array::from(settlements)));
        let batch = self.measures.run(columns).await?;
        if batch.num_rows() != origins.len() {
            return exec_err!("Expected one row per settled match");
        }
        Ok(Some(Rows {
            batch,
            origins: origin_array_from_bytes(origins),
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
    fn new(plan: &LogicalPlan, expected: Option<(&Schema, Option<&Schema>)>) -> Result<Self> {
        let slot = BatchSlot::default();
        let schema = input_schema(plan);
        if let Some((payload_schema, part_schema)) = expected {
            let in_fields = schema.fields();
            let p_len = payload_schema.fields().len();
            let payload_ok = in_fields.len() >= p_len
                && in_fields[..p_len]
                    .iter()
                    .zip(payload_schema.fields().iter())
                    .all(|(a, b)| a.data_type() == b.data_type());
            let schema_ok = match part_schema {
                None => {
                    payload_ok
                        && in_fields.len() == p_len + 3
                        && in_fields[p_len].data_type() == &DataType::Int64
                        && !in_fields[p_len].is_nullable()
                        && in_fields[p_len + 1].data_type() == &DataType::Int64
                        && !in_fields[p_len + 1].is_nullable()
                        && in_fields[p_len + 2].data_type() == &DataType::Utf8
                        && !in_fields[p_len + 2].is_nullable()
                }
                Some(part) => {
                    let k = part.fields().len();
                    payload_ok
                        && in_fields.len() == p_len + k + 4
                        && in_fields[p_len..p_len + k]
                            .iter()
                            .zip(part.fields().iter())
                            .all(|(a, b)| {
                                a.data_type() == b.data_type()
                                    && (a.is_nullable() || !b.is_nullable())
                            })
                        && in_fields[p_len + k].data_type() == &DataType::Int64
                        && !in_fields[p_len + k].is_nullable()
                        && in_fields[p_len + k + 1].data_type() == &DataType::Int64
                        && !in_fields[p_len + k + 1].is_nullable()
                        && in_fields[p_len + k + 2].data_type() == &DataType::Utf8
                        && !in_fields[p_len + k + 2].is_nullable()
                        && in_fields[p_len + k + 3].data_type() == &DataType::Int64
                        && !in_fields[p_len + k + 3].is_nullable()
                }
            };
            if !schema_ok {
                return plan_err!(
                    "Completed stream measure input schema disagrees with matcher input"
                );
            }
        }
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
        if !plan
            .schema()
            .fields()
            .last()
            .is_some_and(|f| f.data_type() == &DataType::Int64 && !f.is_nullable())
        {
            return plan_err!("Completed stream measures require a non-null INT64 match ordinal");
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

#[cfg(test)]
mod tests {
    use super::*;
    use avenger_datafusion_transforms::match_recognize::Pattern;
    use datafusion::{
        arrow::{
            array::{StringViewArray, StructArray},
            datatypes::{Field, Fields, IntervalUnit},
        },
        datasource::empty::EmptyTable,
        functions_aggregate::{min_max::min_udaf, sum::sum_udaf},
        logical_expr::{
            LogicalPlanBuilder, col,
            expr::{AggregateFunction, AggregateFunctionParams},
            lit,
        },
    };

    fn scan_plan(name: &str, schema: SchemaRef) -> LogicalPlanBuilder {
        LogicalPlanBuilder::scan(
            name,
            provider_as_source(Arc::new(EmptyTable::new(schema))),
            None,
        )
        .unwrap()
    }

    fn opt(p: Pattern) -> Pattern {
        Pattern::Repeat {
            body: Box::new(p),
            min: 0,
            max: Some(1),
            greedy: true,
        }
    }

    fn star(p: Pattern) -> Pattern {
        Pattern::Repeat {
            body: Box::new(p),
            min: 0,
            max: None,
            greedy: true,
        }
    }

    #[test]
    fn invalid_measure_ordinals_are_rejected_before_running_the_plan() {
        for columns in [
            vec![],
            vec![lit("text")],
            vec![lit(ScalarValue::Int64(None))],
        ] {
            let plan = LogicalPlanBuilder::empty(false)
                .project(columns)
                .unwrap()
                .build()
                .unwrap();
            assert!(Measures::new(&plan, None).is_err());
        }
    }

    #[test]
    fn partition_key_converter_rejects_empty_and_nested_general_intervals() {
        assert!(partition_key_converter(&Schema::empty()).is_err());
        let flat = Schema::new(vec![Field::new(
            "d",
            DataType::Interval(IntervalUnit::MonthDayNano),
            true,
        )]);
        assert!(partition_key_converter(&flat).is_err());
        let nested_struct = Schema::new(vec![Field::new(
            "s",
            DataType::Struct(Fields::from(vec![Field::new(
                "d",
                DataType::Interval(IntervalUnit::MonthDayNano),
                true,
            )])),
            true,
        )]);
        assert!(partition_key_converter(&nested_struct).is_err());
        let nested_list = Schema::new(vec![Field::new(
            "a",
            DataType::List(Arc::new(Field::new(
                "item",
                DataType::Interval(IntervalUnit::MonthDayNano),
                true,
            ))),
            true,
        )]);
        assert!(partition_key_converter(&nested_list).is_err());
        // Calendar and Fixed intervals are allowed.
        let ok = Schema::new(vec![
            Field::new("cal", DataType::Interval(IntervalUnit::YearMonth), true),
            Field::new(
                "dur",
                DataType::Duration(datafusion::arrow::datatypes::TimeUnit::Microsecond),
                true,
            ),
        ]);
        assert!(partition_key_converter(&ok).is_ok());
    }

    #[test]
    fn prev_history_compacts_utf8_view_buffers() {
        let in_schema = Arc::new(Schema::new(vec![Field::new("s", DataType::Utf8View, true)]));
        let input = scan_plan("t", in_schema.clone()).build().unwrap();
        let def_schema = Arc::new(Schema::new(vec![
            Field::new("s", DataType::Utf8View, true),
            Field::new("p1", DataType::Utf8View, true),
            Field::new("p3", DataType::Utf8View, true),
        ]));
        let defined = scan_plan("d", def_schema)
            .project(vec![col("s").eq(col("p3")).alias("hit")])
            .unwrap()
            .build()
            .unwrap();
        let spec = Recognition {
            input,
            partition: None,
            defined,
            previous: vec![(0, 1), (0, 3)],
            names: vec!["hit".into()],
            pattern: Pattern::Variable(0),
            output: crate::declaration::MatchOutput::Live(None),
        };
        let mut machine = Machine::new(&spec).unwrap();
        let MachineMode::Single(single) = &mut machine.mode else {
            panic!("expected unpartitioned single machine");
        };
        // 64 single-row deliveries of >12-byte strings (out-of-line in Utf8View).
        for i in 0..64 {
            let value = format!("long-event-payload-string-{:04}", i % 3);
            let batch = RecordBatch::try_new(
                in_schema.clone(),
                vec![Arc::new(StringViewArray::from(vec![value.as_str()]))],
            )
            .unwrap();
            let flags = single
                .conditions(&Rows {
                    batch,
                    origins: crate::provenance::origin_array([crate::provenance::Provenance::new(
                        1, i as i64,
                    )]),
                })
                .unwrap();
            let hit = flags.column(0).as_boolean();
            let matched = hit.is_valid(0) && hit.value(0);
            assert_eq!(matched, i >= 3, "row {i}");
        }
        // Without gc(), 64 single-row concats accumulate 64 data buffers; with gc(), at most 1.
        let view = single.history[0].1.as_string_view();
        assert!(
            view.data_buffers().len() <= 2,
            "data_buffers leaked: {}",
            view.data_buffers().len()
        );
        // Also verify n >= max_offset (take path) does not pin a large delivery's buffer.
        let big: Vec<String> = (0..500)
            .map(|i| format!("large-delivery-buffer-element-{i:04}-padding-bytes"))
            .collect();
        let batch = RecordBatch::try_new(
            in_schema,
            vec![Arc::new(StringViewArray::from_iter_values(
                big.iter().map(String::as_str),
            ))],
        )
        .unwrap();
        let origins = crate::provenance::origin_array(
            (100..600).map(|p| crate::provenance::Provenance::new(1, p)),
        );
        single.conditions(&Rows { batch, origins }).unwrap();
        let view = single.history[0].1.as_string_view();
        let retained: usize = view.data_buffers().iter().map(|b| b.len()).sum();
        assert!(
            retained < 1024,
            "take path pinned large delivery buffer: {retained} bytes"
        );
    }

    #[test]
    fn live_measures_compact_nested_min_max_and_reject_invalid_plans() {
        use datafusion::functions_aggregate::array_agg::array_agg_udaf;
        let struct_fields = Fields::from(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("s", DataType::Utf8View, true),
        ]);
        let payload_schema = Arc::new(Schema::new(vec![Field::new(
            "v",
            DataType::Struct(struct_fields.clone()),
            true,
        )]));
        let full_schema = Arc::new(Schema::new(vec![
            Field::new("v", DataType::Struct(struct_fields.clone()), true),
            Field::new("pos", DataType::Int64, false),
            Field::new("num", DataType::Int64, false),
            Field::new("cls", DataType::Utf8, false),
        ]));
        let scan = || scan_plan("m", full_schema.clone());

        // Valid MIN(STRUCT(k, s)): verify accumulator does not pin a large delivery's buffers.
        let min_expr = Expr::AggregateFunction(AggregateFunction::new_udf(
            min_udaf(),
            vec![col("v")],
            false,
            None,
            vec![],
            None,
        ))
        .alias("min_v");
        let min_plan = scan()
            .aggregate(vec![col("num"), col("pos"), col("cls")], vec![min_expr])
            .unwrap()
            .project(vec![col("min_v").alias("lo")])
            .unwrap()
            .build()
            .unwrap();
        let live = LiveMeasures::new(&min_plan, &payload_schema).unwrap();
        let strings: Vec<String> = (0..500)
            .map(|i| format!("large-nested-min-struct-payload-{i:04}-padding"))
            .collect();
        let ks = Int64Array::from_iter_values(0..500);
        let sv = StringViewArray::from_iter_values(strings.iter().map(String::as_str));
        let structs = StructArray::try_new(
            struct_fields,
            vec![Arc::new(ks) as ArrayRef, Arc::new(sv) as ArrayRef],
            None,
        )
        .unwrap();
        let batch = RecordBatch::try_new(payload_schema.clone(), vec![Arc::new(structs)]).unwrap();
        let origins = crate::provenance::origin_array(
            (0..500).map(|p| crate::provenance::Provenance::new(1, p)),
        );
        let positions: Vec<i64> = (1..=500).collect();
        let numbers = vec![1i64; 500];
        let labels = vec!["a"; 500];
        let mut started = vec![false; 500];
        started[0] = true;
        let mut accs = None;
        let mut prepared = live
            .prepare(&batch, &origins, positions, numbers, labels)
            .unwrap();
        let mut out_scalars = vec![Vec::with_capacity(500)];
        for (r, &is_start) in started.iter().enumerate() {
            live.step_row(&prepared, r, is_start, &mut accs, &mut out_scalars)
                .unwrap();
        }
        prepared
            .group_cols
            .push(ScalarValue::iter_to_array(out_scalars.pop().unwrap()).unwrap());
        let out = live
            .finish(&batch, &origins, prepared.num_rows, prepared.group_cols)
            .unwrap();
        assert_eq!(out.num_rows(), 500);
        let ScalarValue::Struct(held) = accs.unwrap()[0].evaluate().unwrap() else {
            panic!("expected struct scalar");
        };
        let held_sv = held.column(1).as_string_view();
        let retained: usize = held_sv.data_buffers().iter().map(|b| b.len()).sum();
        assert!(
            retained < 1024,
            "MIN(STRUCT) pinned large delivery buffer: {retained} bytes"
        );

        // Reject Filter below Aggregate.
        let filtered_plan = scan()
            .filter(col("pos").gt(lit(0i64)))
            .unwrap()
            .aggregate(vec![col("num")], Vec::<Expr>::new())
            .unwrap()
            .project(vec![col("num")])
            .unwrap()
            .build()
            .unwrap();
        assert!(LiveMeasures::new(&filtered_plan, &payload_schema).is_err());

        // Reject disallowed aggregate (array_agg).
        let bad_agg = Expr::AggregateFunction(AggregateFunction::new_udf(
            array_agg_udaf(),
            vec![col("pos")],
            false,
            None,
            vec![],
            None,
        ))
        .alias("arr");
        let bad_agg_plan = scan()
            .aggregate(vec![col("num")], vec![bad_agg])
            .unwrap()
            .project(vec![col("arr")])
            .unwrap()
            .build()
            .unwrap();
        assert!(LiveMeasures::new(&bad_agg_plan, &payload_schema).is_err());

        // Reject non-Boolean filter before coercion.
        let bad_filter_agg = Expr::AggregateFunction(AggregateFunction {
            func: min_udaf(),
            params: AggregateFunctionParams {
                args: vec![col("pos")],
                distinct: false,
                filter: Some(Box::new(col("pos"))),
                order_by: vec![],
                null_treatment: None,
            },
        })
        .alias("bad_min");
        let bad_filter_plan = scan()
            .aggregate(vec![col("num")], vec![bad_filter_agg])
            .unwrap()
            .project(vec![col("bad_min")])
            .unwrap()
            .build()
            .unwrap();
        assert!(LiveMeasures::new(&bad_filter_plan, &payload_schema).is_err());
    }

    fn live_sum_spec(pattern: Pattern, with_measures: bool) -> (Recognition, SchemaRef) {
        let in_schema = Arc::new(Schema::new(vec![
            Field::new("k", DataType::Utf8, true),
            Field::new("t", DataType::Utf8, false),
            Field::new("x", DataType::Int64, false),
        ]));
        let input = scan_plan("in", in_schema.clone()).build().unwrap();
        let partition = scan_plan("p", in_schema.clone())
            .project(vec![col("k").alias("$part0")])
            .unwrap()
            .build()
            .unwrap();
        let defined = scan_plan("d", in_schema.clone())
            .project(vec![
                col("t").eq(lit("a")).alias("a"),
                col("t").eq(lit("b")).alias("b"),
                col("t").eq(lit("c")).alias("c"),
            ])
            .unwrap()
            .build()
            .unwrap();
        let measures = with_measures.then(|| {
            let m_schema = Arc::new(Schema::new(vec![
                Field::new("k", DataType::Utf8, true),
                Field::new("t", DataType::Utf8, false),
                Field::new("x", DataType::Int64, false),
                Field::new("pos", DataType::Int64, false),
                Field::new("num", DataType::Int64, false),
                Field::new("cls", DataType::Utf8, false),
            ]));
            let sum_x = Expr::AggregateFunction(AggregateFunction::new_udf(
                sum_udaf(),
                vec![col("x")],
                false,
                None,
                vec![],
                None,
            ))
            .alias("sum_x");
            scan_plan("m", m_schema)
                .aggregate(vec![col("num"), col("pos"), col("cls")], vec![sum_x])
                .unwrap()
                .project(vec![
                    col("num").alias("m"),
                    col("pos").alias("r"),
                    col("sum_x").alias("total"),
                ])
                .unwrap()
                .build()
                .unwrap()
        });
        let spec = Recognition {
            input,
            partition: Some(partition),
            defined,
            previous: vec![],
            names: vec!["a".into(), "b".into(), "c".into()],
            pattern,
            output: crate::declaration::MatchOutput::Live(measures),
        };
        (spec, in_schema)
    }

    fn completed_pair_spec() -> (Recognition, SchemaRef) {
        let in_schema = Arc::new(Schema::new(vec![
            Field::new("k", DataType::Utf8View, true),
            Field::new("t", DataType::Utf8, false),
            Field::new("s", DataType::Utf8View, true),
            Field::new("x", DataType::Int64, false),
        ]));
        let input = scan_plan("in", in_schema.clone()).build().unwrap();
        let partition = scan_plan("p", in_schema.clone())
            .project(vec![col("k").alias("$part0")])
            .unwrap()
            .build()
            .unwrap();
        let defined = scan_plan("d", in_schema.clone())
            .project(vec![
                col("t").eq(lit("a")).alias("a"),
                col("t").eq(lit("b")).alias("b"),
            ])
            .unwrap()
            .build()
            .unwrap();
        let m_schema = Arc::new(Schema::new(vec![
            Field::new("k", DataType::Utf8View, true),
            Field::new("t", DataType::Utf8, false),
            Field::new("s", DataType::Utf8View, true),
            Field::new("x", DataType::Int64, false),
            Field::new("$part0", DataType::Utf8View, true),
            Field::new("pos", DataType::Int64, false),
            Field::new("num", DataType::Int64, false),
            Field::new("cls", DataType::Utf8, false),
            Field::new("settle", DataType::Int64, false),
        ]));
        let sum_x = Expr::AggregateFunction(AggregateFunction::new_udf(
            sum_udaf(),
            vec![col("x")],
            false,
            None,
            vec![],
            None,
        ))
        .alias("sum_x");
        let measures = scan_plan("m", m_schema)
            .aggregate(vec![col("$part0"), col("num"), col("settle")], vec![sum_x])
            .unwrap()
            .project(vec![
                col("$part0").alias("k"),
                col("num").alias("m"),
                col("sum_x").alias("total"),
                col("settle").alias("$stream_ordinal"),
            ])
            .unwrap()
            .build()
            .unwrap();
        let spec = Recognition {
            input,
            partition: Some(partition),
            defined,
            previous: vec![],
            names: vec!["a".into(), "b".into()],
            pattern: Pattern::Concat(vec![Pattern::Variable(0), Pattern::Variable(1)]),
            output: crate::declaration::MatchOutput::Completed(measures),
        };
        (spec, in_schema)
    }

    fn make_live_rows(schema: &SchemaRef, rows: &[(&str, &str, i64)], start_host: i64) -> Rows {
        let ks: Vec<&str> = rows.iter().map(|r| r.0).collect();
        let ts: Vec<&str> = rows.iter().map(|r| r.1).collect();
        let xs: Vec<i64> = rows.iter().map(|r| r.2).collect();
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(StringArray::from(ks)),
                Arc::new(StringArray::from(ts)),
                Arc::new(Int64Array::from(xs)),
            ],
        )
        .unwrap();
        let origins = crate::provenance::origin_array(
            (start_host..start_host + rows.len() as i64)
                .map(|p| crate::provenance::Provenance::new(1, p)),
        );
        Rows { batch, origins }
    }

    #[tokio::test]
    async fn live_mid_batch_active_eviction_preserves_earlier_accumulators() {
        // Pattern `a b*`: active after `a` until a non-`b` arrives.
        let pattern = Pattern::Concat(vec![Pattern::Variable(0), star(Pattern::Variable(1))]);
        let (spec, schema) = live_sum_spec(pattern, true);
        assert!(Machine::new_with_limits(&spec, 0, BUDGET).is_err());

        let mut machine = Machine::new_with_limits(&spec, 2, BUDGET).unwrap();
        // Delivery 1: activate A (sum=10) and B (sum=20).
        let out1 = machine
            .apply(make_live_rows(
                &schema,
                &[("A", "a", 10), ("B", "a", 20)],
                1,
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out1.batch.column(5).as_primitive::<Int64Type>().values(),
            &[10, 20]
        );

        // Delivery 2: row 0 extends A (sum should be 10+5=15), row 1 activates C (evicts B),
        // row 2 activates D (evicts A's slot!). Row 0's accumulator MUST NOT be clobbered.
        let out2 = machine
            .apply(make_live_rows(
                &schema,
                &[("A", "b", 5), ("C", "a", 1), ("D", "a", 2), ("D", "b", 3)],
                3,
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out2.batch.column(5).as_primitive::<Int64Type>().values(),
            &[15, 1, 2, 5]
        );
        assert_eq!(
            out2.batch.column(3).as_primitive::<Int64Type>().values(),
            &[1, 1, 1, 1]
        );

        // Live PARTITION BY without MEASURES also works cleanly.
        let (no_m_spec, no_m_schema) = live_sum_spec(
            Pattern::Concat(vec![Pattern::Variable(0), opt(Pattern::Variable(2))]),
            false,
        );
        let mut no_m = Machine::new_with_limits(&no_m_spec, 2, BUDGET).unwrap();
        let res = no_m
            .apply(make_live_rows(
                &no_m_schema,
                &[("A", "a", 1), ("B", "a", 2), ("A", "c", 3)],
                1,
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(res.batch.num_columns(), 3);
        assert_eq!(res.batch.num_rows(), 3);
    }

    #[tokio::test]
    async fn live_idle_first_eviction_and_unmatched_lru_touch() {
        // Pattern `a b* c?`: `c` eagerly marks the partition idle.
        let pattern = Pattern::Concat(vec![
            Pattern::Variable(0),
            star(Pattern::Variable(1)),
            opt(Pattern::Variable(2)),
        ]);
        let (spec, schema) = live_sum_spec(pattern, true);
        let mut machine = Machine::new_with_limits(&spec, 2, BUDGET).unwrap();

        // A starts and stays active; B starts and finishes with `c` (immediately idle).
        machine
            .apply(make_live_rows(
                &schema,
                &[("A", "a", 10), ("B", "a", 20), ("B", "c", 5)],
                1,
            ))
            .await
            .unwrap();
        // C arrives: B is idle so B is evicted (even though B was touched MORE recently than A!),
        // keeping active A intact.
        let out = machine
            .apply(make_live_rows(&schema, &[("C", "a", 7), ("A", "b", 3)], 4))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out.batch.column(5).as_primitive::<Int64Type>().values(),
            &[7, 13]
        );

        // Now finish A and C so both are idle; touch A with an unmatched row ("z") so C becomes LRU.
        machine
            .apply(make_live_rows(
                &schema,
                &[("A", "c", 1), ("C", "c", 1), ("A", "z", 0)],
                6,
            ))
            .await
            .unwrap();
        // D arrives: evicts C (LRU idle), keeping A (so A's next match gets m=2, r=5).
        let out2 = machine
            .apply(make_live_rows(&schema, &[("D", "a", 4), ("A", "a", 9)], 9))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out2.batch.column(3).as_primitive::<Int64Type>().values(),
            &[1, 2]
        );
        assert_eq!(
            out2.batch.column(4).as_primitive::<Int64Type>().values(),
            &[1, 5]
        );
    }

    #[tokio::test]
    async fn completed_mid_batch_idle_eviction_active_fault_and_shared_budget() {
        let (spec, schema) = completed_pair_spec();
        let make_rows = |rows: &[(&str, &str, &str, i64)], start_host: i64| -> Rows {
            let ks: Vec<&str> = rows.iter().map(|r| r.0).collect();
            let ts: Vec<&str> = rows.iter().map(|r| r.1).collect();
            let ss: Vec<&str> = rows.iter().map(|r| r.2).collect();
            let xs: Vec<i64> = rows.iter().map(|r| r.3).collect();
            Rows {
                batch: RecordBatch::try_new(
                    schema.clone(),
                    vec![
                        Arc::new(StringViewArray::from(ks)),
                        Arc::new(StringArray::from(ts)),
                        Arc::new(StringViewArray::from(ss)),
                        Arc::new(Int64Array::from(xs)),
                    ],
                )
                .unwrap(),
                origins: crate::provenance::origin_array(
                    (start_host..start_host + rows.len() as i64)
                        .map(|p| crate::provenance::Provenance::new(1, p)),
                ),
            }
        };

        // 1. Mid-batch idle eviction + slot reuse without losing settled rows or aliasing slots.
        let mut machine = Machine::new_with_limits(&spec, 2, BUDGET).unwrap();
        // Delivery 1: A opens a match (retained across deliveries); B is touched and stays idle.
        assert!(
            machine
                .apply(make_rows(
                    &[("A", "a", "a0-payload", 10), ("B", "z", "b0", 0)],
                    1
                ))
                .await
                .unwrap()
                .is_none()
        );
        // Delivery 2: row 0 closes A (A is now idle!); row 1 opens B (B is now active);
        // row 2 introduces C (evicts idle slot of A mid-batch!); row 3 closes C on the reused slot.
        let out = machine
            .apply(make_rows(
                &[
                    ("A", "b", "a1-payload", 5),
                    ("B", "a", "b1-payload", 20),
                    ("C", "a", "c0-payload", 30),
                    ("C", "b", "c1-payload", 7),
                ],
                3,
            ))
            .await
            .unwrap()
            .unwrap();
        let ks = out.batch.column(0).as_string_view();
        let ms = out.batch.column(1).as_primitive::<Int64Type>();
        let totals = out.batch.column(2).as_primitive::<Int64Type>();
        assert_eq!(out.batch.num_rows(), 2);
        assert_eq!(ks.value(0), "A");
        assert_eq!(ms.value(0), 1);
        assert_eq!(totals.value(0), 15);
        assert_eq!(ks.value(1), "C");
        assert_eq!(ms.value(1), 1);
        assert_eq!(totals.value(1), 37);

        // Verify total_bytes did not drift across evictions: finish B so all partitions are idle.
        let out_b = machine
            .apply(make_rows(&[("B", "b", "b2", 4)], 7))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            out_b.batch.column(2).as_primitive::<Int64Type>().value(0),
            24
        );
        let MachineMode::Partitioned(pm) = &machine.mode else {
            panic!("expected partitioned");
        };
        let PartitionedOutput::Completed(comp) = &pm.output else {
            panic!("expected completed");
        };
        let exact_sum: usize = (0..comp.table.len())
            .map(|i| comp.table.slot(i).bytes + comp.table.slot(i).matcher.retained_bytes())
            .sum();
        assert_eq!(comp.total_bytes, exact_sum);

        // 2. Completed mode faults when all `max_partitions` slots hold active unsettled matches.
        let mut full = Machine::new_with_limits(&spec, 2, BUDGET).unwrap();
        full.apply(make_rows(&[("A", "a", "x", 1), ("B", "a", "y", 2)], 1))
            .await
            .unwrap();
        let err = full
            .apply(make_rows(&[("C", "a", "z", 3)], 3))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("active partitions"),
            "unexpected error: {err}"
        );

        // 3. Shared byte budget across multiple open partitions + compacted retention.
        let mut budgeted = Machine::new_with_limits(&spec, 8, 2_000).unwrap();
        let big_str = "x".repeat(600);
        // Each open partition retains ~600+ bytes; individually < 2000, combined > 2000 -> fault.
        let mut saw_budget_err = false;
        for i in 0..6 {
            let key = format!("k{i}");
            let res = budgeted
                .apply(make_rows(
                    &[(key.as_str(), "a", big_str.as_str(), i)],
                    i + 1,
                ))
                .await;
            if let Err(e) = res {
                assert!(
                    e.to_string().contains("memory budget"),
                    "unexpected error: {e}"
                );
                saw_budget_err = true;
                break;
            }
        }
        assert!(saw_budget_err, "expected combined memory budget fault");

        // 4. Compacted per-partition retention does not pin a large delivery's Utf8View buffers.
        let mut compact_m = Machine::new_with_limits(&spec, 4, BUDGET).unwrap();
        let mut big_rows: Vec<(String, &'static str, String, i64)> = (0..400)
            .map(|i| {
                (
                    "B".to_string(),
                    "z",
                    format!("large-delivery-unmatched-payload-{i:04}-padding-bytes"),
                    i,
                )
            })
            .collect();
        big_rows.push((
            "A".to_string(),
            "a",
            "small-open-a-payload".to_string(),
            999,
        ));
        let borrowed: Vec<(&str, &str, &str, i64)> = big_rows
            .iter()
            .map(|(k, t, s, x)| (k.as_str(), *t, s.as_str(), *x))
            .collect();
        compact_m.apply(make_rows(&borrowed, 1)).await.unwrap();
        let MachineMode::Partitioned(pm) = &compact_m.mode else {
            panic!("expected partitioned");
        };
        let PartitionedOutput::Completed(comp) = &pm.output else {
            panic!("expected completed");
        };
        let a_bytes: usize = (0..comp.table.len())
            .map(|i| comp.table.slot(i).bytes)
            .sum();
        assert!(
            a_bytes < 2048,
            "open partition retained {a_bytes} bytes from large delivery"
        );
    }

    #[tokio::test]
    async fn partitioned_prev_isolation_compaction_and_eviction_chunking_invariance() {
        let in_schema = Arc::new(Schema::new(vec![
            Field::new("k", DataType::Utf8View, false),
            Field::new("s", DataType::Utf8View, true),
        ]));
        let input = scan_plan("in", in_schema.clone()).build().unwrap();
        let partition = scan_plan("p", in_schema.clone())
            .project(vec![col("k").alias("$part0")])
            .unwrap()
            .build()
            .unwrap();
        let def_schema = Arc::new(Schema::new(vec![
            Field::new("k", DataType::Utf8View, false),
            Field::new("s", DataType::Utf8View, true),
            Field::new("$prev1_1", DataType::Utf8View, true),
        ]));
        let defined = scan_plan("d", def_schema)
            .project(vec![col("s").eq(col("$prev1_1")).alias("dup")])
            .unwrap()
            .build()
            .unwrap();
        let spec = Recognition {
            input,
            partition: Some(partition),
            defined,
            previous: vec![(1, 1)],
            names: vec!["dup".into()],
            pattern: Pattern::Variable(0),
            output: crate::declaration::MatchOutput::Live(None),
        };

        let events: Vec<(&str, &str)> = vec![
            ("A", "long-value-alpha-0001"),
            ("B", "long-value-alpha-0001"), // B's first row: PREV is NULL (no bleed from A)
            ("A", "long-value-alpha-0001"), // A's second row: matches A's prior row
            ("C", "long-value-gamma-0001"), // evicts idle B (cap=2)
            ("A", "long-value-alpha-0001"), // A still resident: matches
            ("B", "long-value-alpha-0001"), // B was evicted: PREV reset to NULL -> no match!
            ("B", "long-value-alpha-0001"), // B's second row post-reinsert: matches
        ];
        let build_batch = |slice: &[(&str, &str)], start_host: i64| -> Rows {
            let ks: Vec<&str> = slice.iter().map(|e| e.0).collect();
            let ss: Vec<&str> = slice.iter().map(|e| e.1).collect();
            Rows {
                batch: RecordBatch::try_new(
                    in_schema.clone(),
                    vec![
                        Arc::new(StringViewArray::from(ks)),
                        Arc::new(StringViewArray::from(ss)),
                    ],
                )
                .unwrap(),
                origins: crate::provenance::origin_array(
                    (start_host..start_host + slice.len() as i64)
                        .map(|p| crate::provenance::Provenance::new(1, p)),
                ),
            }
        };

        // Run as 1-row deliveries vs 1 batched delivery triggering mid-batch eviction fallback.
        let mut one_by_one = Machine::new_with_limits(&spec, 2, BUDGET).unwrap();
        let mut got_single = Vec::new();
        for (i, ev) in events.iter().enumerate() {
            if let Some(out) = one_by_one
                .apply(build_batch(&[*ev], i as i64 + 1))
                .await
                .unwrap()
            {
                let ks = out.batch.column(0).as_string_view();
                for r in 0..out.batch.num_rows() {
                    got_single.push((
                        crate::provenance::Provenance::decode(out.origins.value(r)).pos,
                        ks.value(r).to_string(),
                    ));
                }
            }
        }

        let mut batched = Machine::new_with_limits(&spec, 2, BUDGET).unwrap();
        let out_batch = batched
            .apply(build_batch(&events, 1))
            .await
            .unwrap()
            .unwrap();
        let ks = out_batch.batch.column(0).as_string_view();
        let got_batch: Vec<(i64, String)> = (0..out_batch.batch.num_rows())
            .map(|r| {
                (
                    crate::provenance::Provenance::decode(out_batch.origins.value(r)).pos,
                    ks.value(r).to_string(),
                )
            })
            .collect();

        assert_eq!(
            got_single,
            vec![
                (3, "A".to_string()),
                (5, "A".to_string()),
                (7, "B".to_string()),
            ]
        );
        assert_eq!(got_batch, got_single);

        // Verify fallback max_offset == 1 compacted Utf8View buffers without pinning large batches.
        let big: Vec<(String, String)> = (0..400)
            .map(|i| {
                (
                    format!("K{}", i % 3),
                    format!("large-prev-fallback-payload-{i:04}-padding-bytes"),
                )
            })
            .collect();
        let borrowed: Vec<(&str, &str)> =
            big.iter().map(|(k, s)| (k.as_str(), s.as_str())).collect();
        batched.apply(build_batch(&borrowed, 100)).await.unwrap();
        let MachineMode::Partitioned(pm) = &batched.mode else {
            panic!("expected partitioned");
        };
        let PartitionedOutput::Live(live) = &pm.output else {
            panic!("expected live");
        };
        for s in 0..live.table.len() {
            let view = live.table.slot(s).prev_history[0].as_string_view();
            let retained: usize = view.data_buffers().iter().map(|b| b.len()).sum();
            assert!(
                retained < 1024,
                "partitioned PREV fallback pinned delivery buffer: {retained} bytes"
            );
        }
    }

    #[tokio::test]
    async fn partitioned_live_interactive_delivery_microbenchmark() {
        let pattern = Pattern::Concat(vec![
            Pattern::Variable(0),
            star(Pattern::Variable(1)),
            opt(Pattern::Variable(2)),
        ]);
        let (spec, schema) = live_sum_spec(pattern, true);
        let mut machine = Machine::new(&spec).unwrap();
        let keys = [
            "left", "right", "jump", "fire", "up", "down", "dash", "reset",
        ];
        let mut batch_rows = Vec::new();
        for (i, &k) in keys.iter().enumerate() {
            batch_rows.push((k, if i % 2 == 0 { "a" } else { "b" }, i as i64));
        }
        // Warm up once so all 8 keys are resident.
        for &k in &keys {
            machine
                .apply(make_live_rows(&schema, &[(k, "a", 1)], 1))
                .await
                .unwrap();
        }
        let delivery = make_live_rows(&schema, &batch_rows, 10);
        let iters = 200;
        let start = std::time::Instant::now();
        for _ in 0..iters {
            let out = machine.apply(delivery.clone()).await.unwrap();
            assert!(out.is_some());
        }
        let avg_us = start.elapsed().as_secs_f64() * 1e6 / iters as f64;
        // Sanity check well within interactive budget (debug builds may be slower).
        #[cfg(not(debug_assertions))]
        assert!(
            avg_us < 200.0,
            "partitioned live delivery unexpectedly slow: {avg_us:.1} us"
        );
        eprintln!("partitioned live 8-row/8-key delivery avg: {avg_us:.2} us");
    }
}
