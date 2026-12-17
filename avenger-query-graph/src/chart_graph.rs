//! The charts of one document as one graph: [`ChartGraph`] runs the plans of the charts for the
//! clauses of the document's selections and the values of the variables that its widgets set,
//! and returns the rows of each chart.
//!
//! [`ChartGraph::new`] compiles the plans over their sources, and its graph is live.
//! [`ChartGraph::with_variables`] names the variables that the document's widgets set, each a
//! [`ChartVariable`], and the values that the document computes from them, each a
//! [`ChartValue`], which a run computes in their order before the charts.
//! A value with a [`ChartSchedule`] is that of a statement on a schedule: the graph holds it
//! between the ticks of its period, a run computes it at no other time, and [`ChartGraph::tick`]
//! runs the statements whose periods ended at the time of the tick, which a host gives.
//! [`ChartGraph::next_tick`] tells a host when the graph next wants a tick.
//! [`ChartGraph::with_tables`] adds the document's tables in statement order.
//! Each [`ChartTable`] supplies its readers with one result. [`Period::OnChange`]
//! refreshes it on an input change. A timed table follows its schedule.
//! A live graph can take the log of the events of its document: each plan that scans the log's
//! table runs as the fronts of avenger-streaming and the rest of the plan over their tables, and
//! [`ChartGraph::push`] gives the graph the events of a frame.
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

use avenger_chart::events::{frame, types, Event};
use avenger_chart_datafusion::{
    codec::{Hosts, PlanCodec},
    functions::variable_value,
};
use avenger_common::time::{SystemTime, UNIX_EPOCH};
use avenger_selection::{Clause, Resolution, SelectionState};
pub use avenger_selection::{Focus, FocusDimension};
use avenger_selection_datafusion::preaggregate;
use avenger_streaming::{reads_events, EventLog, Fallbacks, Fronts, Mode, Param, Reason};
use datafusion::{
    arrow::{
        array::{AsArray, RecordBatch},
        compute::{cast, SortOptions},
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
    execution::{context::SessionContext, SessionState, TaskContext},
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
        self, ChartFile, ChartGraphFile, OrderFile, ResultFile, ScheduleFile, ScheduledTableFile,
        SelectionFile, TableFile, ValueFile, VariableFile,
    },
    run::{node_key, projected, resolve, versions, Inputs},
    store::{ResultStore, StoreConfig},
    task,
};

mod blocked;
mod streams;
mod writers;
pub use writers::{ChartRun, ChartWriter, FirstDraw, WriterSnapshot};
use writers::{History, Writer};

/// The version of a graph's file, which a reader checks before it reads the rest.
pub const FILE_VERSION: u32 = 0;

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
                (1, 1) => ScalarValue::try_from_array(batch.column(0), 0),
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
        Some(batch) => ScalarValue::try_from_array(batch.column(0), 0),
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

/// A variable of a document that a widget sets: its name, the placeholder of its value without
/// `$`, and its first value, which gives its type. A run takes the value of the variable by its
/// name, as it takes the clauses of a selection.
#[derive(Clone, Debug)]
pub struct ChartVariable {
    pub name: String,
    pub placeholder: String,
    pub value: ScalarValue,
}

/// A value that a document computes from its variables, as the `SET` of a script variable or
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
    pub values: usize,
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
    pub warnings: Vec<String>,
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
    /// The table of the graph's events, which a plan that reads them scans.
    events: Option<Arc<dyn TableProvider>>,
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
        let codec = match &self.events {
            Some(events) => codec.with_events(events.clone()),
            None => codec,
        };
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
    values: usize,
    new_events: Option<NewEvents>,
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
    moved: BTreeSet<usize>,
    ticked: Option<Ticked>,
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
    variables: BTreeMap<String, ScalarValue>,
    changes: u64,
    inputs: Inputs,
}

impl Ticked {
    fn matches(
        &self,
        changes: u64,
        clauses: &BTreeMap<String, Vec<Clause>>,
        variables: &BTreeMap<String, ScalarValue>,
    ) -> bool {
        self.changes == changes
            && self.variables == *variables
            && self.clauses == fingerprints(clauses)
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

/// The graph of the plan `plan` of `owner`, which `store` compiles in `state`, and the plan
/// with its subqueries as joins. A plan that reads the events of `events` runs as its fronts
/// and the rest of the plan over their tables, which the graph is then of.
fn compiled(
    events: &mut Option<Events>,
    store: &ResultStore,
    state: &SessionState,
    states: &BTreeSet<String>,
    owner: Owner,
    plan: LogicalPlan,
) -> Result<(QueryGraph, LogicalPlan)> {
    let (plan, rest) = split(events, state, states, owner, plan)?;
    Ok((store.compile(state, vec![rest])?, plan))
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
    },
}

/// The plan that a set of fronts is of: the plan of the chart at a position, of the value at
/// a position, or of the table with a schedule at a position.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Chart(usize),
    Value(usize),
    Table(usize),
}

/// The plans whose fronts a step of a run gives their parameters: those of the charts, the
/// plan of the value at a position, or the plan of the table with a schedule at a position.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Of {
    Charts,
    Value(usize),
    Table(usize),
}

impl Of {
    fn holds(&self, owner: Owner) -> bool {
        match (self, owner) {
            (Of::Charts, Owner::Chart(_)) => true,
            (Of::Value(of), Owner::Value(value)) => *of == value,
            (Of::Table(of), Owner::Table(table)) => *of == table,
            _ => false,
        }
    }
}

/// A plan of a graph that reads the events and doesn't split: its chart, its value, or its table,
/// and the reasons, as avenger-streaming's `split` gives them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchPlan {
    pub owner: String,
    pub reasons: Vec<Reason>,
}

/// The owner, then each reason, as `the chart 0: a join over events`.
impl std::fmt::Display for BatchPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reasons: Vec<String> = self.reasons.iter().map(Reason::to_string).collect();
        write!(f, "{}: {}", self.owner, reasons.join(", and "))
    }
}

/// What a graph knows, without a wait, of a plan that reads the events: how the plan runs, and
/// the parameters that its fronts read, without `$`.
#[derive(Clone)]
struct EventPlan {
    owner: Owner,
    mode: Mode,
    reads: BTreeSet<String>,
}

/// The events of a live graph: the log of its document, and the fronts of each plan that scans
/// the log's table, whose rest the graph runs over the tables of the fronts.
///
/// A step changes the log and the fronts: a push of a frame, and the values of the parameters
/// of a run. A step holds the lock of the fronts from its start to its end, so two steps do not
/// interleave, and it runs as a task of its own, which goes to its end when its caller is
/// dropped. A step gives a table its new rows before it gives the table's source a new version
/// in the store: a run between the two keeps the new rows under the old version, which no later
/// run reads. A run that planned its scan before the step reads the old rows, and the store
/// refuses its result.
#[derive(Clone)]
struct Events {
    log: EventLog,
    store: ResultStore,
    fronts: Arc<futures::lock::Mutex<Vec<(Owner, Fronts)>>>,
    fallbacks: Arc<Vec<Fallbacks>>,
    plans: Arc<Vec<EventPlan>>,
}

impl Events {
    fn new(log: EventLog, store: ResultStore) -> Self {
        Self {
            log,
            store,
            fronts: Arc::default(),
            fallbacks: Arc::default(),
            plans: Arc::default(),
        }
    }

    /// The rest of `plan`, the plan of `owner`, over the tables of its fronts, when the plan
    /// scans the log's table: the fronts run in `state`, and a front that reads a placeholder
    /// of `states`, the states of the selections, makes the plan its own rest.
    fn rest(
        &mut self,
        owner: Owner,
        plan: &LogicalPlan,
        state: &SessionState,
        states: &BTreeSet<String>,
    ) -> Result<Option<LogicalPlan>> {
        if !reads_events(plan, &self.log.table()) {
            return Ok(None);
        }
        let ctx = SessionContext::new_with_state(state.clone());
        // A baked plan holds its constants as literals, so each placeholder is a value that a
        // run binds or the state of a selection.
        let param = |name: &str| match states.contains(name) {
            true => Param::State,
            false => Param::Value,
        };
        let fronts = Fronts::new(&ctx, self.log.clone(), plan, &param)?;
        let rest = fronts.rest().clone();
        Arc::make_mut(&mut self.fallbacks).push(fronts.fallback_reader());
        Arc::make_mut(&mut self.plans).push(EventPlan {
            owner,
            mode: fronts.mode(),
            reads: fronts.reads(),
        });
        match self.fronts.try_lock() {
            Some(mut held) => held.push((owner, fronts)),
            None => return plan_err!("a graph takes no plan during a step of its events"),
        }
        Ok(Some(rest))
    }

    /// Gives each table at `tables` of `fronts` a new version in the store.
    fn changed(&self, fronts: &Fronts, tables: &[usize]) {
        for table in tables {
            self.store.provider_changed(&fronts.tables()[*table]);
        }
    }

    /// The step of a push: appends the events of `frames` to the log, in their order, and
    /// applies them to the fronts once, in the order of the plans. Returns whether a table
    /// that a rest reads changed. A front that fails on an event counts as a change, and the
    /// run after it has the error, as the batch plan of its query has over the log.
    ///
    /// A frame that the log refuses ends the step with its error: the frames before it stay
    /// in the log and apply to the fronts, and the frames after it do not join the log.
    async fn push(
        self,
        frames: Vec<RecordBatch>,
        history: bool,
        producers: Vec<Arc<avenger_streaming::producer::Producer>>,
    ) -> Result<bool> {
        let mut accepted = vec![];
        let mut fronts = self.fronts.lock().await;
        let mut appended = false;
        let mut refused = None;
        for frame in frames.into_iter().filter(|frame| frame.num_rows() > 0) {
            match self.log.append_numbered(frame, history).await {
                Ok((_, rows)) => {
                    appended = true;
                    if !producers.is_empty() {
                        accepted.push(rows)
                    }
                }
                Err(error) => {
                    refused = Some(error);
                    break;
                }
            }
        }
        if appended && history {
            // A graph of the store that scans the log itself, as the collect of one query
            // does, reads the new rows.
            self.store.provider_changed(&self.log.table());
        }
        let mut changed = avenger_streaming::producer::deliver(&producers, &accepted).await?;
        for (_, fronts) in fronts.iter_mut().filter(|_| appended) {
            match fronts.apply().await {
                Ok(tables) => {
                    self.changed(fronts, &tables);
                    changed |= !tables.is_empty();
                }
                Err(_) => changed = true,
            }
        }
        match refused {
            Some(error) => Err(error),
            None => Ok(changed),
        }
    }

    /// The step of the parameters of a run: gives the fronts of the plans `of` the values
    /// `params` of their parameters, and applies the log's events to them. A front that reads a
    /// parameter whose value changed builds again from the log.
    async fn bind(self, of: Of, params: HashMap<String, ScalarValue>) -> Result<()> {
        let mut fronts = self.fronts.lock().await;
        for (owner, fronts) in fronts.iter_mut() {
            if of.holds(*owner) {
                let tables = fronts.set_params(&params).await?;
                count_work!(replay, if !tables.is_empty());
                self.changed(fronts, &tables);
            }
        }
        Ok(())
    }
}

/// The values of `params` by the names of their placeholders without `$`: the names of a map,
/// and the positions of a list, from 1.
fn scalars(params: &ParamValues) -> HashMap<String, ScalarValue> {
    match params {
        ParamValues::Map(map) => (map.iter())
            .map(|(name, value)| (name.clone(), value.value.clone()))
            .collect(),
        ParamValues::List(list) => (list.iter().enumerate())
            .map(|(position, value)| ((position + 1).to_string(), value.value.clone()))
            .collect(),
    }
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
    serial: Arc<tokio::sync::Mutex<()>>,
    graph: Option<QueryGraph>,
    charts: Vec<Chart>,
    selections: Vec<ChartSelection>,
    variables: Vec<ChartVariable>,
    values: Vec<Value>,
    /// The temporary tables with a schedule, in the order of their statements.
    tables: Vec<Table>,
    params: ParamValues,
    source: Source,
    /// The store of the graphs of the plans.
    store: ResultStore,
    /// The events of a graph that took a log.
    events: Option<Events>,
    /// The values of the statements on a schedule, which the clones share.
    held: Arc<Mutex<Held>>,
    /// Only hosts that inspect live variables keep the bindings of the last successful run.
    inspection: Option<Arc<Inspection>>,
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

/// Point history scans at the private session used for a one-shot output.
pub fn rebind_events(plan: LogicalPlan, from: &EventLog, to: &EventLog) -> Result<LogicalPlan> {
    scans_replaced(plan, &[(from.table(), to.table())])
}

/// The names of the placeholders of the states of `selections`, without `$`.
fn states(selections: &[ChartSelection]) -> BTreeSet<String> {
    (selections.iter())
        .map(|selection| selection.placeholder.clone())
        .collect()
}

/// The plan `plan` of `owner` with its subqueries as joins, and the plan that the graph compiles
/// in its place: when the plan reads the events of `events`, the rest of the plan over the
/// tables of its fronts, which run in `state`, and otherwise the plan. The fronts take the plan
/// as its query wrote it, before its subqueries are joins.
fn split(
    events: &mut Option<Events>,
    state: &SessionState,
    states: &BTreeSet<String>,
    owner: Owner,
    plan: LogicalPlan,
) -> Result<(LogicalPlan, LogicalPlan)> {
    let rest = match events {
        Some(events) => events.rest(owner, &plan, state, states)?,
        None => None,
    };
    let plan = subqueries_as_joins(plan)?;
    let rest = match rest {
        Some(rest) => subqueries_as_joins(rest)?,
        None => plan.clone(),
    };
    Ok((plan, rest))
}

impl ChartGraph {
    /// The live graph of `plans`, the unoptimized plans of one document's charts, whose
    /// parameters and selection states are placeholders, with the values `params` of the
    /// parameters and the document's selections `selections`. It compiles the plans on `store`
    /// with `state`'s settings, as [`ResultStore::compile`] does, and runs nothing. Its plans
    /// plan in the session that bakes the graph, so the graph bakes: they hold the aggregates of
    /// their charts, or the declarations that the session's hosts write.
    ///
    /// `events` is the log of the document's events, whose table the plans that read the events
    /// scan. Each such plan, of a chart or of a value, runs as its fronts, which keep what the
    /// events so far give, and as the rest of the plan over the tables of the fronts, which the
    /// graph compiles in place of the plan. So a run after [`ChartGraph::push`] computes the
    /// rest, and reads no event again. A plan that doesn't split, which
    /// [`ChartGraph::batch_plans`] reports, is its own rest over the log's table. The fronts
    /// read the parameters, the variables, and the values of a run, and a front that reads the
    /// state of a selection makes its plan its own rest.
    pub fn new(
        store: &ResultStore,
        state: &SessionState,
        plans: Vec<LogicalPlan>,
        params: ParamValues,
        selections: Vec<ChartSelection>,
        events: Option<&EventLog>,
    ) -> Result<Self> {
        let mut registered = state.clone();
        let wasm_owner = avenger_sql_wasm_functions::register(&mut registered);
        let state = &registered;
        let mut events = events.map(|log| Events::new(log.clone(), store.clone()));
        let states = states(&selections);
        let mut rests = Vec::with_capacity(plans.len());
        let mut joined = Vec::with_capacity(plans.len());
        for (position, plan) in plans.into_iter().enumerate() {
            let owner = Owner::Chart(position);
            let (plan, rest) = split(&mut events, state, &states, owner, plan)?;
            rests.push(rest);
            joined.push(plan);
        }
        let charts = (rests.iter().enumerate())
            .map(|(position, plan)| Chart {
                schema: Arc::new(plan.schema().as_arrow().clone()),
                first: None,
                plan: Some(position),
            })
            .collect();
        let graph = match rests.is_empty() {
            true => None,
            false => Some(store.compile(state, rests)?),
        };
        Ok(Self {
            wasm_owner,
            graph,
            charts,
            selections,
            variables: Vec::new(),
            values: Vec::new(),
            tables: Vec::new(),
            params,
            source: Source::Live {
                store: store.clone(),
                state: state.clone(),
                plans: joined,
                values: Vec::new(),
                scheduled: Vec::new(),
            },
            store: store.clone(),
            events,
            held: Arc::default(),
            writers: Vec::new(),
            serial: Arc::default(),
            inspection: None,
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
    pub fn with_variables(
        mut self,
        variables: Vec<ChartVariable>,
        values: Vec<ChartValue>,
    ) -> Result<Self> {
        self.name_params()?;
        let Source::Live {
            store,
            state,
            values: plans,
            ..
        } = &mut self.source
        else {
            return plan_err!("a baked graph holds its variables, and takes no others");
        };
        let states = states(&self.selections);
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
            if reads.is_some() && self.events.is_none() {
                return plan_err!(
                    "the value of `{}` reads the events since its last tick, and the graph has no log of events",
                    value.name
                );
            }
            let owner = Owner::Value(self.values.len());
            let (graph, plan) =
                compiled(&mut self.events, store, state, &states, owner, value.plan)?;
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
            let owner = Owner::Value(self.values.len());
            let (graph, plan) = compiled(&mut self.events, store, state, &states, owner, plan)?;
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
        self.variables = variables;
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

    /// Add the tables in statement order after [`Self::with_variables`].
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
        let states = states(&self.selections);
        // The values that a caller gave the graph, before which the tables stand.
        let given = (self.values.iter())
            .filter(|value| value.auxiliary.is_none())
            .count();
        for table in tables {
            let after = self.tables.last().map_or(0, |before| before.values);
            if table.values > given || table.values < after {
                return plan_err!(
                    "the table `{}` stands after {} values, which the graph does not hold in the order of its tables",
                    table.name,
                    table.values
                );
            }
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
            if table.new_events.is_some() && self.events.is_none() {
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
            let owner = Owner::Table(self.tables.len());
            let (graph, plan) =
                compiled(&mut self.events, store, state, &states, owner, table.plan)?;
            // The plan of an option stands after the values: its position among them.
            let mut option = |option: &'static str, plan: LogicalPlan| -> Result<usize> {
                let position = self.values.len();
                let owner = Owner::Value(position);
                let (graph, plan) = compiled(&mut self.events, store, state, &states, owner, plan)?;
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
                },
                values: table.values,
                new_events: table.new_events,
            });
            plans.push(plan);
        }
        Ok(self)
    }

    /// The events since the last tick of each statement on a schedule that reads them, once
    /// each.
    fn new_events(&self) -> Vec<&NewEvents> {
        let values = self
            .values
            .iter()
            .filter_map(|value| value.new_events.as_ref());
        let tables = self
            .tables
            .iter()
            .filter_map(|table| table.new_events.as_ref());
        let mut found: Vec<&NewEvents> = Vec::new();
        for events in values.chain(tables) {
            if !found.iter().any(|known| known.same(events)) {
                found.push(events);
            }
        }
        found
    }

    fn producers(&self) -> Vec<Arc<avenger_streaming::producer::Producer>> {
        let mut order = vec![];
        for reader in self.new_events() {
            if let Some(source) = &reader.source {
                source.register(&mut order)
            }
        }
        order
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

    /// Whether a plan of a chart, of a value, or of a table with a schedule reads the events of
    /// the graph's log, or the events since the last tick of its statement, so a host captures
    /// the events of its charts and pushes them.
    pub fn reads_events(&self) -> bool {
        (self.events.as_ref()).is_some_and(|events| !events.plans.is_empty())
            || !self.new_events().is_empty()
    }

    /// Each plan that reads the events and doesn't split, with its chart or its value and the
    /// reasons: such a plan runs over every event of the log after each frame, where the fronts
    /// of a plan that splits read the events of the frame.
    pub fn batch_plans(&self) -> Vec<BatchPlan> {
        let plans = self.events.iter().flat_map(|events| events.plans.iter());
        plans
            .filter_map(|plan| {
                let Mode::Batch(reasons) = &plan.mode else {
                    return None;
                };
                let owner = match plan.owner {
                    Owner::Chart(position) => format!("the chart {position}"),
                    Owner::Value(position) => self.values[position].label(),
                    Owner::Table(position) => {
                        format!("the table `{}`", self.tables[position].name)
                    }
                };
                Some(BatchPlan {
                    owner,
                    reasons: reasons.clone(),
                })
            })
            .collect()
    }

    /// Appends the events of `frame`, with the columns of the log's events, to the log of the
    /// graph, and applies them to the fronts of the plans that read the events. Returns whether
    /// a table that the plans read changed, so the rows of a chart can differ, and the host
    /// runs the graph again.
    ///
    /// A push is a step of its own: it goes to its end when its caller drops it, no run stops
    /// it, and two pushes apply their frames one after the other. A run that computes during a
    /// push returns the rows of the events before the frame or after it, and the store keeps no
    /// result that read the tables before the push.
    pub async fn push(&self, frame: RecordBatch) -> Result<bool> {
        self.push_frames(vec![frame]).await
    }

    /// Appends the events of `frames`, in their order, as one push: the fronts of the plans
    /// apply the events of every frame once, where a push for each frame applies each on its
    /// own, with the same rows after the last. A host that holds several frames, as a host
    /// that runs one pass in each frame of its screen does, gives them together.
    ///
    /// A frame without the columns of the log's events ends the push with an error: the
    /// frames before it stay in the log, and the frames after it do not join it.
    pub async fn push_frames(&self, frames: Vec<RecordBatch>) -> Result<bool> {
        let lane = self.serial.clone().lock_owned().await;
        let graph = self.clone();
        task::detached(async move {
            let _lane = lane;
            graph.append(frames).await
        })
        .await?
    }

    async fn append(&self, frames: Vec<RecordBatch>) -> Result<bool> {
        let Some(events) = &self.events else {
            return plan_err!("a graph without a log of events takes no frame");
        };
        let history = !events.plans.is_empty() || events.log.inspects_history();
        let changed = events
            .clone()
            .push(frames, history, self.producers())
            .await?;
        if changed && self.producers().iter().any(|source| source.blocked()) {
            self.block_dependents()
        }
        if self.has_writers() {
            self.invalidate();
        }
        Ok(changed)
    }

    /// Gives the fronts of the plans `of` the values `params` of a run, before the run computes
    /// the rests of those plans.
    async fn bind(&self, of: Of, params: &ParamValues) -> Result<()> {
        let Some(events) = &self.events else {
            return Ok(());
        };
        if !events.plans.iter().any(|plan| of.holds(plan.owner)) {
            return Ok(());
        }
        task::detached(events.clone().bind(of, scalars(params))).await?
    }

    /// Whether the graph is baked, so its plans read no source and it encodes.
    pub fn is_baked(&self) -> bool {
        matches!(self.source, Source::Baked { .. })
    }

    /// The ids of the placeholders that a run binds: those of the variables, of the values,
    /// and of the values that the variables with a schedule held when the latest tick began.
    fn bound(&self) -> BTreeSet<String> {
        (self.variables.iter().map(|variable| &variable.placeholder))
            .chain(self.values.iter().map(|value| &value.placeholder))
            .chain(
                self.values
                    .iter()
                    .filter_map(|value| value.previous.as_ref()),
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
        if !self.reads_events() && self.tables.is_empty() && !self.immediate_writes() {
            return self.bake_live(session, None).await;
        }
        let image = self.fresh()?;
        let log = image.events.as_ref().map(|e| e.log.clone());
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
        } = &self.source
        else {
            return plan_err!("a fresh live graph requires live plans");
        };
        let read = self.new_events();
        let events =
            (self.events.as_ref()).filter(|events| !events.plans.is_empty() || !read.is_empty());
        // This graph over a new log and new tables of what a graph holds between its ticks,
        // whose bake reads no event and no row.
        let mut swaps: Vec<Swap> = Vec::new();
        let log = match events {
            Some(events) => {
                let log = EventLog::new(events.log.input_schema())?;
                swaps.push((events.log.table(), log.table()));
                Some(log)
            }
            None => None,
        };
        let mut producers = avenger_streaming::producer::Producers::default();
        let mut new_events = Vec::with_capacity(read.len());
        for old in &read {
            let Some(log) = &log else {
                return internal_err!("a statement reads the events of a graph without a log");
            };
            let new = match &old.source {
                Some(source) => NewEvents::derived(producers.resolve(&source.spec)?)?,
                None => NewEvents::new(log)?,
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
                    values: table.values,
                    new_events: renewed(&table.new_events),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let (params, selections) = (self.params.clone(), self.selections.clone());
        let mut graph = Self::new(store, state, plans, params, selections, log.as_ref())?;
        if !self.variables.is_empty() || !chart_values.is_empty() {
            graph = graph.with_variables(self.variables.clone(), chart_values)?;
        }
        if !tables.is_empty() {
            graph = graph.with_tables(tables)?;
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
                    values_before: writer.values_before,
                    tables_before: writer.tables_before,
                })
            })
            .collect::<Result<_>>()?;
        Ok((graph.with_writers(writers, FirstDraw::default())?, swaps))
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
    async fn bake_live(&self, session: &SessionState, log: Option<EventLog>) -> Result<ChartGraph> {
        let Source::Live {
            store,
            state,
            plans,
            values,
            scheduled,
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
        moving.extend(log.as_ref().map(EventLog::table));
        // A read of previous can precede the statement that owns the timer.
        moving.extend(
            self.tables
                .iter()
                .filter(|t| t.schedule.every != Every::OnChange)
                .map(|t| t.rows.previous()),
        );
        let mut live_tables = Vec::new();
        let mut writers = self.writers.clone();
        let mut live_plans = Vec::new();
        for (index, (table, plan)) in self.tables.iter().zip(scheduled).enumerate() {
            let reads_log = self
                .events
                .iter()
                .flat_map(|events| events.plans.iter())
                .any(|p| Of::Table(index).holds(p.owner));
            let dynamic = table.schedule.every != Every::OnChange
                || reads_log
                || table.graph.as_ref().is_some_and(|graph| {
                    graph.inner.direct.nodes.iter().any(|node| {
                        !node.reads.selections.is_empty()
                            || node.reads.params.iter().any(|id| bound.contains(id))
                            || node.sources.iter().any(|(_, source)| {
                                moving.iter().any(|other| Arc::ptr_eq(source, other))
                            })
                    })
                });
            for (writer, original) in writers.iter_mut().zip(&self.writers) {
                if original.tables_before == index {
                    writer.tables_before = live_tables.len();
                }
            }
            if dynamic {
                moving.push(table.rows.now());
                live_tables.push(table.clone());
                live_plans.push(plan.clone());
            }
        }
        for (writer, original) in writers.iter_mut().zip(&self.writers) {
            if original.tables_before == self.tables.len() {
                writer.tables_before = live_tables.len();
            }
        }
        let scheduled = &live_plans;
        // The first state: empty selections, the first value of each variable, the value of
        // each statement on a schedule before its first run, and the values that the document
        // computes from them.
        let (none, first) = (BTreeMap::new(), BTreeMap::new());
        let mut done = Walked::default();
        let initialize = self.immediate_writes();
        let inputs = if initialize {
            self.start(&none, &first, Some(Duration::ZERO)).await?;
            self.inputs(&none, &first).await?.0
        } else {
            self.walk(&none, &first, Pass::First, &mut done).await?
        };
        for table in &mut live_tables {
            if table.schedule.every == Every::OnChange {
                table.first = Some(table.rows.rows().await);
            }
        }
        let params = &inputs.params;
        let all: Vec<LogicalPlan> = (plans.iter().chain(values).chain(scheduled))
            .cloned()
            .collect();
        let cut = store.compile_cut_scans(state, all)?;
        let inner = &cut.inner;
        let selections = &self.selections;
        let nodes = inner.direct.clone();
        let count = nodes.nodes.len();
        let fields = fields(selections);
        // A node follows when a run can give it other rows: it reads a selection, a variable or
        // a value that a run binds, or the events or the rows of a table with a schedule, whose
        // scan is a node that follows too. The plan of a value or of a table with a schedule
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
        // Writer plans travel even if their guard is initially false. Retain
        // every expression below them and snapshot only the fixed source scans.
        let first_writer = writers.first().map_or(values.len(), |w| w.first_input);
        let lazy = if initialize {
            // The disposable graph already executed the schedules. Do not
            // evaluate the next tick (or a disabled writer) to build the file.
            plans.len()..nodes.tops.len()
        } else {
            plans.len() + first_writer..plans.len() + values.len()
        };
        let mut deferred = vec![false; count];
        for &top in &nodes.tops[lazy.clone()] {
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
        let resolved = resolve(&cut, &inputs, &extra, lazy.clone()).await?;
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
        let mut firsts = Vec::with_capacity(values.len());
        for (position, top) in nodes.tops.iter().enumerate() {
            let node = &nodes.nodes[*top];
            if lazy.contains(&position) {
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
                } else {
                    baked_scheduled.push(Some(plan));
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
            } else {
                baked_scheduled.push(plan);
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
        // Keep the picture but open on cold providers. The live and decoded
        // cases start from the same DECLARE values and empty event sources.
        let mut log = log;
        if initialize {
            let (cold, swaps) = self.fresh_with_sources()?;
            for plan in baked
                .iter_mut()
                .chain(baked_values.iter_mut().flatten())
                .chain(baked_scheduled.iter_mut().flatten())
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
            log = cold.events.map(|e| e.log);
        }
        Self::baked(
            session,
            tables.tables,
            baked,
            charts,
            selections.clone(),
            self.variables.clone(),
            values,
            baked_values,
            live_tables,
            baked_scheduled,
            writers,
            log,
        )
    }

    /// The baked graph of `tables`, of the plans `plans` of its charts `charts` over them, of
    /// its values `values` with their plans `value_plans`, and of its tables with a schedule
    /// `scheduled` with their plans `scheduled_plans`, which it compiles in `state` on a store
    /// of its own. Each chart's rows and each value for the first state go into the store, so
    /// the first run computes nothing.
    ///
    /// `log` is the log of the graph's events, an empty log, whose table the plans that read
    /// the events scan. Each such plan runs as its fronts and the rest of the plan over their
    /// tables, as a plan of a live graph does.
    #[allow(clippy::too_many_arguments)]
    fn baked(
        state: &SessionState,
        tables: Vec<BakedTable>,
        plans: Vec<LogicalPlan>,
        charts: Vec<Chart>,
        selections: Vec<ChartSelection>,
        variables: Vec<ChartVariable>,
        mut values: Vec<Value>,
        value_plans: Vec<Option<LogicalPlan>>,
        mut scheduled: Vec<Table>,
        scheduled_plans: Vec<Option<LogicalPlan>>,
        writers: Vec<Writer>,
        log: Option<EventLog>,
    ) -> Result<Self> {
        let mut registered = state.clone();
        let wasm_owner = avenger_sql_wasm_functions::register(&mut registered);
        let state = &registered;
        let store = ResultStore::new(STORE);
        let mut events = log.map(|log| Events::new(log, store.clone()));
        let states = states(&selections);
        // The rest of a plan that reads the events, or the plan.
        let mut rest = |owner: Owner, plan: &LogicalPlan| -> Result<LogicalPlan> {
            let rest = match &mut events {
                Some(events) => events.rest(owner, plan, state, &states)?,
                None => None,
            };
            Ok(rest.unwrap_or_else(|| plan.clone()))
        };
        let mut rests = Vec::with_capacity(plans.len());
        for (index, plan) in plans.iter().enumerate() {
            let chart = charts.iter().position(|chart| chart.plan == Some(index));
            let Some(chart) = chart else {
                return internal_err!("the plan {index} of a baked graph is of no chart");
            };
            rests.push(rest(Owner::Chart(chart), plan)?);
        }
        let graph = match rests.is_empty() {
            true => None,
            false => Some(store.compile(state, rests)?),
        };
        for (position, (value, plan)) in values.iter_mut().zip(&value_plans).enumerate() {
            value.graph = match plan {
                Some(plan) => {
                    let rest = rest(Owner::Value(position), plan)?;
                    Some(store.compile(state, vec![rest])?)
                }
                None => None,
            };
        }
        for (position, (table, plan)) in scheduled.iter_mut().zip(&scheduled_plans).enumerate() {
            table.graph = match plan {
                Some(plan) => {
                    let rest = rest(Owner::Table(position), plan)?;
                    Some(store.compile(state, vec![rest])?)
                }
                None => None,
            };
        }
        let mut graph = ChartGraph {
            wasm_owner,
            graph,
            charts,
            selections,
            variables,
            values,
            tables: scheduled,
            params: ParamValues::Map(HashMap::new()),
            source: Source::Baked {
                state: state.clone(),
                tables,
                plans,
                values: value_plans,
                scheduled: scheduled_plans,
            },
            store,
            events: None,
            held: Arc::default(),
            writers: Vec::new(),
            serial: Arc::default(),
            inspection: None,
        };
        // The log stays for the statements that read the events since their last tick.
        graph.writers = writers;
        for writer in &mut graph.writers {
            writer.reset_inputs();
        }
        let read = !graph.new_events().is_empty();
        graph.events = events.filter(|events| read || !events.plans.is_empty());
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
            ..
        } = &mut self.source
        else {
            return plan_err!("JavaScript inventory requires a baked graph");
        };
        let modules = inventory(
            plans
                .iter()
                .chain(values.iter().flatten())
                .chain(scheduled.iter().flatten()),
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
            ..
        } = &mut self.source
        else {
            return plan_err!("Wasm inventory requires a baked graph");
        };
        let modules = wasm::inventory(
            plans
                .iter()
                .chain(values.iter().flatten())
                .chain(scheduled.iter().flatten()),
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
        } = &self.source
        else {
            return plan_err!("a graph encodes after it bakes, since its file holds no source");
        };
        let wasm_modules = wasm::inventory(
            plans
                .iter()
                .chain(value_plans.iter().flatten())
                .chain(scheduled_plans.iter().flatten()),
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
                .chain(scheduled_plans.iter().flatten()),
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
        let log = self.events.as_ref().map(|events| &events.log);
        let new_events = self.new_events();
        let (streams, readers) = streams::encode(&self.producers(), &new_events, state)?;
        // The position of the events since the last tick of a statement among the file's.
        let events_at = |events: &Option<NewEvents>| {
            let events = events.as_ref()?;
            let position = new_events.iter().position(|known| known.same(events))?;
            Some(position as u32)
        };
        let travel = Travel {
            state,
            tables,
            events: log.map(EventLog::table),
            held: self.held_tables(),
            fields: &fields,
            hosts: Hosts::of(state.config()),
            context: TaskContext::from(state),
            bound: self.bound(),
            first: self.first_inputs()?.params,
        };
        // What the top node of `graph`, the graph of `owner`, reads, as a warning names it.
        let reads = |graph: &QueryGraph, top: usize, owner: Owner| {
            let inner = &graph.inner;
            let node = &inner.direct.nodes[inner.direct.tops[top]];
            let plans = self.events.iter().flat_map(|events| events.plans.iter());
            let events = plans.clone().any(|plan| plan.owner == owner);
            (node.reads.selections.keys())
                .chain(node.reads.params.iter())
                .cloned()
                .chain(events.then(|| "the events".to_string()))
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
                        reads(graph, index, Owner::Chart(position))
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
        for (position, (value, plan)) in self.values.iter().zip(value_plans).enumerate() {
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
                }),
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
                        reads(graph, 0, Owner::Value(position))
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
                values: table.values as u32,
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
            variables: (self.variables.iter())
                .map(|variable| {
                    Ok(VariableFile {
                        name: variable.name.clone(),
                        placeholder: variable.placeholder.clone(),
                        value: value_bytes(&variable.value)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?,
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
        };
        Ok(Encoded {
            has_writers: self.has_writers(),
            plans: (file.charts.iter())
                .filter(|chart| chart.plan.is_some())
                .count(),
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
        // The plans that read the events scan the table of a new log.
        let log = match &file.events {
            Some(schema) => Some(EventLog::new(schema_of(schema)?)?),
            None => None,
        };
        let codec = match &log {
            Some(log) => codec.with_events(log.table()),
            None => codec,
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
        let new_events = streams::decode(&file.streams, &file.new_events, log.as_ref(), state)?;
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
        let variables = (file.variables.iter())
            .map(|variable| {
                Ok(ChartVariable {
                    name: variable.name.clone(),
                    placeholder: variable.placeholder.clone(),
                    value: value_of(&variable.value)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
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
                }),
                previous: schedule.and_then(|schedule| schedule.previous.clone()),
                new_events: events_at(schedule.and_then(|schedule| schedule.new_events))?,
                auxiliary: None,
            });
            value_plans.push(match &value.plan {
                Some(bytes) => Some(codec.decode(bytes, &context)?),
                None => None,
            });
        }
        let mut names = BTreeSet::new();
        let mut preceding = 0;
        let mut scheduled = Vec::with_capacity(file.scheduled.len());
        let mut scheduled_plans = Vec::with_capacity(file.scheduled.len());
        for (table, (rows, first)) in file.scheduled.iter().zip(rows) {
            if !names.insert(table.name.to_lowercase()) || table.values < preceding {
                return Err(invalid("duplicate or out-of-order table declaration"));
            }
            preceding = table.values;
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
            if table.values as usize > file.values.len() {
                return Err(invalid(
                    "a table with a schedule stands after a value of no place",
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
                },
                values: table.values as usize,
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
        // The values that the schedules name as the plans of their options.
        let schedules = (values.iter().filter_map(|value| value.schedule))
            .chain(scheduled.iter().map(|table| table.schedule))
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
        let modules = wasm::inventory(
            plans
                .iter()
                .chain(value_plans.iter().flatten())
                .chain(scheduled_plans.iter().flatten()),
        )?;
        if !modules.keys().eq(file.wasm.iter()) {
            return plan_err!("Wasm inventory mismatch");
        }
        let modules = inventory(
            plans
                .iter()
                .chain(value_plans.iter().flatten())
                .chain(scheduled_plans.iter().flatten()),
        )?;
        if !modules.keys().eq(file.javascript.iter()) {
            return plan_err!("JavaScript inventory mismatch");
        }
        Self::baked(
            state,
            tables,
            plans,
            charts,
            selections,
            variables,
            values,
            value_plans,
            scheduled,
            scheduled_plans,
            writers,
            log,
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

    /// The graph's parameters by name, with the value of each variable: its value of
    /// `variables`, by its name, or its first value when `variables` does not name it, or names
    /// it with a value of another type than the variable's, which no run casts.
    fn named(
        &self,
        variables: &BTreeMap<String, ScalarValue>,
    ) -> Result<HashMap<String, ScalarAndMetadata>> {
        let mut params = match &self.params {
            ParamValues::Map(map) => map.clone(),
            ParamValues::List(_) => {
                return internal_err!("a graph with variables names its parameters")
            }
        };
        for variable in &self.variables {
            let declared = variable.value.data_type();
            let value = (variables.get(&variable.name))
                .and_then(|value| variable_value(value, &declared))
                .unwrap_or_else(|| variable.value.clone());
            params.insert(variable.placeholder.clone(), value.into());
        }
        Ok(params)
    }

    /// The inputs of a run with `clauses`, by the names of their selections, and with the
    /// values `variables` of the variables, by their names: the run computes each value of the
    /// graph in order, with the variables and the values before it bound. A value with a
    /// schedule is the value that the graph holds.
    ///
    /// The first run after a tick with the tick's clauses and values, when no source of the
    /// store changed since, takes the inputs that the tick computed, so a value without a
    /// schedule has the value of the tick, which a value that reads the time or a random number
    /// keeps. A run with other clauses, as a focused run, leaves them to a later run. The count
    /// of the changes is the store's, so a change of a source that another graph of the store
    /// reads makes the run compute its inputs again, and so do the rows that a tick writes to
    /// the log of a graph that reads the events.
    async fn inputs(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        variables: &BTreeMap<String, ScalarValue>,
    ) -> Result<(Inputs, History)> {
        let changes = self.store.changes();
        {
            let mut held = self.held();
            if let Some(t) = held
                .ticked
                .as_ref()
                .filter(|t| t.matches(changes, clauses, variables))
            {
                let pair = (t.inputs.clone(), t.history.clone());
                if self.writers.is_empty() {
                    held.ticked = None;
                }
                return Ok(pair);
            }
        }
        let mut done = Walked::default();
        let inputs = self.walk(clauses, variables, Pass::Hold, &mut done).await?;
        if self.has_writers() {
            self.held().ticked = Some(Ticked {
                clauses: fingerprints(clauses),
                variables: variables.clone(),
                changes: self.store.changes(),
                inputs: inputs.clone(),
                history: done.history.clone(),
            });
        }
        Ok((inputs, done.history))
    }

    /// A first-draw value skips execution, but its event front must still
    /// receive its parameters. Otherwise the first push has no listener.
    async fn bind_seed(
        &self,
        position: usize,
        params: &HashMap<String, ScalarAndMetadata>,
    ) -> Result<()> {
        let of = Of::Value(position);
        if self
            .events
            .as_ref()
            .is_some_and(|e| e.plans.iter().any(|p| of.holds(p.owner)))
        {
            self.bind(of, &ParamValues::Map(params.clone())).await?;
        }
        Ok(())
    }

    /// The value of the value at `position`, with the parameters `params` and the states
    /// `selections` of the selections: of its plan, or its first value when it has no plan.
    async fn computed(
        &self,
        position: usize,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Result<ScalarValue> {
        let value = &self.values[position];
        match (&value.graph, &value.first) {
            (Some(graph), _) => {
                // A private scalar usually reads only its own inputs. Copying
                // every earlier panel into each run makes a move quadratic.
                let of = Of::Value(position);
                let nodes = &graph.inner.direct.nodes;
                let names = nodes
                    .iter()
                    .flat_map(|n| n.reads.params.iter())
                    .map(|id| id.trim_start_matches('$'));
                let fronts = self
                    .events
                    .iter()
                    .flat_map(|events| events.plans.iter())
                    .filter(|plan| of.holds(plan.owner))
                    .flat_map(|plan| plan.reads.iter().map(String::as_str));
                let bound = names
                    .chain(fronts)
                    .filter_map(|name| Some((name.to_owned(), params.get(name)?.clone())))
                    .collect();
                let inputs = Inputs {
                    params: ParamValues::Map(bound),
                    selections: selections.clone(),
                    ..Inputs::default()
                };
                self.bind(of, &inputs.params).await?;
                let run = graph.run(&inputs).await?;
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
        variables: &BTreeMap<String, ScalarValue>,
        pass: Pass,
        done: &mut Walked,
    ) -> Result<Inputs> {
        let mut selections = self.states(clauses);
        if self.variables.is_empty()
            && self.values.is_empty()
            && self.tables.is_empty()
            && self.writers.is_empty()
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
        let mut params = self.named(variables)?;
        for (placeholder, value) in self.previous_values(first)? {
            params.insert(placeholder, value.into());
        }
        let handoff = if first || !self.has_writers() {
            None
        } else {
            self.held().first.take().filter(|_| {
                clauses.values().all(Vec::is_empty)
                    && self
                        .variables
                        .iter()
                        .all(|v| variables.get(&v.name).is_none_or(|x| *x == v.value))
                    && self.events.as_ref().is_none_or(|e| e.log.position() == 0)
            })
        };
        let blocked = self.held().blocked.clone();
        let mut outputs = Vec::with_capacity(self.writers.len());
        let mut index = 0;
        let mut position = 0;
        loop {
            // A table and a writer may have the same preceding value count.
            // The second coordinate fixes their order even for consecutive writers.
            if let Some(w) = self
                .writers
                .get(outputs.len())
                .filter(|w| w.values_before == position && w.tables_before == index)
            {
                if blocked.writers.contains(&outputs.len()) {
                    outputs.push(self.retained_writer(w));
                    continue;
                }
                let clause = match &handoff {
                    Some(draw) => {
                        let output = &draw.outputs[outputs.len()];
                        let end = if w.guarded && output.conditions.is_empty() {
                            w.first_input + 1
                        } else {
                            w.end()
                        };
                        for slot in w.first_input..end {
                            self.bind_seed(slot, &params).await?;
                        }
                        output.clone()
                    }
                    None => self.evaluate_writer(w, &params, &selections).await?,
                };
                outputs.push(clause);
                continue;
            }
            if let Some(table) = self
                .tables
                .get(index)
                .filter(|table| table.values == position)
            {
                if blocked.statements.contains(&table.schedule.statement) {
                    index += 1;
                    continue;
                }
                let seed = handoff.as_ref().map(|d| d.tables[index].as_slice());
                if table.schedule.every == Every::OnChange {
                    done.changed |= self.step(index, &params, &selections, seed).await?;
                } else if table.schedule.every == Every::Input {
                    if matches!(pass, Pass::Tick(_) | Pass::Input) {
                        let key = self
                            .input_key(
                                table.schedule.statement,
                                std::iter::once(Of::Table(index)),
                                &params,
                                &selections,
                            )
                            .await?;
                        let id = table.schedule.statement;
                        if self.input_due(id, &key).await {
                            self.freeze_input(done, &mut params).await?;
                            done.changed |= self.step(index, &params, &selections, seed).await?;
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
                        done.changed |= self.step(index, &params, &selections, seed).await?;
                        self.renew(table.schedule, at, &params, &selections).await?;
                    }
                } else if matches!(pass, Pass::Input) && table.new_events.is_some() {
                    self.arm_reader(table.schedule, &params, &selections)
                        .await?;
                }
                index += 1;
                continue;
            }
            let Some(value) = self.values.get(position) else {
                break;
            };
            if value.auxiliary.is_some() {
                // Schedule options and writer inputs have already had their turn.
                position += 1;
                continue;
            }
            let Some(schedule) = value.schedule else {
                let computed = match handoff
                    .as_ref()
                    .and_then(|draw| draw.values.get(&value.placeholder))
                {
                    Some(seed) => {
                        self.bind_seed(position, &params).await?;
                        seed.clone()
                    }
                    None => self.computed(position, &params, &selections).await?,
                };
                params.insert(value.placeholder.clone(), computed.into());
                position += 1;
                continue;
            };
            // The values of one statement stand side by side.
            let same = |other: &&Value| other.schedule == Some(schedule);
            let end = position + self.values[position..].iter().take_while(same).count();
            let group = &self.values[position..end];
            for value in group {
                let Some(current) = held.get(&value.placeholder).or(value.first.as_ref()) else {
                    return internal_err!(
                        "the value of `{}` on a schedule has no value",
                        value.name
                    );
                };
                params.insert(value.placeholder.clone(), current.clone().into());
            }
            let events = group.iter().find_map(|value| value.new_events.as_ref());
            if blocked.statements.contains(&schedule.statement) {
                position = end;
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
                        )
                        .await?;
                    if !self.input_due(schedule.statement, &key).await {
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
                let mut next = Vec::with_capacity(end - position);
                for position in position..end {
                    let seeded = handoff
                        .as_ref()
                        .and_then(|d| d.values.get(&self.values[position].placeholder));
                    next.push(match seeded {
                        Some(v) => {
                            self.bind_seed(position, &params).await?;
                            v.clone()
                        }
                        None => self.computed(position, &params, &selections).await?,
                    });
                }
                let mut assigned = Vec::with_capacity(next.len());
                for (value, next) in group.iter().zip(next) {
                    let was = params.insert(value.placeholder.clone(), next.clone().into());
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
            position = end;
        }
        if self.has_writers() {
            if outputs.len() != self.writers.len() {
                return Err(invalid("unreachable selection writer"));
            }
            self.publish(clauses, &mut selections, outputs, done, first);
        }
        Ok(Inputs {
            params: ParamValues::Map(params),
            selections,
            ..Inputs::default()
        })
    }

    /// Check only plans that actually run this tick. A slower timer that
    /// samples input state must not move the snapshot on a faster timer's tick.
    fn samples_input(&self, of: Of) -> bool {
        *self.held().timed_sample.entry(of).or_insert_with(|| {
            let graph = match of {
                Of::Value(i) => &self.values[i].graph,
                Of::Table(i) => &self.tables[i].graph,
                Of::Charts => unreachable!(),
            };
            let input = |id: &String| {
                self.values.iter().any(|v| {
                    v.schedule.is_some_and(|s| s.every == Every::Input)
                        && v.previous.as_deref() == Some(id.trim_start_matches('$'))
                })
            };
            self.events
                .iter()
                .flat_map(|e| e.plans.iter())
                .any(|p| of.holds(p.owner) && p.reads.iter().any(input))
                || graph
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

    fn input_reads(&self, statement: usize, plans: impl Iterator<Item = Of>) -> InputReads {
        use std::hash::{Hash, Hasher};
        let mut inputs = InputReads::default();
        let mut definition = std::collections::hash_map::DefaultHasher::new();
        for of in plans {
            let (name, graph, delta) = match of {
                Of::Value(i) => (
                    &self.values[i].name,
                    &self.values[i].graph,
                    &self.values[i].new_events,
                ),
                Of::Table(i) => (
                    &self.tables[i].name,
                    &self.tables[i].graph,
                    &self.tables[i].new_events,
                ),
                Of::Charts => unreachable!(),
            };
            name.hash(&mut definition);
            inputs.log |= delta.is_some();
            if let Some(reader) = delta {
                inputs.reader = Some(reader.clone());
            }
            if let Some(events) = &self.events {
                for front in events.plans.iter().filter(|p| of.holds(p.owner)) {
                    inputs.log = true;
                    inputs.reads.params.extend(front.reads.iter().cloned());
                }
            }
            let Some(graph) = graph else { continue };
            for node in graph.inner.direct.nodes.iter() {
                node.plan().hash(&mut definition);
                inputs.reads.add(&node.reads);
                for (_, source) in &node.sources {
                    if delta
                        .as_ref()
                        .is_some_and(|d| Arc::ptr_eq(source, &d.table()))
                        || self
                            .tables
                            .iter()
                            .any(|t| Arc::ptr_eq(source, &t.rows.previous()))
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
        inputs.reads.params.retain(|id| {
            let name = id.trim_start_matches('$');
            !self.values.iter().any(|v| {
                v.previous.as_deref() == Some(name)
                    || (v.placeholder == name
                        && v.schedule.is_some_and(|s| s.statement == statement))
            })
        });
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
    ) -> Result<InputKey> {
        use std::hash::{Hash, Hasher};
        let inputs = self
            .held()
            .input_reads
            .entry(statement)
            .or_insert_with(|| Arc::new(self.input_reads(statement, plans)))
            .clone();
        let mut key = InputKey::default();
        if inputs.log {
            key.log = inputs
                .reader
                .as_ref()
                .map(|r| r.log.position())
                .or_else(|| self.events.as_ref().map(|events| events.log.position()));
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
        let enabled = self.computed(position, params, selections).await?;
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
                let condition = self.computed(position, params, selections).await?;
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
            if let (true, Some(events)) = (turned && !held.armed.remove(&statement), events) {
                if events.source.is_none() {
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
        let value = self.computed(position, params, selections).await?;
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
        let Some(events) = &self.events else { return };
        let end = events.log.position();
        let mut held = self.held();
        held.log = end;
        let values = self
            .values
            .iter()
            .filter_map(|v| Some((v.schedule?, v.new_events.as_ref()?, v.name.as_str())));
        let tables = self
            .tables
            .iter()
            .filter_map(|t| Some((t.schedule, t.new_events.as_ref()?, t.name.as_str())));
        let mut floors = HashMap::new();
        for (schedule, reader, name) in values.chain(tables) {
            let end = reader.log.position();
            let (_, through, holder) = floors
                .entry(reader.source.as_ref().map(Arc::as_ptr))
                .or_insert((&reader.log, end, "current delivery"));
            if held.blocked.statements.contains(&schedule.statement)
                || (schedule.every != Every::Input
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
        self.events.as_ref()?.log.retention()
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
        let inputs = Inputs {
            params: ParamValues::Map(params.clone()),
            selections: selections.clone(),
            ..Inputs::default()
        };
        self.bind(Of::Table(index), &inputs.params).await?;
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
        // The plans without a schedule: of the charts, and of the values that a run computes.
        let values = self.values.iter().enumerate();
        let plain = |value: &Value| value.schedule.is_none() && value.auxiliary.is_none();
        let computed: Vec<usize> = (values.filter(|(_, value)| plain(value)))
            .map(|(position, _)| position)
            .collect();
        let graphs = (self.graph.iter()).chain(
            computed
                .iter()
                .filter_map(|position| self.values[*position].graph.as_ref()),
        );
        let mut nodes = graphs.flat_map(|graph| graph.inner.direct.nodes.iter());
        let read = nodes.any(|node| {
            node.reads.params.iter().any(|id| params.contains(id))
                || (node.sources.iter())
                    .any(|(_, source)| tables.iter().any(|table| Arc::ptr_eq(source, table)))
        });
        // The fronts of a plan read parameters that the rest of the plan can leave out.
        let fronts = self.events.iter().flat_map(|events| events.plans.iter());
        let mut fronts = fronts.filter(|plan| match plan.owner {
            Owner::Chart(_) => true,
            Owner::Value(position) => computed.contains(&position),
            Owner::Table(_) => false,
        });
        read || fronts.any(|plan| plan.reads.iter().any(|name| params.contains(&id(name))))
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
        if let Err(error) = self.append(vec![writes.clone()]).await {
            // These values have already committed. Never replay the clock
            // walk to recover them or let later host input overtake them.
            self.held().pending = Some(Pending {
                snapshot: true,
                writes: Some(writes),
            });
            return Err(error);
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
        .filter(|s| s.every != Every::OnChange)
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
        variables: &BTreeMap<String, ScalarValue>,
        pass: Pass,
        fresh: bool,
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
        let walked = self.walk(clauses, variables, pass, &mut done).await;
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
            inputs = self
                .walk(clauses, variables, Pass::Input, &mut done)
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
                variables: variables.clone(),
                changes: self.store.changes(),
                inputs,
            });
        }
        Ok(changed)
    }

    /// The start of the graph, when the graph has not started: its first tick, which its first
    /// run or its first call of [`ChartGraph::tick`] is, at the time `at` of that call. The
    /// first tick enables each statement that the graph did not take as enabled from the
    /// graph before it: it runs each such statement with `immediate`, and each statement of
    /// each frame, and a statement of a period without `immediate` waits for the end of its
    /// first period. The start of a run has no time: the periods start at the first tick with
    /// a time. Returns `None` after the start, or whether the rows of a chart can differ.
    async fn start(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        variables: &BTreeMap<String, ScalarValue>,
        at: Option<Duration>,
    ) -> Result<Option<bool>> {
        if self.schedules().next().is_none() {
            return Ok(None);
        }
        if std::mem::replace(&mut self.held().started, true) {
            return Ok(None);
        }
        Ok(Some(
            self.ticked(clauses, variables, Pass::Tick(at), true)
                .await?,
        ))
    }

    /// Whether the host must deliver input batches even without a timer.
    pub fn has_input_statements(&self) -> bool {
        self.schedules().any(|s| s.every == Every::Input)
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
    /// A host pushes the frames of events that it holds before a tick. A statement that reads
    /// the events reads what its fronts keep of the events so far, and no push runs it.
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
        variables: &BTreeMap<String, ScalarValue>,
    ) -> Result<bool> {
        self.advance(Some(at), false, clauses, variables).await
    }

    /// Deliver a complete host batch. A deadline and input can coincide.
    /// With neither, a poll never advances the previous snapshot.
    pub async fn advance(
        &self,
        at: Option<Duration>,
        input: bool,
        clauses: &BTreeMap<String, Vec<Clause>>,
        variables: &BTreeMap<String, ScalarValue>,
    ) -> Result<bool> {
        self.update(Vec::new(), at, input, clauses, variables).await
    }

    /// A complete host delivery. Acquire in submission order, then keep the
    /// lane until the work finishes even if the waiter drops its future.
    pub async fn update(
        &self,
        frames: Vec<RecordBatch>,
        at: Option<Duration>,
        input: bool,
        clauses: &BTreeMap<String, Vec<Clause>>,
        variables: &BTreeMap<String, ScalarValue>,
    ) -> Result<bool> {
        let lane = self.serial.clone().lock_owned().await;
        let graph = self.clone();
        let clauses = clauses.clone();
        let variables = variables.clone();
        task::detached(async move {
            let _lane = lane;
            let writes = graph.held().pending.as_ref().and_then(|p| p.writes.clone());
            if let Some(writes) = writes {
                graph.append(vec![writes]).await?;
                graph.held().pending.as_mut().unwrap().writes = None;
            }
            let before = graph.events.as_ref().map(|e| e.log.position());
            let appended = if frames.is_empty() {
                Ok(false)
            } else {
                graph.append(frames).await
            };
            let accepted = before != graph.events.as_ref().map(|e| e.log.position());
            // A schema error after a valid prefix must not strand the prefix.
            // Changes already submitted by widgets and a due clock are
            // independent of a refused frame, including a full unread queue.
            if appended.is_err() && !accepted && !input && at.is_none() {
                return appended;
            }
            let changed = graph
                .advance_locked(at, input || accepted, &clauses, &variables)
                .await?;
            appended.map(|pushed| changed || pushed)
        })
        .await?
    }

    async fn advance_locked(
        &self,
        at: Option<Duration>,
        input: bool,
        clauses: &BTreeMap<String, Vec<Clause>>,
        variables: &BTreeMap<String, ScalarValue>,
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
        };
        let idle = !(clock
            || input && (self.has_input_statements() || arm())
            || self.held().pending.is_some());
        if self.has_writers() {
            // An idle poll of the very same inputs must not supersede a
            // candidate that the host has yet to accept.
            if idle {
                let changes = self.store.changes();
                let held = self.held();
                if let Some(t) = held
                    .ticked
                    .as_ref()
                    .filter(|t| t.matches(changes, clauses, variables))
                {
                    let changed = t.history.differs(&held.accepted);
                    drop(held);
                    self.finish_delivery();
                    return Ok(changed);
                }
            }
            self.invalidate();
        }
        if let Some(changed) = self.start(clauses, variables, at).await? {
            return Ok(changed);
        }
        if idle {
            self.finish_delivery();
            if self.has_writers() {
                let (_, pending) = self.inputs(clauses, variables).await?;
                return Ok(pending.differs(&self.held().accepted));
            }
            self.held().ticked = None;
            return Ok(false);
        }
        self.ticked(
            clauses,
            variables,
            if clock { Pass::Tick(at) } else { Pass::Input },
            clock || input,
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
        let _lane = self.serial.lock().await;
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

    /// What the graph holds of its statements on a schedule: the value of each variable of a
    /// `SET`, as [`ChartGraph::scheduled_values`] gives it, and the rows of each table, each
    /// with the number of the log's events that the runs of its statement have read, and
    /// with the start of the period of its statement.
    pub async fn scheduled(&self) -> Scheduled {
        let _lane = self.serial.lock().await;
        let (enabled, starts, lengths, inputs) = {
            let held = self.held();
            (
                held.enabled.clone(),
                held.starts.clone(),
                held.lengths.clone(),
                held.input_keys.clone(),
            )
        };
        // finish_delivery has already advanced every disabled reader.
        let mut previous_inputs = HashMap::new();
        for (&statement, key) in &inputs {
            previous_inputs.insert(statement, self.input_state(statement, key).await);
        }
        let mut kept = Scheduled::default();
        let producers = self.producers();
        if !producers.is_empty() {
            let mut sources = BTreeMap::new();
            for p in producers {
                sources.insert(p.spec.name.clone(), p.checkpoint().await);
            }
            let held = self.held();
            kept.streams = Some(Arc::new(crate::scheduled::StreamState {
                identity: self.stream_identity(),
                sources,
                armed: held.armed.clone(),
                position: held.log,
            }));
        }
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
                read: value.new_events.as_ref().map(NewEvents::read),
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
                read: table.new_events.as_ref().map(NewEvents::read),
                enabled: enabled.contains(&statement),
                start: starts.get(&statement).copied(),
                period: lengths.get(&statement).copied(),
            };
            kept.rows.insert(table.name.clone(), held);
        }
        kept
    }

    /// Gives the statements on a schedule what `kept` holds of them, by the names of their
    /// variables and of their tables, as a host does that kept it from the graph of the
    /// document before a reload. A value of another type than its variable's is left out, and
    /// so are the rows of other columns than their table's: such a statement starts as the
    /// document writes it, its first run reads every event so far, and its period starts at
    /// the next tick. The start of the graph then runs the statements of the first tick from
    /// what it holds. The period of a statement that takes what `kept` holds goes on from its start,
    /// on the clock of the ticks of the graph before, which is the clock of this graph's.
    pub async fn set_scheduled(&self, kept: &Scheduled) {
        self.restore_document(kept).await;
    }

    /// False means the candidate must start fresh, including its writers.
    pub async fn restore_document(&self, kept: &Scheduled) -> bool {
        let _lane = self.serial.lock().await;
        if let Some(previous) = &kept.streams {
            let sources = self.producers();
            if previous.identity != self.stream_identity()
                || sources.len() != previous.sources.len()
                || sources
                    .iter()
                    .any(|p| !previous.sources.contains_key(&p.spec.name))
            {
                return false;
            }
            for source in sources {
                source.restore(&previous.sources[&source.spec.name]).await;
            }
            self.block_dependents();
            let mut held = self.held();
            held.armed = previous.armed.clone();
            held.log = previous.position;
        } else if (!kept.values.is_empty() || !kept.rows.is_empty()) && !self.producers().is_empty()
        {
            return false;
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
                if let Some(events) = &value.new_events {
                    events.restore(kept.read);
                }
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
            if let Some(events) = &table.new_events {
                events.restore(kept.read);
            }
        }
        true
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
        if self.variables.is_empty()
            && self.values.is_empty()
            && self.tables.is_empty()
            && self.writers.is_empty()
        {
            return Ok(Inputs {
                params: self.params.clone(),
                selections,
                ..Inputs::default()
            });
        }
        let mut params = self.named(&BTreeMap::new())?;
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

    /// The variables of the document that its widgets set, each with its first value.
    pub fn variables(&self) -> &[ChartVariable] {
        &self.variables
    }

    /// The query graphs of charts, computed values and held tables.
    fn graphs(&self) -> impl Iterator<Item = &QueryGraph> {
        (self.graph.iter())
            .chain(self.values.iter().filter_map(|value| value.graph.as_ref()))
            .chain(self.tables.iter().filter_map(|t| t.graph.as_ref()))
    }

    /// The error of each node that stopped preparing its plan or reusing its physical plan, as
    /// [`QueryGraph::fallbacks`] gives them, of the graph of the charts' plans and of the graph of
    /// each plan of a value or of a table with a schedule, together with the fallbacks of the
    /// streaming fronts ([`Fronts::fallbacks`]).
    pub fn fallbacks(&self) -> Vec<String> {
        let front_fallbacks = self
            .events
            .iter()
            .flat_map(|events| events.fallbacks.iter())
            .flat_map(Fallbacks::get);
        self.graphs()
            .flat_map(QueryGraph::fallbacks)
            .chain(front_fallbacks)
            .collect()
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

    /// The names of the variables that the rows of the charts depend on, directly or through the
    /// values that the document computes from them, so a caller runs the graph when a widget
    /// sets one of them.
    pub fn variable_reads(&self) -> BTreeSet<String> {
        let params = |graph: &QueryGraph| -> BTreeSet<String> {
            (graph.inner.direct.nodes.iter())
                .flat_map(|node| node.reads.params.iter())
                .map(|id| id.trim_start_matches('$').to_string())
                .collect()
        };
        // The fronts of a plan read parameters that the rest of the plan can leave out.
        let fronts = |of: Of| {
            let plans = self.events.iter().flat_map(|events| events.plans.iter());
            plans
                .filter(move |plan| of.holds(plan.owner))
                .flat_map(|plan| plan.reads.iter().cloned())
        };
        let mut read = self.graph.as_ref().map(params).unwrap_or_default();
        read.extend(fronts(Of::Charts));
        for writer in &self.writers {
            for slot in writer.first_input..writer.end() {
                if let Some(graph) = &self.values[slot].graph {
                    read.extend(params(graph));
                }
                read.extend(fronts(Of::Value(slot)));
            }
        }
        for (index, table) in self.tables.iter().enumerate() {
            if matches!(table.schedule.every, Every::Input | Every::OnChange) {
                if let Some(graph) = &table.graph {
                    read.extend(params(graph));
                }
                read.extend(fronts(Of::Table(index)));
            }
        }
        // A value reads the variables and the values before it.
        for (position, value) in self.values.iter().enumerate().rev() {
            if value.schedule.is_some_and(|s| s.every != Every::Input) {
                continue;
            }
            // Inspection also follows a widget that drives a computed value
            // outside the charts. A widget target alone still needs no run.
            let needed = value.schedule.is_some()
                || read.contains(&value.placeholder)
                || (self.inspection.is_some() && value.auxiliary.is_none());
            if let (true, Some(graph)) = (needed, &value.graph) {
                read.extend(params(graph));
                read.extend(fronts(Of::Value(position)));
            }
        }
        (self.variables.iter())
            .filter(|variable| read.contains(&variable.placeholder))
            .map(|variable| variable.name.clone())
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
        variables: &BTreeMap<String, ScalarValue>,
        focus: Option<&Focus>,
    ) -> Result<Vec<Vec<RecordBatch>>> {
        if self.has_writers() {
            let result = self.run_candidate(clauses, variables, focus).await?;
            if !self.accept(&result) {
                return plan_err!("chart run superseded by newer inputs");
            }
            return Ok(result.batches);
        }
        let _lane = self.draw_lane(clauses, variables).await?;
        if self.graph.is_none() {
            return self.render(Inputs::default(), None).await;
        }
        let (inputs, _) = self.inputs(clauses, variables).await?;
        self.render(inputs, focus).await
    }

    // A first draw may start the graph. Keep initialization together on
    // cancellation and transfer ownership back to the renderer afterwards.
    async fn draw_lane(
        &self,
        clauses: &BTreeMap<String, Vec<Clause>>,
        variables: &BTreeMap<String, ScalarValue>,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let lane = self.serial.clone().lock_owned().await;
        if self.held().pending.is_some() {
            return plan_err!("input evaluation is unfinished. Retry the update before drawing");
        }
        if self.held().started || self.schedules().next().is_none() {
            return Ok(lane);
        }
        let graph = self.clone();
        let clauses = clauses.clone();
        let variables = variables.clone();
        task::detached(async move {
            graph.start(&clauses, &variables, None).await?;
            Ok(lane)
        })
        .await?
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
                self.bind(Of::Charts, &inputs.params).await?;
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
        (self.charts.iter().enumerate())
            .map(|(position, chart)| match (chart.plan, &chart.first) {
                (Some(plan), _) => Ok(std::mem::take(&mut batches[plan])),
                (None, Some(first)) => {
                    let columns: Vec<usize> = (0..chart.schema.fields().len()).collect();
                    first.project(&columns, chart.schema.clone())
                }
                (None, None) => internal_err!("the chart {position} has no plan and no rows"),
            })
            .collect()
    }
}

impl ChartGraph {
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
                ..
            } => plans.iter().chain(values).chain(scheduled).any(has),
            Source::Baked {
                plans,
                values,
                scheduled,
                ..
            } => plans
                .iter()
                .chain(values.iter().flatten())
                .chain(scheduled.iter().flatten())
                .any(has),
        }
    }
}
