//! The state of a document's graph in a page: the clauses of its selections and the values of its
//! variables, as the changes of its views write them, and the latest focus of its views. The
//! graph holds the log of the document's events, which takes the frames of the views, and the
//! values of the document's statements on a schedule, which it runs at the ticks of a page. The
//! page's
//! [`ChartGraph`](crate::ChartGraph) holds one, and the tests run one natively.

use std::collections::{BTreeMap, BTreeSet};

use arrow::{
    array::{Array, RecordBatch},
    ipc::reader::StreamReader,
};
use avenger_chart::{results::is_chart_field, ChangeMessage, FocusMessage};
use avenger_chart_app::{ChartChange, SelectionFocus};
use avenger_query_graph::chart_graph::{ChartGraph, Period};
use avenger_selection::{Clause, Condition, Focus};
use datafusion_common::ScalarValue;

/// A document's graph with what its runs read: the clauses and the values that the changes of
/// its views wrote, and the latest focus of its views.
pub struct GraphSession {
    graph: ChartGraph,
    clauses: BTreeMap<String, Vec<Clause>>,
    /// The values that the widgets set, by the names of their variables.
    variables: BTreeMap<String, ScalarValue>,
    reads: BTreeSet<String>,
    variable_reads: BTreeSet<String>,
    /// The latest focus that a view reported, the selection that is about to move there, with
    /// the number of the view.
    focus: Option<(u32, Focus)>,
}

/// What a run reads, as [`GraphSession::inputs`] gives it, so a run does not hold the session
/// while it waits.
pub struct RunInputs {
    graph: ChartGraph,
    clauses: BTreeMap<String, Vec<Clause>>,
    variables: BTreeMap<String, ScalarValue>,
    focus: Option<Focus>,
}

/// The frames of a push, as [`GraphSession::push`] gives them, so a push does not hold the
/// session while it waits.
pub struct Push {
    graph: ChartGraph,
    frames: Vec<RecordBatch>,
}

/// The statements of a tick, as [`GraphSession::tick`] gives them, so a tick does not hold the
/// session while it waits.
pub struct Tick {
    graph: ChartGraph,
    periods: BTreeSet<Period>,
    clauses: BTreeMap<String, Vec<Clause>>,
    variables: BTreeMap<String, ScalarValue>,
}

impl GraphSession {
    /// Reads the file `bytes` of a baked graph, and compiles its plans in a baked graph's
    /// session. It fails for bytes of no file, or of a file whose plans name a function or a
    /// node that the library lacks.
    pub fn new(bytes: &[u8]) -> Result<Self, String> {
        let graph = avenger_sql::bake::baked_session()
            .and_then(|session| ChartGraph::decode(bytes, &session.state()))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            reads: graph.reads(),
            variable_reads: graph.variable_reads(),
            graph,
            clauses: BTreeMap::new(),
            variables: BTreeMap::new(),
            focus: None,
        })
    }

    /// The names of the selections that the graph's queries read.
    pub fn reads(&self) -> &BTreeSet<String> {
        &self.reads
    }

    /// The names of the variables that the graph's queries read, directly or through a value
    /// that the document computes from them.
    pub fn variable_reads(&self) -> &BTreeSet<String> {
        &self.variable_reads
    }

    /// Whether a query of the graph reads the events of the document, so a page gives the
    /// frames of its views to the graph.
    pub fn reads_events(&self) -> bool {
        self.graph.reads_events()
    }

    /// The push of the frames `frames`, in their order, each the bytes of an Arrow IPC stream
    /// of the rows of the events that a view captured, as the view's `onEvents` gives them. It
    /// fails for bytes of no stream, and then it holds no frame.
    pub fn push<'a>(&self, frames: impl IntoIterator<Item = &'a [u8]>) -> Result<Push, String> {
        let mut batches = Vec::new();
        for bytes in frames {
            let reader = StreamReader::try_new(bytes, None).map_err(|error| error.to_string())?;
            for batch in reader {
                batches.push(batch.map_err(|error| error.to_string())?);
            }
        }
        Ok(Push {
            graph: self.graph.clone(),
            frames: batches,
        })
    }

    /// The periods of the graph's statements on a schedule, in milliseconds, with 0 for the
    /// period of each frame that the page draws: a page keeps a timer for each one, or takes
    /// them at its frames.
    pub fn periods(&self) -> Vec<f64> {
        let periods = self.graph.periods().into_iter().map(|period| match period {
            Period::Millis(millis) => millis as f64,
            Period::Frame => 0.0,
        });
        let mut periods: Vec<f64> = periods.collect();
        periods.sort_by(f64::total_cmp);
        periods
    }

    /// The tick of the statements whose periods are `periods`, as [`GraphSession::periods`]
    /// gives them, with the clauses and the values that the session holds.
    pub fn tick(&self, periods: &[f64]) -> Tick {
        let periods = periods.iter().map(|period| match *period {
            millis if millis > 0.0 => Period::Millis(millis as u64),
            _ => Period::Frame,
        });
        Tick {
            graph: self.graph.clone(),
            periods: periods.collect(),
            clauses: self.clauses.clone(),
            variables: self.variables.clone(),
        }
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
        let message = ChangeMessage::from_bytes(bytes).map_err(|error| error.to_string())?;
        let change = ChartChange::from_message(&message).map_err(|error| error.to_string())?;
        let mut read = false;
        for (name, written) in change.selections {
            read |= self.reads.contains(&name);
            let written = match self.focus().filter(|focus| focus.selection == name) {
                Some(focus) => focus.with_cells(&written),
                None => written,
            };
            let held = self.clauses.remove(&name).unwrap_or_default();
            self.clauses.insert(name, with_held_cells(written, &held));
        }
        for (name, value) in change.variables {
            let value = avenger_sql::analysis::widget_value(&name, &value)?;
            read |= self.variable_reads.contains(&name);
            self.variables.insert(name, value);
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
            graph: self.graph.clone(),
            clauses: self.clauses.clone(),
            variables: self.variables.clone(),
            focus: self.focus().cloned(),
        }
    }
}

impl Push {
    /// Appends the rows of the frames to the log of the graph, in their order, as one push,
    /// which applies them to the graph's queries once. Returns whether a table that the
    /// graph's queries read changed, so a page runs the graph. It fails for a graph that reads
    /// no event, and for rows without the columns of the events.
    pub async fn run(self) -> Result<bool, String> {
        (self.graph.push_frames(self.frames).await).map_err(|error| error.to_string())
    }
}

impl Tick {
    /// Runs the statements of the tick, in the order of the document. Returns whether one gave
    /// its variable another value, so a page runs the graph. The first tick of a graph that has
    /// not run runs each statement once.
    pub async fn run(self) -> Result<bool, String> {
        (self.graph)
            .tick(&self.periods, &self.clauses, &self.variables)
            .await
            .map_err(|error| error.to_string())
    }
}

impl RunInputs {
    /// Runs the graph, and gives the chart of each of its outputs, in order: the bytes of the
    /// first chart of the output's first row, or `None` for an output without a chart.
    pub async fn run(self) -> Result<Vec<Option<Vec<u8>>>, String> {
        let outputs = (self.graph)
            .run(&self.clauses, &self.variables, self.focus.as_ref())
            .await
            .map_err(|error| error.to_string())?;
        Ok((outputs.iter())
            .map(|batches| {
                let batch = batches.iter().find(|batch| batch.num_rows() > 0)?;
                let schema = batch.schema();
                let column = (schema.fields().iter()).position(|field| is_chart_field(field))?;
                chart_bytes(batch.column(column).as_ref())
            })
            .collect())
    }
}

/// `written` where each range without cells takes the cells of the range of `held` of the same
/// owner, column, and ends.
fn with_held_cells(mut written: Vec<Clause>, held: &[Clause]) -> Vec<Clause> {
    for clause in &mut written {
        let before = (held.iter())
            .find(|held| held.owner == clause.owner && held.partition == clause.partition);
        let Some(before) = before else {
            continue;
        };
        for condition in &mut clause.conditions {
            let Condition::Range {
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
