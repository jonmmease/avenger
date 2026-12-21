//! DEFINE runs once per surviving row. Completed matches run through a
//! reusable single-partition aggregate plan; live matches step constant-state
//! accumulators per kept row.
use super::{Program, Rows, Scalar, compile_scalar};
use crate::{
    declaration::Recognition,
    reuse::{BatchSlot, BatchSlotTable, Reusable},
};
use avenger_datafusion_transforms::match_recognize::resume::Resume;
use datafusion::{
    arrow::{
        array::{
            Array, ArrayRef, AsArray, Int64Array, RecordBatch, RecordBatchOptions, StringArray,
            UInt32Array, new_null_array,
        },
        compute::{SortOptions, concat, concat_batches, sort_to_indices, take, take_record_batch},
        datatypes::{Int64Type, Schema, SchemaRef},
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
    collections::VecDeque,
    sync::{Arc, LazyLock},
};

pub(super) struct Machine {
    pre: Program,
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
    state: avenger_datafusion_transforms::match_recognize::live::Live,
    rows_fed: i64,
    match_number: i64,
    measures: Option<LiveMeasures>,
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
    accumulators: Vec<Box<dyn Accumulator>>,
    agg_schema: SchemaRef,
    post: Program,
}
struct Completed {
    matcher: Resume,
    retained: VecDeque<RecordBatch>,
    bytes: usize,
    measures: Measures,
}

fn is_nested_type(data_type: &datafusion::arrow::datatypes::DataType) -> bool {
    use datafusion::arrow::datatypes::DataType;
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

fn has_view_type(data_type: &datafusion::arrow::datatypes::DataType) -> bool {
    use datafusion::arrow::datatypes::DataType;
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

/// Compacts `Utf8View` / `BinaryView` buffers so retained `PREV` history does not
/// accumulate or pin out-of-line buffers from earlier deliveries.
fn gc_views(array: ArrayRef) -> Result<ArrayRef> {
    use datafusion::arrow::{
        array::{
            FixedSizeListArray, GenericListArray, GenericListViewArray, MapArray, StructArray,
        },
        datatypes::DataType,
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

fn input_schema(plan: &LogicalPlan) -> SchemaRef {
    let mut node = plan;
    while let [input] = node.inputs().as_slice() {
        node = input;
    }
    Arc::new(node.schema().as_arrow().clone())
}

impl Machine {
    pub(super) fn new(spec: &Recognition) -> Result<Self> {
        use crate::declaration::MAX_PREV_OFFSET;
        let num_fields = spec.input.schema().fields().len();
        let mut max_offsets: Vec<(usize, usize)> = vec![];
        let mut previous = Vec::with_capacity(spec.previous.len());
        for &(col, offset) in &spec.previous {
            if col >= num_fields {
                return datafusion::common::plan_err!("PREV refers to a missing stream column");
            }
            if !(1..=MAX_PREV_OFFSET).contains(&offset) {
                return datafusion::common::plan_err!(
                    "PREV offset in an event stream must be from 1 to {MAX_PREV_OFFSET}"
                );
            }
            let slot = if let Some(slot) = max_offsets.iter().position(|&(c, _)| c == col) {
                max_offsets[slot].1 = max_offsets[slot].1.max(offset);
                slot
            } else {
                max_offsets.push((col, offset));
                max_offsets.len() - 1
            };
            previous.push((slot, offset));
        }
        let history = max_offsets
            .into_iter()
            .map(|(col, max_offset)| {
                (
                    col,
                    new_null_array(spec.input.schema().field(col).data_type(), max_offset),
                )
            })
            .collect();
        Ok(Self {
            pre: Program::compile(&spec.input)?,
            flags: Program::compile(&spec.defined)?,
            schema: input_schema(&spec.defined),
            history,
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
                crate::declaration::MatchOutput::Live(plan) => Output::Live(Box::new(LiveOutput {
                    state: avenger_datafusion_transforms::match_recognize::live::Live::new(
                        &spec.pattern,
                    )
                    .map_err(|e| DataFusionError::Plan(e.to_string()))?,
                    rows_fed: 0,
                    match_number: 0,
                    measures: plan
                        .as_ref()
                        .map(|p| LiveMeasures::new(p, spec.input.schema().as_arrow()))
                        .transpose()?,
                })),
            },
        })
    }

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
            Output::Live(live) => live.apply(rows, flags, &self.names),
        }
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
        let host = take(&rows.host, &indices, None)?
            .as_primitive::<Int64Type>()
            .clone();
        let mut batch = take_record_batch(&rows.batch, &indices)?;
        if let Some(measures) = &mut self.measures {
            batch = measures.apply(&batch, &host, positions, numbers, labels, &started)?;
        }
        Ok(Some(Rows { batch, host }))
    }
}

impl LiveMeasures {
    fn new(plan: &LogicalPlan, payload_schema: &Schema) -> Result<Self> {
        use datafusion::{
            arrow::datatypes::DataType,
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
        let pre = Program::compile_projections(&agg.input)?;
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
        let mut accumulators = Vec::with_capacity(agg.aggr_expr.len());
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
            let acc = physical.create_accumulator()?;
            aggregates.push(LiveAggregate {
                expr: physical,
                filter,
            });
            accumulators.push(acc);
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
            accumulators,
            agg_schema,
            post,
        })
    }

    fn apply(
        &mut self,
        kept_payload: &RecordBatch,
        host: &Int64Array,
        positions: Vec<i64>,
        numbers: Vec<i64>,
        labels: Vec<&str>,
        started: &[bool],
    ) -> Result<RecordBatch> {
        let mut pre_cols = kept_payload.columns().to_vec();
        pre_cols.push(Arc::new(Int64Array::from(positions)));
        pre_cols.push(Arc::new(Int64Array::from(numbers)));
        pre_cols.push(Arc::new(StringArray::from(labels)));
        let pre_rows = Rows {
            batch: RecordBatch::try_new(self.input_schema.clone(), pre_cols)?,
            host: host.clone(),
        };
        let Some(pre_rows) = self.pre.apply(pre_rows)? else {
            return exec_err!("Live stream measures must preserve all kept rows");
        };
        let m = pre_rows.batch.num_rows();
        if m != kept_payload.num_rows() {
            return exec_err!("Live stream measures must preserve all kept rows");
        }
        let mut agg_cols = Vec::with_capacity(self.groups.len() + self.aggregates.len());
        for g in &self.groups {
            agg_cols.push(g.evaluate(&pre_rows.batch)?.into_array(m)?);
        }
        if !self.aggregates.is_empty() {
            let mut all_inputs: Vec<Vec<ArrayRef>> = Vec::with_capacity(self.aggregates.len());
            let mut filters: Vec<Option<ArrayRef>> = Vec::with_capacity(self.aggregates.len());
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
            let mut out_scalars: Vec<Vec<ScalarValue>> = (0..self.aggregates.len())
                .map(|_| Vec::with_capacity(m))
                .collect();
            for (r, &is_start) in started.iter().enumerate() {
                if is_start {
                    for (a, acc) in self.aggregates.iter().zip(&mut self.accumulators) {
                        *acc = a.expr.create_accumulator()?;
                    }
                }
                for k in 0..self.aggregates.len() {
                    let pass = filters[k].as_ref().is_none_or(|f| {
                        let mask = f.as_boolean();
                        mask.is_valid(r) && mask.value(r)
                    });
                    if pass {
                        let slices: Vec<ArrayRef> = all_inputs[k]
                            .iter()
                            .map(|col| row_slice(col, r))
                            .collect::<Result<_>>()?;
                        self.accumulators[k].update_batch(&slices)?;
                    }
                    out_scalars[k].push(self.accumulators[k].evaluate()?);
                }
            }
            for scalars in out_scalars {
                agg_cols.push(ScalarValue::iter_to_array(scalars)?);
            }
        }
        let agg_batch = RecordBatch::try_new_with_options(
            self.agg_schema.clone(),
            agg_cols,
            &RecordBatchOptions::new().with_row_count(Some(m)),
        )?;
        let Some(post_rows) = self.post.apply(Rows {
            batch: agg_batch,
            host: host.clone(),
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

    #[test]
    fn prev_history_compacts_utf8_view_buffers() {
        use avenger_datafusion_transforms::match_recognize::Pattern;
        use datafusion::{
            arrow::{
                array::StringViewArray,
                datatypes::{DataType, Field, Schema},
            },
            datasource::empty::EmptyTable,
            logical_expr::col,
        };
        let in_schema = Arc::new(Schema::new(vec![Field::new("s", DataType::Utf8View, true)]));
        let input = LogicalPlanBuilder::scan(
            "t",
            provider_as_source(Arc::new(EmptyTable::new(in_schema.clone()))),
            None,
        )
        .unwrap()
        .build()
        .unwrap();
        let def_schema = Arc::new(Schema::new(vec![
            Field::new("s", DataType::Utf8View, true),
            Field::new("p1", DataType::Utf8View, true),
            Field::new("p3", DataType::Utf8View, true),
        ]));
        let defined = LogicalPlanBuilder::scan(
            "d",
            provider_as_source(Arc::new(EmptyTable::new(def_schema))),
            None,
        )
        .unwrap()
        .project(vec![col("s").eq(col("p3")).alias("hit")])
        .unwrap()
        .build()
        .unwrap();
        let spec = Recognition {
            input,
            defined,
            previous: vec![(0, 1), (0, 3)],
            names: vec!["hit".into()],
            pattern: Pattern::Variable(0),
            output: crate::declaration::MatchOutput::Live(None),
        };
        let mut machine = Machine::new(&spec).unwrap();
        // 64 single-row deliveries of >12-byte strings (out-of-line in Utf8View).
        for i in 0..64 {
            let value = format!("long-event-payload-string-{:04}", i % 3);
            let batch = RecordBatch::try_new(
                in_schema.clone(),
                vec![Arc::new(StringViewArray::from(vec![value.as_str()]))],
            )
            .unwrap();
            let flags = machine
                .conditions(&Rows {
                    batch,
                    host: Int64Array::from(vec![i as i64]),
                })
                .unwrap();
            let hit = flags.column(0).as_boolean();
            let matched = hit.is_valid(0) && hit.value(0);
            assert_eq!(matched, i >= 3, "row {i}");
        }
        // Without gc(), 64 single-row concats accumulate 64 data buffers; with gc(), at most 1.
        let view = machine.history[0].1.as_string_view();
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
        let host = Int64Array::from_iter_values(100..600);
        machine.conditions(&Rows { batch, host }).unwrap();
        let view = machine.history[0].1.as_string_view();
        let retained: usize = view.data_buffers().iter().map(|b| b.len()).sum();
        assert!(
            retained < 1024,
            "take path pinned large delivery buffer: {retained} bytes"
        );
    }

    #[test]
    fn live_measures_compact_nested_min_max_and_reject_invalid_plans() {
        use datafusion::{
            arrow::{
                array::{StringViewArray, StructArray},
                datatypes::{DataType, Field, Fields, Schema},
            },
            datasource::empty::EmptyTable,
            functions_aggregate::{array_agg::array_agg_udaf, min_max::min_udaf},
            logical_expr::{
                col,
                expr::{AggregateFunction, AggregateFunctionParams},
            },
        };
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
        let scan = || {
            LogicalPlanBuilder::scan(
                "m",
                provider_as_source(Arc::new(EmptyTable::new(full_schema.clone()))),
                None,
            )
            .unwrap()
        };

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
        let mut live = LiveMeasures::new(&min_plan, &payload_schema).unwrap();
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
        let host = Int64Array::from_iter_values(0..500);
        let positions: Vec<i64> = (1..=500).collect();
        let numbers = vec![1i64; 500];
        let labels = vec!["a"; 500];
        let mut started = vec![false; 500];
        started[0] = true;
        let out = live
            .apply(&batch, &host, positions, numbers, labels, &started)
            .unwrap();
        assert_eq!(out.num_rows(), 500);
        let ScalarValue::Struct(held) = live.accumulators[0].evaluate().unwrap() else {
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
}
