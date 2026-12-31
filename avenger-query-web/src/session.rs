//! The state of a document's graph in a page: the clauses of its selections and the values of its
//! variables, as the changes of its views write them, and the latest focus of its views. The
//! graph holds the log of the document's events, which takes the frames of the views, and the
//! values of the document's statements on a schedule, which it runs at the ticks of a page. The
//! query worker holds one, and the tests run one natively.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use arrow::{
    array::{Array, RecordBatch},
    ipc::reader::StreamReader,
};
use avenger_chart::{results::is_chart_field, ChangeMessage, FocusMessage};
use avenger_chart_app::{ChartChange, SelectionFocus};
use avenger_query_graph::chart_graph::{ChartGraph, ChartRun, NextTick};
use avenger_selection::{Clause, Condition, Focus};
use datafusion_common::{ParamValues, ScalarValue};

/// A document's graph with what its runs read: the clauses that the changes of
/// its views wrote, and the latest focus of its views.
pub struct GraphSession {
    graph: ChartGraph,
    revision: u64,
    clauses: BTreeMap<String, Vec<Clause>>,
    reads: BTreeSet<String>,
    /// The latest focus that a view reported, the selection that is about to move there, with
    /// the number of the view.
    focus: Option<(u32, Focus)>,
}

/// What a run reads, as [`GraphSession::inputs`] gives it, so a run does not hold the session
/// while it waits.
pub struct RunInputs {
    graph: ChartGraph,
    revision: u64,
    clauses: BTreeMap<String, Vec<Clause>>,
    focus: Option<Focus>,
}

/// The statements of a tick, as [`GraphSession::tick`] gives them, so a tick does not hold the
/// session while it waits.
pub struct Tick {
    frames: Vec<RecordBatch>,
    graph: ChartGraph,
    at: Option<Duration>,
    input: bool,
    clauses: BTreeMap<String, Vec<Clause>>,
}

/// A read-only deferred custom tooltip evaluation snapshot.
pub struct TooltipRun {
    graph: ChartGraph,
    chart: usize,
    slot: u32,
    params: ParamValues,
    clauses: BTreeMap<String, Vec<Clause>>,
}

impl GraphSession {
    /// Reads the file `bytes` of a baked graph, and compiles its plans in a baked graph's
    /// session. It fails for bytes of no file, or of a file whose plans name a function or a
    /// node that the library lacks.
    pub fn new(bytes: &[u8]) -> Result<Self, String> {
        let graph = avenger_sql::bake::baked_session()
            .and_then(|session| ChartGraph::decode(bytes, &session.state()))
            .map_err(|error| error.to_string())?;
        Self::from_graph(graph)
    }
    pub(crate) fn from_graph(graph: ChartGraph) -> Result<Self, String> {
        Ok(Self {
            reads: graph.reads(),
            graph,
            revision: 0,
            clauses: BTreeMap::new(),
            focus: None,
        })
    }

    /// The names of the selections that the graph's queries read.
    pub fn reads(&self) -> &BTreeSet<String> {
        &self.reads
    }

    /// Whether a query of the graph reads the events of the document, so a page gives the
    /// frames of its views to the graph.
    pub fn reads_events(&self) -> bool {
        self.graph.reads_events()
    }

    /// Whether the graph contains any deferred custom tooltip plans.
    pub fn has_tooltips(&self) -> bool {
        self.graph.has_tooltips()
    }

    /// Prepares a read-only deferred custom tooltip evaluation for `(chart, slot)` with an
    /// optional 1-row Arrow IPC stream of captured hit parameters.
    pub fn tooltip(
        &self,
        chart: usize,
        slot: u32,
        params: Option<&[u8]>,
    ) -> Result<TooltipRun, String> {
        Ok(TooltipRun {
            graph: self.graph.clone(),
            chart,
            slot,
            params: decode_tooltip_params(params)?,
            clauses: self.clauses.clone(),
        })
    }

    fn decode_frames<'a>(
        frames: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<Vec<RecordBatch>, String> {
        let mut batches = Vec::new();
        for bytes in frames {
            let reader = StreamReader::try_new(bytes, None).map_err(|error| error.to_string())?;
            for batch in reader {
                batches.push(batch.map_err(|error| error.to_string())?);
            }
        }
        Ok(batches)
    }

    /// Whether the graph wants a tick at each frame that the page draws, as it does for a
    /// statement on a schedule of each frame. A page asks again after each tick.
    pub fn ticks_each_frame(&self) -> bool {
        self.graph.next_tick() == Some(NextTick::Frame)
    }

    /// The time where the graph next wants a tick, in milliseconds on the clock of the times
    /// that the page gives [`GraphSession::tick`], for a graph that wants no tick at each
    /// frame: the earliest end of a period of its statements on a schedule. A time that
    /// passed, as 0 is before the first tick, asks for a tick at once. `None` for a graph
    /// that wants a tick at each frame, and for one without a statement on a schedule.
    pub fn next_tick(&self) -> Option<f64> {
        match self.graph.next_tick()? {
            NextTick::At(at) => Some(at.as_secs_f64() * 1000.0),
            NextTick::Frame => None,
        }
    }

    /// The tick of the graph at the time `at`, in milliseconds on a clock of the page that
    /// does not go back, as `performance.now()` is, with the clauses and the values that the
    /// session holds. A time that is no number, and a time below 0, count as 0.
    pub fn tick(&self, at: f64) -> Tick {
        self.advance(Some(at), false)
    }

    /// Whether the worker needs complete input batches between clock ticks.
    pub fn stream_errors(&self) -> BTreeSet<String> {
        self.graph.stream_errors()
    }

    pub fn has_input_statements(&self) -> bool {
        self.graph.has_input_statements()
    }

    pub fn has_debounced_streams(&self) -> bool {
        self.graph.has_debounced_streams()
    }

    /// Capture inputs after the worker applies all reports for the batch.
    pub fn advance(&self, at: Option<f64>, input: bool) -> Tick {
        Tick {
            frames: Vec::new(),
            graph: self.graph.clone(),
            at: at.map(|t| {
                Duration::from_secs_f64(if t.is_finite() { t.max(0.) / 1000. } else { 0. })
            }),
            input,
            clauses: self.clauses.clone(),
        }
    }

    /// Decode the entire transport envelope before submitting anything.
    /// A malformed IPC stream cannot partially advance the graph.
    pub fn update<'a>(
        &self,
        frames: impl IntoIterator<Item = &'a [u8]>,
        at: Option<f64>,
        input: bool,
    ) -> Result<Tick, String> {
        let mut tick = self.advance(at, input);
        tick.frames = Self::decode_frames(frames)?;
        Ok(tick)
    }

    /// The latest focus of the views.
    pub fn focus(&self) -> Option<&Focus> {
        self.focus.as_ref().map(|(_, focus)| focus)
    }

    /// Takes the clauses of the selections that the change message `bytes` writes, and the
    /// values of the variables that it sets. Returns whether a selection or a variable that the
    /// graph reads changed.
    ///
    /// A change writes a range by its ends alone. A range of the focused owner takes its cells
    /// again from the grid of the focus, and a range that the session held with cells, of the
    /// same owner and the same ends, keeps them. So the runs with a focus and the runs without
    /// one select the same rows, and the cells of a box that its plot's pointer left stay.
    pub fn change(&mut self, bytes: Vec<u8>) -> Result<bool, String> {
        self.change_from(0, bytes)
    }

    pub fn writes(&self) -> BTreeSet<String> {
        self.graph.written_selections().map(str::to_owned).collect()
    }

    /// View ids distinguish complete snapshots received before the next delivery.
    pub fn change_from(&mut self, view: u32, bytes: Vec<u8>) -> Result<bool, String> {
        let message = ChangeMessage::from_bytes(bytes).map_err(|error| error.to_string())?;
        let change = ChartChange::from_message(&message).map_err(|error| error.to_string())?;
        let mut read = false;
        for (name, written) in change.selections {
            let written = match self.focus().filter(|focus| focus.selection == name) {
                Some(focus) => focus.with_cells(&written),
                None => written,
            };
            let held = self.clauses.entry(name.clone()).or_default();
            let written = with_held_cells(written, held);
            read |=
                self.graph.gesture(view.into(), &name, written, held) && self.reads.contains(&name);
        }
        if read {
            self.revision = self.revision.wrapping_add(1);
            self.graph.invalidate();
        }
        Ok(read)
    }

    /// Takes the focus of the view `view`, the bytes of a focus message, as the view's `onFocus`
    /// gives it: the selection that is about to move there, or a message without one, which
    /// clears the focus only when that view holds it. So does `None`, for a view that went away.
    /// Returns whether the latest focus is new and the graph reads its selection: a page then
    /// runs the graph once, so that the cells of the focus are ready before the first move.
    pub fn focused(&mut self, view: u32, bytes: Option<Vec<u8>>) -> Result<bool, String> {
        let focus = match bytes {
            Some(bytes) => {
                let message = FocusMessage::from_bytes(bytes).map_err(|error| error.to_string())?;
                SelectionFocus::from_message(&message).and_then(|focus| focus.focus())
            }
            None => None,
        };
        let before = self.focus().cloned();
        match focus {
            Some(focus) => self.focus = Some((view, focus)),
            None => {
                if self.focus.as_ref().is_some_and(|(held, _)| *held == view) {
                    self.focus = None;
                }
            }
        }
        Ok(self.focus().is_some_and(|focus| {
            before.as_ref() != Some(focus) && self.reads.contains(&focus.selection)
        }))
    }

    /// What a run reads now: the clauses, the values, and the latest focus.
    pub fn inputs(&self) -> RunInputs {
        RunInputs {
            revision: self.revision,
            graph: self.graph.clone(),
            clauses: self.clauses.clone(),
            focus: self.focus().cloned(),
        }
    }

    /// An input can arrive even before the snapshot starts running.
    pub fn accept(&mut self, run: &PageRun) -> bool {
        run.revision == self.revision
            && run
                .candidate
                .as_ref()
                .is_none_or(|r| self.graph.accept_into(r, &mut self.clauses))
    }
}

/// Chart bytes and the independent change message of the SQL-written selections.
/// Publish both together only after the session accepts this run.
pub struct PageRun {
    pub charts: Vec<Option<Vec<u8>>>,
    pub state: Option<Vec<u8>>,
    revision: u64,
    candidate: Option<ChartRun>,
}

/// A guest failure invalidates the entire generation. An ordinary graph
/// diagnostic can still be reported by the worker as a recoverable warning.
#[derive(Debug)]
pub enum RunError {
    Guest(avenger_sql_js_functions::Failure),
    Wasm,
    Graph(String),
}
impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wasm => f.write_str("Wasm function failed"),
            Self::Guest(e) => std::fmt::Display::fmt(e, f),
            Self::Graph(m) => f.write_str(m),
        }
    }
}
impl std::error::Error for RunError {}
impl From<String> for RunError {
    fn from(value: String) -> Self {
        Self::Graph(value)
    }
}
impl From<datafusion_common::DataFusionError> for RunError {
    fn from(error: datafusion_common::DataFusionError) -> Self {
        fn guest(mut cause: &(dyn std::error::Error + 'static)) -> Option<RunError> {
            use datafusion_common::DataFusionError;
            loop {
                if let Some(failure) = cause.downcast_ref::<avenger_sql_js_functions::Failure>() {
                    return Some(RunError::Guest(failure.clone()));
                }
                #[cfg(target_arch = "wasm32")]
                if cause.is::<avenger_sql_wasm_functions_browser::Failure>() {
                    return Some(RunError::Wasm);
                }
                if let Some(DataFusionError::Collection(errors)) =
                    cause.downcast_ref::<DataFusionError>()
                {
                    return errors.iter().find_map(|e| guest(e));
                }
                cause = cause.source()?;
            }
        }
        if let Some(failure) = guest(&error) {
            return failure;
        }
        Self::Graph(error.to_string())
    }
}
impl Tick {
    /// Runs the statements that are due at the time of the tick, in the order of the
    /// document. Returns whether one gave its variable another value or its table other rows,
    /// so a page runs the graph. The first tick of a graph that has not run also runs each
    /// statement with `immediate`, and starts the periods.
    pub async fn run(self) -> Result<bool, RunError> {
        (self.graph)
            .update(self.frames, self.at, self.input, &self.clauses)
            .await
            .map_err(RunError::from)
    }
}

impl TooltipRun {
    /// Runs the deferred tooltip plan and returns the first chart bytes, if any.
    pub async fn run(self) -> Result<Option<Vec<u8>>, RunError> {
        let batches = self
            .graph
            .run_tooltip(self.chart, self.slot, self.params, &self.clauses)
            .await?;
        let batch = match batches.iter().find(|batch| batch.num_rows() > 0) {
            Some(batch) => batch,
            None => return Ok(None),
        };
        let schema = batch.schema();
        let Some(column) = schema
            .fields()
            .iter()
            .position(|field| is_chart_field(field))
        else {
            return Ok(None);
        };
        Ok(chart_bytes(batch.column(column).as_ref()))
    }
}

fn decode_tooltip_params(bytes: Option<&[u8]>) -> Result<ParamValues, String> {
    let Some(bytes) = bytes.filter(|b| !b.is_empty()) else {
        return Ok(ParamValues::Map(HashMap::new()));
    };
    let reader = StreamReader::try_new(bytes, None).map_err(|error| error.to_string())?;
    let mut batches = Vec::new();
    for batch in reader {
        batches.push(batch.map_err(|error| error.to_string())?);
    }
    let total_rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
    if total_rows == 0 {
        return Ok(ParamValues::Map(HashMap::new()));
    }
    if total_rows != 1 {
        return Err(format!(
            "tooltip params stream must contain 0 or 1 row, got {total_rows}"
        ));
    }
    let batch = batches
        .into_iter()
        .find(|batch| batch.num_rows() == 1)
        .expect("verified total_rows == 1");
    let schema = batch.schema();
    let mut map = HashMap::with_capacity(batch.num_columns());
    for (index, field) in schema.fields().iter().enumerate() {
        let scalar = ScalarValue::try_from_array(batch.column(index).as_ref(), 0)
            .map_err(|error| error.to_string())?;
        map.insert(field.name().clone(), scalar.into());
    }
    Ok(ParamValues::Map(map))
}

impl RunInputs {
    /// Runs the graph, and gives the chart of each of its outputs, in order: the bytes of the
    /// first chart of the output's first row, or `None` for an output without a chart.
    pub async fn run(self) -> Result<PageRun, RunError> {
        let mut candidate = None;
        let mut state = None;
        let outputs = if self.graph.has_writers() {
            let mut run = self
                .graph
                .run_candidate(&self.clauses, self.focus.as_ref())
                .await?;
            let change = ChartChange {
                selections: run
                    .selections()
                    .iter()
                    .map(|(name, clauses)| (name.clone(), clauses.clone()))
                    .collect(),
                ..Default::default()
            };
            let message = change.to_message().map_err(|e| e.to_string())?;
            state = Some(message.to_bytes().map_err(|e| e.to_string())?.to_vec());
            let outputs = std::mem::take(&mut run.batches);
            candidate = Some(run);
            outputs
        } else {
            self.graph.run(&self.clauses, self.focus.as_ref()).await?
        };
        let charts = outputs
            .iter()
            .map(|batches| {
                let batch = batches.iter().find(|batch| batch.num_rows() > 0)?;
                let schema = batch.schema();
                let column = (schema.fields().iter()).position(|field| is_chart_field(field))?;
                let mut bytes = chart_bytes(batch.column(column).as_ref())?;
                avenger_chart::results::attach_edit_revision(batch, &mut bytes);
                Some(bytes)
            })
            .collect();
        Ok(PageRun {
            charts,
            state,
            revision: self.revision,
            candidate,
        })
    }

    /// A speculative run never consumes an undelivered writer result.
    pub async fn warm(self) -> Result<(), RunError> {
        if self.graph.has_guests() {
            return Ok(());
        }
        if let Some(focus) = &self.focus {
            if self.graph.has_writers() {
                self.graph.warm_focus(focus).await?;
            } else {
                self.graph.run(&self.clauses, Some(focus)).await?;
            }
        }
        Ok(())
    }
}

/// `written` where each range without cells takes the cells of the range of `held` of the same
/// owner, column, and ends.
fn with_held_cells(mut written: Vec<Clause>, held: &[Clause]) -> Vec<Clause> {
    for clause in &mut written {
        let before = (held.iter()).find(|held| held.same_writer(clause));
        let Some(before) = before else {
            continue;
        };
        for condition in &mut clause.conditions {
            let Condition::Range {
                exclude_start: false,
                exclude_end: false,
                column,
                ends,
                cells: cells @ None,
                ..
            } = condition
            else {
                continue;
            };
            *cells = before.conditions.iter().find_map(|held| match held {
                Condition::Range {
                    exclude_start: false,
                    exclude_end: false,
                    column: known,
                    ends: known_ends,
                    cells: Some(cells),
                    ..
                } if known == column && known_ends.to_data() == ends.to_data() => {
                    Some(cells.clone())
                }
                _ => None,
            });
        }
    }
    written
}

/// The bytes of the first chart of `column`, a column of charts.
fn chart_bytes(column: &dyn Array) -> Option<Vec<u8>> {
    use arrow::array::AsArray;
    use arrow::datatypes::DataType;
    if column.is_null(0) {
        return None;
    }
    match column.data_type() {
        DataType::BinaryView => Some(column.as_binary_view().value(0).to_vec()),
        DataType::Binary => Some(column.as_binary::<i32>().value(0).to_vec()),
        DataType::LargeBinary => Some(column.as_binary::<i64>().value(0).to_vec()),
        _ => None,
    }
}
