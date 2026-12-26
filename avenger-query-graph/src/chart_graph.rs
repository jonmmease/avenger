//! The charts of one document as one graph: [`ChartGraph`] runs the plans of the charts for the
//! clauses of the document's selections and the values of the variables that its widgets set,
//! and returns the rows of each chart.
//!
//! [`ChartGraph::new`] compiles the plans over their sources, and its graph is live.
//! [`ChartGraph::with_values`] names the values that the document computes, each a
//! [`ChartValue`], which a run computes in their order before the charts.
//! A value with a [`ChartSchedule`] is that of a statement on a schedule: the graph holds it
//! between the ticks of its period, a run computes it at no other time, and [`ChartGraph::tick`]
//! runs the statements whose periods ended at the time of the tick, which a host gives.
//! [`ChartGraph::next_tick`] tells a host when the graph next wants a tick.
//! [`ChartGraph::with_tables`] adds the document's tables in statement order.
//! Each [`ChartTable`] supplies its readers with one result. [`Period::OnChange`]
//! refreshes it on an input change. A timed table follows its schedule.
//! `update` delivers frames to the document streams before running input statements.
//! [`ChartGraph::bake`] runs a live graph once for empty selections and the first values of the
//! variables, and keeps what the plans read below their selections and their variables, so the
//! baked graph reads no source, and runs where the sources are not, such as a page, without a
//! server. A baked graph holds the tables that its plans scan, each the result of a node that
//! reads no selection and no variable, the plan of each chart and of each value that reads one,
//! above those tables, and each chart's rows for the first state, which a host draws before
//! anything changes. [`ChartGraph::encode`] writes a baked graph as a file, and
//! [`ChartGraph::decode`] reads the file as a baked graph, which runs as a native host runs a
//! graph. The messages of a file are those of [`crate::proto`].

use std::{
    collections::{hash_map::Entry, BTreeMap, BTreeSet, HashMap},
    io::Cursor,
    sync::{Arc, Mutex},
    time::Duration,
};

use avenger_chart::events::{frame, types, Event, ViewportSubscription};
use avenger_chart_datafusion::codec::{Hosts, PlanCodec};
use avenger_common::time::{SystemTime, UNIX_EPOCH};
use avenger_selection::{Clause, Resolution, SelectionState};
pub use avenger_selection::{Focus, FocusDimension};
use avenger_selection_datafusion::preaggregate;
use avenger_streaming::{
    constant_origin_array,
    declaration::StreamSource,
    origin_array_from_bytes,
    producer::{Delivery, Producer, StepOutcome},
    EventQueue, Provenance,
};
use chrono::{DateTime, Utc};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, BooleanArray, FixedSizeBinaryArray, RecordBatch},
        compute::{cast, concat_batches, filter_record_batch, interleave, SortOptions},
        datatypes::{DataType, Field, Schema, SchemaRef},
        ipc::{reader::StreamReader, writer::StreamWriter},
    },
    catalog::TableProvider,
    common::{
        exec_datafusion_err, internal_err,
        metadata::ScalarAndMetadata,
        plan_err, project_schema,
        tree_node::{Transformed, TransformedResult, TreeNode, TreeNodeRecursion},
        Column, DFSchemaRef, DataFusionError, ParamValues, Result, ScalarValue,
    },
    datasource::{provider_as_source, source_as_provider},
    execution::{SessionState, TaskContext},
    logical_expr::{
        expr::{Placeholder, ScalarFunction},
        expr_rewriter::NamePreserver,
        utils::merge_schema,
        ColumnarValue, Expr, LogicalPlan, Projection, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};
use datafusion_proto_common as protobuf;
use prost::Message;

use crate::javascript::{inventory, Modules, Registry};
pub use crate::scheduled::{InputState, KeptStatement, NewEvents, Scheduled, TableRows};
use crate::wasm;
use crate::{
    cut::{cut_requests, cut_schema, kept_table, scan_under, CutSource, Kept},
    graph::{Nodes, QueryGraph, QueryNode},
    proto::{
        self, ChartFile, ChartGraphFile, DagStepFile, InsertFile, OrderFile, ResultFile,
        ScheduleFile, ScheduledTableFile, SelectionFile, StreamChangesFile, TableFile,
        TooltipPlanFile, ValueFile,
    },
    run::{node_key, projected, resolve, versions, Inputs},
    store::{ResultStore, StoreConfig},
    task,
};

mod blocked;
mod empty;
mod streams;
mod tuples;
mod writers;
pub use writers::{ChartRun, ChartWriter, FirstDraw, WriterSnapshot};
use writers::{History, Writer};

/// The version of a graph's file, which a reader checks before it reads the rest.
pub const FILE_VERSION: u32 = 1;

/// The bytes of the results that a baked graph's store keeps, and of the largest that it keeps.
const STORE: StoreConfig = StoreConfig {
    budget: 256 << 20,
    max_result: 64 << 20,
};

#[derive(Debug)]
pub struct UnapprovedJavaScript;
impl std::fmt::Display for UnapprovedJavaScript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cannot publish a live JavaScript function without an approved package")
    }
}
impl std::error::Error for UnapprovedJavaScript {}

fn invalid(error: impl std::fmt::Display) -> DataFusionError {
    exec_datafusion_err!("the file of a chart graph: {error}")
}

/// The bytes of `schema` in a file: an encoded `datafusion_common.Schema`.
fn schema_bytes(schema: &Schema) -> Result<Vec<u8>> {
    let schema = protobuf::Schema::try_from(schema).map_err(invalid)?;
    Ok(schema.encode_to_vec())
}

/// The schema of `bytes`, which [`schema_bytes`] wrote.
fn schema_of(bytes: &[u8]) -> Result<SchemaRef> {
    let schema = protobuf::Schema::decode(bytes).map_err(invalid)?;
    Ok(Arc::new(Schema::try_from(&schema).map_err(invalid)?))
}

/// The name of the column of a value in a file.
const VALUE: &str = "value";

/// The bytes of `value` in a file: an Arrow IPC stream of one column and one row.
fn value_bytes(value: &ScalarValue) -> Result<Vec<u8>> {
    let array = value.to_array()?;
    let field = Field::new(VALUE, array.data_type().clone(), true);
    let schema = Arc::new(Schema::new(vec![field]));
    let batch = RecordBatch::try_new(schema.clone(), vec![array])?;
    batch_bytes(&schema, &[batch])
}

fn batch_bytes(schema: &Schema, batches: &[RecordBatch]) -> Result<Vec<u8>> {
    let mut ipc = Vec::new();
    let mut writer = StreamWriter::try_new(&mut ipc, schema)?;
    for batch in batches {
        writer.write(batch)?;
    }
    writer.finish()?;
    drop(writer);
    Ok(ipc)
}

/// The value of `bytes`, which [`value_bytes`] wrote.
fn value_of(bytes: &[u8]) -> Result<ScalarValue> {
    let mut reader = StreamReader::try_new(Cursor::new(bytes), None)?;
    match reader.next() {
        Some(batch) => {
            let batch = batch?;
            match (batch.num_columns(), batch.num_rows()) {
                (1, 1) => avenger_datafusion_shared::scalar_from_array(batch.column(0).as_ref(), 0),
                _ => Err(invalid("a value of several columns or rows")),
            }
        }
        None => Err(invalid("no value")),
    }
}

/// The value of the one row and the first column of `batches`, the rows of the plan of a value
/// whose schema is `schema`, or a null of the column's type for no row.
fn first_value(batches: &[RecordBatch], schema: &Schema) -> Result<ScalarValue> {
    match batches.iter().find(|batch| batch.num_rows() > 0) {
        Some(batch) => avenger_datafusion_shared::scalar_from_array(batch.column(0).as_ref(), 0),
        None => match schema.fields().first() {
            Some(field) => ScalarValue::try_from(field.data_type()),
            None => plan_err!("the plan of a value has no column"),
        },
    }
}

/// The resolution of a selection as a file names it.
fn resolution_file(resolution: Resolution) -> proto::Resolution {
    match resolution {
        Resolution::Global => proto::Resolution::Global,
        Resolution::Union => proto::Resolution::Union,
        Resolution::Intersect => proto::Resolution::Intersect,
    }
}

/// The resolution that a file names, which is global when the file names none.
fn resolution_of(resolution: proto::Resolution) -> Resolution {
    match resolution {
        proto::Resolution::Union => Resolution::Union,
        proto::Resolution::Intersect => Resolution::Intersect,
        proto::Resolution::Global | proto::Resolution::Unspecified => Resolution::Global,
    }
}

impl ChartGraphFile {
    /// The file of `bytes`, of a version that this reader reads.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let file = ChartGraphFile::decode(bytes).map_err(invalid)?;
        if file.version != FILE_VERSION {
            return Err(invalid(format!(
                "version {} of the file, which this reader, of version {FILE_VERSION}, does not read",
                file.version
            )));
        }
        Ok(file)
    }
}

impl ResultFile {
    /// The file of `kept`, whose batches take the schema `schema` of the columns that it holds.
    fn of(kept: &Kept, schema: SchemaRef) -> Result<Self> {
        let batches = kept.project(&kept.columns, schema.clone())?;
        let ipc = batch_bytes(&schema, &batches)?;
        Ok(Self {
            columns: kept.columns.iter().map(|column| *column as u32).collect(),
            ordered: kept.ordered,
            ordering: (kept.ordering.iter())
                .map(|(column, options)| OrderFile {
                    column: *column as u32,
                    descending: options.descending,
                    nulls_first: options.nulls_first,
                })
                .collect(),
            ipc,
        })
    }

    fn kept(&self) -> Result<Kept> {
        let reader = StreamReader::try_new(Cursor::new(&self.ipc), None)?;
        let batches = reader.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Kept::new(
            self.columns.iter().map(|column| *column as usize).collect(),
            batches,
            self.ordered,
            (self.ordering.iter())
                .map(|order| {
                    let options = SortOptions {
                        descending: order.descending,
                        nulls_first: order.nulls_first,
                    };
                    (order.column as usize, options)
                })
                .collect(),
        ))
    }
}

/// A selection of a document: its name, the placeholder of its state without `$`, its
/// resolution, and the columns that its tools test, or `None` when they are unknown, as in a
/// graph that a file gave.
#[derive(Clone, Debug)]
pub struct ChartSelection {
    pub name: String,
    pub placeholder: String,
    pub resolution: Resolution,
    pub fields: Option<Vec<String>>,
}

/// A value that a document computes, as the `SET` of a script variable or
/// the `DEFAULT` of a later one does: the name of the variable that takes it, the placeholder of
/// the value without `$`, and its plan, of one row and one column, which reads the variables and
/// the values before it by their placeholders. A run computes the values in their order, and
/// binds each for the plans after it.
///
/// A value with a `schedule` is that of a statement on a schedule, as a `SET` with
/// `OPTIONS (every = ...)` is. The graph holds it between the runs of its statement, and its
/// plan reads the value that it holds by the value's own placeholder.
#[derive(Clone, Debug)]
pub struct ChartValue {
    pub name: String,
    pub placeholder: String,
    pub plan: LogicalPlan,
    pub schedule: Option<ChartSchedule>,
}

/// How often a statement on a schedule runs: at each period of a number of milliseconds, at
/// each frame that the host draws, or at each period of the milliseconds that a plan gives.
///
/// The plan has one row and one column, of a whole number. It reads the variables and the
/// values before the statement by their placeholders, as the plan of a value does, and the
/// values of its own statement, which the graph holds. The graph computes it when a period
/// starts: in the tick where the statement is enabled, at the place of the statement, and
/// after each run of the statement, with the values of that run. The period keeps that
/// length until it ends. A number of zero or less is an error, which ends the tick as a
/// statement that fails does. A null starts no period: the graph computes the plan again at
/// each tick, and the period starts in the tick where the plan gives a number.
#[derive(Clone, Debug, PartialEq)]
pub enum Period {
    /// The table runs on its first read and after an input changes.
    OnChange,
    /// Run once at startup and on changes to current inputs.
    Input,
    Millis(u64),
    Frame,
    Plan(LogicalPlan),
}

/// When a graph next wants a tick of its statements on a schedule: at each frame that the host
/// draws, or at a time on the clock of the host, which is the time that the host gives
/// [`ChartGraph::tick`]. A time that passed asks for a tick at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextTick {
    Frame,
    At(Duration),
}

/// The schedule of a value: the position `statement` of its statement among the document's
/// statements on a schedule, its period, and the value `first` that the variable has before
/// the first run of the statement. The values of one statement of several variables have one
/// `statement` and one period, and stand side by side among the values of the graph: a run of
/// the statement computes each of them from the values before it, and then holds them all.
///
/// `enabled` is the plan of the condition of the schedule, of one row and one column of a
/// boolean, which reads what the plan of a [`Period::Plan`] reads. The graph computes it at
/// each tick, at the place of the statement, and a null counts as false. While it is false,
/// the statement does not run, and keeps its value. In the tick where it turns true, a period
/// starts, and the time that passed before is not kept. A statement without it is enabled at
/// the first tick of the graph. A plan that fails ends the tick as a statement that fails
/// does.
///
/// `immediate` is whether the statement also runs in the tick where it is enabled, where a
/// statement of each frame runs too. A statement with a period of milliseconds and without
/// it first runs when its first period ends.
///
/// With `events`, a graph whose plans read the events adds a row of the type `set` to its log
/// for each new value that a run of the statement gives the variable, with the name of the
/// variable and the value as text, after the tick of the run.
///
/// `previous` is the placeholder, without `$`, of the value that the variable held when the
/// latest tick of the graph began, which any plan of the graph can read. The values of one
/// variable have one such placeholder.
///
/// `new_events` is the events since the last tick of the statement, whose table the plan of
/// the value scans: the graph gives the table its events before each run of the statement.
/// The values of one statement share it.
#[derive(Clone, Debug)]
pub struct ChartSchedule {
    pub statement: usize,
    pub period: Period,
    pub enabled: Option<LogicalPlan>,
    pub immediate: bool,
    pub first: ScalarValue,
    pub events: bool,
    pub previous: Option<String>,
    pub new_events: Option<NewEvents>,
    pub skip_initial_if_empty: bool,
}

/// An `INSERT [INTO]` statement targeting a writable stream.
#[derive(Clone, Debug)]
pub struct ChartInsert {
    pub statement: usize,
    pub target: Arc<Producer>,
    pub plan: LogicalPlan,
    /// Whether the plan's trailing output column is `__avenger_origin: FixedSizeBinary(16)`.
    pub has_origin_col: bool,
    pub period: Period,
    pub enabled: Option<LogicalPlan>,
    pub immediate: bool,
    pub new_events: Option<NewEvents>,
    pub writer_order: usize,
    pub skip_initial_if_empty: bool,
}

/// A `STREAM_CHANGES(expr)` emitter targeting a change stream `(value T)`.
#[derive(Clone, Debug)]
pub struct ChartChanges {
    pub statement: usize,
    pub target: Arc<Producer>,
    pub plan: LogicalPlan,
}

/// One step in the unified topological DAG schedule of a [`ChartGraph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DagStep {
    Stream(usize),
    Insert(usize),
    FlushStream(usize),
    Changes(usize),
    Value(usize),
    Table(usize),
    Writer(usize),
}

/// A script table and its query. `values` counts the values that precede the
/// table. The graph runs them before the table and makes the result available
/// to the values and charts that follow it.
///
/// A timer also has a statement index and access to the rows at tick start.
/// With [`Period::OnChange`], leave timer options empty and `immediate` false.
///
/// `enabled` is the plan of the condition of the schedule, as [`ChartSchedule::enabled`] is,
/// and `immediate` is whether the statement also runs in the tick where it is enabled, as
/// [`ChartSchedule::immediate`] is. `new_events` is the events since the last tick of the
/// statement, as [`ChartSchedule::new_events`] is.
#[derive(Clone, Debug)]
pub struct ChartTable {
    pub name: String,
    pub rows: TableRows,
    pub plan: LogicalPlan,
    pub statement: usize,
    pub period: Period,
    pub enabled: Option<LogicalPlan>,
    pub immediate: bool,
    pub new_events: Option<NewEvents>,
}

/// The file of a baked graph, with the number of its charts that travel with their plans, which
/// run again where the file runs, and a warning for each chart or value that reads a selection
/// or a variable and travels without its plan, so it does not follow them there. A file without
/// a plan shows the charts of its rows for every state of its selections and every value of its
/// variables, so a host can draw them without the file.
#[derive(Clone, Debug)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub plans: usize,
    pub has_writers: bool,
    pub tooltips: usize,
    pub warnings: Vec<String>,
}

/// A deferred tooltip content plan attached to a chart in a [`ChartGraph`].
#[derive(Clone, Debug)]
pub struct ChartTooltip {
    pub chart: usize,
    pub slot: u32,
    pub plan: LogicalPlan,
    /// Placeholder names (without `$`) bound from the hovered mark row at execution time.
    pub params: Vec<String>,
}

#[derive(Clone)]
struct TooltipPlan {
    chart: usize,
    slot: u32,
    schema: SchemaRef,
    params: Vec<String>,
    graph: QueryGraph,
}

/// The columns that the tools of each of `selections` test, by its placeholder.
fn fields(selections: &[ChartSelection]) -> BTreeMap<String, Option<Vec<String>>> {
    (selections.iter())
        .map(|selection| (selection.placeholder.clone(), selection.fields.clone()))
        .collect()
}

/// A stand-in for a `selected` call whose state is unknown: a predicate that reads the columns
/// that the selection's tools test. It is volatile, so the optimizer neither folds nor drops it,
/// and a plan with it reads the columns that the plan reads for any state. It never runs.
#[derive(Debug, PartialEq, Eq, Hash)]
struct AnyState {
    signature: Signature,
}

impl ScalarUDFImpl for AnyState {
    fn name(&self) -> &str {
        "selected_for_any_state"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Boolean)
    }

    fn invoke_with_args(&self, _: ScalarFunctionArgs) -> Result<ColumnarValue> {
        internal_err!("the stand-in of a selection's test never runs")
    }
}

/// The placeholder of `expr` when `expr` is a `selected` call on a placeholder.
fn selected_placeholder(expr: &Expr) -> Option<&str> {
    let Expr::ScalarFunction(ScalarFunction { func, args }) = expr else {
        return None;
    };
    match args.first() {
        Some(Expr::Placeholder(Placeholder { id, .. })) if func.name() == "selected" => Some(id),
        _ => None,
    }
}

/// `plan` with each `selected` call replaced by a stand-in that reads the call's other arguments
/// and the columns that `fields` names for its selection, by its placeholder without `$`, or
/// every column of the call's input when `fields` names none.
fn for_any_state(
    plan: LogicalPlan,
    fields: &BTreeMap<String, Option<Vec<String>>>,
) -> Result<LogicalPlan> {
    let stand_in = Arc::new(ScalarUDF::new_from_impl(AnyState {
        signature: Signature::variadic_any(Volatility::Volatile),
    }));
    plan.transform_up_with_subqueries(|plan| {
        let schema = merge_schema(&plan.inputs());
        let names = NamePreserver::new(&plan);
        plan.map_expressions(|expr| {
            let name = names.save(&expr);
            let replaced = expr.transform_up(|expr| {
                let Some(id) = selected_placeholder(&expr) else {
                    return Ok(Transformed::no(expr));
                };
                let known = fields.get(id.trim_start_matches('$')).cloned().flatten();
                let columns: Vec<Column> = match known {
                    Some(names) => (names.iter())
                        .flat_map(|name| schema.columns_with_unqualified_name(name))
                        .collect(),
                    None => schema.columns(),
                };
                let Expr::ScalarFunction(ScalarFunction { args, .. }) = expr else {
                    unreachable!("a `selected` call");
                };
                // The first argument is the placeholder, and the others can read columns, as the
                // struct of a faceted plot's partition does.
                let mut read: Vec<Expr> = args.into_iter().skip(1).collect();
                read.extend(columns.into_iter().map(Expr::Column));
                // A call always has an argument, so the stand-in is a call of one at least.
                read.push(Expr::Literal(true.into(), None));
                Ok(Transformed::yes(stand_in.call(read)))
            })?;
            Ok(replaced.update_data(|expr| name.restore(expr)))
        })
    })
    .data()
}

/// `plan` with the placeholder of each parameter that `bound` accepts, by its id, replaced by
/// its value in `params`. The other placeholders stay, as those of selections and of the
/// variables that a run binds, where `LogicalPlan::with_param_values` fails on a placeholder
/// without a value.
fn with_params(
    plan: LogicalPlan,
    bound: impl Fn(&str) -> bool,
    params: &ParamValues,
) -> Result<LogicalPlan> {
    plan.transform_up_with_subqueries(|plan| {
        let names = NamePreserver::new(&plan);
        plan.map_expressions(|expr| {
            let name = names.save(&expr);
            let bound = expr.transform_up(|expr| match &expr {
                Expr::Placeholder(Placeholder { id, .. }) if bound(id) => {
                    let value = params.get_placeholders_with_values(id)?;
                    Ok(Transformed::yes(Expr::Literal(value.value, value.metadata)))
                }
                _ => Ok(Transformed::no(expr)),
            })?;
            Ok(bound.update_data(|expr| name.restore(expr)))
        })
    })
    .data()
}

/// The names of the columns of `plan`'s output.
fn names(plan: &LogicalPlan) -> Vec<String> {
    let fields = plan.schema().fields().iter();
    fields.map(|field| field.name().clone()).collect()
}

/// A table of a baked graph: the schema of its scan, the names of its scan's columns in the plan
/// that computed the table, its rows, with the columns that the plans can read, and the provider
/// through which the graph's plans scan it.
#[derive(Clone)]
struct BakedTable {
    scan: SchemaRef,
    names: Vec<String>,
    kept: Arc<Kept>,
    provider: Arc<dyn TableProvider>,
}

/// The tables of a baked graph as its bake finds them, with the node of each.
#[derive(Default)]
struct Tables {
    nodes: Vec<usize>,
    tables: Vec<BakedTable>,
}

/// What a bake knows of the graph that it runs: the nodes, whether each reads a selection or a
/// variable that a run binds, the columns of each node that the plans read for any state, and
/// the result of each node for the first state.
struct Bake<'a> {
    nodes: &'a Nodes,
    follows: Vec<bool>,
    columns: Vec<BTreeSet<usize>>,
    results: Vec<Option<Arc<Kept>>>,
}

impl Bake<'_> {
    /// The columns of the node at `index` that its table holds: the columns that the plans read,
    /// with its first column when they read only its rows.
    fn table_columns(&self, index: usize) -> Vec<usize> {
        self.columns[index].iter().copied().collect()
    }

    /// The result of the node at `index` with its table's columns.
    fn table(&self, index: usize) -> Result<Kept> {
        let Some(kept) = &self.results[index] else {
            return internal_err!("the bake of a graph has no result of the node {index}");
        };
        let columns = self.table_columns(index);
        let scan = cut_schema(&self.nodes.nodes[index].plan);
        let schema = project_schema(&scan, Some(&columns))?;
        let batches = kept.project(&columns, schema)?;
        Ok(Kept::new(
            columns,
            batches,
            kept.ordered,
            kept.ordering.clone(),
        ))
    }

    /// The plan of the node at `index` with the plans of the nodes below it that read a
    /// selection, a variable, or the events in place of their cuts, and a scan of a table of
    /// `tables` at each cut over a node that reads none. A cut is `cut_scan`'s projection over
    /// the scan of an input, so the plan below replaces the projection, with the names of the
    /// projection's columns.
    fn assemble(&self, index: usize, tables: &mut Tables) -> Result<LogicalPlan> {
        let node = &self.nodes.nodes[index];
        node.plan
            .clone()
            .transform_down_with_subqueries(|plan| {
                let LogicalPlan::Projection(projection) = &plan else {
                    return Ok(Transformed::no(plan));
                };
                let LogicalPlan::TableScan(scan) = projection.input.as_ref() else {
                    return Ok(Transformed::no(plan));
                };
                let Some(cut) = scan.source.as_ref().downcast_ref::<CutSource>() else {
                    return Ok(Transformed::no(plan));
                };
                let input = node.inputs[cut.input];
                if self.follows[input] {
                    let below = named_as(self.assemble(input, tables)?, &projection.schema)?;
                    return Ok(Transformed::new(below, true, TreeNodeRecursion::Jump));
                }
                let position = match tables.nodes.iter().position(|node| *node == input) {
                    Some(position) => position,
                    None => {
                        let below = &self.nodes.nodes[input].plan;
                        let kept = Arc::new(self.table(input)?);
                        let scan = cut_schema(below);
                        let names = names(below);
                        tables.nodes.push(input);
                        tables.tables.push(BakedTable {
                            provider: kept_table(scan.clone(), kept.clone(), names.clone()),
                            scan,
                            names,
                            kept,
                        });
                        tables.nodes.len() - 1
                    }
                };
                let source = provider_as_source(tables.tables[position].provider.clone());
                let scan = scan_under(&projection.schema, &format!("table_{position}"), source)?;
                Ok(Transformed::new(scan, true, TreeNodeRecursion::Jump))
            })
            .data()
    }
}

/// `below` with the qualifier and the name that `schema` gives each column. Two cuts over one
/// node, such as two scans of a table under two names, give its columns different qualifiers.
fn named_as(below: LogicalPlan, schema: &DFSchemaRef) -> Result<LogicalPlan> {
    let named =
        (below.schema().iter().zip(schema.iter())).all(|((had, field), (qualifier, as_field))| {
            had == qualifier && field.name() == as_field.name()
        });
    if named {
        return Ok(below);
    }
    let exprs = (below.schema().columns().into_iter().zip(schema.iter()))
        .map(|(column, (qualifier, field))| {
            Expr::Column(column).alias_qualified(qualifier.cloned(), field.name())
        })
        .collect();
    Ok(LogicalPlan::Projection(Projection::try_new_with_schema(
        exprs,
        Arc::new(below),
        schema.clone(),
    )?))
}

/// The positions among `tables` of the tables that `plan` scans, in the order of its scans.
fn tables_of(plan: &LogicalPlan, tables: &[BakedTable]) -> Result<Vec<usize>> {
    let mut found = Vec::new();
    plan.apply_with_subqueries(|plan| {
        if let LogicalPlan::TableScan(scan) = plan {
            if let Ok(provider) = source_as_provider(&scan.source) {
                let position =
                    (tables.iter()).position(|table| Arc::ptr_eq(&table.provider, &provider));
                if let Some(position) = position {
                    if !found.contains(&position) {
                        found.push(position);
                    }
                }
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(found)
}

/// What the encoder of a graph's file checks a plan with: the graph's session and tables, the
/// columns that the tools of the selections test, the hosts of the session, and the first values
/// of the variables and of the values.
struct Travel<'a> {
    state: &'a SessionState,
    tables: &'a [BakedTable],
    /// The tables that the graph holds between the ticks of its statements on a schedule.
    held: Vec<Arc<dyn TableProvider>>,
    fields: &'a BTreeMap<String, Option<Vec<String>>>,
    hosts: Hosts,
    context: TaskContext,
    /// The ids of the placeholders that a run binds, and their first values.
    bound: BTreeSet<String>,
    first: ParamValues,
}

impl Travel<'_> {
    /// The bytes of `plan` when it travels, with the tables of the file, `used`, and the tables
    /// that the plan scans, by their positions among the graph's.
    async fn of(
        &self,
        plan: &LogicalPlan,
        used: &[usize],
        deferred: bool,
    ) -> Result<(Vec<u8>, Vec<usize>)> {
        let mut with_plan = used.to_vec();
        for table in tables_of(plan, self.tables)? {
            if !with_plan.contains(&table) {
                with_plan.push(table);
            }
        }
        let providers = (with_plan.iter())
            .map(|table| self.tables[*table].provider.clone())
            .collect();
        let codec = PlanCodec::new(self.hosts.clone(), providers).with_held(self.held.clone());
        let bytes = codec.encode(plan)?;
        // The reader's check: the plan decodes, optimizes, and plans in the graph's session, for
        // a state that tests the selections' columns and the first values of the variables.
        let decoded = codec.decode(&bytes, &self.context)?;
        if wasm::inventory(std::iter::once(plan))? != wasm::inventory(std::iter::once(&decoded))? {
            return plan_err!("Wasm reference lost in plan round trip");
        }
        if inventory(std::iter::once(plan))? != inventory(std::iter::once(&decoded))? {
            return plan_err!("JavaScript reference lost in plan round trip");
        }
        // Physical planning can fold a failing scalar in an inactive branch.
        // The decoder checks the plan schema and slot types without executing it.
        if deferred {
            return Ok((bytes, with_plan));
        }
        let decoded = for_any_state(decoded, self.fields)?;
        let decoded = with_params(decoded, |id| self.bound.contains(id), &self.first)?;
        let state = self.state;
        state
            .create_physical_plan(&state.optimize(&decoded)?)
            .await?;
        Ok((bytes, with_plan))
    }
}

/// A chart of a graph: the schema of its rows, its rows for the first state, which a baked
/// graph holds, and the position of its plan among the graph's plans, when it has one.
#[derive(Clone)]
struct Chart {
    schema: SchemaRef,
    first: Option<Arc<Kept>>,
    plan: Option<usize>,
}

/// A value of a graph: the name of the variable that takes it, the placeholder of the value
/// without `$`, the value for the first values of the variables, which a baked graph holds, and
/// the graph of its plan, when it has one. A value without a plan is its first value in every
/// run. The first value of a value with a schedule is the value before the first run of its
/// statement, which a live graph holds too.
#[derive(Clone)]
struct Value {
    name: String,
    placeholder: String,
    first: Option<ScalarValue>,
    graph: Option<QueryGraph>,
    schedule: Option<Schedule>,
    /// The placeholder of the value of the variable as the latest tick began, without `$`, of
    /// a value with a schedule.
    previous: Option<String>,
    /// The events since the last tick of the statement of a value with a schedule.
    new_events: Option<NewEvents>,
    /// Auxiliary scalar plans run only when the owning producer asks for them.
    auxiliary: Option<Auxiliary>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Auxiliary {
    Schedule(&'static str),
    Writer,
}

impl Value {
    /// A tuple assignment occupies adjacent slots. Both optimizations must
    /// agree on its boundaries so no one output can be cached on its own.
    fn statements(values: &[Self]) -> impl Iterator<Item = (usize, &[Self])> {
        let mut start = 0;
        values
            .chunk_by(|a, b| a.schedule.is_some() && a.schedule == b.schedule)
            .map(move |group| {
                let position = start;
                start += group.len();
                (position, group)
            })
    }

    /// The value in a message: the value of its variable, or the option of its statement.
    fn label(&self) -> String {
        match self.auxiliary {
            Some(Auxiliary::Writer) => format!("an input of writer `{}`", self.name),
            Some(Auxiliary::Schedule(option)) => {
                format!("the option `{option}` of `{}`", self.name)
            }
            None => format!("the value of `{}`", self.name),
        }
    }
}

/// A table of a graph: its name, the rows that the graph holds of
/// it, the graph of its plan, when it has one, its schedule, the number of the graph's values
/// that stand before its statement, and the events since the last tick of its statement. A
/// table without a plan keeps its initial rows.
#[derive(Clone)]
struct Table {
    name: String,
    rows: TableRows,
    // Snapshot at bake time. The mutable provider may have moved by the time
    // we encode the graph. Some(empty) is a valid initial result.
    first: Option<Vec<RecordBatch>>,
    graph: Option<QueryGraph>,
    schedule: Schedule,
    new_events: Option<NewEvents>,
}

#[derive(Clone)]
struct Insert {
    target_stream: usize,
    graph: Option<QueryGraph>,
    has_origin_col: bool,
    schedule: Schedule,
    new_events: Option<NewEvents>,
    writer_order: usize,
}

#[derive(Clone)]
struct StreamChanges {
    statement: usize,
    target_stream: usize,
    graph: Option<QueryGraph>,
}

/// The schedule of a statement: the position of the statement among the statements on a
/// schedule, its period, the position among the graph's values of the plan of its condition
/// `enabled`, when it has one, whether the statement also runs in the tick where it is
/// enabled, and whether a new value of its variable is a row of the events.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Schedule {
    statement: usize,
    every: Every,
    enabled: Option<usize>,
    immediate: bool,
    events: bool,
    skip_initial_if_empty: bool,
}

/// The period of a statement, as [`Period`] is, with the position among the graph's values of
/// the plan that gives a period its length.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Every {
    OnChange,
    /// Run once at startup and on changes to current inputs.
    Input,
    Millis(u64),
    Frame,
    Value(usize),
}

/// What a graph holds of its statements on a schedule: whether the graph started, as its
/// first tick does, the number of the log's events when the latest tick ended, before the
/// rows that the tick wrote, the positions of the statements that are enabled, the time where the
/// period of each statement with a period of milliseconds started, by the position of the
/// statement, once a tick gave the graph a time, the length of the period in progress of
/// each statement whose plan gives it, the value of each statement that ran, by its
/// placeholder without `$`, the value that each variable held when the latest tick began, by
/// the placeholder of that value, the positions of the tables whose rows changed since
/// the latest tick began, and the inputs of a run that the latest tick computed, when the
/// tick changed what a chart reads, until a run or the next tick takes them.
#[derive(Default)]
struct Held {
    edit_revision: u64,
    blocked: Arc<blocked::Blocked>,
    first: Option<FirstDraw>,
    generation: u64,
    accepted: History,
    reported: BTreeMap<(u64, String), Vec<Clause>>,
    delivered: Option<Inputs>,
    installed: HashMap<usize, Vec<crate::key::NodeKey>>,
    input_reads: HashMap<usize, Arc<InputReads>>,
    input_keys: HashMap<usize, InputKey>,
    restored: HashMap<usize, InputState>,
    timed_sample: HashMap<Of, bool>,
    started: bool,
    tick_id: i64,
    // A failed evaluation leaves its cursor and change key untouched.
    pending: Option<Pending>,
    log: i64,
    // A disabled timer can become eligible during an input-only pass. Pin
    // that interval without starting its deadline or firing it until a tick.
    armed: BTreeSet<usize>,
    enabled: BTreeSet<usize>,
    starts: HashMap<usize, Duration>,
    lengths: HashMap<usize, Duration>,
    values: HashMap<String, ScalarValue>,
    previous: HashMap<String, ScalarValue>,
    change_values: HashMap<usize, ScalarValue>,
    moved: BTreeSet<usize>,
    ticked: Option<Ticked>,
    /// Active popup sessions keyed by trigger `(panel, mark_id)`.
    open_popups: BTreeMap<(Option<Vec<u8>>, Option<String>), String>,
}

// A retry continues the failed snapshot unless new input has arrived. Timer
// rows published after a failed model walk are themselves new input.
struct Pending {
    snapshot: bool,
    writes: Option<RecordBatch>,
}

/// Resolved once per graph. Keep source addresses local to this graph.
#[derive(Default)]
struct InputReads {
    reads: crate::reads::Reads,
    sources: Vec<usize>,
    tables: BTreeSet<usize>,
    log: bool,
    reader: Option<NewEvents>,
    definition: u64,
}

/// Only current dependencies can wake a statement. The execution cache still
/// sees every parameter and source, including the previous snapshot.
#[derive(Default, PartialEq, Eq, Clone)]
struct InputKey {
    params: Vec<ScalarValue>,
    selections: Vec<crate::key::SelectionKey>,
    versions: Vec<u64>,
    files: u64,
    log: Option<i64>,
}

/// The inputs of a run that a tick computed, with what they read: the fingerprints of the
/// clauses of each selection, by its name, the values of the variables, and the store's count
/// of the changes of its sources when the tick's statements ended, before the tick wrote its
/// rows of the log.
#[derive(Clone)]
struct Ticked {
    history: History,
    clauses: BTreeMap<String, Vec<u64>>,
    changes: u64,
    inputs: Inputs,
}

impl Ticked {
    fn matches(&self, changes: u64, clauses: &BTreeMap<String, Vec<Clause>>) -> bool {
        self.changes == changes && self.clauses == fingerprints(clauses)
    }
}

/// The fingerprints of the clauses of each selection of `clauses`, by its name.
fn fingerprints(clauses: &BTreeMap<String, Vec<Clause>>) -> BTreeMap<String, Vec<u64>> {
    (clauses.iter())
        .map(|(name, clauses)| {
            (
                name.clone(),
                clauses.iter().map(Clause::fingerprint).collect(),
            )
        })
        .collect()
}

/// What the statements on a schedule of a computation of a run's inputs did, up to its end or
/// its error: whether one gave its variable another value or its table other rows, and the new
/// values of the variables whose schedules ask for a row of the events, each with the name of
/// its variable, in the order of the values.
#[derive(Default)]
struct Walked {
    history: History,
    deferred_input: bool,
    changed: bool,
    rows: Vec<(String, ScalarValue)>,
}

/// A period of `millis` milliseconds as a time: 1 millisecond at least.
fn period_of(millis: u64) -> Duration {
    Duration::from_millis(millis.max(1))
}

/// What a computation of a run's inputs does with the statements on a schedule.
#[derive(Clone, Copy)]
enum Pass {
    /// The first state of a bake: each value with a schedule is its value before the first
    /// run, and no statement runs.
    First,
    /// A run: each statement holds its value, and none runs.
    Hold,
    /// A tick, at the time that its host gave it, which the start of a run does not have:
    /// each statement that is due runs.
    Tick(Option<Duration>),
    Input,
}

fn compiled(
    store: &ResultStore,
    state: &SessionState,
    plan: LogicalPlan,
) -> Result<(QueryGraph, LogicalPlan)> {
    let plan = subqueries_as_joins(plan)?;
    Ok((store.compile(state, vec![plan.clone()])?, plan))
}

/// Where the plans of a graph read their rows.
#[derive(Clone)]
enum Source {
    /// The sources of the charts' plans `plans`, of the values' plans `values`, and of the
    /// plans `scheduled` of the tables with a schedule, which the graph compiled on `store` in
    /// `state`.
    Live {
        store: ResultStore,
        state: SessionState,
        plans: Vec<LogicalPlan>,
        values: Vec<LogicalPlan>,
        scheduled: Vec<LogicalPlan>,
        inserts: Vec<LogicalPlan>,
        changes: Vec<LogicalPlan>,
        tooltips: Vec<LogicalPlan>,
    },
    /// The graph's own tables `tables`, which its plans `plans` scan in `state`, the plans
    /// `values` of its values, one for each value, or none for a value without a plan, and the
    /// plans `scheduled` of its tables with a schedule, likewise.
    Baked {
        state: SessionState,
        tables: Vec<BakedTable>,
        plans: Vec<LogicalPlan>,
        values: Vec<Option<LogicalPlan>>,
        scheduled: Vec<Option<LogicalPlan>>,
        inserts: Vec<Option<LogicalPlan>>,
        changes: Vec<Option<LogicalPlan>>,
        tooltips: Vec<LogicalPlan>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Of {
    Value(usize),
    Table(usize),
    Insert(usize),
    Changes(usize),
}

/// The final binding of a script variable at the point being inspected.
pub enum InspectionBinding {
    Constant(ScalarValue),
    /// A graph parameter without the leading dollar sign.
    Parameter(String),
}

struct Inspection {
    bindings: BTreeMap<String, InspectionBinding>,
    last: Mutex<Option<ParamValues>>,
}

/// The charts of one document as one graph, which returns the rows of each chart for the clauses
/// of the document's selections and the values of the variables that its widgets set. A live
/// graph reads the sources of its plans. A baked graph reads its own tables, so it runs where
/// the sources are not, and it encodes as a file. Clones share the graph.
#[derive(Clone)]
pub struct ChartGraph {
    wasm_owner: Option<avenger_sql_wasm_functions::Owner>,
    writers: Vec<Writer>,
    serial: Arc<tokio::sync::RwLock<()>>,
    graph: Option<QueryGraph>,
    charts: Vec<Chart>,
    tooltips: Vec<TooltipPlan>,
    selections: Vec<ChartSelection>,
    /// One execution plan per eligible multi-target SET, keyed by its first value.
    tuples: Arc<BTreeMap<usize, tuples::Tuple>>,
    empty: Arc<BTreeMap<usize, empty::Empty>>,
    values: Vec<Value>,
    /// The temporary tables with a schedule, in the order of their statements.
    tables: Vec<Table>,
    /// All streams (derived, writable, and change streams) in topological order.
    streams: Vec<Arc<Producer>>,
    inserts: Vec<Insert>,
    changes: Vec<StreamChanges>,
    steps: Vec<DagStep>,
    params: ParamValues,
    source: Source,
    /// The store of the graphs of the plans.
    store: ResultStore,
    /// Raw `avenger.events` log, when the graph reads host events.
    events: Option<EventQueue>,
    /// The values of the statements on a schedule, which the clones share.
    held: Arc<Mutex<Held>>,
    /// Only hosts that inspect live variables keep the bindings of the last successful run.
    inspection: Option<Arc<Inspection>>,
    /// Which laid-out elements the document observes via `size.<id>` or `type = 'viewport'`.
    viewport_subscription: ViewportSubscription,
}

/// `plan` with its subqueries as joins, by the rules of DataFusion's optimizer that rewrite them
/// when a plan runs, in the optimizer's order: a comparison with `ANY` or `ALL` becomes a scalar
/// subquery, an `IN` or an `EXISTS` subquery of a filter becomes a semi join, an anti join, or,
/// inside another expression, as under an `OR`, a mark join whose mark the filter reads, and a
/// scalar subquery becomes a join with its one row. The filter stays above the join with the
/// rest of its predicate, so a read of a selection or of a variable beside the subquery stays
/// where it was.
///
/// A graph rewrites its plans before it cuts them, for two reasons. The subquery is then a
/// node of the graph, whose rows a run keeps, where the cells of a subquery expression are no
/// nodes of their own. And DataFusion's message of a plan holds no `IN`, no `EXISTS`, no
/// comparison with `ANY` or `ALL`, and no reference of a subquery to the query outside it, so
/// only the joins pass through a graph's file. A subquery that the rules leave stays an
/// expression.
///
/// Equal extension nodes stay equal: the rules name each join by a counter, so they would
/// rewrite two copies of one node, such as the two references of an input that its readers
/// share, to two plans. The rewrite takes each extension node once, innermost first, and gives
/// every copy the one result. The counter is of the plan, so equal plans rewrite equally.
fn subqueries_as_joins(plan: LogicalPlan) -> Result<LogicalPlan> {
    use datafusion::optimizer::{
        decorrelate_predicate_subquery::DecorrelatePredicateSubquery,
        rewrite_set_comparison::RewriteSetComparison,
        scalar_subquery_to_join::ScalarSubqueryToJoin, Optimizer, OptimizerContext,
    };
    let optimizer = Optimizer::with_rules(vec![
        Arc::new(RewriteSetComparison::new()),
        Arc::new(DecorrelatePredicateSubquery::new()),
        Arc::new(ScalarSubqueryToJoin::new()),
    ]);
    let config = OptimizerContext::new();
    let rewrite = |plan: LogicalPlan| optimizer.optimize(plan, &config, |_, _| {});
    let mut rewritten: HashMap<LogicalPlan, LogicalPlan> = HashMap::new();
    let plan = plan
        .transform_up_with_subqueries(|node| {
            if !matches!(node, LogicalPlan::Extension(_)) {
                return Ok(Transformed::no(node));
            }
            if let Some(known) = rewritten.get(&node) {
                return Ok(Transformed::yes(known.clone()));
            }
            let inputs = (node.inputs().into_iter().cloned())
                .map(&rewrite)
                .collect::<Result<Vec<_>>>()?;
            let result = node.with_new_exprs(node.expressions(), inputs)?;
            rewritten.insert(node, result.clone());
            Ok(Transformed::yes(result))
        })
        .data()?;
    rewrite(plan)
}

/// The id of the placeholder whose name is `placeholder`, as a plan holds it.
fn id(placeholder: &str) -> String {
    format!("${placeholder}")
}

/// A table that the plans of a graph scan, and the table of the same schema that the plans of
/// another graph scan in its place.
type Swap = (Arc<dyn TableProvider>, Arc<dyn TableProvider>);

/// `plan` with each scan of the first table of a pair of `swaps`, in its subqueries too, as a
/// scan of the second.
fn scans_replaced(plan: LogicalPlan, swaps: &[Swap]) -> Result<LogicalPlan> {
    plan.transform_up_with_subqueries(|plan| {
        let LogicalPlan::TableScan(scan) = &plan else {
            return Ok(Transformed::no(plan));
        };
        let Ok(scanned) = source_as_provider(&scan.source) else {
            return Ok(Transformed::no(plan));
        };
        let Some((_, new)) = swaps.iter().find(|(old, _)| Arc::ptr_eq(&scanned, old)) else {
            return Ok(Transformed::no(plan));
        };
        let mut scan = scan.clone();
        scan.source = provider_as_source(new.clone());
        Ok(Transformed::yes(LogicalPlan::TableScan(scan)))
    })
    .data()
}

impl ChartGraph {
    /// The live graph of `plans`, the unoptimized plans of one document's charts, whose
    /// parameters and selection states are placeholders, with the values `params` of the
    /// parameters and the document's selections `selections`. It compiles the plans on `store`
    /// with `state`'s settings, as [`ResultStore::compile`] does, and runs nothing. Its plans
    /// plan in the session that bakes the graph, so the graph bakes: they hold the aggregates of
    /// their charts, or the declarations that the session's hosts write.
    /// `events` owns the document sequence and unread input for this graph.
    pub fn new(
        store: &ResultStore,
        state: &SessionState,
        plans: Vec<LogicalPlan>,
        params: ParamValues,
        selections: Vec<ChartSelection>,
        events: Option<&EventQueue>,
    ) -> Result<Self> {
        let mut registered = state.clone();
        let wasm_owner = avenger_sql_wasm_functions::register(&mut registered);
        let state = &registered;
        let events = events.cloned();
        let joined = plans
            .into_iter()
            .map(subqueries_as_joins)
            .collect::<Result<Vec<_>>>()?;
        let charts = joined
            .iter()
            .enumerate()
            .map(|(position, plan)| Chart {
                schema: Arc::new(plan.schema().as_arrow().clone()),
                first: None,
                plan: Some(position),
            })
            .collect();
        let graph = match joined.is_empty() {
            true => None,
            false => Some(store.compile(state, joined.clone())?),
        };
        Ok(Self {
            wasm_owner,
            graph,
            charts,
            selections,
            tuples: Arc::default(),
            empty: Arc::default(),
            values: Vec::new(),
            tables: Vec::new(),
            streams: Vec::new(),
            inserts: Vec::new(),
            changes: Vec::new(),
            steps: Vec::new(),
            params,
            source: Source::Live {
                store: store.clone(),
                state: state.clone(),
                plans: joined,
                values: Vec::new(),
                scheduled: Vec::new(),
                inserts: Vec::new(),
                changes: Vec::new(),
                tooltips: Vec::new(),
            },
            tooltips: Vec::new(),
            store: store.clone(),
            events,
            held: Arc::default(),
            writers: Vec::new(),
            serial: Arc::default(),
            inspection: None,
            viewport_subscription: ViewportSubscription::None,
        })
    }

    /// The live graph with the variables `variables` that the document's widgets set, and the
    /// values `values` that the document computes from them, in the order in which a run
    /// computes them. The plans of the charts and of the values read each by its placeholder,
    /// which the parameters of the graph do not name, so the parameters are named too.
    ///
    /// A value with a schedule holds its first value until its statement runs. The first tick
    /// of the graph, which its first run is, runs each such statement of each frame and each
    /// with `immediate`, before it computes the charts, and [`ChartGraph::tick`] runs those
    /// that are due. A run computes none of them at another
    /// time, so a value whose plan reads the time, a chance, or the events stays between its
    /// ticks.
    pub fn with_values(mut self, values: Vec<ChartValue>) -> Result<Self> {
        self.name_params()?;
        let Source::Live {
            store,
            state,
            values: plans,
            ..
        } = &mut self.source
        else {
            return plan_err!("a baked graph holds its values, and takes no others");
        };
        // The plans of the options of the statements stand after the values, one for each
        // statement: its position among the statements, the name of its first variable, and
        // the plan.
        let after = self.values.len() + values.len();
        let mut options: Vec<(usize, &'static str, String, LogicalPlan)> = Vec::new();
        // The position among the values of the plan `plan` of the option `option` of the
        // statement at `statement`, whose first variable is `name`.
        let mut option_at = |statement: usize, option, name: &str, plan| {
            let known = |known: &(usize, &str, _, _)| known.0 == statement && known.1 == option;
            let position = options.iter().position(known).unwrap_or_else(|| {
                options.push((statement, option, name.to_string(), plan));
                options.len() - 1
            });
            after + position
        };
        for value in values {
            let reads = value
                .schedule
                .as_ref()
                .and_then(|schedule| schedule.new_events.as_ref());
            if reads.is_some_and(|r| r.source.is_none()) && self.events.is_none() {
                return plan_err!(
                    "the value of `{}` reads the events since its last tick, and the graph has no log of events",
                    value.name
                );
            }
            let (graph, plan) = compiled(store, state, value.plan)?;
            let (mut schedule, mut first, mut previous, mut new_events) = (None, None, None, None);
            if let Some(of) = value.schedule {
                if of.period == Period::Input
                    && (of.enabled.is_some() || of.immediate || of.events || of.previous.is_none())
                {
                    return plan_err!("invalid input schedule for `{}`", value.name);
                }
                let every = match of.period {
                    Period::Millis(millis) => Every::Millis(millis),
                    Period::Frame => Every::Frame,
                    Period::Input => Every::Input,
                    Period::OnChange => {
                        return plan_err!("Only a table supports the on-change cache")
                    }
                    Period::Plan(plan) => {
                        Every::Value(option_at(of.statement, "every", &value.name, plan))
                    }
                };
                let enabled =
                    (of.enabled).map(|plan| option_at(of.statement, "enabled", &value.name, plan));
                schedule = Some(Schedule {
                    statement: of.statement,
                    every,
                    enabled,
                    immediate: of.immediate,
                    events: of.events,
                    skip_initial_if_empty: of.skip_initial_if_empty,
                });
                first = Some(of.first);
                previous = of.previous;
                new_events = of.new_events;
            }
            self.values.push(Value {
                name: value.name,
                placeholder: value.placeholder,
                first,
                graph: Some(graph),
                schedule,
                previous,
                new_events,
                auxiliary: None,
            });
            plans.push(plan);
        }
        for (statement, option, name, plan) in options {
            let (graph, plan) = compiled(store, state, plan)?;
            self.values.push(Value {
                name,
                placeholder: format!("__{option}_{statement}"),
                first: None,
                graph: Some(graph),
                schedule: None,
                previous: None,
                new_events: None,
                auxiliary: Some(Auxiliary::Schedule(option)),
            });
            plans.push(plan);
        }
        self.empty = Arc::new(empty::compile(&self.values));
        self.tuples = Arc::new(tuples::compile(&self.values, store, state)?);
        self.bind_streams();
        Ok(self)
    }

    /// Names the parameters of the graph, which a graph with variables, values, or tables with
    /// a schedule binds by name.
    fn name_params(&mut self) -> Result<()> {
        match &self.params {
            ParamValues::List(list) if !list.is_empty() => {
                plan_err!("a graph with variables names its parameters, and these are in a list")
            }
            ParamValues::List(_) => {
                self.params = ParamValues::Map(HashMap::new());
                Ok(())
            }
            ParamValues::Map(_) => Ok(()),
        }
    }

    /// Add the tables in statement order after [`Self::with_values`].
    /// A table without a timer runs on its first pass and when an input changes.
    /// A timed table starts empty and takes its first rows when its timer fires.
    pub fn with_tables(mut self, tables: Vec<ChartTable>) -> Result<Self> {
        self.name_params()?;
        let Source::Live {
            store,
            state,
            values: options,
            scheduled: plans,
            ..
        } = &mut self.source
        else {
            return plan_err!("a baked graph holds its tables, and takes no others");
        };
        for table in tables {
            if table.period == Period::Input && (table.enabled.is_some() || table.immediate) {
                return plan_err!("invalid input schedule for table `{}`", table.name);
            }
            if table.period == Period::OnChange
                && (table.immediate || table.enabled.is_some() || table.new_events.is_some())
            {
                return plan_err!(
                    "the table `{}` has timer options without a schedule",
                    table.name
                );
            }
            if table
                .new_events
                .as_ref()
                .is_some_and(|r| r.source.is_none())
                && self.events.is_none()
            {
                return plan_err!(
                    "the table `{}` reads the events since its last tick, and the graph has no log of events",
                    table.name
                );
            }
            let (wanted, found) = (table.rows.schema(), table.plan.schema().as_arrow().clone());
            let fits = wanted.fields().len() == found.fields().len()
                && (wanted.fields().iter().zip(found.fields()))
                    .all(|(wanted, found)| wanted.data_type() == found.data_type());
            if !fits {
                return plan_err!(
                    "the plan of the table `{}` has the columns {found}, and the table {wanted}",
                    table.name
                );
            }
            let (graph, plan) = compiled(store, state, table.plan)?;
            // The plan of an option stands after the values: its position among them.
            let mut option = |option: &'static str, plan: LogicalPlan| -> Result<usize> {
                let position = self.values.len();
                let (graph, plan) = compiled(store, state, plan)?;
                self.values.push(Value {
                    name: table.name.clone(),
                    placeholder: format!("__{option}_{}", table.statement),
                    first: None,
                    graph: Some(graph),
                    schedule: None,
                    previous: None,
                    new_events: None,
                    auxiliary: Some(Auxiliary::Schedule(option)),
                });
                options.push(plan);
                Ok(position)
            };
            let every = match table.period {
                Period::OnChange => Every::OnChange,
                Period::Millis(millis) => Every::Millis(millis),
                Period::Frame => Every::Frame,
                Period::Input => Every::Input,
                Period::Plan(plan) => Every::Value(option("every", plan)?),
            };
            let enabled = match table.enabled {
                Some(plan) => Some(option("enabled", plan)?),
                None => None,
            };
            self.tables.push(Table {
                name: table.name,
                rows: table.rows,
                first: None,
                graph: Some(graph),
                schedule: Schedule {
                    statement: table.statement,
                    every,
                    enabled,
                    immediate: table.immediate,
                    events: false,
                    skip_initial_if_empty: false,
                },
                new_events: table.new_events,
            });
            plans.push(plan);
        }
        self.bind_streams();
        Ok(self)
    }

    /// Register explicit streams (writable, change, or derived) so they participate in
    /// serialization, reload sequence preservation, and DAG execution even without a direct reader.
    pub fn with_streams(mut self, streams: Vec<Arc<Producer>>) -> Self {
        for source in streams {
            source.register(&mut self.streams);
        }
        self.rebuild_default_steps();
        self
    }

    /// Add `INSERT [INTO]` statements targeting writable streams.
    pub fn with_inserts(mut self, inserts: Vec<ChartInsert>) -> Result<Self> {
        if inserts.is_empty() {
            return Ok(self);
        }
        self.name_params()?;
        let mut targets = Vec::with_capacity(inserts.len());
        for ins in &inserts {
            if ins.target.source() != StreamSource::Writable {
                return plan_err!(
                    "INSERT INTO targets non-writable stream `{}`",
                    ins.target.spec.name
                );
            }
            if ins.new_events.as_ref().is_some_and(|r| r.source.is_none()) && self.events.is_none()
            {
                return plan_err!(
                    "INSERT INTO `{}` reads avenger.events, and the graph has no log of events",
                    ins.target.spec.name
                );
            }
            ins.target.register(&mut self.streams);
            let idx = self
                .streams
                .iter()
                .position(|s| Arc::ptr_eq(s, &ins.target))
                .expect("registered stream");
            targets.push(idx);
        }
        let Source::Live {
            store,
            state,
            values: options,
            inserts: insert_plans,
            ..
        } = &mut self.source
        else {
            return plan_err!("a baked graph holds its inserts, and takes no others");
        };
        for (ins, target_stream) in inserts.into_iter().zip(targets) {
            if ins.period == Period::OnChange {
                return plan_err!("INSERT INTO does not support OnChange period");
            }
            if ins.period == Period::Input && (ins.enabled.is_some() || ins.immediate) {
                return plan_err!(
                    "invalid input schedule for INSERT INTO `{}`",
                    ins.target.spec.name
                );
            }
            let (graph, plan) = compiled(store, state, ins.plan)?;
            let mut option = |option: &'static str, plan: LogicalPlan| -> Result<usize> {
                let position = self.values.len();
                let (graph, plan) = compiled(store, state, plan)?;
                self.values.push(Value {
                    name: ins.target.spec.name.clone(),
                    placeholder: format!("__{option}_{}", ins.statement),
                    first: None,
                    graph: Some(graph),
                    schedule: None,
                    previous: None,
                    new_events: None,
                    auxiliary: Some(Auxiliary::Schedule(option)),
                });
                options.push(plan);
                Ok(position)
            };
            let every = match ins.period {
                Period::OnChange => unreachable!(),
                Period::Millis(millis) => Every::Millis(millis),
                Period::Frame => Every::Frame,
                Period::Input => Every::Input,
                Period::Plan(plan) => Every::Value(option("every", plan)?),
            };
            let enabled = ins
                .enabled
                .map(|plan| option("enabled", plan))
                .transpose()?;
            self.inserts.push(Insert {
                target_stream,
                graph: Some(graph),
                has_origin_col: ins.has_origin_col,
                schedule: Schedule {
                    statement: ins.statement,
                    every,
                    enabled,
                    immediate: ins.immediate,
                    events: false,
                    skip_initial_if_empty: ins.skip_initial_if_empty,
                },
                new_events: ins.new_events,
                writer_order: ins.writer_order,
            });
            insert_plans.push(plan);
        }
        self.bind_streams();
        Ok(self)
    }

    /// Add `STREAM_CHANGES(expr)` emitters targeting change streams.
    pub fn with_changes(mut self, changes: Vec<ChartChanges>) -> Result<Self> {
        if changes.is_empty() {
            return Ok(self);
        }
        self.name_params()?;
        let mut targets = Vec::with_capacity(changes.len());
        for ch in &changes {
            if ch.target.source() != StreamSource::Changes {
                return plan_err!(
                    "STREAM_CHANGES targets non-change stream `{}`",
                    ch.target.spec.name
                );
            }
            ch.target.register(&mut self.streams);
            let idx = self
                .streams
                .iter()
                .position(|s| Arc::ptr_eq(s, &ch.target))
                .expect("registered stream");
            targets.push(idx);
        }
        let Source::Live {
            store,
            state,
            changes: change_plans,
            ..
        } = &mut self.source
        else {
            return plan_err!("a baked graph holds its change emitters, and takes no others");
        };
        for (ch, target_stream) in changes.into_iter().zip(targets) {
            let (graph, plan) = compiled(store, state, ch.plan)?;
            self.changes.push(StreamChanges {
                statement: ch.statement,
                target_stream,
                graph: Some(graph),
            });
            change_plans.push(plan);
        }
        self.bind_streams();
        Ok(self)
    }

    /// Set which laid-out elements this graph observes via `size.<id>` or `type = 'viewport'`.
    pub fn with_viewport_subscription(mut self, subscription: ViewportSubscription) -> Self {
        self.viewport_subscription = subscription;
        self
    }

    /// Which laid-out elements this graph observes via `size.<id>` or `type = 'viewport'`.
    pub fn viewport_subscription(&self) -> &ViewportSubscription {
        &self.viewport_subscription
    }

    /// Supply an explicit topological DAG execution schedule across streams, inserts,
    /// writable stream flushes, `STREAM_CHANGES` emitters, values, tables, and writers.
    pub fn with_dag_steps(mut self, steps: Vec<DagStep>) -> Result<Self> {
        self.validate_steps(&steps)?;
        self.steps = steps;
        Ok(self)
    }

    fn validate_steps(&self, steps: &[DagStep]) -> Result<()> {
        let mut seen = std::collections::HashSet::with_capacity(steps.len());
        let mut writers_seen = 0usize;
        for &step in steps {
            if !seen.insert(step) {
                return Err(invalid("duplicate DAG step"));
            }
            match step {
                DagStep::Stream(i) => {
                    let Some(s) = self.streams.get(i) else {
                        return Err(invalid(format!("DAG step stream index {i} out of bounds")));
                    };
                    if s.source() != StreamSource::Derived {
                        return Err(invalid("DAG stream step targets non-derived stream"));
                    }
                }
                DagStep::FlushStream(i) => {
                    let Some(s) = self.streams.get(i) else {
                        return Err(invalid(format!("DAG step stream index {i} out of bounds")));
                    };
                    if s.source() != StreamSource::Writable {
                        return Err(invalid("DAG flush step targets non-writable stream"));
                    }
                }
                DagStep::Insert(i) if i >= self.inserts.len() => {
                    return Err(invalid(format!("DAG step insert index {i} out of bounds")));
                }
                DagStep::Changes(i) if i >= self.changes.len() => {
                    return Err(invalid(format!("DAG step changes index {i} out of bounds")));
                }
                DagStep::Value(i) => {
                    let Some(v) = self.values.get(i) else {
                        return Err(invalid(format!("DAG step value index {i} out of bounds")));
                    };
                    if v.auxiliary.is_some() {
                        return Err(invalid("DAG value step targets auxiliary value"));
                    }
                }
                DagStep::Table(i) if i >= self.tables.len() => {
                    return Err(invalid(format!("DAG step table index {i} out of bounds")));
                }
                DagStep::Writer(i) => {
                    if i >= self.writers.len() {
                        return Err(invalid(format!("DAG step writer index {i} out of bounds")));
                    }
                    writers_seen += 1;
                }
                _ => {}
            }
        }
        if writers_seen != self.writers.len() {
            return Err(invalid("DAG steps omit a selection writer"));
        }
        Ok(())
    }

    pub(super) fn rebuild_default_steps(&mut self) {
        let mut steps = Vec::new();
        for (i, stream) in self.streams.iter().enumerate() {
            if stream.source() == StreamSource::Derived {
                steps.push(DagStep::Stream(i));
            }
        }
        let mut flushed = BTreeSet::new();
        for (i, ins) in self.inserts.iter().enumerate() {
            steps.push(DagStep::Insert(i));
            flushed.insert(ins.target_stream);
        }
        for s in flushed {
            steps.push(DagStep::FlushStream(s));
        }
        let mut position = 0;
        while let Some(value) = self.values.get(position) {
            if value.auxiliary.is_some() {
                position += 1;
                continue;
            }
            steps.push(DagStep::Value(position));
            if let Some(schedule) = value.schedule {
                let same = |other: &&Value| other.schedule == Some(schedule);
                position += self.values[position..].iter().take_while(same).count();
            } else {
                position += 1;
            }
        }
        for i in 0..self.tables.len() {
            steps.push(DagStep::Table(i));
        }
        for i in 0..self.writers.len() {
            steps.push(DagStep::Writer(i));
        }
        for i in 0..self.changes.len() {
            steps.push(DagStep::Changes(i));
        }
        self.steps = steps;
    }

    fn readers(&self) -> impl Iterator<Item = &NewEvents> {
        self.values
            .iter()
            .filter_map(|v| v.new_events.as_ref())
            .chain(self.tables.iter().filter_map(|t| t.new_events.as_ref()))
            .chain(self.inserts.iter().filter_map(|i| i.new_events.as_ref()))
    }

    /// One binding per statement. A tuple can share the same binding.
    fn new_events(&self) -> Vec<&NewEvents> {
        let mut found: Vec<&NewEvents> = Vec::new();
        for events in self.readers() {
            if !found.iter().any(|known| known.same(events)) {
                found.push(events);
            }
        }
        found
    }

    /// The dependency order changes only when the graph acquires readers or streams.
    /// Share it across all subsequent deliveries, draws and reloads.
    fn bind_streams(&mut self) {
        let mut order = std::mem::take(&mut self.streams);
        for source in self.readers().filter_map(|reader| reader.source.as_ref()) {
            source.register(&mut order);
        }
        self.streams = order;
        self.rebuild_default_steps();
    }

    fn producers(&self) -> &[Arc<Producer>] {
        &self.streams
    }

    /// Look up the index of a registered stream by `Arc::ptr_eq`.
    pub fn stream_index(&self, producer: &Arc<Producer>) -> Option<usize> {
        self.streams.iter().position(|s| Arc::ptr_eq(s, producer))
    }

    /// Root failures persist for the lifetime of the session. Descendants
    /// blocked by the same cause share its diagnostic.
    pub fn stream_errors(&self) -> BTreeSet<String> {
        self.producers()
            .iter()
            .filter_map(|source| source.fault().map(str::to_owned))
            .collect()
    }

    /// Counts help hosts distinguish shared queues from transient edges.
    pub fn stream_stats(&self) -> Vec<(String, u64, Option<avenger_streaming::Retention>)> {
        self.producers()
            .iter()
            .map(|source| {
                (
                    source.spec.name.clone(),
                    source.executions(),
                    source.log.retention(),
                )
            })
            .collect()
    }

    /// Whether this document has a reader of raw or derived events, or any stream.
    pub fn reads_events(&self) -> bool {
        self.readers().next().is_some()
    }

    /// Whether any reader or derived stream consumes raw `avenger.events`.
    fn reads_raw_events(&self) -> bool {
        self.readers().any(|r| r.source.is_none())
            || self
                .streams
                .iter()
                .any(|s| s.source() == StreamSource::Derived && s.inputs().is_empty())
    }

    /// Append raw host event frames to `events`, stamping `(tick_id, host_seq)`.
    /// Returns the accepted numbered frames and any frame-rejection error.
    fn append_raw_frames(
        &self,
        frames: Vec<RecordBatch>,
        tick_id: i64,
    ) -> Result<(Vec<RecordBatch>, Option<DataFusionError>)> {
        let Some(log) = &self.events else {
            return plan_err!("a graph without a log of events takes no frame");
        };
        let mut accepted = vec![];
        let mut refused = None;
        for mut frame in frames.into_iter().filter(|frame| frame.num_rows() > 0) {
            // Consume transport metadata before the log checks its fixed schema.
            let revision = avenger_chart::events::edit_revision(&frame);
            if revision != 0 {
                frame
                    .schema_metadata_mut()
                    .remove(avenger_chart::events::EDIT_REVISION);
            }
            if let Err(error) = log.validate_input(&frame) {
                refused = Some(error);
                break;
            }
            let filtered = {
                let held = self.held();
                filter_popup_sessions(&frame, &held.open_popups)?
            };
            let Some((filtered, next_open)) = filtered else {
                continue;
            };
            match log.append_host_events(filtered, tick_id) {
                Ok((rows, _)) => {
                    if revision != 0 || next_open.is_some() {
                        let mut held = self.held();
                        if revision != 0 {
                            held.edit_revision = held.edit_revision.max(revision);
                        }
                        if let Some(open) = next_open {
                            held.open_popups = open;
                        }
                    }
                    accepted.push(rows);
                }
                Err(error) => {
                    refused = Some(error);
                    break;
                }
            }
        }
        if self.has_writers() && !accepted.is_empty() {
            self.invalidate();
        }
        Ok((accepted, refused))
    }

    /// Whether the graph is baked, so its plans read no source and it encodes.
    pub fn is_baked(&self) -> bool {
        matches!(self.source, Source::Baked { .. })
    }

    /// The ids of the placeholders that a run binds: those of the variables, of the values,
    /// of the previous snapshots, and of any `INSERT INTO` tick-origin fallback placeholders.
    fn bound(&self) -> BTreeSet<String> {
        (self.values.iter().map(|value| &value.placeholder))
            .chain(
                self.values
                    .iter()
                    .filter_map(|value| value.previous.as_ref()),
            )
            .chain(
                self.tooltips
                    .iter()
                    .flat_map(|tooltip| tooltip.params.iter()),
            )
            .map(|placeholder| id(placeholder))
            .collect()
    }

    /// The graph baked: a graph that reads no source, whose plans plan in `session`, such as
    /// avenger-sql's `baked_session`. A baked graph bakes to itself.
    ///
    /// The bake runs the graph once for empty selections and the first values of the variables.
    /// A chart that reads no selection and no variable keeps its rows. A chart that reads one
    /// keeps its rows and its plan, above the tables of the nodes that read none, with the
    /// values of its parameters, and so does a value. A table holds the columns that the plans
    /// read for any state of the selections and any value of the variables, and the columns
    /// that each selection's tools test.
    ///
    /// A graph whose plans read the events bakes for no event: the baked graph has an empty log
    /// of its own, its first rows and its first values are those of no event, and each chart
    /// and each value that reads the events keeps its plan, which scans the table of that log.
    /// So the baked graph follows the frames that its host pushes, as this graph does, and the
    /// events of this graph's log stay here.
    ///
    /// Timers do not fire during baking. Timed tables start empty. A table that
    /// runs on input changes keeps its initial rows and its plan when the plan
    /// reads a changing input. This preserves the initial sample across unrelated
    /// edits. Each decoded graph has its own mutable providers.
    pub async fn bake(&self, session: &SessionState) -> Result<ChartGraph> {
        if self.is_baked() {
            return Ok(self.clone());
        }
        if !self.reads_events()
            && self.tables.is_empty()
            && self.inserts.is_empty()
            && self.changes.is_empty()
            && self.streams.is_empty()
            && !self.immediate_writes()
        {
            return self.bake_live(session, None).await;
        }
        let image = self.fresh()?;
        let log = image.events.clone();
        image.bake_live(session, log).await
    }

    fn immediate_writes(&self) -> bool {
        self.schedules()
            .any(|s| s.events && (s.every == Every::Frame || s.immediate))
    }

    /// An independent live session with the same plans and initial values.
    /// In particular it never inherits an observer or consumes a live reader.
    fn fresh(&self) -> Result<Self> {
        self.fresh_with_sources().map(|(graph, _)| graph)
    }

    fn fresh_with_sources(&self) -> Result<(Self, Vec<Swap>)> {
        let Source::Live {
            store,
            state,
            plans,
            values,
            scheduled,
            inserts: insert_plans,
            changes: change_plans,
            tooltips: tooltip_plans,
        } = &self.source
        else {
            return plan_err!("a fresh live graph requires live plans");
        };
        let read = self.new_events();
        let mut swaps: Vec<Swap> = Vec::new();
        let log = self
            .events
            .as_ref()
            .filter(|_| self.reads_raw_events())
            .map(|log| EventQueue::new(log.input_schema()))
            .transpose()?;
        let mut producers = avenger_streaming::producer::Producers::default();
        let mut fresh_streams = Vec::with_capacity(self.streams.len());
        for old in &self.streams {
            fresh_streams.push(producers.resolve(&old.spec)?);
        }
        let mut new_events = Vec::with_capacity(read.len());
        for old in &read {
            let new = match &old.source {
                Some(source) => NewEvents::derived_with_origin(
                    producers.resolve(&source.spec)?,
                    old.with_origin(),
                )?,
                None => {
                    let Some(log) = &log else {
                        return internal_err!(
                            "a statement reads the events of a graph without a log"
                        );
                    };
                    NewEvents::new_with_origin(log, old.with_origin())?
                }
            };
            swaps.push((old.table(), new.table()));
            new_events.push(new);
        }
        let renewed = |events: &Option<NewEvents>| {
            let events = events.as_ref()?;
            let position = read.iter().position(|old| old.same(events))?;
            Some(new_events[position].clone())
        };
        let mut rows = Vec::with_capacity(self.tables.len());
        for table in &self.tables {
            let new = TableRows::new(table.rows.schema())?;
            swaps.push((table.rows.now(), new.now()));
            swaps.push((table.rows.previous(), new.previous()));
            rows.push(new);
        }
        let over = |plan: &LogicalPlan| scans_replaced(plan.clone(), &swaps);
        let plans = plans.iter().map(over).collect::<Result<Vec<_>>>()?;
        // The period of a schedule as a caller gives it, with the plan of its option.
        let period = |every: Every| -> Result<Period> {
            Ok(match every {
                Every::Millis(millis) => Period::Millis(millis),
                Every::Frame => Period::Frame,
                Every::Input => Period::Input,
                Every::OnChange => Period::OnChange,
                Every::Value(position) => Period::Plan(over(&values[position])?),
            })
        };
        let enabled = |position: Option<usize>| -> Result<Option<LogicalPlan>> {
            position.map(|position| over(&values[position])).transpose()
        };
        // The values as a caller gives them: the new graph takes the plans of the options
        // from the schedules.
        let given = (self.values.iter().zip(values)).filter(|(value, _)| value.auxiliary.is_none());
        let chart_values = given
            .map(|(value, plan)| {
                let schedule = match (value.schedule, &value.first) {
                    (Some(schedule), Some(first)) => Some(ChartSchedule {
                        statement: schedule.statement,
                        period: period(schedule.every)?,
                        enabled: enabled(schedule.enabled)?,
                        immediate: schedule.immediate,
                        first: first.clone(),
                        events: schedule.events,
                        previous: value.previous.clone(),
                        new_events: renewed(&value.new_events),
                        skip_initial_if_empty: schedule.skip_initial_if_empty,
                    }),
                    (Some(_), None) => {
                        return internal_err!(
                            "the value of `{}` on a schedule has no value",
                            value.name
                        )
                    }
                    (None, _) => None,
                };
                Ok(ChartValue {
                    name: value.name.clone(),
                    placeholder: value.placeholder.clone(),
                    plan: over(plan)?,
                    schedule,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let tables = (self.tables.iter().zip(scheduled).zip(rows))
            .map(|((table, plan), rows)| {
                Ok(ChartTable {
                    name: table.name.clone(),
                    rows,
                    plan: over(plan)?,
                    statement: table.schedule.statement,
                    period: period(table.schedule.every)?,
                    enabled: enabled(table.schedule.enabled)?,
                    immediate: table.schedule.immediate,
                    new_events: renewed(&table.new_events),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let chart_inserts = (self.inserts.iter().zip(insert_plans))
            .map(|(ins, plan)| {
                Ok(ChartInsert {
                    statement: ins.schedule.statement,
                    target: fresh_streams[ins.target_stream].clone(),
                    plan: over(plan)?,
                    has_origin_col: ins.has_origin_col,
                    period: period(ins.schedule.every)?,
                    enabled: enabled(ins.schedule.enabled)?,
                    immediate: ins.schedule.immediate,
                    new_events: renewed(&ins.new_events),
                    writer_order: ins.writer_order,
                    skip_initial_if_empty: ins.schedule.skip_initial_if_empty,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let chart_changes = (self.changes.iter().zip(change_plans))
            .map(|(ch, plan)| {
                Ok(ChartChanges {
                    statement: ch.statement,
                    target: fresh_streams[ch.target_stream].clone(),
                    plan: over(plan)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let (params, selections) = (self.params.clone(), self.selections.clone());
        let mut graph = Self::new(store, state, plans, params, selections, log.as_ref())?;
        if !fresh_streams.is_empty() {
            graph = graph.with_streams(fresh_streams);
        }
        if !chart_values.is_empty() {
            graph = graph.with_values(chart_values)?;
        }
        if !tables.is_empty() {
            graph = graph.with_tables(tables)?;
        }
        if !chart_inserts.is_empty() {
            graph = graph.with_inserts(chart_inserts)?;
        }
        if !chart_changes.is_empty() {
            graph = graph.with_changes(chart_changes)?;
        }
        let writers = self
            .writers
            .iter()
            .map(|writer| {
                Ok(ChartWriter {
                    recipe: writer.recipe.clone(),
                    guarded: writer.guarded,
                    inputs: values[writer.first_input..writer.end()]
                        .iter()
                        .map(over)
                        .collect::<Result<_>>()?,
                })
            })
            .collect::<Result<_>>()?;
        graph = graph.with_writers(writers, FirstDraw::default())?;
        if !tooltip_plans.is_empty() {
            let tooltips = self
                .tooltips
                .iter()
                .zip(tooltip_plans)
                .map(|(tooltip, plan)| {
                    Ok(ChartTooltip {
                        chart: tooltip.chart,
                        slot: tooltip.slot,
                        plan: over(plan)?,
                        params: tooltip.params.clone(),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            graph = graph.with_tooltips(tooltips)?;
        }
        graph = graph.with_dag_steps(self.steps.clone())?;
        Ok((graph, swaps))
    }

    /// The tables that the graph holds between the ticks of its statements on a schedule, as
    /// the codec of its plans numbers them: the rows of each table with a schedule, of now and
    /// then of the tick before, and then the events since the last tick of each statement that
    /// reads them.
    fn held_tables(&self) -> Vec<Arc<dyn TableProvider>> {
        let rows = self.tables.iter().map(|table| &table.rows);
        (rows.flat_map(|rows| [rows.now(), rows.previous()]))
            .chain(self.new_events().into_iter().map(NewEvents::table))
            .collect()
    }

    /// The bake of a live graph, whose plans scan the table of `log`, an empty log, when they
    /// read the events, and whose tables with a schedule have no row.
    async fn bake_live(
        &self,
        session: &SessionState,
        log: Option<EventQueue>,
    ) -> Result<ChartGraph> {
        let Source::Live {
            store,
            state,
            plans,
            values,
            scheduled,
            inserts: insert_plans,
            changes: change_plans,
            tooltips: tooltip_plans,
        } = &self.source
        else {
            return internal_err!("the bake of a graph that is not live");
        };
        // Static holders are ordinary sources for the cut. Only a surviving
        // plan that scans one needs its rows in the file.
        let bound = self.bound();
        let mut moving: Vec<_> = self
            .new_events()
            .into_iter()
            .map(NewEvents::table)
            .collect();
        // A read of previous can precede the statement that owns the timer.
        moving.extend(
            self.tables
                .iter()
                .filter(|t| t.schedule.every != Every::OnChange)
                .map(|t| t.rows.previous()),
        );
        let mut live_tables = Vec::new();
        let writers = self.writers.clone();
        let mut live_plans = Vec::new();
        let mut table_remap = vec![None; self.tables.len()];
        for (index, (table, plan)) in self.tables.iter().zip(scheduled).enumerate() {
            let dynamic = table.schedule.every != Every::OnChange
                || table.graph.as_ref().is_some_and(|graph| {
                    graph.inner.direct.nodes.iter().any(|node| {
                        !node.reads.selections.is_empty()
                            || node.reads.params.iter().any(|id| bound.contains(id))
                            || node.sources.iter().any(|(_, source)| {
                                moving.iter().any(|other| Arc::ptr_eq(source, other))
                            })
                    })
                });
            if dynamic {
                table_remap[index] = Some(live_tables.len());
                moving.push(table.rows.now());
                live_tables.push(table.clone());
                live_plans.push(plan.clone());
            }
        }
        let baked_steps = self
            .steps
            .iter()
            .filter_map(|&step| match step {
                DagStep::Table(idx) => table_remap[idx].map(DagStep::Table),
                other => Some(other),
            })
            .collect::<Vec<_>>();
        let scheduled = &live_plans;
        // The first state: empty selections, the first value of each variable, the value of
        // each statement on a schedule before its first run, and the values that the document
        // computes from them.
        let none = BTreeMap::new();
        let mut done = Walked::default();
        let initialize = self.immediate_writes();
        let inputs = if initialize {
            self.start(&none, Some(Duration::ZERO)).await?;
            self.inputs(&none).await?.0
        } else {
            let mut delivery = Delivery::default();
            self.walk(&none, Pass::First, &mut done, &mut delivery, 0)
                .await?
        };
        for table in &mut live_tables {
            if table.schedule.every == Every::OnChange {
                table.first = Some(table.rows.rows().await);
            }
        }
        let params = &inputs.params;
        let all: Vec<LogicalPlan> = plans
            .iter()
            .chain(values)
            .chain(scheduled)
            .chain(insert_plans)
            .chain(change_plans)
            .chain(tooltip_plans)
            .cloned()
            .collect();
        let inserts_start = plans.len() + values.len() + scheduled.len();
        let changes_start = inserts_start + insert_plans.len();
        let tooltips_start = changes_start + change_plans.len();
        let cut = store.compile_cut_scans(state, all)?;
        let inner = &cut.inner;
        let selections = &self.selections;
        let nodes = inner.direct.clone();
        let count = nodes.nodes.len();
        let fields = fields(selections);
        // A node follows when a run can give it other rows: it reads a selection, a variable or
        // a value that a run binds, or the events or the rows of a table with a schedule, whose
        // scan is a node that follows too. The plan of a value, table, insert, or change emitter
        // follows its ticks, and so does the plan of an option of a schedule.
        let mut follows: Vec<bool> = (nodes.nodes.iter())
            .map(|node| {
                let scanned = |table: &Arc<dyn TableProvider>| {
                    let mut sources = node.sources.iter();
                    sources.any(|(_, source)| Arc::ptr_eq(source, table))
                };
                !node.reads.selections.is_empty()
                    || node.reads.params.iter().any(|id| bound.contains(id))
                    || moving.iter().any(scanned)
            })
            .collect();
        for (position, value) in self.values.iter().enumerate() {
            if value.schedule.is_some() || value.auxiliary.is_some() {
                follows[nodes.tops[plans.len() + position]] = true;
            }
        }
        for position in 0..scheduled.len() {
            follows[nodes.tops[plans.len() + values.len() + position]] = true;
        }
        for position in 0..insert_plans.len() {
            follows[nodes.tops[inserts_start + position]] = true;
        }
        for position in 0..change_plans.len() {
            follows[nodes.tops[changes_start + position]] = true;
        }
        for position in 0..tooltip_plans.len() {
            follows[nodes.tops[tooltips_start + position]] = true;
        }
        // Writer, insert, and change-emitter plans travel lazily. Retain every
        // expression below them and snapshot only the fixed source scans.
        // Tooltip plans stay non-deferred so unused source columns are pruned.
        let first_writer = writers.first().map_or(values.len(), |w| w.first_input);
        let lazy = if initialize {
            // The disposable graph already executed the schedules. Do not
            // evaluate the next tick (or a disabled writer) to build the file.
            plans.len()..tooltips_start
        } else {
            plans.len() + first_writer..plans.len() + values.len()
        };
        let extra_lazy = inserts_start..tooltips_start;
        let mut deferred = vec![false; count];
        for &top in &nodes.tops[lazy.clone()] {
            deferred[top] = true;
        }
        for &top in &nodes.tops[extra_lazy.clone()] {
            deferred[top] = true;
        }
        for i in (0..count).rev() {
            if deferred[i] {
                let node = &nodes.nodes[i];
                if !matches!(node.plan, LogicalPlan::TableScan(_)) {
                    follows[i] = true;
                }
                for &input in &node.inputs {
                    deferred[input] = true;
                }
            }
        }
        // The parameters that a node reads and that no run binds, whose values its plan holds.
        let constant = |node: &QueryNode| {
            let ids: BTreeSet<String> = (node.reads.params.iter())
                .filter(|id| !bound.contains(*id))
                .cloned()
                .collect();
            move |id: &str| ids.contains(id)
        };

        // From the top down: the columns that the plans read of each node for any state of the
        // selections and any value of the variables, through the nodes that follow.
        // This pass only finds columns to keep. A placeholder shared by a
        // widget and a mark must remain visible to both simplifiers until a
        // run binds it. Common subexpression elimination would replace it by
        // a column in a new projection. Actual runs use the full optimizer.
        use datafusion::optimizer::{
            common_subexpr_eliminate::CommonSubexprEliminate, Optimizer, OptimizerRule,
        };
        let cse = CommonSubexprEliminate::new();
        let optimizer = Optimizer::with_rules(
            inner
                .state
                .optimizers()
                .iter()
                .filter(|rule| rule.name() != cse.name())
                .cloned()
                .collect(),
        );
        let mut columns: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); count];
        let mut reached = vec![false; count];
        for top in &nodes.tops {
            reached[*top] = true;
            columns[*top] = (0..nodes.nodes[*top].plan.schema().fields().len()).collect();
        }
        for index in (0..count).rev() {
            let node = &nodes.nodes[index];
            if !reached[index] || !follows[index] {
                continue;
            }
            if deferred[index] {
                for &input in &node.inputs {
                    reached[input] = true;
                    columns[input].extend(0..nodes.nodes[input].plan.schema().fields().len());
                }
                continue;
            }
            let shared: Vec<&String> = (node.reads.params.iter())
                .filter(|id| node.reads.selections.contains_key(*id))
                .collect();
            if let Some(id) = shared.first() {
                return plan_err!(
                    "the parameter {id} has the name of a selection, which a baked graph's plans cannot hold"
                );
            }
            if !node.plan.schema().fields().is_empty() {
                // A reader that needs only the rows keeps the first column, as a run does. The
                // baked graph cuts its plans on a store of its own, so a reader of its rows can
                // read a node of this graph that another reader reads for its columns here, as
                // when this store keeps a result of a subplan and cuts there. So each node that
                // follows keeps its first column, whatever its readers read here.
                columns[index].insert(0);
            }
            // The placeholders of the variables stay, so the optimizer folds nothing on the
            // first value of one, and the plan reads the columns that it reads for any value.
            let plan = for_any_state(projected(node, &columns[index])?, &fields)?;
            let plan = with_params(plan, constant(node), params)?;
            let plan = inner.state.analyzer().execute_and_check(
                plan,
                inner.state.config_options(),
                |_, _| {},
            )?;
            let plan = optimizer.optimize(plan, &inner.state, |_, _| {})?;
            let wanted = cut_requests(&plan, node.inputs.len())?;
            for (position, wanted) in wanted.into_iter().enumerate() {
                if let Some(wanted) = wanted {
                    let input = node.inputs[position];
                    columns[input].extend(wanted);
                    reached[input] = true;
                }
            }
        }

        // A table that the plans read only for its rows holds its first column, as a run keeps
        // one for a reader of rows: an aggregate without a column, such as a slider with a
        // `domain`, reads a table so.
        for index in 0..count {
            let empty = nodes.nodes[index].plan.schema().fields().is_empty();
            if reached[index] && !follows[index] && columns[index].is_empty() && !empty {
                columns[index].insert(0);
            }
        }

        // The results for the first state, with each table's columns.
        let extra: Vec<(usize, BTreeSet<usize>)> = (0..count)
            .filter(|index| reached[*index] && !follows[*index])
            .map(|index| (index, columns[index].clone()))
            .collect();
        // Skip evaluating lazy writer/insert/change tops and deferred tooltips during resolve.
        let mut resolve_skip = Vec::new();
        if initialize {
            resolve_skip.push(plans.len()..tooltips_start);
        } else {
            if !lazy.is_empty() {
                resolve_skip.push(lazy.clone());
            }
            if !extra_lazy.is_empty() {
                resolve_skip.push(extra_lazy.clone());
            }
        }
        if tooltips_start < nodes.tops.len() {
            resolve_skip.push(tooltips_start..nodes.tops.len());
        }
        let resolved = resolve(&cut, &inputs, &extra, &resolve_skip, None).await?;
        let bake = Bake {
            nodes: &nodes,
            follows,
            columns,
            results: resolved.results,
        };

        let mut tables = Tables::default();
        let mut charts = Vec::with_capacity(plans.len());
        let mut baked = Vec::new();
        let mut baked_values = Vec::with_capacity(values.len());
        let mut baked_scheduled = Vec::with_capacity(scheduled.len());
        let mut baked_inserts = Vec::with_capacity(insert_plans.len());
        let mut baked_changes = Vec::with_capacity(change_plans.len());
        let mut baked_tooltips = Vec::with_capacity(tooltip_plans.len());
        let mut firsts = Vec::with_capacity(values.len());
        for (position, top) in nodes.tops.iter().enumerate() {
            let node = &nodes.nodes[*top];
            if position >= tooltips_start {
                let plan = with_params(bake.assemble(*top, &mut tables)?, constant(node), params)?;
                baked_tooltips.push(plan);
                continue;
            }
            if lazy.contains(&position) || extra_lazy.contains(&position) {
                let plan = with_params(bake.assemble(*top, &mut tables)?, constant(node), params)?;
                if position < plans.len() + values.len() {
                    // The disposable first pass already computed ordinary
                    // assignments. Use real values for portable plan checks.
                    let value = &self.values[position - plans.len()];
                    let first = match params {
                        ParamValues::Map(map) if initialize => map.get(&value.placeholder),
                        _ => None,
                    };
                    firsts.push(match first {
                        Some(bound) => bound.value.clone(),
                        None => ScalarValue::try_from(plan.schema().field(0).data_type())?,
                    });
                    baked_values.push(Some(plan));
                } else if position < inserts_start {
                    baked_scheduled.push(Some(plan));
                } else if position < changes_start {
                    baked_inserts.push(Some(plan));
                } else {
                    baked_changes.push(Some(plan));
                }
                continue;
            }
            let Some(first) = &bake.results[*top] else {
                return internal_err!("the bake of a graph has no result of the plan {position}");
            };
            let plan = match bake.follows[*top] {
                true => {
                    let plan = bake.assemble(*top, &mut tables)?;
                    Some(with_params(plan, constant(node), params)?)
                }
                false => None,
            };
            let schema: SchemaRef = Arc::new(node.plan.schema().as_arrow().clone());
            if position < plans.len() {
                let plan = plan.map(|plan| {
                    baked.push(plan);
                    baked.len() - 1
                });
                charts.push(Chart {
                    schema,
                    first: Some(first.clone()),
                    plan,
                });
            } else if position < plans.len() + values.len() {
                let columns: Vec<usize> = (0..schema.fields().len()).collect();
                let batches = first.project(&columns, schema.clone())?;
                firsts.push(first_value(&batches, &schema)?);
                baked_values.push(plan);
            } else if position < inserts_start {
                baked_scheduled.push(plan);
            } else if position < changes_start {
                baked_inserts.push(plan);
            } else {
                baked_changes.push(plan);
            }
        }
        let mut values: Vec<_> = (self.values.iter().zip(firsts))
            .map(|(value, first)| Value {
                // A value with a schedule has its value before the first run.
                first: match value.schedule {
                    Some(_) => value.first.clone(),
                    None => Some(first),
                },
                graph: None,
                ..value.clone()
            })
            .collect();
        let mut live_streams = self.streams.clone();
        let mut live_inserts = self.inserts.clone();
        let mut live_changes = self.changes.clone();
        // Keep the picture but open on cold providers. The live and decoded
        // cases start from the same DECLARE values and empty event sources.
        let mut log = log;
        if initialize {
            let (cold, swaps) = self.fresh_with_sources()?;
            for plan in baked
                .iter_mut()
                .chain(baked_values.iter_mut().flatten())
                .chain(baked_scheduled.iter_mut().flatten())
                .chain(baked_inserts.iter_mut().flatten())
                .chain(baked_changes.iter_mut().flatten())
                .chain(baked_tooltips.iter_mut())
            {
                *plan = scans_replaced(plan.clone(), &swaps)?;
            }
            for (v, initial) in values.iter_mut().zip(cold.values) {
                v.new_events = initial.new_events;
            }
            for t in &mut live_tables {
                let initial = cold
                    .tables
                    .iter()
                    .find(|other| other.name == t.name)
                    .expect("same table");
                t.rows = initial.rows.clone();
                t.new_events = initial.new_events.clone();
                if t.first.is_some() {
                    t.first = Some(Vec::new());
                }
            }
            live_streams = cold.streams;
            for (ins, initial) in live_inserts.iter_mut().zip(cold.inserts) {
                ins.new_events = initial.new_events;
            }
            live_changes = cold.changes;
            log = cold.events;
        }
        let tooltip_meta: Vec<(usize, u32, SchemaRef, Vec<String>)> = self
            .tooltips
            .iter()
            .map(|t| (t.chart, t.slot, t.schema.clone(), t.params.clone()))
            .collect();
        Self::baked(
            session,
            tables.tables,
            baked,
            charts,
            selections.clone(),
            values,
            baked_values,
            live_tables,
            baked_scheduled,
            live_streams,
            live_inserts,
            baked_inserts,
            live_changes,
            baked_changes,
            tooltip_meta,
            baked_tooltips,
            baked_steps,
            writers,
            log,
            self.viewport_subscription.clone(),
        )
    }

    /// The baked graph of `tables`, of the plans `plans` of its charts `charts` over them, of
    /// its values `values` with their plans `value_plans`, and of its tables with a schedule
    /// `scheduled` with their plans `scheduled_plans`, which it compiles in `state` on a store
    /// of its own. Each chart's rows and each value for the first state go into the store, so
    /// the first run computes nothing.
    #[allow(clippy::too_many_arguments)]
    fn baked(
        state: &SessionState,
        tables: Vec<BakedTable>,
        plans: Vec<LogicalPlan>,
        charts: Vec<Chart>,
        selections: Vec<ChartSelection>,
        mut values: Vec<Value>,
        value_plans: Vec<Option<LogicalPlan>>,
        mut scheduled: Vec<Table>,
        scheduled_plans: Vec<Option<LogicalPlan>>,
        streams: Vec<Arc<Producer>>,
        mut inserts: Vec<Insert>,
        insert_plans: Vec<Option<LogicalPlan>>,
        mut changes: Vec<StreamChanges>,
        change_plans: Vec<Option<LogicalPlan>>,
        tooltip_meta: Vec<(usize, u32, SchemaRef, Vec<String>)>,
        tooltip_plans: Vec<LogicalPlan>,
        steps: Vec<DagStep>,
        writers: Vec<Writer>,
        log: Option<EventQueue>,
        viewport_subscription: ViewportSubscription,
    ) -> Result<Self> {
        let mut registered = state.clone();
        let wasm_owner = avenger_sql_wasm_functions::register(&mut registered);
        let state = &registered;
        let store = ResultStore::new(STORE);
        for index in 0..plans.len() {
            if !charts.iter().any(|chart| chart.plan == Some(index)) {
                return internal_err!("the plan {index} of a baked graph is of no chart");
            }
        }
        let graph = if plans.is_empty() {
            None
        } else {
            Some(store.compile(state, plans.clone())?)
        };
        let compile = |plan: &LogicalPlan| store.compile(state, vec![plan.clone()]);
        for (value, plan) in values.iter_mut().zip(&value_plans) {
            value.graph = plan.as_ref().map(compile).transpose()?;
        }
        for (table, plan) in scheduled.iter_mut().zip(&scheduled_plans) {
            table.graph = plan.as_ref().map(compile).transpose()?;
        }
        for (ins, plan) in inserts.iter_mut().zip(&insert_plans) {
            ins.graph = plan.as_ref().map(compile).transpose()?;
        }
        for (ch, plan) in changes.iter_mut().zip(&change_plans) {
            ch.graph = plan.as_ref().map(compile).transpose()?;
        }
        let mut tooltips = Vec::with_capacity(tooltip_meta.len());
        for ((chart, slot, schema, params), plan) in tooltip_meta.into_iter().zip(&tooltip_plans) {
            let graph = compile(plan)?;
            tooltips.push(TooltipPlan {
                chart,
                slot,
                schema,
                params,
                graph,
            });
        }
        let mut graph = ChartGraph {
            wasm_owner,
            graph,
            charts,
            tooltips,
            selections,
            empty: Arc::new(empty::compile(&values)),
            tuples: Arc::new(tuples::compile(&values, &store, state)?),
            values,
            tables: scheduled,
            streams,
            inserts,
            changes,
            steps: Vec::new(),
            params: ParamValues::Map(HashMap::new()),
            source: Source::Baked {
                state: state.clone(),
                tables,
                plans,
                values: value_plans,
                scheduled: scheduled_plans,
                inserts: insert_plans,
                changes: change_plans,
                tooltips: tooltip_plans,
            },
            store,
            events: None,
            held: Arc::default(),
            writers: Vec::new(),
            serial: Arc::default(),
            inspection: None,
            viewport_subscription,
        };
        // The log stays for the statements that read raw host events.
        graph.writers = writers;
        for writer in &mut graph.writers {
            writer.reset_inputs();
        }
        graph.events = log.filter(|_| graph.reads_raw_events());
        graph.bind_streams();
        graph.validate_steps(&steps)?;
        graph.steps = steps;
        graph.seed()?;
        Ok(graph)
    }

    /// Authorize exactly the calls that remain after baking. The publisher
    /// must include these checked modules outside the graph in a trusted package.
    pub fn authorize_export(
        &mut self,
        policy: avenger_sql_js_functions::Policy,
    ) -> Result<Modules> {
        let Source::Baked {
            state,
            plans,
            values,
            scheduled,
            inserts,
            changes,
            ..
        } = &mut self.source
        else {
            return plan_err!("JavaScript inventory requires a baked graph");
        };
        let modules = inventory(
            plans
                .iter()
                .chain(values.iter().flatten())
                .chain(scheduled.iter().flatten())
                .chain(inserts.iter().flatten())
                .chain(changes.iter().flatten()),
        )?;
        if !modules.is_empty() {
            crate::javascript::install(state, modules.clone(), None, policy)?;
        }
        Ok(modules)
    }

    /// Authorize exactly the calls that remain after baking. The publisher
    /// must include these checked modules outside the graph in a trusted package.
    pub fn authorize_wasm_export(
        &mut self,
        policy: avenger_sql_wasm_functions::Policy,
    ) -> Result<wasm::Modules> {
        let Source::Baked {
            state,
            plans,
            values,
            scheduled,
            inserts,
            changes,
            ..
        } = &mut self.source
        else {
            return plan_err!("Wasm inventory requires a baked graph");
        };
        let modules = wasm::inventory(
            plans
                .iter()
                .chain(values.iter().flatten())
                .chain(scheduled.iter().flatten())
                .chain(inserts.iter().flatten())
                .chain(changes.iter().flatten()),
        )?;
        if !modules.is_empty() {
            wasm::install(state, modules.clone(), None, policy)?;
            self.wasm_owner = avenger_sql_wasm_functions::register(state);
        }
        Ok(modules)
    }

    /// The file of the graph, which is baked. A chart that reads no selection and no variable
    /// travels as its rows. A chart that reads one travels as its rows and its plan, with the
    /// tables that the plan scans, and a value travels as its first value and its plan. A plan
    /// that does not encode, or that does not decode and plan in the graph's session, does not
    /// travel, and a warning names its chart or its value, what it reads, and the reason.
    pub async fn encode(&self) -> Result<Encoded> {
        let Source::Baked {
            state,
            tables,
            plans,
            values: value_plans,
            scheduled: scheduled_plans,
            inserts: insert_plans,
            changes: change_plans,
            tooltips: tooltip_plans,
        } = &self.source
        else {
            return plan_err!("a graph encodes after it bakes, since its file holds no source");
        };
        let wasm_modules = wasm::inventory(
            plans
                .iter()
                .chain(value_plans.iter().flatten())
                .chain(scheduled_plans.iter().flatten())
                .chain(insert_plans.iter().flatten())
                .chain(change_plans.iter().flatten())
                .chain(tooltip_plans.iter()),
        )?;
        if !wasm_modules.is_empty()
            && !state
                .config()
                .get_extension::<wasm::Registry>()
                .is_some_and(|r| r.exports(&wasm_modules))
        {
            return plan_err!("Missing approved Wasm export");
        }
        let modules = inventory(
            plans
                .iter()
                .chain(value_plans.iter().flatten())
                .chain(scheduled_plans.iter().flatten())
                .chain(insert_plans.iter().flatten())
                .chain(change_plans.iter().flatten())
                .chain(tooltip_plans.iter()),
        )?;
        if !modules.is_empty()
            && !state
                .config()
                .get_extension::<Registry>()
                .is_some_and(|r| r.exports(&modules))
        {
            return Err(DataFusionError::External(Box::new(UnapprovedJavaScript)));
        }
        let fields = fields(&self.selections);
        // The tables of the file, by their positions among the graph's.
        let mut used: Vec<usize> = Vec::new();
        let log = self.events.as_ref();
        let new_events = self.new_events();
        let (streams, readers) = streams::encode(self.producers(), &new_events, state)?;
        // The position of the events since the last tick of a statement among the file's.
        let events_at = |events: &Option<NewEvents>| {
            let events = events.as_ref()?;
            let position = new_events.iter().position(|known| known.same(events))?;
            Some(position as u32)
        };
        let travel = Travel {
            state,
            tables,
            held: self.held_tables(),
            fields: &fields,
            hosts: Hosts::of(state.config()),
            context: TaskContext::from(state),
            bound: self.bound(),
            first: self.first_inputs()?.params,
        };
        let reads = |graph: &QueryGraph, top: usize| {
            let inner = &graph.inner;
            let node = &inner.direct.nodes[inner.direct.tops[top]];
            (node.reads.selections.keys())
                .chain(node.reads.params.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut charts = Vec::with_capacity(self.charts.len());
        let mut warnings = Vec::new();
        for (position, chart) in self.charts.iter().enumerate() {
            let Some(first) = &chart.first else {
                return internal_err!("the chart {position} of a baked graph has no rows");
            };
            let mut file = ChartFile {
                schema: schema_bytes(&chart.schema)?,
                first: Some(ResultFile::of(first, chart.schema.clone())?),
                plan: None,
            };
            if let (Some(index), Some(graph)) = (chart.plan, &self.graph) {
                // The tables of a chart whose plan does not travel stay out of the file.
                match travel.of(&plans[index], &used,false).await {
                    Ok((bytes, with_chart)) => {
                        file.plan = Some(bytes);
                        used = with_chart;
                    }
                    Err(error) => warnings.push(format!(
                        "the chart {position} reads {} and does not follow it from the graph's file: {error}",
                        reads(graph,index)
                    )),
                }
            }
            charts.push(file);
        }
        // The period of a schedule in the file: its milliseconds, or the position of the plan
        // that gives them.
        let millis = |every: Every| match every {
            Every::Millis(millis) => Some(millis),
            Every::Input | Every::OnChange | Every::Frame | Every::Value(_) => None,
        };
        let every = |every: Every| match every {
            Every::Value(position) => Some(position as u32),
            Every::Input | Every::OnChange | Every::Millis(_) | Every::Frame => None,
        };
        let mut values = Vec::with_capacity(self.values.len());
        for (value, plan) in self.values.iter().zip(value_plans) {
            let Some(first) = &value.first else {
                return internal_err!(
                    "the value of `{}` of a baked graph has no value",
                    value.name
                );
            };
            let mut file = ValueFile {
                name: value.name.clone(),
                placeholder: value.placeholder.clone(),
                first: value_bytes(first)?,
                plan: None,
                schedule: value.schedule.map(|schedule| ScheduleFile {
                    input: schedule.every == Every::Input,
                    statement: schedule.statement as u32,
                    millis: millis(schedule.every),
                    events: schedule.events,
                    previous: value.previous.clone(),
                    new_events: events_at(&value.new_events),
                    immediate: schedule.immediate,
                    every: every(schedule.every),
                    enabled: schedule.enabled.map(|position| position as u32),
                    skip_initial_if_empty: schedule.skip_initial_if_empty,
                }),
                previous: if value.schedule.is_none() {
                    value.previous.clone()
                } else {
                    None
                },
            };
            if let (Some(plan), Some(graph)) = (plan, &value.graph) {
                match travel
                    .of(plan, &used, value.auxiliary == Some(Auxiliary::Writer))
                    .await
                {
                    Ok((bytes, with_value)) => {
                        file.plan = Some(bytes);
                        used = with_value;
                    }
                    Err(error) if value.auxiliary == Some(Auxiliary::Writer) => {
                        return Err(invalid(format!(
                            "cannot encode writer {}: {error}",
                            value.name
                        )))
                    }
                    Err(error) => warnings.push(format!(
                        "{} reads {} and does not follow it from the graph's file: {error}",
                        value.label(),
                        reads(graph, 0)
                    )),
                }
            }
            values.push(file);
        }
        let mut scheduled = Vec::with_capacity(self.tables.len());
        for (table, plan) in self.tables.iter().zip(scheduled_plans) {
            let mut file = ScheduledTableFile {
                input: table.schedule.every == Every::Input,
                on_change: table.schedule.every == Every::OnChange,
                first_ipc: table
                    .first
                    .as_ref()
                    .map(|rows| batch_bytes(&table.rows.schema(), rows))
                    .transpose()?,
                name: table.name.clone(),
                schema: schema_bytes(&table.rows.schema())?,
                plan: None,
                statement: table.schedule.statement as u32,
                millis: millis(table.schedule.every),
                new_events: events_at(&table.new_events),
                immediate: table.schedule.immediate,
                every: every(table.schedule.every),
                enabled: table.schedule.enabled.map(|position| position as u32),
            };
            if let Some(plan) = plan {
                match travel.of(plan, &used,false).await {
                    Ok((bytes, with_table)) => {
                        file.plan = Some(bytes);
                        used = with_table;
                    }
                    Err(error) => warnings.push(format!(
                        "the table `{}` has no row from the graph's file, where its statement does not run: {error}",
                        table.name
                    )),
                }
            }
            scheduled.push(file);
        }
        let mut encoded_inserts = Vec::with_capacity(self.inserts.len());
        for (ins, plan) in self.inserts.iter().zip(insert_plans) {
            let mut file = InsertFile {
                statement: ins.schedule.statement as u32,
                target_stream: ins.target_stream as u32,
                plan: None,
                has_origin_col: ins.has_origin_col,
                writer_order: ins.writer_order as u32,
                millis: millis(ins.schedule.every),
                new_events: events_at(&ins.new_events),
                immediate: ins.schedule.immediate,
                every: every(ins.schedule.every),
                enabled: ins.schedule.enabled.map(|p| p as u32),
                input: ins.schedule.every == Every::Input,
                skip_initial_if_empty: ins.schedule.skip_initial_if_empty,
            };
            if let Some(plan) = plan {
                match travel.of(plan, &used, true).await {
                    Ok((bytes, with_ins)) => {
                        file.plan = Some(bytes);
                        used = with_ins;
                    }
                    Err(error) => {
                        return Err(invalid(format!(
                            "cannot encode INSERT INTO {}: {error}",
                            self.streams[ins.target_stream].spec.name
                        )));
                    }
                }
            }
            encoded_inserts.push(file);
        }
        let mut encoded_changes = Vec::with_capacity(self.changes.len());
        for (ch, plan) in self.changes.iter().zip(change_plans) {
            let mut file = StreamChangesFile {
                statement: ch.statement as u32,
                target_stream: ch.target_stream as u32,
                plan: None,
            };
            if let Some(plan) = plan {
                match travel.of(plan, &used, true).await {
                    Ok((bytes, with_ch)) => {
                        file.plan = Some(bytes);
                        used = with_ch;
                    }
                    Err(error) => {
                        return Err(invalid(format!(
                            "cannot encode STREAM_CHANGES {}: {error}",
                            self.streams[ch.target_stream].spec.name
                        )));
                    }
                }
            }
            encoded_changes.push(file);
        }
        let mut encoded_tooltips = Vec::with_capacity(self.tooltips.len());
        for (tooltip, plan) in self.tooltips.iter().zip(tooltip_plans) {
            match travel.of(plan, &used, true).await {
                Ok((bytes, with_tip)) => {
                    used = with_tip;
                    encoded_tooltips.push(TooltipPlanFile {
                        chart: tooltip.chart as u32,
                        slot: tooltip.slot,
                        schema: schema_bytes(&tooltip.schema)?,
                        plan: bytes,
                        params: tooltip.params.clone(),
                    });
                }
                Err(error) => {
                    warnings.push(format!(
                        "tooltip slot {} on chart {} does not follow from the graph's file: {error}",
                        tooltip.slot, tooltip.chart
                    ));
                }
            }
        }
        let encoded_steps = self
            .steps
            .iter()
            .map(|&step| {
                let (kind, index) = match step {
                    DagStep::Stream(i) => (proto::dag_step_file::Kind::DagStepStream, i),
                    DagStep::Insert(i) => (proto::dag_step_file::Kind::DagStepInsert, i),
                    DagStep::FlushStream(i) => (proto::dag_step_file::Kind::DagStepFlushStream, i),
                    DagStep::Changes(i) => (proto::dag_step_file::Kind::DagStepChanges, i),
                    DagStep::Value(i) => (proto::dag_step_file::Kind::DagStepValue, i),
                    DagStep::Table(i) => (proto::dag_step_file::Kind::DagStepTable, i),
                    DagStep::Writer(i) => (proto::dag_step_file::Kind::DagStepWriter, i),
                };
                DagStepFile {
                    kind: kind.into(),
                    index: index as u32,
                }
            })
            .collect();

        let tables = (used.iter())
            .map(|table| {
                let table = &tables[*table];
                let schema = project_schema(&table.scan, Some(&table.kept.columns))?;
                Ok(TableFile {
                    schema: schema_bytes(&table.scan)?,
                    names: table.names.clone(),
                    result: Some(ResultFile::of(&table.kept, schema)?),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if (!modules.is_empty() || !wasm_modules.is_empty()) && !warnings.is_empty() {
            return plan_err!("Incomplete guest graph: {}", warnings.join(", "));
        }
        let (viewport_all, viewport_ids) = match &self.viewport_subscription {
            ViewportSubscription::None => (false, Vec::new()),
            ViewportSubscription::Ids(ids) => (false, ids.iter().cloned().collect()),
            ViewportSubscription::All => (true, Vec::new()),
        };
        let file = ChartGraphFile {
            version: FILE_VERSION,
            javascript: modules.into_keys().collect(),
            wasm: wasm_modules.into_keys().collect(),
            tables,
            charts,
            selections: (self.selections.iter())
                .map(|selection| SelectionFile {
                    name: selection.name.clone(),
                    placeholder: selection.placeholder.clone(),
                    resolution: resolution_file(selection.resolution).into(),
                })
                .collect(),
            datafusion: datafusion::DATAFUSION_VERSION.to_string(),
            values,
            // The schema of the graph's log, for the plans that scan its table.
            events: match log {
                Some(log) => Some(schema_bytes(&log.input_schema())?),
                None => None,
            },
            scheduled,
            writers: self
                .writers
                .iter()
                .map(Writer::file)
                .collect::<Result<_>>()?,
            new_events: readers,
            streams,
            inserts: encoded_inserts,
            changes: encoded_changes,
            steps: encoded_steps,
            viewport_all,
            viewport_ids,
            tooltips: encoded_tooltips,
        };
        Ok(Encoded {
            has_writers: self.has_writers(),
            plans: (file.charts.iter())
                .filter(|chart| chart.plan.is_some())
                .count(),
            tooltips: file.tooltips.len(),
            bytes: file.encode_to_vec(),
            warnings,
        })
    }

    /// The baked graph of the file `bytes`, whose plans decode and plan in the session `state`,
    /// such as avenger-sql's `baked_session`.
    pub fn decode(bytes: &[u8], state: &SessionState) -> Result<Self> {
        let file = ChartGraphFile::from_bytes(bytes)?;
        if !state
            .config()
            .get_extension::<wasm::Registry>()
            .map_or_else(|| file.wasm.is_empty(), |r| r.matches(&file.wasm, bytes))
        {
            return plan_err!("Missing or incorrect Wasm authorization");
        }
        if !state.config().get_extension::<Registry>().map_or_else(
            || file.javascript.is_empty(),
            |r| r.matches(&file.javascript, bytes),
        ) {
            return Err(DataFusionError::External(Box::new(UnapprovedJavaScript)));
        }
        let tables = (file.tables.iter())
            .map(|table| {
                let result = table.result.as_ref().ok_or_else(|| invalid("no rows"))?;
                let scan = schema_of(&table.schema)?;
                let kept = Arc::new(result.kept()?);
                Ok(BakedTable {
                    provider: kept_table(scan.clone(), kept.clone(), table.names.clone()),
                    scan,
                    names: table.names.clone(),
                    kept,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let providers = tables.iter().map(|table| table.provider.clone()).collect();
        let codec = PlanCodec::new(Hosts::of(state.config()), providers);
        let log = match &file.events {
            Some(schema) => Some(EventQueue::new(schema_of(schema)?)?),
            None => None,
        };
        // Decode the holders before their consumers so the plans scan the
        // same providers that the first input keys describe.
        let mut rows = Vec::with_capacity(file.scheduled.len());
        for table in &file.scheduled {
            let schema = schema_of(&table.schema)?;
            let first = match (table.on_change, &table.first_ipc) {
                (false, None) => None,
                (false, Some(_)) => return Err(invalid("initial rows require an on-change table")),
                (true, None) => return Err(invalid("missing initial rows for an on-change table")),
                (true, Some(bytes)) => {
                    let reader = StreamReader::try_new(bytes.as_slice(), None)?;
                    if reader.schema() != schema {
                        return Err(invalid("initial rows do not match the table schema"));
                    }
                    Some(reader.collect::<Result<Vec<_>, _>>()?)
                }
            };
            let holder = TableRows::with_rows(schema, first.clone().unwrap_or_default())?;
            rows.push((holder, first));
        }
        let (decoded_streams, new_events) =
            streams::decode(&file.streams, &file.new_events, log.as_ref(), state)?;
        let events_at = |position: Option<u32>| match position {
            Some(position) => match new_events.get(position as usize) {
                Some(events) => Ok(Some(events.clone())),
                None => Err(invalid("no events of the statement at the position")),
            },
            None => Ok(None),
        };
        let held = (rows
            .iter()
            .flat_map(|(rows, _)| [rows.now(), rows.previous()]))
        .chain(new_events.iter().map(NewEvents::table))
        .collect();
        let codec = codec.with_held(held);
        let context = TaskContext::from(state);
        let mut plans = Vec::new();
        let mut charts = Vec::with_capacity(file.charts.len());
        for chart in &file.charts {
            let first = chart.first.as_ref().ok_or_else(|| invalid("no rows"))?;
            let plan = match &chart.plan {
                Some(bytes) => {
                    plans.push(codec.decode(bytes, &context)?);
                    Some(plans.len() - 1)
                }
                None => None,
            };
            charts.push(Chart {
                schema: schema_of(&chart.schema)?,
                first: Some(Arc::new(first.kept()?)),
                plan,
            });
        }
        let selections: Vec<_> = (file.selections.iter())
            .map(|selection| ChartSelection {
                name: selection.name.clone(),
                placeholder: selection.placeholder.clone(),
                resolution: resolution_of(selection.resolution()),
                fields: None,
            })
            .collect();
        let mut values = Vec::with_capacity(file.values.len());
        let mut value_plans = Vec::with_capacity(file.values.len());
        let mut groups = BTreeMap::new();
        for value in &file.values {
            let Some(schedule) = &value.schedule else {
                continue;
            };
            if schedule.input
                && (schedule.millis.is_some()
                    || schedule.every.is_some()
                    || schedule.enabled.is_some()
                    || schedule.immediate
                    || schedule.events
                    || schedule.previous.is_none())
            {
                return Err(invalid("invalid input schedule for a value"));
            }
            if groups
                .insert(schedule.statement, schedule.input)
                .is_some_and(|mode| mode != schedule.input)
            {
                return Err(invalid("inconsistent input schedules in one SET"));
            }
        }
        let period = |millis: Option<u64>, every: Option<u32>| match (every, millis) {
            (Some(position), _) => Every::Value(position as usize),
            (None, Some(millis)) => Every::Millis(millis),
            (None, None) => Every::Frame,
        };
        for value in &file.values {
            let schedule = value.schedule.as_ref();
            values.push(Value {
                name: value.name.clone(),
                placeholder: value.placeholder.clone(),
                first: Some(value_of(&value.first)?),
                graph: None,
                schedule: schedule.map(|schedule| Schedule {
                    statement: schedule.statement as usize,
                    every: if schedule.input {
                        Every::Input
                    } else {
                        period(schedule.millis, schedule.every)
                    },
                    enabled: schedule.enabled.map(|position| position as usize),
                    immediate: schedule.immediate,
                    events: schedule.events,
                    skip_initial_if_empty: schedule.skip_initial_if_empty,
                }),
                previous: schedule
                    .and_then(|schedule| schedule.previous.clone())
                    .or_else(|| value.previous.clone()),
                new_events: events_at(schedule.and_then(|schedule| schedule.new_events))?,
                auxiliary: None,
            });
            value_plans.push(match &value.plan {
                Some(bytes) => Some(codec.decode(bytes, &context)?),
                None => None,
            });
        }
        let mut names = BTreeSet::new();
        let mut scheduled = Vec::with_capacity(file.scheduled.len());
        let mut scheduled_plans = Vec::with_capacity(file.scheduled.len());
        for (table, (rows, first)) in file.scheduled.iter().zip(rows) {
            if !names.insert(table.name.to_lowercase()) {
                return Err(invalid("duplicate table declaration"));
            }
            if !table.on_change && groups.insert(table.statement, table.input).is_some() {
                return Err(invalid("duplicate statement for a scheduled table"));
            }
            if table.input
                && (table.on_change
                    || table.millis.is_some()
                    || table.every.is_some()
                    || table.enabled.is_some()
                    || table.immediate)
            {
                return Err(invalid("invalid input schedule for a table"));
            }
            if table.on_change
                && (table.millis.is_some()
                    || table.every.is_some()
                    || table.new_events.is_some()
                    || table.enabled.is_some()
                    || table.immediate)
            {
                return Err(invalid(
                    "a table without a schedule cannot use timer options",
                ));
            }
            scheduled.push(Table {
                name: table.name.clone(),
                rows,
                first,
                graph: None,
                schedule: Schedule {
                    statement: table.statement as usize,
                    every: if table.input {
                        Every::Input
                    } else if table.on_change {
                        Every::OnChange
                    } else {
                        period(table.millis, table.every)
                    },
                    enabled: table.enabled.map(|position| position as usize),
                    immediate: table.immediate,
                    events: false,
                    skip_initial_if_empty: false,
                },
                new_events: events_at(table.new_events)?,
            });
            scheduled_plans.push(match &table.plan {
                Some(bytes) => {
                    let plan = codec.decode(bytes, &context)?;
                    let expected = scheduled.last().unwrap().rows.schema();
                    let actual = plan.schema();
                    if expected.fields().len() != actual.fields().len()
                        || expected
                            .fields()
                            .iter()
                            .zip(actual.fields())
                            .any(|(a, b)| a.data_type() != b.data_type())
                    {
                        return Err(invalid(
                            "the table plan has different columns from its declaration",
                        ));
                    }
                    Some(plan)
                }
                None => None,
            });
        }
        let mut decoded_inserts = Vec::with_capacity(file.inserts.len());
        let mut insert_plans = Vec::with_capacity(file.inserts.len());
        for ins in &file.inserts {
            let target_stream = ins.target_stream as usize;
            if decoded_streams
                .get(target_stream)
                .is_none_or(|s| s.source() != StreamSource::Writable)
            {
                return Err(invalid(
                    "INSERT INTO targets invalid or non-writable stream",
                ));
            }
            if ins.input
                && (ins.millis.is_some()
                    || ins.every.is_some()
                    || ins.enabled.is_some()
                    || ins.immediate)
            {
                return Err(invalid("invalid input schedule for INSERT INTO"));
            }
            decoded_inserts.push(Insert {
                target_stream,
                graph: None,
                has_origin_col: ins.has_origin_col,
                schedule: Schedule {
                    statement: ins.statement as usize,
                    every: if ins.input {
                        Every::Input
                    } else {
                        period(ins.millis, ins.every)
                    },
                    enabled: ins.enabled.map(|p| p as usize),
                    immediate: ins.immediate,
                    events: false,
                    skip_initial_if_empty: ins.skip_initial_if_empty,
                },
                new_events: events_at(ins.new_events)?,
                writer_order: ins.writer_order as usize,
            });
            insert_plans.push(match &ins.plan {
                Some(bytes) => Some(codec.decode(bytes, &context)?),
                None => None,
            });
        }
        let mut decoded_changes = Vec::with_capacity(file.changes.len());
        let mut change_plans = Vec::with_capacity(file.changes.len());
        for ch in &file.changes {
            let target_stream = ch.target_stream as usize;
            if decoded_streams
                .get(target_stream)
                .is_none_or(|s| s.source() != StreamSource::Changes)
            {
                return Err(invalid(
                    "STREAM_CHANGES targets invalid or non-change stream",
                ));
            }
            decoded_changes.push(StreamChanges {
                statement: ch.statement as usize,
                target_stream,
                graph: None,
            });
            change_plans.push(match &ch.plan {
                Some(bytes) => Some(codec.decode(bytes, &context)?),
                None => None,
            });
        }
        let mut decoded_steps = Vec::with_capacity(file.steps.len());
        for step in &file.steps {
            let kind = proto::dag_step_file::Kind::try_from(step.kind)
                .map_err(|_| invalid("unknown DAG step kind"))?;
            let idx = step.index as usize;
            decoded_steps.push(match kind {
                proto::dag_step_file::Kind::DagStepStream => DagStep::Stream(idx),
                proto::dag_step_file::Kind::DagStepInsert => DagStep::Insert(idx),
                proto::dag_step_file::Kind::DagStepFlushStream => DagStep::FlushStream(idx),
                proto::dag_step_file::Kind::DagStepChanges => DagStep::Changes(idx),
                proto::dag_step_file::Kind::DagStepValue => DagStep::Value(idx),
                proto::dag_step_file::Kind::DagStepTable => DagStep::Table(idx),
                proto::dag_step_file::Kind::DagStepWriter => DagStep::Writer(idx),
                proto::dag_step_file::Kind::DagStepUnspecified => {
                    return Err(invalid("unspecified DAG step kind"));
                }
            });
        }
        // The values that the schedules name as the plans of their options.
        let schedules = (values.iter().filter_map(|value| value.schedule))
            .chain(scheduled.iter().map(|table| table.schedule))
            .chain(decoded_inserts.iter().map(|ins| ins.schedule))
            .collect::<Vec<_>>();
        for schedule in schedules {
            let every = match schedule.every {
                Every::Value(position) => Some(("every", position)),
                Every::Input | Every::OnChange | Every::Millis(_) | Every::Frame => None,
            };
            let enabled = schedule.enabled.map(|position| ("enabled", position));
            for (option, position) in every.into_iter().chain(enabled) {
                match values.get_mut(position) {
                    Some(value) if value.schedule.is_none() => {
                        value.auxiliary = Some(Auxiliary::Schedule(option))
                    }
                    _ => return Err(invalid("no plan of an option at the position")),
                }
            }
        }
        let writers = file
            .writers
            .iter()
            .map(Writer::decode)
            .collect::<Result<Vec<_>>>()?;
        writers::validate(
            &writers,
            &mut values,
            |i| value_plans[i].as_ref(),
            &scheduled,
            &selections,
        )?;
        let mut tooltip_meta = Vec::with_capacity(file.tooltips.len());
        let mut tooltip_plans = Vec::with_capacity(file.tooltips.len());
        for tip in &file.tooltips {
            tooltip_meta.push((
                tip.chart as usize,
                tip.slot,
                schema_of(&tip.schema)?,
                tip.params.clone(),
            ));
            tooltip_plans.push(codec.decode(&tip.plan, &context)?);
        }
        let modules = wasm::inventory(
            plans
                .iter()
                .chain(value_plans.iter().flatten())
                .chain(scheduled_plans.iter().flatten())
                .chain(insert_plans.iter().flatten())
                .chain(change_plans.iter().flatten())
                .chain(tooltip_plans.iter()),
        )?;
        if !modules.keys().eq(file.wasm.iter()) {
            return plan_err!("Wasm inventory mismatch");
        }
        let modules = inventory(
            plans
                .iter()
                .chain(value_plans.iter().flatten())
                .chain(scheduled_plans.iter().flatten())
                .chain(insert_plans.iter().flatten())
                .chain(change_plans.iter().flatten())
                .chain(tooltip_plans.iter()),
        )?;
        if !modules.keys().eq(file.javascript.iter()) {
            return plan_err!("JavaScript inventory mismatch");
        }
        let viewport_subscription = if file.viewport_all {
            ViewportSubscription::All
        } else if !file.viewport_ids.is_empty() {
            ViewportSubscription::Ids(file.viewport_ids.into_iter().collect())
        } else {
            ViewportSubscription::None
        };
        Self::baked(
            state,
            tables,
            plans,
            charts,
            selections,
            values,
            value_plans,
            scheduled,
            scheduled_plans,
            decoded_streams,
            decoded_inserts,
            insert_plans,
            decoded_changes,
            change_plans,
            tooltip_meta,
            tooltip_plans,
            decoded_steps,
            writers,
            log,
            viewport_subscription,
        )
    }

    /// Puts each chart's rows and each value for the first state into the store, as the kept
    /// result of the top node of its plan. A top node that is not kept, because its plan calls
    /// a volatile or a stable function, takes no rows, and each run computes it. A value with a
    /// schedule takes none: its first value is no result of its plan.
    fn seed(&self) -> Result<()> {
        if self.immediate_writes() {
            return Ok(());
        }
        let inputs = self.first_inputs()?;
        // Only install keys for materializations actually present in the
        // holders. A first interaction may already change an upstream table.
        for (index, table) in self.tables.iter().enumerate() {
            if let (Some(graph), Some(_)) = (&table.graph, &table.first) {
                let inner = &graph.inner;
                let key = crate::run::table_key_at(inner, &inputs, &versions(inner))?;
                self.held().installed.insert(index, key);
            }
        }
        // Chart firsts were computed with effective SQL clauses. A new
        // session must not cache them under the empty selection key.
        if self.has_writers() {
            return Ok(());
        }
        if let Some(graph) = &self.graph {
            let inner = &graph.inner;
            let versions = versions(inner);
            for chart in &self.charts {
                let (Some(plan), Some(first)) = (chart.plan, &chart.first) else {
                    continue;
                };
                let node = &inner.direct.nodes[inner.direct.tops[plan]];
                if node.kept {
                    let key = node_key(inner, node, &inputs, &versions)?;
                    let mut store = inner.store.state();
                    store.keep(inner.store.config(), key, first.clone());
                }
            }
        }
        for value in &self.values {
            let (Some(graph), Some(first), None) = (&value.graph, &value.first, value.schedule)
            else {
                continue;
            };
            let inner = &graph.inner;
            let node = &inner.direct.nodes[inner.direct.tops[0]];
            if node.kept {
                let schema: SchemaRef = Arc::new(node.plan.schema().as_arrow().clone());
                let batch = RecordBatch::try_new(schema, vec![first.to_array()?])?;
                let kept = Arc::new(Kept::new(vec![0], vec![batch], true, Vec::new()));
                let key = node_key(inner, node, &inputs, &versions(inner))?;
                let mut store = inner.store.state();
                store.keep(inner.store.config(), key, kept);
            }
        }
        Ok(())
    }

    /// The states of the selections with `clauses`, by the placeholders of the selections.
    fn states(&self, clauses: &BTreeMap<String, Vec<Clause>>) -> BTreeMap<String, SelectionState> {
        (self.selections.iter())
            .map(|selection| {
                let clauses = clauses.get(&selection.name).cloned().unwrap_or_default();
                let state = SelectionState::new(selection.resolution, clauses);
                (selection.placeholder.clone(), state)
            })
            .collect()
    }

    /// The graph's parameters by name.
    fn named(&self) -> Result<HashMap<String, ScalarAndMetadata>> {
        match &self.params {
            ParamValues::Map(map) => Ok(map.clone()),
            ParamValues::List(_) => internal_err!("a graph with values names its parameters"),
        }
    }

    async fn inputs(&self, clauses: &BTreeMap<String, Vec<Clause>>) -> Result<(Inputs, History)> {
        let changes = self.store.changes();
        {
            let mut held = self.held();
            if let Some(t) = held.ticked.as_ref().filter(|t| t.matches(changes, clauses)) {
                let pair = (t.inputs.clone(), t.history.clone());
                if self.writers.is_empty() {
                    held.ticked = None;
                }
                return Ok(pair);
            }
        }
        let mut done = Walked::default();
        let mut delivery = Delivery::default();
        let tick_id = self.held().tick_id;
        let inputs = self
            .walk(clauses, Pass::Hold, &mut done, &mut delivery, tick_id)
            .await?;
        if self.has_writers() {
            self.held().ticked = Some(Ticked {
                clauses: fingerprints(clauses),
                changes: self.store.changes(),
                inputs: inputs.clone(),
                history: done.history.clone(),
            });
        }
        Ok((inputs, done.history))
    }

    // A private statement usually reads only its own inputs. Copying every
    // earlier panel into each scalar or table makes a move quadratic.
    fn statement_inputs(
        graph: &QueryGraph,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Inputs {
        let bound = graph
            .inner
            .direct
            .nodes
            .iter()
            .flat_map(|node| &node.reads.params)
            .map(|id| id.trim_start_matches('$'))
            .filter_map(|name| Some((name.to_owned(), params.get(name)?.clone())))
            .collect();
        Inputs {
            params: ParamValues::Map(bound),
            selections: selections.clone(),
            ..Inputs::default()
        }
    }

    /// The value of the value at `position`, with the parameters `params` and the states
    /// `selections` of the selections: of its plan, or its first value when it has no plan.
    async fn computed(
        &self,
        position: usize,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
        statement_time: Option<DateTime<Utc>>,
    ) -> Result<ScalarValue> {
        let value = &self.values[position];
        match (&value.graph, &value.first) {
            (Some(graph), _) => {
                let inputs = Self::statement_inputs(graph, params, selections);
                let run = crate::run::run(graph, &inputs, statement_time).await?;
                let schema = graph.inner.plans[0].schema();
                first_value(&run.batches[0], schema.as_arrow())
            }
            (None, Some(first)) => Ok(first.clone()),
            (None, None) => {
                internal_err!("the value of `{}` has no plan and no value", value.name)
            }
        }
    }

    /// The inputs of a run, as [`ChartGraph::inputs`] gives them. In a tick, which `pass`
    /// tells, the statements on a schedule that are due run first, in the order of the
    /// document, as [`ChartGraph::turn`] decides at the place of each. A statement reads the
    /// values and the rows that the graph holds then, its own among them, and the values
    /// before it that have no schedule, which the walk computes. The plans of one statement
    /// of several variables all read the values before the statement, and the graph then
    /// holds their values. The rows of the plan of a table are the rows of the table for the
    /// statements and the values after it. In the first state of a bake, each value with a
    /// schedule is its value before the first run.
    ///
    /// `done` takes what the statements did. A statement that fails ends the walk with its
    /// error: its variables keep their values and its table keeps its rows, the statements
    /// after it do not run, and the statements before it keep what they did, which `done`
    /// holds.
    async fn walk(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        pass: Pass,
        done: &mut Walked,
        delivery: &mut Delivery,
        tick_id: i64,
    ) -> Result<Inputs> {
        let mut selections = self.states(clauses);
        if self.values.is_empty()
            && self.tables.is_empty()
            && self.writers.is_empty()
            && self.streams.is_empty()
            && self.inserts.is_empty()
            && self.changes.is_empty()
        {
            return Ok(Inputs {
                params: self.params.clone(),
                selections,
                ..Inputs::default()
            });
        }
        let first = matches!(pass, Pass::First);
        let held = match first {
            true => HashMap::new(),
            false => self.held().values.clone(),
        };
        let mut params = self.named()?;
        for (placeholder, value) in self.previous_values(first)? {
            params.insert(placeholder, value.into());
        }
        let handoff = if first || !self.has_writers() {
            None
        } else {
            self.held().first.take().filter(|_| {
                clauses.values().all(Vec::is_empty)
                    && self.events.as_ref().is_none_or(|log| log.position() == 0)
            })
        };
        let mut blocked = self.held().blocked.clone();
        let mut outputs: Vec<Option<Clause>> = vec![None; self.writers.len()];
        let mut staged: HashMap<usize, Vec<StagedWrite>> = HashMap::new();
        let result: Result<()> = async {
            for &step in &self.steps {
                match step {
                    DagStep::Stream(s) => {
                        if matches!(pass, Pass::Tick(_) | Pass::Input) {
                            let stream = &self.streams[s];
                            if stream.source() == StreamSource::Derived && !stream.blocked() {
                                let was_blocked =
                                    stream.inputs().iter().any(|p| p.fault().is_some());
                                if delivery.step(stream).await? == StepOutcome::Faulted
                                    && !was_blocked
                                {
                                    self.block_dependents();
                                    blocked = self.held().blocked.clone();
                                }
                            }
                        }
                    }
                    DagStep::Insert(idx) => {
                        let ins = &self.inserts[idx];
                        if blocked.statements.contains(&ins.schedule.statement) {
                            continue;
                        }
                        let mut input_key_to_save = None;
                        let turn = match pass {
                            Pass::Tick(_) | Pass::Input if ins.schedule.every == Every::Input => {
                                let key = self
                                    .input_key(
                                        ins.schedule.statement,
                                        std::iter::once(Of::Insert(idx)),
                                        &params,
                                        &selections,
                                        false,
                                    )
                                    .await?;
                                if self.skip_empty_initial(
                                    ins.schedule,
                                    ins.new_events.as_ref(),
                                    &key,
                                ) || !self.input_due(ins.schedule.statement, &key).await
                                {
                                    None
                                } else {
                                    self.freeze_input(done, &mut params).await?;
                                    input_key_to_save = Some(key);
                                    Some(None)
                                }
                            }
                            Pass::Tick(at) => {
                                let due = self
                                    .turn(
                                        ins.schedule,
                                        ins.new_events.as_ref(),
                                        at,
                                        &mut params,
                                        &selections,
                                        done,
                                    )
                                    .await?;
                                if due && done.deferred_input && self.samples_input(Of::Insert(idx))
                                {
                                    self.freeze_input(done, &mut params).await?;
                                }
                                due.then_some(at)
                            }
                            Pass::Input if ins.new_events.is_some() => {
                                self.arm_reader(ins.schedule, &params, &selections).await?;
                                None
                            }
                            Pass::Input | Pass::First | Pass::Hold => None,
                        };
                        if let Some(at) = turn {
                            if let Some(graph) = &ins.graph {
                                let read = match &ins.new_events {
                                    Some(events) => Some(events.fill(&self.store)?),
                                    None => None,
                                };
                                let stmt_prov = match read
                                    .as_ref()
                                    .map(|b| b.max_origin())
                                    .transpose()?
                                    .flatten()
                                {
                                    Some(orig) => orig,
                                    None if ins.schedule.every != Every::Input => {
                                        Provenance::timer(tick_id)
                                    }
                                    None => Provenance::reactive(tick_id),
                                };
                                let inputs = Self::statement_inputs(graph, &params, &selections);
                                let run = graph.run(&inputs).await?;
                                let target_schema =
                                    self.streams[ins.target_stream].log.input_schema();
                                if let Some((payload, origins)) = extract_insert_batch(
                                    &run.batches[0],
                                    &target_schema,
                                    ins.has_origin_col,
                                    stmt_prov,
                                )? {
                                    staged.entry(ins.target_stream).or_default().push(
                                        StagedWrite {
                                            payload,
                                            origins,
                                            writer_order: ins.writer_order,
                                        },
                                    );
                                }
                                if let Some(binding) = read {
                                    binding.commit();
                                }
                                if let Some(key) = input_key_to_save {
                                    self.held().input_keys.insert(ins.schedule.statement, key);
                                } else {
                                    self.renew(ins.schedule, at, &params, &selections).await?;
                                }
                            }
                        }
                    }
                    DagStep::FlushStream(s) => {
                        if let Some(writes) = staged.remove(&s) {
                            flush_staged(&self.streams[s], writes, delivery)?;
                        }
                    }
                    DagStep::Changes(idx) => {
                        let ch = &self.changes[idx];
                        if blocked.statements.contains(&ch.statement) {
                            continue;
                        }
                        let Some(graph) = &ch.graph else {
                            continue;
                        };
                        let initialized = self.held().change_values.contains_key(&idx);
                        if first || !initialized {
                            let key = self
                                .input_key(
                                    ch.statement,
                                    std::iter::once(Of::Changes(idx)),
                                    &params,
                                    &selections,
                                    true,
                                )
                                .await?;
                            let inputs = Self::statement_inputs(graph, &params, &selections);
                            let run = graph.run(&inputs).await?;
                            let schema = graph.inner.direct.nodes[graph.inner.direct.tops[0]]
                                .plan
                                .schema()
                                .as_arrow()
                                .clone();
                            let val = first_value(&run.batches[0], &Arc::new(schema))?;
                            let mut held = self.held();
                            held.change_values.insert(idx, val);
                            held.input_keys.insert(ch.statement, key);
                        } else if matches!(pass, Pass::Tick(_) | Pass::Input) {
                            let key = self
                                .input_key(
                                    ch.statement,
                                    std::iter::once(Of::Changes(idx)),
                                    &params,
                                    &selections,
                                    true,
                                )
                                .await?;
                            if self.input_due(ch.statement, &key).await {
                                let inputs = Self::statement_inputs(graph, &params, &selections);
                                let run = graph.run(&inputs).await?;
                                let schema = graph.inner.direct.nodes[graph.inner.direct.tops[0]]
                                    .plan
                                    .schema()
                                    .as_arrow()
                                    .clone();
                                let val = first_value(&run.batches[0], &Arc::new(schema))?;
                                let distinct = {
                                    let mut held = self.held();
                                    let changed =
                                        held.change_values.get(&idx).is_none_or(|p| p != &val);
                                    held.change_values.insert(idx, val.clone());
                                    held.input_keys.insert(ch.statement, key);
                                    changed
                                };
                                if distinct {
                                    let target = &self.streams[ch.target_stream];
                                    let col = val.to_array()?;
                                    let batch =
                                        RecordBatch::try_new(target.log.input_schema(), vec![col])?;
                                    let origins =
                                        constant_origin_array(Provenance::reactive(tick_id), 1);
                                    delivery.append_writable(target, batch, origins)?;
                                }
                            }
                        }
                    }
                    DagStep::Writer(w_idx) => {
                        let w = &self.writers[w_idx];
                        if blocked.writers.contains(&w_idx) {
                            outputs[w_idx] = Some(self.retained_writer(w));
                            continue;
                        }
                        let clause = match &handoff {
                            Some(draw) => draw.outputs[w_idx].clone(),
                            None => self.evaluate_writer(w, &params, &selections).await?,
                        };
                        outputs[w_idx] = Some(clause);
                    }
                    DagStep::Table(index) => {
                        let table = &self.tables[index];
                        if blocked.statements.contains(&table.schedule.statement) {
                            continue;
                        }
                        let seed = handoff.as_ref().map(|d| d.tables[index].as_slice());
                        if table.schedule.every == Every::OnChange {
                            if done.deferred_input && self.samples_input(Of::Table(index)) {
                                self.freeze_input(done, &mut params).await?;
                            }
                            done.changed |= self.step(index, &params, &selections, seed).await?;
                        } else if table.schedule.every == Every::Input {
                            if matches!(pass, Pass::Tick(_) | Pass::Input) {
                                let key = self
                                    .input_key(
                                        table.schedule.statement,
                                        std::iter::once(Of::Table(index)),
                                        &params,
                                        &selections,
                                        false,
                                    )
                                    .await?;
                                let id = table.schedule.statement;
                                if !self.skip_empty_initial(
                                    table.schedule,
                                    table.new_events.as_ref(),
                                    &key,
                                ) && self.input_due(id, &key).await
                                {
                                    self.freeze_input(done, &mut params).await?;
                                    done.changed |=
                                        self.step(index, &params, &selections, seed).await?;
                                    self.held().input_keys.insert(id, key);
                                }
                            }
                        } else if let Pass::Tick(at) = pass {
                            let events = table.new_events.as_ref();
                            if self
                                .turn(table.schedule, events, at, &mut params, &selections, done)
                                .await?
                            {
                                if done.deferred_input && self.samples_input(Of::Table(index)) {
                                    self.freeze_input(done, &mut params).await?;
                                }
                                done.changed |=
                                    self.step(index, &params, &selections, seed).await?;
                                self.renew(table.schedule, at, &params, &selections).await?;
                            }
                        } else if matches!(pass, Pass::Input) && table.new_events.is_some() {
                            self.arm_reader(table.schedule, &params, &selections)
                                .await?;
                        }
                    }
                    DagStep::Value(position) => {
                        let value = &self.values[position];
                        if value.auxiliary.is_some() {
                            continue;
                        }
                        let Some(schedule) = value.schedule else {
                            if done.deferred_input && self.samples_input(Of::Value(position)) {
                                self.freeze_input(done, &mut params).await?;
                            }
                            let computed = match handoff
                                .as_ref()
                                .and_then(|draw| draw.values.get(&value.placeholder))
                            {
                                Some(seed) => seed.clone(),
                                None => self.computed(position, &params, &selections, None).await?,
                            };
                            params.insert(value.placeholder.clone(), computed.into());
                            continue;
                        };
                        // The values of one statement stand side by side. Execute the tuple group
                        // once at its first member; later members in the same statement would
                        // otherwise overwrite `params` with stale start-of-tick `held` values.
                        if position > 0 && self.values[position - 1].schedule == Some(schedule) {
                            continue;
                        }
                        let same = |other: &&Value| other.schedule == Some(schedule);
                        let end =
                            position + self.values[position..].iter().take_while(same).count();
                        let group = &self.values[position..end];
                        for value in group {
                            let Some(current) =
                                held.get(&value.placeholder).or(value.first.as_ref())
                            else {
                                return internal_err!(
                                    "the value of `{}` on a schedule has no value",
                                    value.name
                                );
                            };
                            params.insert(value.placeholder.clone(), current.clone().into());
                        }
                        let events = group.iter().find_map(|value| value.new_events.as_ref());
                        if blocked.statements.contains(&schedule.statement) {
                            continue;
                        }
                        let mut input = None;
                        let turn = match pass {
                            Pass::Tick(_) | Pass::Input if schedule.every == Every::Input => {
                                let key = self
                                    .input_key(
                                        schedule.statement,
                                        (position..end).map(Of::Value),
                                        &params,
                                        &selections,
                                        false,
                                    )
                                    .await?;
                                if self.skip_empty_initial(schedule, events, &key)
                                    || !self.input_due(schedule.statement, &key).await
                                {
                                    None
                                } else {
                                    self.freeze_input(done, &mut params).await?;
                                    input = Some(key);
                                    Some(None)
                                }
                            }
                            Pass::Tick(at) => {
                                let due = self
                                    .turn(schedule, events, at, &mut params, &selections, done)
                                    .await?;
                                if due
                                    && done.deferred_input
                                    && (position..end).any(|i| self.samples_input(Of::Value(i)))
                                {
                                    self.freeze_input(done, &mut params).await?;
                                }
                                due.then_some(at)
                            }
                            Pass::Input if events.is_some() => {
                                self.arm_reader(schedule, &params, &selections).await?;
                                None
                            }
                            Pass::Input | Pass::First | Pass::Hold => None,
                        };
                        if let Some(at) = turn {
                            let read = match events {
                                Some(events) => Some(events.fill(&self.store)?),
                                None => None,
                            };
                            // All output graphs of one SET see the same CURRENT_TIMESTAMP().
                            let statement_time = (group.len() > 1).then(Utc::now);
                            let tuple = self.tuples.get(&position).filter(|_| {
                                !handoff.as_ref().is_some_and(|d| {
                                    group.iter().any(|v| d.values.contains_key(&v.placeholder))
                                })
                            });
                            let empty = read
                                .as_ref()
                                .and_then(|binding| self.empty.get(&position)?.result(binding));
                            let next = if let Some(tuple) = tuple {
                                let inputs =
                                    Self::statement_inputs(&tuple.graph, &params, &selections);
                                let run =
                                    crate::run::run(&tuple.graph, &inputs, statement_time).await?;
                                tuple.values(&run.batches[0])?
                            } else {
                                let mut next = Vec::with_capacity(end - position);
                                for position in position..end {
                                    let seeded = handoff.as_ref().and_then(|d| {
                                        d.values.get(&self.values[position].placeholder)
                                    });
                                    let cached =
                                        seeded.or_else(|| empty.and_then(|entry| entry.get()));
                                    let result = if let Some(value) = cached {
                                        value.clone()
                                    } else {
                                        let value = self
                                            .computed(
                                                position,
                                                &params,
                                                &selections,
                                                statement_time,
                                            )
                                            .await?;
                                        if let Some(entry) =
                                            empty.filter(|_| value.size() <= 64 * 1024)
                                        {
                                            let _ = entry.set(value.clone());
                                        }
                                        value
                                    };
                                    next.push(result);
                                }
                                next
                            };
                            let mut assigned = Vec::with_capacity(next.len());
                            for (value, next) in group.iter().zip(next) {
                                let was =
                                    params.insert(value.placeholder.clone(), next.clone().into());
                                if was.is_none_or(|was| was.value != next) {
                                    done.changed = true;
                                    if schedule.events {
                                        done.rows.push((value.name.clone(), next.clone()));
                                    }
                                }
                                assigned.push((value.placeholder.clone(), next));
                            }
                            self.held().values.extend(assigned);
                            if let Some(binding) = read {
                                binding.commit();
                            }
                            if let Some(key) = input {
                                self.held().input_keys.insert(schedule.statement, key);
                            } else {
                                self.renew(schedule, at, &params, &selections).await?;
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        .await;
        if let Err(err) = result {
            // Preserve rows from earlier succeeded INSERT INTO statements in this tick.
            for (s, writes) in staged {
                let _ = flush_staged(&self.streams[s], writes, delivery);
            }
            return Err(err);
        }
        if self.has_writers() {
            let Some(outputs): Option<Vec<Clause>> = outputs.into_iter().collect() else {
                return Err(invalid("unreachable selection writer"));
            };
            self.publish(clauses, &mut selections, outputs, done, first);
        }
        Ok(Inputs {
            params: ParamValues::Map(params),
            selections,
            ..Inputs::default()
        })
    }

    /// On script open (when no input key has been recorded yet), skip evaluating an unscheduled
    /// stream-consuming statement if its stream has 0 unread rows, preserving its `DEFAULT` value.
    fn skip_empty_initial(
        &self,
        schedule: Schedule,
        events: Option<&NewEvents>,
        key: &InputKey,
    ) -> bool {
        if !schedule.skip_initial_if_empty {
            return false;
        }
        let Some(reader) = events else {
            return false;
        };
        if reader.read() != reader.log.position() {
            return false;
        }
        let mut held = self.held();
        if held.input_keys.contains_key(&schedule.statement)
            || held.restored.contains_key(&schedule.statement)
        {
            return false;
        }
        held.input_keys.insert(schedule.statement, key.clone());
        true
    }

    /// Check only plans that actually run this tick. A slower timer that
    /// samples input state must not move the snapshot on a faster timer's tick.
    fn samples_input(&self, of: Of) -> bool {
        *self.held().timed_sample.entry(of).or_insert_with(|| {
            let graph = match of {
                Of::Value(i) => &self.values[i].graph,
                Of::Table(i) => &self.tables[i].graph,
                Of::Insert(i) => &self.inserts[i].graph,
                Of::Changes(i) => &self.changes[i].graph,
            };
            let input = |id: &String| {
                self.values.iter().any(|v| {
                    v.schedule.is_some_and(|s| s.every == Every::Input)
                        && v.previous.as_deref() == Some(id.trim_start_matches('$'))
                })
            };
            graph
                .iter()
                .flat_map(|g| g.inner.direct.nodes.iter())
                .any(|n| {
                    n.reads.params.iter().any(input)
                        || n.sources.iter().any(|(_, p)| {
                            self.tables.iter().any(|t| {
                                t.schedule.every == Every::Input
                                    && Arc::ptr_eq(p, &t.rows.previous())
                            })
                        })
                })
        })
    }

    /// Leave the published snapshot alone until the first input statement
    /// runs or a due timer needs it. No inferred writer has run at this point.
    async fn freeze_input(
        &self,
        done: &mut Walked,
        params: &mut HashMap<String, ScalarAndMetadata>,
    ) -> Result<()> {
        if std::mem::take(&mut done.deferred_input) {
            done.changed |= self.begin(true).await;
            for (name, value) in self.previous_values(false)? {
                params.insert(name, value.into());
            }
        }
        Ok(())
    }

    /// Reloads rebuild provider versions and plan identities. Compare the
    /// logical definitions and effective parameters once, then adopt the new
    /// graph's source versions without executing the transition again.
    async fn input_state(&self, statement: usize, key: &InputKey) -> InputState {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        let reads = self.held().input_reads[&statement].clone();
        reads.definition.hash(&mut hash);
        key.files.hash(&mut hash);
        let mut sources = BTreeMap::new();
        for &index in &reads.tables {
            let t = &self.tables[index];
            sources.insert(t.name.clone(), t.rows.rows().await);
        }
        key.params.hash(&mut hash);
        key.selections.hash(&mut hash);
        key.log.hash(&mut hash);
        InputState {
            fingerprint: hash.finish(),
            tables: sources,
        }
    }

    async fn input_due(&self, statement: usize, key: &InputKey) -> bool {
        let restored = {
            let mut held = self.held();
            if let Some(last) = held.input_keys.get(&statement) {
                return last != key;
            }
            held.restored.remove(&statement)
        };
        if let Some(old) = restored {
            if old == self.input_state(statement, key).await {
                self.held().input_keys.insert(statement, key.clone());
                return false;
            }
        }
        true
    }

    fn input_reads(
        &self,
        statement: usize,
        plans: impl Iterator<Item = Of>,
        include_previous: bool,
    ) -> InputReads {
        use std::hash::{Hash, Hasher};
        let mut inputs = InputReads::default();
        let mut definition = std::collections::hash_map::DefaultHasher::new();
        for of in plans {
            let (name, graph, delta) = match of {
                Of::Value(i) => (
                    self.values[i].name.as_str(),
                    &self.values[i].graph,
                    &self.values[i].new_events,
                ),
                Of::Table(i) => (
                    self.tables[i].name.as_str(),
                    &self.tables[i].graph,
                    &self.tables[i].new_events,
                ),
                Of::Insert(i) => (
                    self.streams[self.inserts[i].target_stream]
                        .spec
                        .name
                        .as_str(),
                    &self.inserts[i].graph,
                    &self.inserts[i].new_events,
                ),
                Of::Changes(i) => (
                    self.streams[self.changes[i].target_stream]
                        .spec
                        .name
                        .as_str(),
                    &self.changes[i].graph,
                    &None,
                ),
            };
            name.hash(&mut definition);
            inputs.log |= delta.is_some();
            if let Some(reader) = delta {
                inputs.reader = Some(reader.clone());
            }
            let Some(graph) = graph else { continue };
            for node in graph.inner.direct.nodes.iter() {
                node.plan().hash(&mut definition);
                inputs.reads.add(&node.reads);
                for (_, source) in &node.sources {
                    if delta
                        .as_ref()
                        .is_some_and(|d| Arc::ptr_eq(source, &d.table()))
                        || (!include_previous
                            && self
                                .tables
                                .iter()
                                .any(|t| Arc::ptr_eq(source, &t.rows.previous())))
                    {
                        continue;
                    }
                    if let Some(index) = self
                        .tables
                        .iter()
                        .position(|t| Arc::ptr_eq(source, &t.rows.now()))
                    {
                        inputs.tables.insert(index);
                    }
                    let address = crate::key::address(source);
                    if !inputs.sources.contains(&address) {
                        inputs.sources.push(address);
                    }
                }
            }
        }
        if !include_previous {
            inputs.reads.params.retain(|id| {
                let name = id.trim_start_matches('$');
                !self.values.iter().any(|v| {
                    v.previous.as_deref() == Some(name)
                        || (v.placeholder == name
                            && v.schedule.is_some_and(|s| s.statement == statement))
                })
            });
        }
        inputs.definition = definition.finish();
        inputs
    }

    /// Compare a whole assignment before filling its event table. The table
    /// changes on fill, so use the log position for it instead of its version.
    async fn input_key(
        &self,
        statement: usize,
        plans: impl Iterator<Item = Of>,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
        include_previous: bool,
    ) -> Result<InputKey> {
        use std::hash::{Hash, Hasher};
        let inputs = self
            .held()
            .input_reads
            .entry(statement)
            .or_insert_with(|| Arc::new(self.input_reads(statement, plans, include_previous)))
            .clone();
        let mut key = InputKey::default();
        if inputs.log {
            key.log = inputs
                .reader
                .as_ref()
                .map(|r| r.log.position())
                .or_else(|| self.events.as_ref().map(|log| log.position()));
        }
        for name in &inputs.reads.params {
            if let Some(value) = params.get(name.trim_start_matches('$')) {
                key.params.push(value.value.clone());
            }
        }
        for (name, owners) in &inputs.reads.selections {
            key.selections
                .push(crate::run::selection_key(selections, name, owners)?);
        }
        if !inputs.sources.is_empty() {
            // Check files before deciding to skip. Provider versions are local
            // to this store, while file metadata survives a project reload.
            crate::sources::check(&self.store, &inputs.sources).await?;
            let state = self.store.state();
            let mut files = std::collections::hash_map::DefaultHasher::new();
            for address in &inputs.sources {
                if let Some(source) = state.sources.get(address) {
                    key.versions.push(source.version);
                    source.files.hash(&mut files);
                }
            }
            key.files = files.finish();
        }
        Ok(key)
    }

    async fn arm_reader(
        &self,
        schedule: Schedule,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Result<()> {
        let Some(position) = schedule.enabled else {
            return Ok(());
        };
        if self.held().enabled.contains(&schedule.statement) {
            return Ok(());
        }
        let enabled = self.computed(position, params, selections, None).await?;
        let mut held = self.held();
        if enabled == ScalarValue::Boolean(Some(true)) {
            held.armed.insert(schedule.statement);
        } else {
            held.armed.remove(&schedule.statement);
        }
        Ok(())
    }

    /// Whether the statement of `schedule` runs in a tick at the time `at`, which the start
    /// of a run does not have, at the place of the statement, with the parameters `params`
    /// and the states `selections` of the selections. `events` is the events since the last
    /// tick of the statement, when its plans read them.
    ///
    /// The tick computes the condition of the statement, when it has one. While the condition
    /// is not true, the statement does not run, and has no period. A statement without a
    /// condition is enabled from the first tick that reaches it.
    ///
    /// A statement that the tick finds enabled, and that was not, reads the events since the
    /// latest tick ended, and none from before. It runs when it has `immediate`, and its
    /// period starts after that run. Otherwise its period starts in the
    /// tick: at `at`, or at the first tick with a time. A statement of each frame runs. A
    /// statement with a period in progress runs when `at` reaches the start of the period plus
    /// its length, and the period then starts again at the latest time where a run was due,
    /// so a tick that comes late does not delay the runs after it, and the periods that
    /// passed without a run are left out. The period starts again before the statement runs,
    /// so a statement that fails is due again when that period ends.
    ///
    /// A period whose length a plan gives has no length while the plan gives a null: no
    /// period starts, the statement does not run, and each tick computes the plan again.
    async fn turn(
        &self,
        schedule: Schedule,
        events: Option<&NewEvents>,
        at: Option<Duration>,
        params: &mut HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
        done: &mut Walked,
    ) -> Result<bool> {
        let statement = schedule.statement;
        if done.deferred_input
            && (schedule
                .enabled
                .is_some_and(|i| self.samples_input(Of::Value(i)))
                || matches!(schedule.every, Every::Value(i) if self.samples_input(Of::Value(i))))
        {
            self.freeze_input(done, params).await?;
        }
        let on = match schedule.enabled {
            Some(position) => {
                let condition = self.computed(position, params, selections, None).await?;
                condition == ScalarValue::Boolean(Some(true))
            }
            None => true,
        };
        if !on {
            let mut held = self.held();
            held.armed.remove(&statement);
            held.enabled.remove(&statement);
            held.starts.remove(&statement);
            held.lengths.remove(&statement);
            return Ok(false);
        }
        let turned = {
            let mut held = self.held();
            let turned = held.enabled.insert(statement);
            if turned && schedule.enabled.is_some() && !held.armed.remove(&statement) {
                if let Some(events) = events.filter(|reader| reader.source.is_none()) {
                    events.set_read(events.read().max(held.log));
                }
            }
            turned
        };
        if schedule.every == Every::Frame || (turned && schedule.immediate) {
            return Ok(true);
        }
        let Some(length) = self.length(schedule, params, selections).await? else {
            return Ok(false);
        };
        let Some(at) = at else {
            return Ok(false);
        };
        let mut held = self.held();
        let start = match held.starts.entry(statement) {
            Entry::Occupied(start) => start.into_mut(),
            Entry::Vacant(start) => {
                start.insert(at);
                return Ok(false);
            }
        };
        let Some(passed) = at.checked_sub(*start).filter(|passed| *passed >= length) else {
            return Ok(false);
        };
        let into = passed.as_nanos() % length.as_nanos();
        *start = at.saturating_sub(Duration::from_nanos(into as u64));
        Ok(true)
    }

    /// The length of the period in progress of the statement of `schedule`, which has a period
    /// of milliseconds. A statement whose plan gives the length and that has no period in
    /// progress starts one here, when the plan gives a number: the graph computes the plan, and
    /// the period starts in the tick at hand. `None` is a plan that gave a null.
    async fn length(
        &self,
        schedule: Schedule,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Result<Option<Duration>> {
        let position = match schedule.every {
            Every::Input | Every::OnChange | Every::Frame => return Ok(None),
            Every::Millis(millis) => return Ok(Some(period_of(millis))),
            Every::Value(position) => position,
        };
        let statement = schedule.statement;
        if let Some(length) = self.held().lengths.get(&statement) {
            return Ok(Some(*length));
        }
        self.held().starts.remove(&statement);
        let length = self.every(position, params, selections).await?;
        if let Some(length) = length {
            self.held().lengths.insert(statement, length);
        }
        Ok(length)
    }

    /// The length of a period that the plan of the value at `position` gives, with the
    /// parameters `params` and the states `selections` of the selections: its number of
    /// milliseconds, or `None` for a null. A number of zero or less is an error.
    async fn every(
        &self,
        position: usize,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Result<Option<Duration>> {
        let value = self.computed(position, params, selections, None).await?;
        match value.cast_to(&DataType::Int64)? {
            ScalarValue::Int64(Some(millis)) if millis > 0 => {
                Ok(Some(Duration::from_millis(millis as u64)))
            }
            ScalarValue::Int64(Some(millis)) => plan_err!(
                "`every` of the statement of `{}` gave {millis}, and a period is a number of milliseconds more than 0",
                self.values[position].name
            ),
            _ => Ok(None),
        }
    }

    /// The period of the statement of `schedule` that starts after a run of the statement in
    /// a tick at the time `at`, which the start of a run does not have. A period that had no
    /// start, as that of a statement with `immediate` in the tick where it was enabled,
    /// starts at `at`, or at the first tick with a time. A plan that gives the length of the
    /// period gives it here, with the values of the run in `params`. When the plan gives a
    /// null, or fails, as with a number of zero or less, no period starts, and each tick
    /// computes the plan again: the statement keeps what its run gave it, and the error ends
    /// the tick.
    async fn renew(
        &self,
        schedule: Schedule,
        at: Option<Duration>,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Result<()> {
        let statement = schedule.statement;
        let length = match schedule.every {
            Every::Input | Every::OnChange | Every::Frame => return Ok(()),
            Every::Millis(_) => Ok(None),
            Every::Value(position) => match self.every(position, params, selections).await {
                Ok(Some(length)) => Ok(Some(length)),
                Ok(None) => Err(None),
                Err(error) => Err(Some(error)),
            },
        };
        let mut held = self.held();
        match length {
            Ok(length) => {
                held.lengths
                    .extend(length.map(|length| (statement, length)));
                if let Some(at) = at {
                    held.starts.entry(statement).or_insert(at);
                }
                Ok(())
            }
            Err(error) => {
                held.lengths.remove(&statement);
                held.starts.remove(&statement);
                error.map_or(Ok(()), Err)
            }
        }
    }

    /// The value that each variable with a schedule held when the latest tick began, by the
    /// placeholder of that value: the value before the first run of the variable's first
    /// statement, before the first tick and with `first`.
    fn previous_values(&self, first: bool) -> Result<Vec<(String, ScalarValue)>> {
        let held = self.held();
        let mut values: Vec<(String, ScalarValue)> = Vec::new();
        for value in &self.values {
            let Some(placeholder) = &value.previous else {
                continue;
            };
            if values.iter().any(|(known, _)| known == placeholder) {
                continue;
            }
            let kept = held.previous.get(placeholder).filter(|_| !first);
            let Some(previous) = kept.or(value.first.as_ref()) else {
                return internal_err!("the value of `{}` on a schedule has no value", value.name);
            };
            values.push((placeholder.clone(), previous.clone()));
        }
        Ok(values)
    }

    /// Complete the host boundary only after every statement installed its
    /// claim. An error leaves the old floor in place for the next attempt.
    fn finish_delivery(&self) {
        let mut held = self.held();
        if let Some(log) = &self.events {
            held.log = log.position();
        }
        let values = self
            .values
            .iter()
            .filter_map(|v| Some((v.schedule?, v.new_events.as_ref()?, v.name.as_str())));
        let tables = self
            .tables
            .iter()
            .filter_map(|t| Some((t.schedule, t.new_events.as_ref()?, t.name.as_str())));
        let inserts = self.inserts.iter().filter_map(|i| {
            Some((
                i.schedule,
                i.new_events.as_ref()?,
                self.streams[i.target_stream].spec.name.as_str(),
            ))
        });
        let mut floors = HashMap::new();
        for (schedule, reader, name) in values.chain(tables).chain(inserts) {
            let end = reader.log.position();
            let (_, through, holder) = floors
                .entry(reader.source.as_ref().map(Arc::as_ptr))
                .or_insert((&reader.log, end, "current delivery"));
            // A new unconditional reader owns its rows immediately, even
            // between a reload and the first host tick of its schedule.
            if held.blocked.statements.contains(&schedule.statement)
                || (schedule.every != Every::Input
                    && schedule.enabled.is_some()
                    && !held.enabled.contains(&schedule.statement)
                    && !held.armed.contains(&schedule.statement))
            {
                reader.set_read(end);
            } else if reader.read() < *through {
                *through = reader.read();
                *holder = name;
            }
        }
        for (_, (log, through, holder)) in floors {
            log.release(through, holder)
        }
    }

    /// Shared capacity retained for unread statements, excluding history and recordings.
    pub fn unread_retention(&self) -> Option<avenger_streaming::Retention> {
        self.events.as_ref()?.retention()
    }

    /// Runs the statement of the table at `index`, with the parameters `params` and the states
    /// `selections` of the selections: the rows of its plan are the rows of the table. Returns
    /// whether the rows of the table changed.
    async fn step(
        &self,
        index: usize,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
        seed: Option<&[RecordBatch]>,
    ) -> Result<bool> {
        let table = &self.tables[index];
        let Some(graph) = &table.graph else {
            return Ok(false);
        };
        let read = match &table.new_events {
            Some(events) => Some(events.fill(&self.store)?),
            None => None,
        };
        let inputs = Self::statement_inputs(graph, params, selections);
        let key = if table.schedule.every == Every::OnChange {
            let key = crate::run::table_key(graph, &inputs).await?;
            if self.held().installed.get(&index) == Some(&key) {
                return Ok(false);
            }
            Some(key)
        } else {
            None
        };
        let changed = match seed {
            Some(rows) => table.rows.set(rows).await?,
            None => {
                let run = graph.run(&inputs).await?;
                table.rows.set(&run.batches[0]).await?
            }
        };
        if let Some(binding) = read {
            binding.commit();
        }
        if let Some(key) = key {
            self.held().installed.insert(index, key);
        }
        if changed {
            self.store.provider_changed(&table.rows.now());
            if table.schedule.every != Every::OnChange {
                self.held().moved.insert(index);
            }
        }
        Ok(changed)
    }

    /// Freeze one set of previous values and rows. Input and clock snapshots
    /// move independently. Return whether an ordinary plan reads a changed snapshot.
    async fn begin(&self, input: bool) -> bool {
        let include = |every| (every == Every::Input) == input;
        let moved = std::mem::take(&mut self.held().moved);
        let mut tables = Vec::with_capacity(moved.len());
        for index in moved {
            if !include(self.tables[index].schedule.every) {
                self.held().moved.insert(index);
                continue;
            }
            let rows = &self.tables[index].rows;
            rows.keep().await;
            self.store.provider_changed(&rows.previous());
            tables.push(rows.previous());
        }
        let mut params = Vec::new();
        {
            let mut held = self.held();
            for (position, value) in self.values.iter().enumerate() {
                if !value.schedule.is_some_and(|s| include(s.every)) {
                    continue;
                }
                let Some(placeholder) = &value.previous else {
                    continue;
                };
                let same = |other: &&Value| other.previous.as_ref() == Some(placeholder);
                if self.values[..position].iter().any(|before| same(&before)) {
                    continue;
                }
                // The value of the variable: of its last statement that ran, or its value
                // before the first run of its first statement.
                let statements = self.values.iter().rev().filter(same);
                let current = (statements.clone())
                    .find_map(|value| held.values.get(&value.placeholder))
                    .or(value.first.as_ref())
                    .cloned();
                let Some(current) = current else {
                    continue;
                };
                if held.previous.get(placeholder) != Some(&current) {
                    held.previous.insert(placeholder.clone(), current);
                    params.push(id(placeholder));
                }
            }
        }
        if tables.is_empty() && params.is_empty() {
            return false;
        }
        let graphs = self.graph.iter().chain(
            self.values
                .iter()
                .filter(|v| v.schedule.is_none() && v.auxiliary.is_none())
                .filter_map(|v| v.graph.as_ref()),
        );
        graphs
            .flat_map(|g| g.inner.direct.nodes.iter())
            .any(|node| {
                node.reads.params.iter().any(|id| params.contains(id))
                    || (node.sources.iter())
                        .any(|(_, source)| tables.iter().any(|table| Arc::ptr_eq(source, table)))
            })
    }

    /// Adds a row of the type `set` to the log of the graph for each new value of `rows`, with
    /// the name of its variable, as one frame at the time of the call, while a plan of the
    /// graph reads the events. Returns whether a table that the plans read changed.
    async fn write_rows(&self, rows: Vec<(String, ScalarValue)>) -> Result<bool> {
        let clock = crate::ReplayClock::of(self.state());
        if rows.is_empty() || self.events.is_none() || (!self.reads_events() && clock.is_none()) {
            return Ok(false);
        }
        let now = match clock {
            Some(replay) => replay.time().timestamp_micros(),
            None => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_micros() as i64),
        };
        let mut events = Vec::with_capacity(rows.len());
        for (variable, value) in rows {
            let text = cast(&value.to_array()?, &DataType::Utf8)?;
            let text = text.as_string::<i32>().iter().next().flatten();
            events.push(Event {
                ts: now,
                ty: types::SET.to_string(),
                variable: Some(variable),
                value_text: text.map(String::from),
                ..Event::default()
            });
        }
        let writes = frame(&events);
        let tick_id = {
            let mut held = self.held();
            held.tick_id += 1;
            held.tick_id
        };
        let (accepted, refused) = match self.append_raw_frames(vec![writes.clone()], tick_id) {
            Ok(pair) => pair,
            Err(error) => {
                self.held().pending = Some(Pending {
                    snapshot: true,
                    writes: Some(writes),
                });
                return Err(error);
            }
        };
        if let Some(error) = refused {
            // These values have already committed. Never replay the clock
            // walk to recover them or let later host input overtake them.
            self.held().pending = Some(Pending {
                snapshot: true,
                writes: Some(writes),
            });
            return Err(error);
        }
        if !accepted.is_empty() && !self.streams.is_empty() {
            let faulted =
                avenger_streaming::producer::deliver_tick(&self.streams, &accepted, tick_id)
                    .await?;
            if faulted {
                self.block_dependents();
            }
        }
        Ok(true)
    }

    /// What the graph holds of its statements on a schedule.
    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The schedules of the graph's statements on a schedule. A statement of several
    /// variables gives its schedule once for each of them.
    fn schedules(&self) -> impl Iterator<Item = Schedule> + '_ {
        (self
            .values
            .iter()
            .filter(|v| !v.new_events.as_ref().is_some_and(NewEvents::blocked))
            .filter_map(|value| value.schedule))
        .chain(
            self.tables
                .iter()
                .filter(|t| !t.new_events.as_ref().is_some_and(NewEvents::blocked))
                .map(|table| table.schedule),
        )
        .chain(
            self.inserts
                .iter()
                .filter(|i| !i.new_events.as_ref().is_some_and(NewEvents::blocked))
                .map(|ins| ins.schedule),
        )
        .filter(|s| s.every != Every::OnChange)
    }

    fn needs_start(&self) -> bool {
        self.schedules().next().is_some() || !self.changes.is_empty()
    }

    /// When the graph next wants a tick, or `None` for a graph without a statement on a
    /// schedule. With a statement of each frame, the graph wants a tick at each frame, and
    /// the periods of milliseconds end at those ticks. It also wants one at each frame with a
    /// statement that has a condition, which each tick computes, also while the statement is
    /// not enabled, and while a period has no length, as before the first tick, and while
    /// its plan gives a null.
    /// Otherwise it wants one at the earliest time where a period ends, and at once while a
    /// period has no start, which the first tick with a time gives it. The answer changes
    /// with the ticks, so a host asks again after each tick.
    pub fn next_tick(&self) -> Option<NextTick> {
        let held = self.held();
        let mut next: Option<Duration> = None;
        for schedule in self.schedules() {
            if held.blocked.statements.contains(&schedule.statement) {
                continue;
            }
            if schedule.enabled.is_some() {
                return Some(NextTick::Frame);
            }
            let length = match schedule.every {
                Every::Input | Every::OnChange => continue,
                Every::Frame => return Some(NextTick::Frame),
                Every::Millis(millis) => period_of(millis),
                Every::Value(_) => match held.lengths.get(&schedule.statement) {
                    Some(length) => *length,
                    None => return Some(NextTick::Frame),
                },
            };
            let ends = (held.starts.get(&schedule.statement))
                .map_or(Duration::ZERO, |start| *start + length);
            next = Some(next.map_or(ends, |next| next.min(ends)));
        }
        next.map(NextTick::At)
    }

    /// Whether a tick at the time `at` has nothing to do: each statement on a schedule has no
    /// condition, is enabled, and has a period in progress, which has not ended. Such a tick
    /// is no tick of the graph. A statement with a period in progress is enabled, so `at` is
    /// then before the time that [`ChartGraph::next_tick`] names.
    fn idle(&self, at: Duration) -> bool {
        match self.next_tick() {
            None => true,
            Some(NextTick::Frame) => false,
            Some(NextTick::At(next)) => at < next,
        }
    }

    /// A tick of the statements on a schedule at the time `at`, which the start of a run does
    /// not have, with the clauses `clauses` of the selections and the values `variables` of
    /// the variables: the graph keeps the rows and the values that it holds as those of the
    /// tick before, and runs the statements that are due, in the order of the document.
    /// Returns whether the rows of a chart can differ.
    ///
    /// The new values of the schedules with [`ChartSchedule::events`] are rows of the log,
    /// also after a statement that fails, whose error the tick then returns.
    async fn ticked(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        pass: Pass,
        fresh: bool,
        mut delivery: Delivery,
        tick_id: i64,
    ) -> Result<bool> {
        let pending = {
            let mut held = self.held();
            held.ticked = None;
            held.pending.take()
        };
        let clock = matches!(pass, Pass::Tick(_));
        let read = clock && self.begin(false).await;
        let mut done = Walked {
            deferred_input: pending.as_ref().map_or_else(
                || self.has_input_statements(),
                |retry| fresh || retry.snapshot,
            ),
            ..Default::default()
        };
        let walked = self
            .walk(clauses, pass, &mut done, &mut delivery, tick_id)
            .await;
        // Successful writers before a failure already committed. Publish their
        // rows exactly once even though evaluation of the suffix has to wait.
        let wrote = self.write_rows(std::mem::take(&mut done.rows)).await?;
        let mut inputs = walked.inspect_err(|_| {
            self.held().pending = Some(Pending {
                snapshot: wrote || done.deferred_input,
                writes: None,
            });
        })?;
        let mut changed = read || done.changed || pending.is_some();
        if wrote {
            // One more walk. No clock deadlines or recursive timer writes.
            done = Walked {
                deferred_input: self.has_input_statements(),
                ..Default::default()
            };
            let mut follow_delivery = Delivery::default();
            let follow_tick = self.held().tick_id;
            inputs = self
                .walk(
                    clauses,
                    Pass::Input,
                    &mut done,
                    &mut follow_delivery,
                    follow_tick,
                )
                .await
                .inspect_err(|_| {
                    self.held().pending = Some(Pending {
                        snapshot: done.deferred_input,
                        writes: None,
                    });
                })?;
            changed = true;
        }
        self.finish_delivery();
        if changed || self.has_writers() {
            self.held().ticked = Some(Ticked {
                history: done.history,
                clauses: fingerprints(clauses),
                changes: self.store.changes(),
                inputs,
            });
        }
        Ok(changed)
    }

    async fn start(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        at: Option<Duration>,
    ) -> Result<Option<bool>> {
        self.start_with_delivery(clauses, at, Delivery::default(), 0)
            .await
    }

    async fn start_with_delivery(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        at: Option<Duration>,
        delivery: Delivery,
        tick_id: i64,
    ) -> Result<Option<bool>> {
        if !self.needs_start() {
            return Ok(None);
        }
        if std::mem::replace(&mut self.held().started, true) {
            return Ok(None);
        }
        Ok(Some(
            self.ticked(clauses, Pass::Tick(at), true, delivery, tick_id)
                .await?,
        ))
    }

    /// Whether the host must deliver input batches even without a timer.
    pub fn has_input_statements(&self) -> bool {
        self.schedules().any(|s| s.every == Every::Input) || !self.changes.is_empty()
    }

    /// A tick of the graph at the time `at`: runs the statements on a schedule that are due,
    /// in the order of the document, with the clauses `clauses` of the selections and the
    /// values `variables` of the variables, as [`ChartGraph::run`] takes them. Each statement
    /// reads the values and the rows of that time, those of its own variable or table among
    /// them, and the graph holds its new value or its new rows. Returns whether the rows of a
    /// chart can differ, so the host runs the graph again: a statement gave its variable
    /// another value or its table other rows, or a plan without a schedule reads a value or
    /// rows of the tick before, which changed.
    ///
    /// `at` is a time on a clock of the host that does not go back, from any origin, as the
    /// time since the host started is. Each tick is a frame of the host, so each statement of
    /// each frame is due. A statement with a period of milliseconds is due when `at` reaches
    /// the start of its period plus the period. Its next period then starts at the time where
    /// the run was due, and not at `at`, so a period of 1000 milliseconds gives a run each
    /// 1000 milliseconds on average. A tick later than a whole period runs the statement
    /// once, and the periods that passed without a run are left out. A statement runs once in
    /// a tick at most, so a period shorter than a frame gives a run at each tick. The first
    /// tick of a graph starts each period at `at`. [`ChartGraph::next_tick`] tells the host
    /// when the graph wants its next tick.
    ///
    /// A tick where each statement has a period in progress that has not ended does nothing:
    /// it is no tick of the graph, and the values and the rows of the tick before stay as
    /// they are.
    ///
    /// The tick begins with what the graph holds: the rows of each table and the value of
    /// each variable with a schedule are, until the next tick begins, those of the tick
    /// before, which a plan reads beside those of now.
    ///
    /// A statement that fails ends the tick with its error. Its variables keep their values
    /// and its table keeps its rows, the statements after it do not run, and the statements
    /// before it keep their new values and rows. The period of a statement that is due starts
    /// again before the statement runs, so a statement that fails is due again when that
    /// period ends. A statement after it that was due, which the tick did not reach, is due
    /// at the next tick.
    ///
    /// A period whose length a plan gives, as [`Period::Plan`] is, takes its length when it
    /// starts, and keeps it until it ends. A plan that fails, or that gives a number of zero
    /// or less, ends the tick with its error as a statement that fails does, and a statement
    /// that ran keeps what its run gave it. No period then starts: each tick computes the
    /// plan again, at the place of the statement, as it does while the plan gives a null.
    ///
    /// The first tick of a graph that has not run is its start, which also runs each statement
    /// with [`ChartSchedule::immediate`]. A statement with a period of milliseconds and without
    /// it first runs when its first period ends.
    ///
    /// The new values of the schedules with [`ChartSchedule::events`] are rows of the log after
    /// the first walk. One input-only walk delivers them before drawing. A timer
    /// reads its own rows at its next eligible tick.
    pub async fn tick(
        &self,
        at: Duration,
        clauses: &BTreeMap<String, Vec<Clause>>,
    ) -> Result<bool> {
        self.advance(Some(at), false, clauses).await
    }

    /// Deliver a complete host batch. A deadline and input can coincide.
    /// With neither, a poll never advances the previous snapshot.
    pub async fn advance(
        &self,
        at: Option<Duration>,
        input: bool,
        clauses: &BTreeMap<String, Vec<Clause>>,
    ) -> Result<bool> {
        self.update(Vec::new(), at, input, clauses).await
    }

    /// A complete host delivery. Acquire in submission order, then keep the
    /// lane until the work finishes even if the waiter drops its future.
    pub async fn update(
        &self,
        frames: Vec<RecordBatch>,
        at: Option<Duration>,
        input: bool,
        clauses: &BTreeMap<String, Vec<Clause>>,
    ) -> Result<bool> {
        let lane = self.serial.clone().write_owned().await;
        let graph = self.clone();
        let clauses = clauses.clone();
        task::detached(async move {
            let _lane = lane;
            let writes = graph.held().pending.as_ref().and_then(|p| p.writes.clone());
            if let Some(writes) = writes {
                let tick_id = {
                    let mut held = graph.held();
                    held.tick_id += 1;
                    held.tick_id
                };
                let (accepted, refused) = graph.append_raw_frames(vec![writes], tick_id)?;
                if !accepted.is_empty() && !graph.streams.is_empty() {
                    let faulted = avenger_streaming::producer::deliver_tick(
                        &graph.streams,
                        &accepted,
                        tick_id,
                    )
                    .await?;
                    if faulted {
                        graph.block_dependents();
                    }
                }
                if let Some(err) = refused {
                    return Err(err);
                }
                graph.held().pending.as_mut().unwrap().writes = None;
            }
            let tick_id = {
                let mut held = graph.held();
                if !frames.is_empty() || input || at.is_some() || held.pending.is_some() {
                    held.tick_id += 1;
                }
                held.tick_id
            };
            let before = graph.events.as_ref().map(|log| log.position());
            let (accepted_frames, refused) = if frames.is_empty() {
                (Vec::new(), None)
            } else {
                graph.append_raw_frames(frames, tick_id)?
            };
            let accepted = before != graph.events.as_ref().map(|log| log.position());
            // A schema error after a valid prefix must not strand the prefix.
            // Changes already submitted by widgets and a due clock are
            // independent of a refused frame, including a full unread queue.
            if let Some(err) = refused {
                if !accepted && !input && at.is_none() {
                    return Err(err);
                }
                let delivery = Delivery::from_host_frames(&accepted_frames, tick_id)?;
                let _ = graph
                    .advance_locked(at, input || accepted, &clauses, delivery, tick_id)
                    .await?;
                return Err(err);
            }
            let delivery = Delivery::from_host_frames(&accepted_frames, tick_id)?;
            graph
                .advance_locked(at, input || accepted, &clauses, delivery, tick_id)
                .await
        })
        .await?
    }

    async fn advance_locked(
        &self,
        at: Option<Duration>,
        input: bool,
        clauses: &BTreeMap<String, Vec<Clause>>,
        mut delivery: Delivery,
        tick_id: i64,
    ) -> Result<bool> {
        let clock = at.is_some_and(|t| !self.idle(t));
        let arm = || {
            self.values
                .iter()
                .any(|v| v.new_events.is_some() && v.schedule.is_some_and(|s| s.enabled.is_some()))
                || self
                    .tables
                    .iter()
                    .any(|t| t.new_events.is_some() && t.schedule.enabled.is_some())
                || self
                    .inserts
                    .iter()
                    .any(|i| i.new_events.is_some() && i.schedule.enabled.is_some())
        };
        let idle = !(clock
            || input && (self.has_input_statements() || arm())
            || self.held().pending.is_some());
        if self.has_writers() {
            // An idle poll of the very same inputs must not supersede a
            // candidate that the host has yet to accept.
            if idle {
                let mut faulted = false;
                for stream in &self.streams {
                    if stream.source() == StreamSource::Derived && !stream.blocked() {
                        let was_blocked = stream.inputs().iter().any(|p| p.fault().is_some());
                        if delivery.step(stream).await? == StepOutcome::Faulted && !was_blocked {
                            faulted = true;
                        }
                    }
                }
                if faulted {
                    self.block_dependents();
                }
                let changes = self.store.changes();
                let held = self.held();
                if let Some(t) = held.ticked.as_ref().filter(|t| t.matches(changes, clauses)) {
                    let changed = t.history.differs(&held.accepted) || faulted;
                    drop(held);
                    self.finish_delivery();
                    return Ok(changed);
                }
            }
            self.invalidate();
        }
        let should_start = self.needs_start() && !std::mem::replace(&mut self.held().started, true);
        if should_start {
            return self
                .ticked(clauses, Pass::Tick(at), true, delivery, tick_id)
                .await;
        }
        if idle {
            let mut faulted = false;
            for stream in &self.streams {
                if stream.source() == StreamSource::Derived && !stream.blocked() {
                    let was_blocked = stream.inputs().iter().any(|p| p.fault().is_some());
                    if delivery.step(stream).await? == StepOutcome::Faulted && !was_blocked {
                        faulted = true;
                    }
                }
            }
            if faulted {
                self.block_dependents();
            }
            self.finish_delivery();
            if self.has_writers() {
                let (_, pending) = self.inputs(clauses).await?;
                return Ok(pending.differs(&self.held().accepted) || faulted);
            }
            self.held().ticked = None;
            return Ok(faulted);
        }
        self.ticked(
            clauses,
            if clock { Pass::Tick(at) } else { Pass::Input },
            clock || input,
            delivery,
            tick_id,
        )
        .await
    }

    /// The values that the graph holds of its statements on a schedule, by the names of their
    /// variables: of the latest run of each, or the value before its first run.
    pub fn scheduled_values(&self) -> BTreeMap<String, ScalarValue> {
        let held = self.held();
        let scheduled = self.values.iter().filter(|value| value.schedule.is_some());
        scheduled
            .filter_map(|value| {
                let current = held
                    .values
                    .get(&value.placeholder)
                    .or(value.first.as_ref())?;
                Some((value.name.clone(), current.clone()))
            })
            .collect()
    }

    /// Keep the parameters of successful runs for read-only inspection. A graph
    /// without this option retains no snapshot. Baked graphs start without it.
    pub fn with_inspection(mut self, bindings: BTreeMap<String, InspectionBinding>) -> Self {
        self.inspection = Some(Arc::new(Inspection {
            bindings,
            last: Mutex::new(None),
        }));
        self
    }

    /// Read the final bindings without evaluating statements or consuming a tick.
    /// Returns None without inspection or before the first successful run.
    pub fn current_values(&self) -> Option<BTreeMap<String, ScalarValue>> {
        let inspection = self.inspection.as_ref()?;
        let last = inspection.last.lock().unwrap();
        let last = last.as_ref()?;
        let mut values = BTreeMap::new();
        for (name, binding) in &inspection.bindings {
            let value = match binding {
                InspectionBinding::Constant(value) => value,
                InspectionBinding::Parameter(key) => {
                    let ParamValues::Map(params) = last else {
                        continue;
                    };
                    let Some(current) = params.get(key) else {
                        continue;
                    };
                    &current.value
                }
            };
            values.insert(name.clone(), value.clone());
        }
        Some(values)
    }

    /// The providers of a scheduled table for a query planned after opening this graph.
    pub fn table_rows(&self, name: &str) -> Option<&TableRows> {
        self.tables
            .iter()
            .find(|table| table.name.eq_ignore_ascii_case(name))
            .map(|table| &table.rows)
    }

    fn state(&self) -> &SessionState {
        match &self.source {
            Source::Live { state, .. } | Source::Baked { state, .. } => state,
        }
    }

    /// Run one read-only plan over the same providers and parameters as the last frame.
    /// A private store keeps inspection out of the document's cache and running jobs.
    pub async fn inspect(
        &self,
        plan: LogicalPlan,
        clauses: &BTreeMap<String, Vec<Clause>>,
    ) -> Result<Vec<RecordBatch>> {
        let _lane = self.serial.read().await;
        let params = self
            .inspection
            .as_ref()
            .and_then(|inspection| inspection.last.lock().unwrap().clone())
            .unwrap_or_else(|| self.params.clone());
        let inputs = Inputs {
            params,
            selections: self.states(clauses),
            focus: None,
        };
        let store = ResultStore::new(StoreConfig {
            budget: 0,
            max_result: 0,
        });
        let graph = store.compile(self.state(), vec![plan])?;
        let mut run = graph.run(&inputs).await?;
        Ok(run.batches.remove(0))
    }

    /// Save the committed model, timer periods and sequence numbers at a
    /// delivery boundary. Each new graph starts with fresh subscriptions.
    pub async fn scheduled(&self) -> Scheduled {
        let _lane = self.serial.read().await;
        let (enabled, starts, lengths, inputs, open_popups) = {
            let held = self.held();
            (
                held.enabled.clone(),
                held.starts.clone(),
                held.lengths.clone(),
                held.input_keys.clone(),
                held.open_popups.clone(),
            )
        };
        let mut previous_inputs = HashMap::new();
        for (&statement, key) in &inputs {
            previous_inputs.insert(statement, self.input_state(statement, key).await);
        }
        let mut kept = Scheduled {
            event_seq: Some(self.events.as_ref().map_or(0, |log| log.position())),
            tick_id: self.held().tick_id,
            streams: self
                .producers()
                .iter()
                .map(|p| (p.spec.name.clone(), p.sequences()))
                .collect(),
            open_popups,
            ..Default::default()
        };
        let values = self.scheduled_values();
        for value in &self.values {
            let (Some(schedule), Some(current)) = (value.schedule, values.get(&value.name)) else {
                continue;
            };
            let held = KeptStatement {
                input: previous_inputs.get(&schedule.statement).cloned(),
                held: current.clone(),
                previous: value
                    .previous
                    .as_ref()
                    .filter(|_| schedule.every == Every::Input)
                    .and_then(|id| {
                        self.held()
                            .previous
                            .get(id)
                            .cloned()
                            .or_else(|| value.first.clone())
                    }),
                enabled: enabled.contains(&schedule.statement),
                start: starts.get(&schedule.statement).copied(),
                period: lengths.get(&schedule.statement).copied(),
            };
            kept.values.insert(value.name.clone(), held);
        }
        for table in &self.tables {
            if table.schedule.every == Every::OnChange {
                continue;
            }
            let statement = table.schedule.statement;
            let held = KeptStatement {
                input: previous_inputs.get(&statement).cloned(),
                held: table.rows.rows().await,
                previous: if table.schedule.every == Every::Input {
                    Some(table.rows.previous_rows().await)
                } else {
                    None
                },
                enabled: enabled.contains(&statement),
                start: starts.get(&statement).copied(),
                period: lengths.get(&statement).copied(),
            };
            kept.rows.insert(table.name.clone(), held);
        }
        for insert in &self.inserts {
            if matches!(insert.schedule.every, Every::OnChange | Every::Input) {
                continue;
            }
            let Some(stream) = self.streams.get(insert.target_stream) else {
                continue;
            };
            let statement = insert.schedule.statement;
            let held = KeptStatement {
                input: previous_inputs.get(&statement).cloned(),
                held: (),
                previous: None,
                enabled: enabled.contains(&statement),
                start: starts.get(&statement).copied(),
                period: lengths.get(&statement).copied(),
            };
            kept.inserts
                .insert((stream.spec.name.clone(), insert.writer_order), held);
        }
        {
            let held = self.held();
            for (idx, ch) in self.changes.iter().enumerate() {
                let Some(stream) = self.streams.get(ch.target_stream) else {
                    continue;
                };
                if let Some(val) = held.change_values.get(&idx) {
                    kept.changes.insert(stream.spec.name.clone(), val.clone());
                }
            }
        }
        kept
    }

    /// Restore compatible values and rows by name on a newly built graph.
    /// Timers keep their deadlines. Stream readers start at the new boundary
    /// so that no unread input or partial gesture crosses the edit.
    pub async fn set_scheduled(&self, kept: &Scheduled) {
        let _lane = self.serial.write().await;
        {
            let mut held = self.held();
            held.tick_id = held.tick_id.max(kept.tick_id);
        }
        if let (Some(log), Some(position)) = (&self.events, kept.event_seq) {
            log.resume_at(position);
            let mut held = self.held();
            // The host delivers `reload` as input before the first draw.
            // That delivery must not advance frame schedules.
            held.started = self.reads_events();
            held.log = position;
            held.open_popups.clone_from(&kept.open_popups);
        }
        for source in self.producers() {
            if let Some(seq) = kept.streams.get(&source.spec.name) {
                source.resume_at(*seq);
            }
        }
        for reader in self.readers() {
            reader.set_read(reader.log.position());
        }
        self.invalidate();
        if !kept.values.is_empty() || !kept.rows.is_empty() {
            self.held().first = None;
        }
        self.held().delivered = None;
        self.held().ticked = None;
        for value in &self.values {
            let (Some(schedule), Some(kept), Some(first)) =
                (value.schedule, kept.values.get(&value.name), &value.first)
            else {
                continue;
            };
            if kept.held.data_type() == first.data_type() {
                (self.held().values).insert(value.placeholder.clone(), kept.held.clone());
                if let (Every::Input, Some(id), Some(previous)) =
                    (schedule.every, &value.previous, &kept.previous)
                {
                    self.held().previous.insert(id.clone(), previous.clone());
                }
                self.keep_schedule(schedule, kept);
            }
        }
        for (index, table) in self.tables.iter().enumerate() {
            if table.schedule.every == Every::OnChange {
                continue;
            }
            let Some(kept) = kept.rows.get(&table.name) else {
                continue;
            };
            if !table.rows.fits(&kept.held) {
                continue;
            }
            if let Ok(true) = table.rows.set(&kept.held).await {
                self.store.provider_changed(&table.rows.now());
                self.held().moved.insert(index);
            }
            if let (Every::Input, Some(previous)) = (table.schedule.every, &kept.previous) {
                if table.rows.fits(previous) {
                    table.rows.set_previous(previous.clone()).await;
                    self.store.provider_changed(&table.rows.previous());
                    self.held().moved.insert(index);
                }
            }
            self.keep_schedule(table.schedule, kept);
        }
        for insert in &self.inserts {
            if matches!(insert.schedule.every, Every::OnChange | Every::Input) {
                continue;
            }
            let Some(stream) = self.streams.get(insert.target_stream) else {
                continue;
            };
            let Some(kept) = kept
                .inserts
                .get(&(stream.spec.name.clone(), insert.writer_order))
            else {
                continue;
            };
            self.keep_schedule(insert.schedule, kept);
        }
        for (idx, ch) in self.changes.iter().enumerate() {
            let Some(stream) = self.streams.get(ch.target_stream) else {
                continue;
            };
            let Some(val) = kept.changes.get(&stream.spec.name) else {
                continue;
            };
            if stream
                .log
                .input_schema()
                .fields()
                .first()
                .is_some_and(|field| val.data_type() == *field.data_type())
            {
                self.held().change_values.insert(idx, val.clone());
            }
        }
    }

    /// Gives the statement of `schedule` the place in its schedule that `kept` holds of it:
    /// a statement that was enabled stays so, with the start of its period and, for a period
    /// whose length a plan gives, the length of the period in progress.
    fn keep_schedule<T>(&self, schedule: Schedule, kept: &KeptStatement<T>) {
        if schedule.every == Every::Input {
            if let Some(identity) = kept.input.clone() {
                self.held().restored.insert(schedule.statement, identity);
            }
            return;
        }
        if !kept.enabled {
            return;
        }
        let statement = schedule.statement;
        let mut held = self.held();
        held.enabled.insert(statement);
        held.starts
            .extend(kept.start.map(|start| (statement, start)));
        if matches!(schedule.every, Every::Value(_)) {
            held.lengths
                .extend(kept.period.map(|length| (statement, length)));
        }
    }

    /// The inputs of the first state of a baked graph: empty selections, the first value of
    /// each variable, and the first value of each value, which the graph holds.
    fn first_inputs(&self) -> Result<Inputs> {
        let selections = self.states(&BTreeMap::new());
        if self.values.is_empty() && self.tables.is_empty() && self.writers.is_empty() {
            return Ok(Inputs {
                params: self.params.clone(),
                selections,
                ..Inputs::default()
            });
        }
        let mut params = self.named()?;
        for (placeholder, value) in self.previous_values(true)? {
            params.insert(placeholder, value.into());
        }
        for value in &self.values {
            let Some(first) = &value.first else {
                return internal_err!(
                    "the value of `{}` of a baked graph has no value",
                    value.name
                );
            };
            params.insert(value.placeholder.clone(), first.clone().into());
        }
        Ok(Inputs {
            params: ParamValues::Map(params),
            selections,
            ..Inputs::default()
        })
    }

    /// The graph of the charts' plans, or `None` when no chart has a plan, as in a baked graph
    /// whose charts read no selection and no variable.
    pub fn graph(&self) -> Option<&QueryGraph> {
        self.graph.as_ref()
    }

    /// The names of the document's selections.
    pub fn selections(&self) -> impl Iterator<Item = &str> {
        self.selections
            .iter()
            .map(|selection| selection.name.as_str())
    }

    /// The query graphs of charts, computed values, held tables, inserts, and change emitters.
    fn graphs(&self) -> impl Iterator<Item = &QueryGraph> {
        (self.graph.iter())
            .chain(self.tuples.values().map(|tuple| &tuple.graph))
            .chain(self.values.iter().filter_map(|value| value.graph.as_ref()))
            .chain(self.tables.iter().filter_map(|t| t.graph.as_ref()))
            .chain(self.inserts.iter().filter_map(|i| i.graph.as_ref()))
            .chain(self.changes.iter().filter_map(|c| c.graph.as_ref()))
    }

    /// The error of each node that stopped preparing its plan or reusing its physical plan, as
    /// [`QueryGraph::fallbacks`] gives them, of the graph of the charts' plans and of the graph of
    /// each plan of a value or of a table with a schedule.
    pub fn fallbacks(&self) -> Vec<String> {
        self.graphs().flat_map(QueryGraph::fallbacks).collect()
    }

    /// The names of the selections that the charts read, so a caller runs the graph when one of
    /// them changes.
    pub fn reads(&self) -> BTreeSet<String> {
        let placeholders: BTreeSet<&str> = (self.graphs())
            .flat_map(|graph| graph.inner.direct.nodes.iter())
            .flat_map(|node| node.reads.selections.keys())
            .map(|id| id.trim_start_matches('$'))
            .collect();
        (self.selections.iter())
            .filter(|selection| placeholders.contains(selection.placeholder.as_str()))
            .map(|selection| selection.name.clone())
            .chain(self.written_selections().map(str::to_owned))
            .collect()
    }

    /// The focus of the charts' plans for `focus`, by the placeholder of its selection, or
    /// `None` for a selection that the document does not have.
    fn plan_focus(&self, focus: &Focus) -> Option<preaggregate::Focus> {
        let selection = (self.selections.iter()).find(|s| s.name == focus.selection)?;
        Some(preaggregate::Focus {
            parameter: id(&selection.placeholder),
            owner: focus.owner.clone(),
            dimensions: focus.dimensions.clone(),
        })
    }

    /// The rows of each chart, in the order of the charts, with the clauses `clauses` of the
    /// selections, by their names, and the values `variables` of the variables that the
    /// document's widgets set, by their names. A selection that `clauses` does not name is
    /// empty, and a variable that `variables` does not name has its first value, as does one
    /// whose value is of another type than the variable's.
    ///
    /// `focus` is the selection that is about to move, by its name. The run then aggregates the
    /// rows that the charts filter by the selection into cells, which the store keeps, and each
    /// run with the focus answers from the cells, with the rows of a run without it, where only
    /// the rounding of floating-point aggregates can differ. The clauses of the focused owner
    /// take their cells from the grids of the focus, as [`Focus::with_cells`] gives them, so a
    /// host that got its clauses without their cells, as from a change message, passes them as
    /// they are. A focus of a selection that the document does not have, and a focus that the
    /// clauses of its owner do not fit, run the plans as they are, and so does a focus whose
    /// cells the store does not keep.
    ///
    /// The first run of a graph that had no tick is its first tick, which runs each of its
    /// statements of each frame and each with [`ChartSchedule::immediate`]. A run computes
    /// none of them otherwise: each has the value of its latest tick. The first run after a
    /// tick with the clauses and the values of the tick, when no source changed since, also
    /// takes the values without a schedule that the tick computed.
    pub async fn run(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        focus: Option<&Focus>,
    ) -> Result<Vec<Vec<RecordBatch>>> {
        if self.has_writers() {
            let result = self.run_candidate(clauses, focus).await?;
            if !self.accept(&result) {
                return plan_err!("chart run superseded by newer inputs");
            }
            return Ok(result.batches);
        }
        let _lane = self.draw_lane(clauses).await?;
        if self.graph.is_none() {
            return self.render(Inputs::default(), None).await;
        }
        let (inputs, _) = self.inputs(clauses).await?;
        self.render(inputs, focus).await
    }

    // A first draw may start the graph. Keep initialization together on
    // cancellation and transfer ownership back to the renderer afterwards.
    async fn draw_lane(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
    ) -> Result<tokio::sync::OwnedRwLockReadGuard<()>> {
        let lane = self.serial.clone().read_owned().await;
        if self.held().pending.is_some() {
            return plan_err!("input evaluation is unfinished. Retry the update before drawing");
        }
        if self.held().started || !self.needs_start() {
            return Ok(lane);
        }
        drop(lane);
        let write_lane = self.serial.clone().write_owned().await;
        if self.held().pending.is_some() {
            return plan_err!("input evaluation is unfinished. Retry the update before drawing");
        }
        if !self.held().started && self.needs_start() {
            let graph = self.clone();
            let clauses = clauses.clone();
            task::detached(async move {
                graph.start(&clauses, None).await?;
                Ok::<_, DataFusionError>(())
            })
            .await??;
        }
        drop(write_lane);
        Ok(self.serial.clone().read_owned().await)
    }

    async fn render(
        &self,
        mut inputs: Inputs,
        focus: Option<&Focus>,
    ) -> Result<Vec<Vec<RecordBatch>>> {
        let mut batches = match &self.graph {
            Some(graph) => {
                if let Some((focus, plan_focus)) =
                    focus.and_then(|focus| Some((focus, self.plan_focus(focus)?)))
                {
                    if let Some(state) = inputs
                        .selections
                        .get_mut(plan_focus.parameter.trim_start_matches('$'))
                    {
                        state.clauses = focus.with_cells(&state.clauses);
                    }
                    inputs.focus = Some(plan_focus);
                }
                let batches = graph.run(&inputs).await?.batches;
                if !self.has_writers() {
                    if let Some(inspection) = &self.inspection {
                        *inspection.last.lock().unwrap() = Some(inputs.params);
                    }
                }
                batches
            }
            None => Vec::new(),
        };
        let revision = self.held().edit_revision;
        (self.charts.iter().enumerate())
            .map(|(position, chart)| {
                let mut output = match (chart.plan, &chart.first) {
                    (Some(plan), _) => Ok(std::mem::take(&mut batches[plan])),
                    (None, Some(first)) => {
                        let columns: Vec<usize> = (0..chart.schema.fields().len()).collect();
                        first.project(&columns, chart.schema.clone())
                    }
                    (None, None) => internal_err!("the chart {position} has no plan and no rows"),
                }?;
                if revision != 0 {
                    for batch in &mut output {
                        batch.schema_metadata_mut().insert(
                            avenger_chart::events::EDIT_REVISION.into(),
                            revision.to_string(),
                        );
                    }
                }
                Ok(output)
            })
            .collect()
    }
}

impl ChartGraph {
    /// Registers deferred tooltip plans evaluated read-only by [`Self::run_tooltip`].
    pub fn with_tooltips(mut self, tooltips: Vec<ChartTooltip>) -> Result<Self> {
        let Source::Live {
            store,
            state,
            tooltips: live_plans,
            ..
        } = &mut self.source
        else {
            return internal_err!("tooltips can only be added to a live graph");
        };
        for tip in tooltips {
            if tip.chart >= self.charts.len() {
                return plan_err!("tooltip chart index {} out of range", tip.chart);
            }
            let (graph, plan) = compiled(store, state, tip.plan)?;
            let schema: SchemaRef = Arc::new(plan.schema().as_arrow().clone());
            self.tooltips.push(TooltipPlan {
                chart: tip.chart,
                slot: tip.slot,
                schema,
                params: tip.params,
                graph,
            });
            live_plans.push(plan);
        }
        Ok(self)
    }

    /// Whether this graph holds any deferred tooltip plans.
    pub fn has_tooltips(&self) -> bool {
        !self.tooltips.is_empty()
    }

    /// Evaluates a deferred tooltip plan read-only and cancellably without mutating chart
    /// outputs, writers, DAG steps, or undo history.
    pub async fn run_tooltip(
        &self,
        chart: usize,
        slot: u32,
        hit_params: ParamValues,
        clauses: &BTreeMap<String, Vec<Clause>>,
    ) -> Result<Vec<RecordBatch>> {
        let _lane = self.serial.read().await;
        let Some(tooltip) = self
            .tooltips
            .iter()
            .find(|t| t.chart == chart && t.slot == slot)
        else {
            return plan_err!("no tooltip plan for chart {chart} slot {slot}");
        };
        let mut done = Walked::default();
        let mut delivery = Delivery::default();
        let tick_id = self.held().tick_id;
        let mut inputs = self
            .walk(clauses, Pass::Hold, &mut done, &mut delivery, tick_id)
            .await?;
        let mut merged = match inputs.params {
            ParamValues::Map(map) => map,
            ParamValues::List(_) => HashMap::new(),
        };
        match hit_params {
            ParamValues::Map(extra) => {
                merged.extend(extra);
            }
            ParamValues::List(values) => {
                for (name, value) in tooltip.params.iter().zip(values) {
                    merged.insert(id(name), value);
                }
            }
        }
        inputs.params = ParamValues::Map(merged);
        inputs.focus = None;
        let mut run = tooltip.graph.run(&inputs).await?;
        Ok(run.batches.remove(0))
    }

    /// Speculative focus updates must never execute project code.
    pub fn has_javascript(&self) -> bool {
        self.any_plan(|p| avenger_sql_js_functions::contains_js(p).unwrap_or(true))
    }
    pub fn has_wasm(&self) -> bool {
        self.any_plan(|p| avenger_sql_wasm_functions::contains_wasm(p).unwrap_or(true))
    }
    pub fn has_guests(&self) -> bool {
        self.has_javascript() || self.has_wasm()
    }
    pub fn close_wasm(&self) {
        if let Some(owner) = &self.wasm_owner {
            owner.close()
        }
    }
    fn any_plan(&self, has: impl Fn(&LogicalPlan) -> bool) -> bool {
        match &self.source {
            Source::Live {
                plans,
                values,
                scheduled,
                inserts,
                changes,
                tooltips,
                ..
            } => plans
                .iter()
                .chain(values)
                .chain(scheduled)
                .chain(inserts)
                .chain(changes)
                .chain(tooltips)
                .any(has),
            Source::Baked {
                plans,
                values,
                scheduled,
                inserts,
                changes,
                tooltips,
                ..
            } => plans
                .iter()
                .chain(values.iter().flatten())
                .chain(scheduled.iter().flatten())
                .chain(inserts.iter().flatten())
                .chain(changes.iter().flatten())
                .chain(tooltips)
                .any(has),
        }
    }
}

struct StagedWrite {
    payload: RecordBatch,
    origins: FixedSizeBinaryArray,
    writer_order: usize,
}

fn extract_insert_batch(
    batches: &[RecordBatch],
    target_schema: &SchemaRef,
    has_origin_col: bool,
    stmt_prov: Provenance,
) -> Result<Option<(RecordBatch, FixedSizeBinaryArray)>> {
    let non_empty: Vec<&RecordBatch> = batches.iter().filter(|b| b.num_rows() > 0).collect();
    if non_empty.is_empty() {
        return Ok(None);
    }
    let one = if non_empty.len() == 1 {
        non_empty[0].clone()
    } else {
        concat_batches(&non_empty[0].schema(), non_empty)?
    };
    if has_origin_col {
        let n_payload = target_schema.fields().len();
        if one.num_columns() != n_payload + 1 {
            return internal_err!(
                "INSERT INTO origin-propagating plan returned {} columns, expected {}",
                one.num_columns(),
                n_payload + 1
            );
        }
        let raw_origins = one
            .column(n_payload)
            .as_fixed_size_binary_opt()
            .ok_or_else(|| {
                exec_datafusion_err!(
                    "INSERT INTO trailing provenance column must be FixedSizeBinary(16)"
                )
            })?;
        let origins = if raw_origins.null_count() == 0 {
            raw_origins.clone()
        } else {
            let fallback = stmt_prov.encode();
            origin_array_from_bytes((0..raw_origins.len()).map(|i| {
                if raw_origins.is_null(i) {
                    fallback
                } else {
                    raw_origins.value(i).try_into().expect("16-byte provenance")
                }
            }))
        };
        let payload =
            RecordBatch::try_new(target_schema.clone(), one.columns()[..n_payload].to_vec())?;
        Ok(Some((payload, origins)))
    } else {
        let payload = RecordBatch::try_new(target_schema.clone(), one.columns().to_vec())?;
        let origins = constant_origin_array(stmt_prov, payload.num_rows());
        Ok(Some((payload, origins)))
    }
}

fn flush_staged(
    target: &Arc<Producer>,
    mut staged: Vec<StagedWrite>,
    delivery: &mut Delivery,
) -> Result<bool> {
    staged.retain(|w| w.payload.num_rows() > 0);
    if staged.is_empty() {
        return Ok(false);
    }
    let total_rows: usize = staged.iter().map(|w| w.payload.num_rows()).sum();
    let mut entries: Vec<(usize, usize, usize)> = Vec::with_capacity(total_rows);
    for (s_idx, w) in staged.iter().enumerate() {
        for r in 0..w.payload.num_rows() {
            entries.push((s_idx, r, w.writer_order));
        }
    }
    entries.sort_by(|&(s1, r1, w1), &(s2, r2, w2)| {
        staged[s1]
            .origins
            .value(r1)
            .cmp(staged[s2].origins.value(r2))
            .then_with(|| w1.cmp(&w2))
            .then_with(|| r1.cmp(&r2))
    });
    if staged.len() == 1 && entries.iter().enumerate().all(|(pos, &(_, r, _))| pos == r) {
        let single = staged.pop().unwrap();
        return delivery.append_writable(target, single.payload, single.origins);
    }
    let indices: Vec<(usize, usize)> = entries.iter().map(|&(s, r, _)| (s, r)).collect();
    let schema = target.log.input_schema();
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(schema.fields().len());
    for c in 0..schema.fields().len() {
        let arrays: Vec<&dyn Array> = staged
            .iter()
            .map(|w| w.payload.column(c).as_ref())
            .collect();
        columns.push(interleave(&arrays, &indices)?);
    }
    let payload = RecordBatch::try_new(schema, columns)?;
    let origins = origin_array_from_bytes(entries.iter().map(|&(s, r, _)| {
        let bytes: [u8; 16] = staged[s]
            .origins
            .value(r)
            .try_into()
            .expect("16-byte provenance");
        bytes
    }));
    delivery.append_writable(target, payload, origins)
}

type PopupKey = (Option<Vec<u8>>, Option<String>);

/// Drops events carrying a `popup_session` token that is not currently open,
/// tracking active sessions per `(panel, mark_id)` trigger so separate triggers
/// (such as a form popup and a select popup transitioning asynchronously) do not collide.
fn filter_popup_sessions(
    frame: &RecordBatch,
    open_popups: &BTreeMap<PopupKey, String>,
) -> Result<Option<(RecordBatch, Option<BTreeMap<PopupKey, String>>)>> {
    use avenger_chart::events::{MARK_ID, PANEL, POPUP_SESSION, TYPE};
    let schema = frame.schema();
    let Ok(session_idx) = schema.index_of(POPUP_SESSION) else {
        return Ok(Some((frame.clone(), None)));
    };
    let sessions = frame.column(session_idx).as_string::<i32>();
    if sessions.null_count() == frame.num_rows() {
        return Ok(Some((frame.clone(), None)));
    }
    let tys = frame.column(schema.index_of(TYPE)?).as_string::<i32>();
    let marks = frame.column(schema.index_of(MARK_ID)?).as_string::<i32>();
    let panels = frame.column(schema.index_of(PANEL)?).as_binary::<i32>();
    let mut next_open = open_popups.clone();
    let mut keep = Vec::with_capacity(frame.num_rows());
    let mut kept = 0usize;
    let mut changed = false;
    for row in 0..frame.num_rows() {
        let valid = if sessions.is_null(row) {
            true
        } else {
            let session = sessions.value(row);
            let ty = if tys.is_null(row) { "" } else { tys.value(row) };
            match ty {
                types::POPUP_OPEN => {
                    let key = (
                        (!panels.is_null(row)).then(|| panels.value(row).to_vec()),
                        (!marks.is_null(row)).then(|| marks.value(row).to_owned()),
                    );
                    next_open.insert(key, session.to_owned());
                    changed = true;
                    true
                }
                types::POPUP_CLOSE => {
                    let key = (
                        (!panels.is_null(row)).then(|| panels.value(row).to_vec()),
                        (!marks.is_null(row)).then(|| marks.value(row).to_owned()),
                    );
                    if next_open.get(&key).map(String::as_str) == Some(session) {
                        next_open.remove(&key);
                        changed = true;
                        true
                    } else {
                        false
                    }
                }
                _ => next_open.values().any(|active| active == session),
            }
        };
        if valid {
            kept += 1;
        }
        keep.push(valid);
    }
    if kept == 0 {
        return Ok(None);
    }
    let filtered = if kept == frame.num_rows() {
        frame.clone()
    } else {
        filter_record_batch(frame, &BooleanArray::from(keep))?
    };
    Ok(Some((filtered, changed.then_some(next_open))))
}

#[cfg(test)]
mod popup_session_tests {
    use super::*;

    fn event(ty: &str, mark_id: &str, session: Option<&str>) -> Event {
        Event {
            ty: ty.into(),
            mark_id: Some(mark_id.into()),
            popup_session: session.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn separate_select_and_form_popups_stay_active_independently() {
        let open = BTreeMap::new();
        let batch = frame(&[
            event(types::POPUP_OPEN, "editor.menu", Some("B")),
            event(types::POPUP_OPEN, "editor.sort.trigger", Some("C")),
            event(types::INPUT, "editor.field.editor", Some("B")),
            event(types::ACTIVATE, "editor.sort.choices", Some("C")),
            event(types::ACTIVATE, "editor.apply.btn", Some("A")),
            event(types::POPUP_CLOSE, "editor.menu", Some("A")),
            event(types::POPUP_CLOSE, "editor.sort.trigger", Some("C")),
            event(types::ACTIVATE, "editor.sort.choices", Some("C")),
            event(types::ACTIVATE, "editor.apply.btn", Some("B")),
        ]);
        let (filtered, next) = filter_popup_sessions(&batch, &open).unwrap().unwrap();
        let tys = filtered
            .column(filtered.schema().index_of("type").unwrap())
            .as_string::<i32>();
        let sessions = filtered
            .column(filtered.schema().index_of("popup_session").unwrap())
            .as_string::<i32>();
        let kept: Vec<(&str, &str)> = (0..filtered.num_rows())
            .map(|i| (tys.value(i), sessions.value(i)))
            .collect();
        assert_eq!(
            kept,
            vec![
                (types::POPUP_OPEN, "B"),
                (types::POPUP_OPEN, "C"),
                (types::INPUT, "B"),
                (types::ACTIVATE, "C"),
                (types::POPUP_CLOSE, "C"),
                (types::ACTIVATE, "B"),
            ]
        );
        let next = next.unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next.values().next().map(String::as_str), Some("B"));

        let close_b = frame(&[
            event(types::POPUP_CLOSE, "editor.menu", Some("B")),
            event(types::ACTIVATE, "editor.apply.btn", Some("B")),
        ]);
        let (filtered, next) = filter_popup_sessions(&close_b, &next).unwrap().unwrap();
        assert_eq!(filtered.num_rows(), 1);
        assert!(next.unwrap().is_empty());
    }

    #[test]
    fn unopened_and_non_popup_batches_preserve_state() {
        let open = BTreeMap::new();
        let stale = frame(&[
            event(types::ACTIVATE, "editor.apply.btn", Some("A")),
            event(types::POPUP_CLOSE, "editor.menu", Some("A")),
        ]);
        assert!(filter_popup_sessions(&stale, &open).unwrap().is_none());

        let plain = frame(&[event(types::CLICK, "plot", None)]);
        let (filtered, next) = filter_popup_sessions(&plain, &open).unwrap().unwrap();
        assert_eq!(filtered.num_rows(), 1);
        assert!(next.is_none());
    }

    #[test]
    fn same_trigger_reopen_replaces_unclosed_session_and_distinct_panels_are_isolated() {
        let open = BTreeMap::new();
        let reopen = frame(&[
            event(types::POPUP_OPEN, "menu", Some("A")),
            event(types::POPUP_OPEN, "menu", Some("B")),
            event(types::ACTIVATE, "apply.btn", Some("A")),
            event(types::ACTIVATE, "apply.btn", Some("B")),
        ]);
        let (filtered, next) = filter_popup_sessions(&reopen, &open).unwrap().unwrap();
        let sessions = filtered
            .column(filtered.schema().index_of("popup_session").unwrap())
            .as_string::<i32>();
        let kept: Vec<&str> = (0..filtered.num_rows())
            .map(|i| sessions.value(i))
            .collect();
        assert_eq!(kept, vec!["A", "B", "B"]);
        let next = next.unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next.values().next().map(String::as_str), Some("B"));

        let panel_event = |ty: &str, panel: &[u8], session: &str| Event {
            ty: ty.into(),
            mark_id: Some("menu".into()),
            panel: Some(panel.to_vec()),
            popup_session: Some(session.into()),
            ..Default::default()
        };
        let panels = frame(&[
            panel_event(types::POPUP_OPEN, &[1], "P1"),
            panel_event(types::POPUP_OPEN, &[2], "P2"),
            panel_event(types::POPUP_CLOSE, &[1], "P1"),
            panel_event(types::ACTIVATE, &[1], "P1"),
            panel_event(types::ACTIVATE, &[2], "P2"),
        ]);
        let (filtered, next) = filter_popup_sessions(&panels, &BTreeMap::new())
            .unwrap()
            .unwrap();
        let sessions = filtered
            .column(filtered.schema().index_of("popup_session").unwrap())
            .as_string::<i32>();
        let kept: Vec<&str> = (0..filtered.num_rows())
            .map(|i| sessions.value(i))
            .collect();
        assert_eq!(kept, vec!["P1", "P2", "P1", "P2"]);
        let next = next.unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next.values().next().map(String::as_str), Some("P2"));
    }
}
