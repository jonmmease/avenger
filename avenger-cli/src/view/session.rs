//! The chart, its loaded project and its response to file changes.
//! Edits to the chart rerun it. Changes to modules and data files reload
//! affected dependencies. Stylesheet edits restyle the last result without
//! running SQL. Manifest changes reopen the project.
//! A change of another chart does nothing.
//!
//! A window follows its brushes and its widgets through the live graph of its chart, as a page
//! follows them through the baked graph. A run of the chart plans its query, builds the graph of
//! the query, and runs the graph. A brush that writes a selection that the graph reads, and a
//! widget that sets a variable that the rows of the graph depend on, directly or through a
//! `SET`, run the graph again with the clauses of the selections and the values of the variables:
//! the run builds no plan of the script and no graph, and it computes each `SET` and `DEFAULT` that
//! reads the variable again. A result without a chart is a table, which holds no brush and no
//! widget: it builds no graph, and alone in its window it follows no change.
//!
//! A window follows the events of its charts through the same graph. While the graph reads
//! `avenger.events`, the window captures the events of its charts and gives the session their
//! frames. The session pushes each frame to the graph, which appends it to the log of the
//! project, and runs the graph again when the push changed a table that the graph reads. The
//! log holds through the edits of the chart's files and through a project that opens again, so
//! a chart keeps the events of its window. A table without charts follows no event.
//!
//! A window follows the statements with a schedule of its script, the `SET`s and the temporary
//! tables, through the same graph, which holds the value or the rows of each one between its
//! ticks. The window tells the session the time of a tick, the session gives the graph the
//! frames of events that the window held and then the tick, in which the graph runs the
//! statements that are due at that time, and it runs the graph again when a statement gave
//! its variable another value or its table other rows. A run that gives
//! the rows of the run before shows nothing. The values and the rows hold through the edits of
//! the chart's files and through a project that opens again, and so does the start of each
//! period: the graph of the next run starts from them, and its start runs each statement of
//! each frame and each statement with `immediate`, as every graph's does. A table whose
//! columns an edit changed starts without a row. A table without charts follows no schedule.
//!
//! A window shows a query with the queries of its file that change it and that it changes, as
//! avenger-sql-project's `connected_queries` tells them. The units of a file are the cells of a
//! document that have values, or the queries of a chart script. A run plans every unit, takes
//! the target's unit with the units that write a selection or set a variable that it reads,
//! through any chain, and the units that read what it writes, and runs them as a column: one
//! graph of their charts, and the frame of each table without charts. A target that names a file alone runs
//! every unit of the file. A column of one unit is the one result of the lines above. A brush
//! or a widget of any chart of the column runs the graph again, which gives the rows of every
//! chart, so the session sends the sections whose rows changed, and it plans a table again,
//! with the clauses and the values, when a name that the table reads changed. A unit that does
//! not plan gives its errors as its section, and while a unit of the column of the run before
//! does not plan, the column keeps its units. A statement that is no unit, such as one that
//! makes a table, runs alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use avenger_chart::results::QueryResult;
use avenger_query_graph::chart_graph::{ChartGraph, NextTick, Scheduled};
use avenger_query_graph::Replay;
use avenger_sql_project::{
    charts_to_run, connected_queries,
    qmd::{OutlineItem, Qmd},
    watch::{watched, Watched},
    ChartQuery, ProjectFiles, ProjectStylesheet, Role, MANIFEST,
};
use datafusion::prelude::SessionContext;

use avenger_chart::results::is_chart_field;
use avenger_chart_app::ChartChange;
use avenger_results_egui::{ColumnItem, ColumnSection, RowSource, RowStream};
use avenger_selection::{Clause, Focus};
use avenger_sql::analysis::{variable_value, Overrides};
use avenger_streaming::EventLog;
use datafusion::{
    arrow::{array::RecordBatch, datatypes::SchemaRef},
    common::ScalarValue,
    dataframe::DataFrame,
};
use futures::{future::LocalBoxFuture, StreamExt};

use crate::render::{
    cell_aim, collect_target, load, load_for_window, plan_target, plan_target_with, Failure,
    Planned, Target, Unit,
};
use crate::report::{Report, Severity};
use crate::statement::split_line;

/// What a change did to the chart.
pub enum Outcome {
    /// The chart ran, with its result, which has charts.
    Ran(Arc<QueryResult>),
    /// The chart planned a table without charts, whose rows read as the window shows them.
    Rows(Arc<dyn RowSource>),
    /// The chart ran with the units of its file that change it and that it changes, or as every unit of a
    /// file alone, as a column.
    Column(Column),
    /// A gesture changed sections of the column, each by its key.
    Sections(Vec<(String, Section)>),
    /// The chart did not run, with its errors, each a line as `check` prints it, so the window
    /// keeps the result before.
    Failed(Vec<String>),
    /// The project's stylesheets changed, with their new load.
    Restyled(ProjectStylesheet),
    /// A stylesheet edit failed. Keep the last good cascade and SQL result.
    StyleFailed(String),
}

/// The units of a file as a column: its outline, the headings of a document that lead to its
/// sections and the sections, in order, the key of the section of the target, where a window
/// opens, or `None` for a target that names a file alone, and what each section shows.
pub struct Column {
    pub outline: Vec<ColumnItem>,
    pub opened: Option<String>,
    pub sections: Vec<(String, Section)>,
}

/// What a section of a column shows: its result, which has charts, the rows of a table without
/// charts, or the errors of a unit that did not run, each a line as `check` prints it.
#[derive(Clone)]
pub enum Section {
    Ran(Arc<QueryResult>),
    Rows(Arc<dyn RowSource>),
    Failed(Vec<String>),
}

/// The chart of a window: the chart's name, as the command took it, its loaded project, the
/// clauses of its selections, as the brushes of its charts wrote them, the values of its
/// variables, as the widgets of its charts set them, and the live graph of its chart, which its
/// runs run with them.
pub struct Session {
    chart: String,
    /// Only replay sessions collect the initial values for inspection.
    pub(crate) initial: Option<BTreeMap<String, ScalarValue>>,
    target: Target,
    /// The clauses of each selection that a chart's brush wrote, which every run keeps, through
    /// the edits of the chart's files.
    selections: BTreeMap<String, Vec<Clause>>,
    /// The value of each variable that a chart's widget set, by the variable's name, which every
    /// run binds in place of the variable's `DEFAULT`, through the edits of the chart's files. A
    /// run takes the values of the variables that the widgets of its script set, and no others.
    variables: BTreeMap<String, ScalarValue>,
    /// The live graph of the chart of the last run, with the schema of the chart's query, of a
    /// result without rows, or `None` for a table without charts, for
    /// a column, and after a run that failed.
    live: Option<(Live, SchemaRef)>,
    /// Whether the target names a file alone, whose every unit the window shows.
    alone: bool,
    /// Whether the session runs its target alone, as a debugger's does.
    single: bool,
    /// The column of the last run, or `None` after a run of one result.
    column: Option<Shown>,
    /// The latest focus that a chart of the window reported, the selection that is about to move
    /// there, with the id of the chart. The runs of the graph take it.
    focus: Option<(u64, Focus)>,
    /// What the graph before this one held of its statements with a schedule: the values of
    /// the variables of the `SET`s, and the rows of the tables. The graph of a run starts from
    /// them, through the edits of the chart's files.
    scheduled: Scheduled,
    /// The rows of the last run of the graph of one result, which a run that gives the same
    /// rows does not show again.
    rows: Vec<RecordBatch>,
}

/// A live graph, as a window keeps it between the changes of the chart's files.
struct Live {
    graph: ChartGraph,
    /// The selections that the graph reads.
    reads: BTreeSet<String>,
    /// The variables that the rows of the graph depend on.
    variable_reads: BTreeSet<String>,
}

impl Live {
    fn new(graph: ChartGraph) -> Live {
        Live {
            reads: graph.reads(),
            variable_reads: graph.variable_reads(),
            graph,
        }
    }

    /// Whether a change of the selections `selections` or of the variables `variables` changes
    /// rows of the graph.
    fn follows(&self, selections: &BTreeSet<String>, variables: &BTreeSet<String>) -> bool {
        !selections.is_disjoint(&self.reads) || !variables.is_disjoint(&self.variable_reads)
    }
}

/// The column of a run, as a window keeps it between the changes of the chart's files.
struct Shown {
    /// The keys of the sections.
    keys: BTreeSet<String>,
    /// The sections with charts, in the order of the outputs of the graph.
    charts: Vec<Charted>,
    /// The live graph of the charts, or `None` for a column without one.
    live: Option<Live>,
    /// The sections of tables without charts that planned.
    tables: Vec<Tabled>,
}

/// A section with charts: its key, the schema of its query, and the rows of its last run.
struct Charted {
    key: String,
    schema: SchemaRef,
    rows: Vec<RecordBatch>,
}

/// A section of a table without charts: its key, its unit, and the selections and the
/// variables that its rows depend on.
struct Tabled {
    key: String,
    unit: Unit,
    reads: BTreeSet<String>,
    variable_reads: BTreeSet<String>,
}

/// Compare statements after moving an import. The target still updates its
/// source locations, but there is no new query to run for a style-only edit.
fn style_edit(parsed: &avenger_sql_syntax::Parse) -> Option<(Vec<String>, Vec<String>)> {
    use avenger_sql_syntax::ast::{AstNode, Stmt};
    if !parsed.ok() {
        return None;
    }
    let sheets = avenger_sql::analysis::stylesheet_imports(&parsed.syntax())
        .into_iter()
        .map(|(url, _)| url)
        .collect();
    let sql = parsed
        .script()?
        .stmts()
        .filter(|s| !matches!(s, Stmt::ImportStylesheetStmt(_)))
        .map(|s| s.syntax().text().to_string().trim().to_owned())
        .collect();
    Some((sheets, sql))
}

impl Session {
    /// Opens the project of `chart`, a chart script, `doc.av.qmd#NAME`, or the statement at a line
    /// of either as `FILE:LINE`, and runs the chart. A chart whose project does not open fails,
    /// and a chart with errors opens with them.
    ///
    /// The chart runs with the units of its file that change it and that it changes, as a column, and a file
    /// alone, a chart script or a document without a cell and without a line, runs every unit
    /// of the file.
    pub async fn open(chart: &str) -> Result<(Session, Outcome), String> {
        let (selections, values) = (BTreeMap::new(), BTreeMap::new());
        Self::open_with(
            chart,
            false,
            selections,
            values,
            Scheduled::default(),
            None,
            None,
        )
        .await
    }

    /// Open with the replay clock and seed already installed for the first run.
    pub async fn open_replay(
        chart: &str,
        replay: &Arc<Replay>,
    ) -> Result<(Session, Outcome), String> {
        Self::open_with(
            chart,
            false,
            BTreeMap::new(),
            BTreeMap::new(),
            Scheduled::default(),
            None,
            Some(replay),
        )
        .await
    }

    /// Opens the project of `chart`, as [`Session::open`] does, for a session that runs its
    /// target alone, as a debugger's does. A document alone is a target when it has one cell
    /// with a value.
    pub async fn open_single(chart: &str) -> Result<(Session, Outcome), String> {
        let (selections, values) = (BTreeMap::new(), BTreeMap::new());
        Self::open_with(
            chart,
            true,
            selections,
            values,
            Scheduled::default(),
            None,
            None,
        )
        .await
    }

    /// Opens the project of `chart`, as [`Session::open`] does, or as [`Session::open_single`]
    /// for `single`, with the clauses `selections` of its selections, the values `variables`
    /// of its variables, the values and the rows `scheduled` of its statements with a
    /// schedule, and `events`, the log of the events of a session before it, which the project
    /// reads in place of a new log.
    async fn open_with(
        chart: &str,
        single: bool,
        selections: BTreeMap<String, Vec<Clause>>,
        variables: BTreeMap<String, ScalarValue>,
        scheduled: Scheduled,
        events: Option<EventLog>,
        replay: Option<&Arc<Replay>>,
    ) -> Result<(Session, Outcome), String> {
        let loaded = match single {
            true => load(chart).await.map(|target| (target, false)),
            false => {
                let ctx = match replay {
                    Some(replay) => SessionContext::new_with_config(replay.config()),
                    None => SessionContext::new(),
                };
                load_for_window(chart, ctx).await
            }
        };
        let (target, alone) = loaded.map_err(|failure| match failure {
            Failure::Usage(error) => error,
            Failure::Reports(reports) => lines(&reports).join("\n"),
        })?;
        if let Some(events) = events {
            let set = target.loader.set_events(events).await;
            set.map_err(|error| error.to_string())?;
        }
        let mut session = Session {
            chart: chart.to_string(),
            initial: replay.map(|_| BTreeMap::new()),
            target,
            selections,
            variables,
            live: None,
            alone,
            single,
            column: None,
            focus: None,
            scheduled,
            rows: Vec::new(),
        };
        let outcome = session.run().await;
        Ok((session, outcome))
    }

    /// The focus of the runs of the graph: the latest that a chart of the window reported.
    pub fn focus(&self) -> Option<&Focus> {
        self.focus.as_ref().map(|(_, focus)| focus)
    }

    /// Takes the foci that the charts of the window reported, each with the id of its chart:
    /// the selection that is about to move there, or `None` when none is, which clears the
    /// focus only when that chart holds it, so a report that the pointer left one chart does
    /// not clear the focus of the chart that it entered. When the latest focus is new and the
    /// graph reads its selection, the graph runs once with it, so that the cells of the focus
    /// are ready before the first move. That run changes no rows, so it gives the window
    /// nothing.
    pub async fn focused(&mut self, reports: Vec<(u64, Option<Focus>)>) {
        let before = self.focus().cloned();
        for (chart, focus) in reports {
            match focus {
                Some(focus) => self.focus = Some((chart, focus)),
                None => {
                    if self.focus.as_ref().is_some_and(|(held, _)| *held == chart) {
                        self.focus = None;
                    }
                }
            }
        }
        let Some(focus) = self.focus().filter(|focus| before.as_ref() != Some(focus)) else {
            return;
        };
        let live = match &self.column {
            Some(shown) => shown.live.as_ref(),
            None => self.live.as_ref().map(|(live, _)| live),
        };
        if let Some(live) = live.filter(|live| live.reads.contains(&focus.selection)) {
            // A run that fails here fails again at the next change, which reports it.
            let _ = (live.graph)
                .run(&self.selections, &self.variables, Some(focus))
                .await;
        }
    }

    /// What the changes `changes` of the gestures on the charts do to the chart, by the
    /// selections that their brushes wrote and the variables that their widgets set. New clauses
    /// of a selection that the graph of the chart reads, and a new value of a variable that its
    /// rows depend on, run the graph again, with the clauses of the selections and the values of
    /// the variables. Another change does nothing, since the charts restyle by their selections
    /// and the widgets show their values on their own. A table without charts follows no change.
    pub async fn gestured(&mut self, changes: Vec<ChartChange>) -> Option<Outcome> {
        self.pass(changes, Vec::new(), None).await
    }

    /// The live graph of the last run: of its column, or of its one result.
    pub(crate) fn graph(&self) -> Option<&ChartGraph> {
        let live = match &self.column {
            Some(shown) => shown.live.as_ref(),
            None => self.live.as_ref().map(|(live, _)| live),
        };
        live.map(|live| &live.graph)
    }

    /// Widget values can advance without another graph run when no rows depend on them.
    pub(crate) fn widget_values(&self) -> &BTreeMap<String, ScalarValue> {
        &self.variables
    }

    pub(crate) fn clauses(&self) -> &BTreeMap<String, Vec<Clause>> {
        &self.selections
    }

    /// Whether the graph of the last run reads the events of its charts, so the window captures
    /// them and gives their frames to [`Session::pushed`]. A table without charts has no graph,
    /// so it follows no event.
    pub fn reads_events(&self) -> bool {
        self.graph().is_some_and(ChartGraph::reads_events)
    }

    /// When the graph of the last run next wants a tick of its statements with a schedule: at
    /// each frame of the window, or at a time on the clock of the window's ticks. A graph
    /// without such a statement wants none, and a table without charts has no graph. The
    /// window asks again after each tick and after each change of the chart's files.
    pub fn next_tick(&self) -> Option<NextTick> {
        self.graph().and_then(ChartGraph::next_tick)
    }

    /// What the frames `frames` of the events of the window's charts do to the chart, in the
    /// order of their capture: each goes to the log of the project through the graph, and
    /// when one changed a table that the graph reads, the graph runs again, once, as after a
    /// gesture. Frames that change no such table do nothing, and so do the frames of a session
    /// without a graph. The log holds through the edits of the chart's files, and through a
    /// project that opens again.
    pub async fn pushed(&mut self, frames: Vec<RecordBatch>) -> Option<Outcome> {
        self.ticked(frames, None).await
    }

    /// What a tick of the statements with a schedule at the time `at` does to the chart,
    /// after the frames `frames` of the events that the window held, which go to the graph
    /// first, as [`Session::pushed`] gives them. `at` is a time on the clock of the window's
    /// ticks, and without one the frames go to the graph and no statement runs. The graph
    /// runs the statements that are due at the time, and when one gave its variable another
    /// value or its table other rows, or a frame changed a table that the graph reads, the
    /// graph runs again, once. A run that gives the rows of the run before shows nothing, as
    /// a tick whose values come out the same does.
    pub async fn ticked(
        &mut self,
        frames: Vec<RecordBatch>,
        at: Option<Duration>,
    ) -> Option<Outcome> {
        self.pass(Vec::new(), frames, at).await
    }

    /// Apply the reports of one pass, append its events, then tick with the new inputs.
    /// Only the final state of the pass is visible to the charts.
    pub async fn pass(
        &mut self,
        changes: Vec<ChartChange>,
        frames: Vec<RecordBatch>,
        at: Option<Duration>,
    ) -> Option<Outcome> {
        let mut selections = BTreeSet::new();
        let mut variables = BTreeSet::new();
        for change in changes {
            for (name, clauses) in change.selections {
                selections.insert(name.clone());
                self.selections.insert(name, clauses);
            }
            for (name, value) in change.variables {
                let value = match avenger_sql::analysis::widget_value(&name, &value) {
                    Ok(value) => value,
                    Err(error) => return Some(Outcome::Failed(vec![error])),
                };
                if self.variables.get(&name) != Some(&value) {
                    variables.insert(name.clone());
                    self.variables.insert(name, value);
                }
            }
        }
        let mut changed = false;
        if let Some(graph) = self.graph() {
            // The frames that waited for the pass are one push, which the graph's queries take once.
            if !frames.is_empty() {
                match graph.push_frames(frames).await {
                    Ok(pushed) => changed |= pushed,
                    Err(error) => return Some(Outcome::Failed(failed(self.target.failure(error)))),
                }
            }
            if let Some(at) = at {
                let ticked = graph.tick(at, &self.selections, &self.variables);
                match ticked.await {
                    Ok(ticked) => changed |= ticked,
                    Err(error) => return Some(Outcome::Failed(failed(self.target.failure(error)))),
                }
            }
        }
        if !changed && selections.is_empty() && variables.is_empty() {
            return None;
        }
        if self.column.is_some() {
            return self.column_gestured(&selections, &variables, changed).await;
        }
        let (live, _) = self.live.as_ref()?;
        if changed || live.follows(&selections, &variables) {
            self.run_again().await
        } else {
            None
        }
    }

    /// What new clauses of the selections `selections`, new values of the variables
    /// `variables`, and for `pushed`, new events in a table of the graph, do to the column: the
    /// sections with charts whose rows a run of the graph changed, and the sections of tables
    /// that read one of the names, planned again.
    async fn column_gestured(
        &mut self,
        selections: &BTreeSet<String>,
        variables: &BTreeSet<String>,
        pushed: bool,
    ) -> Option<Outcome> {
        let mut shown = self.column.take()?;
        let mut sections = Vec::new();
        if let Some(live) =
            (shown.live.as_ref()).filter(|live| pushed || live.follows(selections, variables))
        {
            let ran = match live
                .graph
                .run(&self.selections, &self.variables, self.focus())
                .await
            {
                Ok(ran) => ran,
                Err(error) => {
                    self.column = Some(shown);
                    return Some(Outcome::Failed(failed(self.target.failure(error))));
                }
            };
            for (charted, rows) in shown.charts.iter_mut().zip(ran) {
                if rows != charted.rows {
                    let section = self.charted(&charted.schema, rows.clone());
                    sections.push((charted.key.clone(), section));
                    charted.rows = rows;
                }
            }
        }
        for tabled in &shown.tables {
            let reads = !selections.is_disjoint(&tabled.reads)
                || !variables.is_disjoint(&tabled.variable_reads);
            if reads {
                let section = self.tabled(&tabled.unit, None).await;
                sections.push((tabled.key.clone(), section));
            }
        }
        self.column = Some(shown);
        (!sections.is_empty()).then_some(Outcome::Sections(sections))
    }

    /// Runs the graph `live` of the chart with the clauses of the selections and the values of
    /// the variables, and gives the rows of the chart. It builds no plan of the script and cuts
    /// no graph: the graph binds the clauses and the values in the plans that it holds, and
    /// plans the nodes that run again.
    async fn graph_rows(&self, live: &Live) -> Result<Vec<RecordBatch>, Outcome> {
        let ran = live
            .graph
            .run(&self.selections, &self.variables, self.focus())
            .await;
        match ran {
            Ok(mut charts) => Ok(charts.remove(0)),
            Err(error) => Err(Outcome::Failed(failed(self.target.failure(error)))),
        }
    }

    /// The outcome of the rows `batches` of the chart, whose query has the schema `schema`.
    fn shown(&self, schema: &SchemaRef, batches: Vec<RecordBatch>) -> Outcome {
        match self.charted(schema, batches) {
            Section::Ran(result) => Outcome::Ran(result),
            Section::Failed(errors) => Outcome::Failed(errors),
            Section::Rows(rows) => Outcome::Rows(rows),
        }
    }

    /// Runs the graph of the one result again, after a gesture, a frame of events, or a tick.
    /// A run that gives the rows of the run before gives the window nothing.
    async fn run_again(&mut self) -> Option<Outcome> {
        let (live, schema) = self.live.as_ref()?;
        let rows = match self.graph_rows(live).await {
            Ok(rows) => rows,
            Err(outcome) => return Some(outcome),
        };
        if rows == self.rows {
            return None;
        }
        let outcome = self.shown(schema, rows.clone());
        self.rows = rows;
        Some(outcome)
    }

    /// The result of the rows `batches` that a graph gave of a query of the schema `schema`.
    fn charted(&self, schema: &SchemaRef, batches: Vec<RecordBatch>) -> Section {
        // The graph plans before a run binds its variables, so its batches say of nulls what
        // the query's frame may not: the schema of the result is that of its rows.
        let schema = (batches.first()).map_or_else(|| schema.clone(), |batch| batch.schema());
        match QueryResult::new(schema, batches) {
            Ok(result) => Section::Ran(Arc::new(result)),
            Err(error) => Section::Failed(lines(&[self.target.report(error.to_string())])),
        }
    }

    /// The rows of the table without charts of `unit`, a unit of the target's file, with the
    /// clauses of the selections and the values of the variables: of `query`, its plan when
    /// its rows depend on no variable that has a value, or else of a plan with the values.
    async fn tabled(&mut self, unit: &Unit, query: Option<ChartQuery>) -> Section {
        let query = match query {
            Some(query)
                if self
                    .variables
                    .keys()
                    .all(|name| !query.variable_reads().contains(name)) =>
            {
                query
            }
            _ => {
                let overrides: Overrides = (self.variables.iter())
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect();
                let aimed = self.target.aimed();
                self.target.point(unit);
                let planned = plan_target_with(&self.target, &overrides).await;
                self.target.aim_again(aimed);
                match planned {
                    Ok(Planned::Query(query)) => *query,
                    Err(failure) => return Section::Failed(failed(failure)),
                }
            }
        };
        match query.with_clauses(&self.selections).await {
            Ok(query) => Section::Rows(Arc::new(FrameRows {
                frame: query.into_frame(),
            })),
            Err(error) => Section::Failed(failed(self.target.failure(error))),
        }
    }

    /// The project directory watched by this window.
    pub fn watched_directory(&self) -> PathBuf {
        self.target.root.clone()
    }

    /// The chart's target: its project, its text, and its file.
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }

    pub(crate) fn target_mut(&mut self) -> &mut Target {
        &mut self.target
    }

    /// The files of the project.
    pub fn files(&self) -> &ProjectFiles {
        &self.target.files
    }

    /// The stylesheet of the project, as it loaded.
    pub fn stylesheet(&self) -> &ProjectStylesheet {
        &self.target.stylesheet
    }

    /// The window's title of the chart: its file, with the line of its statement, its cell, and
    /// what its statement shows, or the file's name for a file alone.
    pub fn title(&self) -> String {
        match self.alone {
            true => self.target.display_name(),
            false => self.target.title(),
        }
    }

    /// The chart's file on disk.
    pub fn file(&self) -> &Path {
        &self.target.file
    }

    /// Runs the chart, with the units of its file that change it and that it changes, as the module
    /// describes. A graph that does not build fails the run.
    pub async fn run(&mut self) -> Outcome {
        // The graph of this run starts from what the graph before held of its schedules.
        if let Some(graph) = self.graph().cloned() {
            self.scheduled.extend(graph.scheduled().await);
        }
        self.live = None;
        let units = match self.single {
            true => Vec::new(),
            false => self.target.units(),
        };
        let Some(own) = self.target.unit(&units).filter(|_| !self.single) else {
            let planned = plan_target(&self.target).await;
            return self.run_one(planned).await;
        };
        // The plan of each unit, which tells the names that it writes and that it reads.
        let aimed = self.target.aimed();
        let mut planned = Vec::with_capacity(units.len());
        for unit in &units {
            self.target.point(unit);
            planned.push(plan_target(&self.target).await);
        }
        self.target.aim_again(aimed);
        let names: Vec<_> = (planned.iter())
            .map(|planned| match planned {
                Ok(Planned::Query(query)) => Some(query.shared_names()),
                _ => None,
            })
            .collect();
        // While a unit of the column of the run before does not plan, the column keeps its
        // units, since the names that linked them are unknown.
        let before = |index: &usize| {
            (self.column.as_ref()).is_some_and(|shown| shown.keys.contains(&units[*index].key))
        };
        let members: Vec<usize> = match self.alone {
            true => (0..units.len()).collect(),
            false => {
                let mut members: BTreeSet<usize> =
                    connected_queries(&names, own).into_iter().collect();
                if (0..units.len()).any(|index| before(&index) && names[index].is_none()) {
                    members.extend((0..units.len()).filter(before));
                }
                members.into_iter().collect()
            }
        };
        if members.len() < 2 {
            return self.run_one(planned.swap_remove(own)).await;
        }
        self.run_column(&units, own, members, planned).await
    }

    /// Runs the target alone, from `planned`, its plan: a result with charts runs from the live
    /// graph of its query, which this builds, and a table without charts reads its rows as the
    /// window scrolls, so a large table never collects.
    async fn run_one(&mut self, planned: Result<Planned, Failure>) -> Outcome {
        let query = match planned {
            Ok(Planned::Query(query)) => query,
            Err(failure) => return Outcome::Failed(failed(failure)),
        };
        let schema = query.schema();
        if !(schema.fields().iter()).any(|field| is_chart_field(field)) {
            self.column = None;
            return outcome(&self.target, Planned::Query(query)).await;
        }
        if let Some(initial) = &mut self.initial {
            initial.extend(
                query
                    .initial_values()
                    .map(|(k, v)| (k.to_string(), v.clone())),
            );
        }
        let graph = match query.chart_graph() {
            Ok(graph) => graph,
            Err(error) => return Outcome::Failed(failed(self.target.failure(error))),
        };
        if let Err(outcome) = self.prepare_graph(&graph).await {
            return outcome;
        }
        let live = Live::new(graph);
        let outcome = match self.graph_rows(&live).await {
            Ok(rows) => {
                self.rows = rows.clone();
                self.shown(&schema, rows)
            }
            Err(outcome) => outcome,
        };
        self.live = Some((live, schema));
        if !matches!(outcome, Outcome::Failed(_)) {
            self.column = None;
        }
        outcome
    }

    async fn prepare_graph(&mut self, graph: &ChartGraph) -> Result<(), Outcome> {
        self.fit_variables(graph);
        graph.set_scheduled(&self.scheduled).await;
        // Replay opens on frame zero. Give the first tick its time before run()
        // can start the schedules without a time, so periods start at zero too.
        if self.initial.is_some() {
            graph
                .tick(Duration::ZERO, &self.selections, &self.variables)
                .await
                .map_err(|error| Outcome::Failed(failed(self.target.failure(error))))?;
        }
        Ok(())
    }

    /// Drops the values of the variables that do not fit the variables of `graph`. A value of
    /// another type than its variable is the value of a widget of an earlier text, whose
    /// `DECLARE` an edit changed. The run would take the first value of the variable in its
    /// place, and the widget of the new chart shows that value, so the session keeps the value
    /// no longer: an edit that brings the type back starts from the `DEFAULT` too.
    fn fit_variables(&mut self, graph: &ChartGraph) {
        for variable in graph.variables() {
            let declared = variable.value.data_type();
            let fits = (self.variables.get(&variable.name))
                .is_none_or(|value| variable_value(value, &declared).is_some());
            if !fits {
                self.variables.remove(&variable.name);
            }
        }
    }

    /// Runs the units at `members` of `units`, the units of the target's file, from `planned`,
    /// the plan of each unit, as a column: the charts from one live graph, and each table
    /// without charts from its frame. `own` is the unit of the target.
    async fn run_column(
        &mut self,
        units: &[Unit],
        own: usize,
        members: Vec<usize>,
        mut planned: Vec<Result<Planned, Failure>>,
    ) -> Outcome {
        let mut sections: Vec<Option<Section>> = vec![None; members.len()];
        let (mut charts, mut tables) = (Vec::new(), Vec::new());
        for (place, index) in members.iter().enumerate() {
            let failure = Failure::Usage("the unit has no plan".to_string());
            match std::mem::replace(&mut planned[*index], Err(failure)) {
                Ok(Planned::Query(query)) => {
                    let schema = query.schema();
                    match (schema.fields().iter()).any(|field| is_chart_field(field)) {
                        true => charts.push((place, *query)),
                        false => tables.push((place, *query)),
                    }
                }
                Err(failure) => sections[place] = Some(Section::Failed(failed(failure))),
            }
        }
        // One graph of the charts, whose run gives the rows of each.
        let (queries, places): (Vec<ChartQuery>, Vec<usize>) = charts
            .into_iter()
            .map(|(place, query)| (query, place))
            .unzip();
        let mut live = None;
        let mut charted = Vec::with_capacity(queries.len());
        if !queries.is_empty() {
            if let Some(initial) = &mut self.initial {
                for query in &queries {
                    initial.extend(
                        query
                            .initial_values()
                            .map(|(k, v)| (k.to_string(), v.clone())),
                    );
                }
            }
            let graph = match ChartQuery::chart_graph_of(&queries) {
                Ok(graph) => graph,
                Err(error) => return Outcome::Failed(failed(self.target.failure(error))),
            };
            if let Err(outcome) = self.prepare_graph(&graph).await {
                return outcome;
            }
            let ran = match (graph.run(&self.selections, &self.variables, self.focus())).await {
                Ok(ran) => ran,
                Err(error) => return Outcome::Failed(failed(self.target.failure(error))),
            };
            for ((query, place), rows) in queries.iter().zip(&places).zip(ran) {
                let schema = query.schema();
                sections[*place] = Some(self.charted(&schema, rows.clone()));
                charted.push(Charted {
                    key: units[members[*place]].key.clone(),
                    schema,
                    rows,
                });
            }
            live = Some(Live::new(graph));
        }
        let mut tabled = Vec::with_capacity(tables.len());
        for (place, query) in tables {
            let unit = &units[members[place]];
            tabled.push(Tabled {
                key: unit.key.clone(),
                unit: unit.clone(),
                reads: query.reads(),
                variable_reads: query.variable_reads().clone(),
            });
            sections[place] = Some(self.tabled(unit, Some(query)).await);
        }
        let section = |index: usize| {
            let unit = &units[index];
            ColumnItem::Section(ColumnSection {
                key: unit.key.clone(),
                caption: unit.caption.clone(),
            })
        };
        let outline = match &self.target.document {
            // The headings of the document that lead to the cells of the column.
            Some(document) => {
                let cells: Vec<usize> = (members.iter())
                    .filter_map(|index| units[*index].cell)
                    .collect();
                (document.outline(&cells).into_iter())
                    .filter_map(|item| match item {
                        OutlineItem::Heading(index) => {
                            let heading = &document.headings[index];
                            Some(ColumnItem::Heading {
                                level: heading.level,
                                text: heading.text.clone(),
                            })
                        }
                        OutlineItem::Cell(cell) => (members.iter())
                            .find(|index| units[**index].cell == Some(cell))
                            .map(|index| section(*index)),
                    })
                    .collect()
            }
            None => members.iter().map(|index| section(*index)).collect(),
        };
        let keys = |index: &usize| units[*index].key.clone();
        self.column = Some(Shown {
            keys: members.iter().map(keys).collect(),
            charts: charted,
            live,
            tables: tabled,
        });
        Outcome::Column(Column {
            outline,
            opened: (!self.alone).then(|| units[own].key.clone()),
            sections: (members.iter().map(keys))
                .zip(sections.into_iter().flatten())
                .collect(),
        })
    }

    /// Opens the project again and runs the chart, as after its manifest changes.
    async fn reopen(&mut self) -> Vec<Outcome> {
        // A target at a line opens at its statement's line now.
        if let (Ok((file, Some(_))), Some(line)) = (split_line(&self.chart), self.target.line) {
            self.chart = format!("{file}:{line}");
        }
        let (selections, variables) = (self.selections.clone(), self.variables.clone());
        let mut scheduled = self.scheduled.clone();
        if let Some(graph) = self.graph().cloned() {
            scheduled.extend(graph.scheduled().await);
        }
        // The project that opens reads the log of this one, so its charts keep their events.
        let events = Some(self.target.loader.events().await);
        let opened = Session::open_with(
            &self.chart,
            self.single,
            selections,
            variables,
            scheduled,
            events,
            None,
        );
        match opened.await {
            Ok((session, outcome)) => {
                let restyled = Outcome::Restyled(session.target.stylesheet.clone());
                *self = session;
                vec![restyled, outcome]
            }
            Err(error) => vec![Outcome::Failed(vec![error])],
        }
    }

    /// What the changes of the files at `paths`, canonical paths on disk, do to the chart, in
    /// order: none, a restyle, a run, or both.
    pub async fn changed(&mut self, paths: &[PathBuf]) -> Vec<Outcome> {
        let root = self.target.root.clone();
        if paths
            .iter()
            .any(|path| path.starts_with(&root) && path.ends_with(MANIFEST))
        {
            return self.reopen().await;
        }
        let (mut run, mut restyle) = (false, false);
        let mut relist_styles = false;
        let mut data = Vec::new();
        let mut changes = Vec::new();
        let mut reading = Vec::new();
        for path in paths {
            if *path == self.target.file {
                let before = self
                    .target
                    .analysis
                    .project()
                    .document(&self.target.script)
                    .and_then(|doc| style_edit(doc.parse()));
                if let Err(error) = self.own_text_changed(path) {
                    return vec![Outcome::Failed(vec![error])];
                }
                let after = self
                    .target
                    .analysis
                    .project()
                    .document(&self.target.script)
                    .and_then(|doc| style_edit(doc.parse()));
                restyle |= self.target.stylesheet.script_entry.is_some()
                    || before
                        .iter()
                        .chain(&after)
                        .any(|(imports, _)| !imports.is_empty());
                let only_styles = self.target.document.is_none()
                    && before.zip(after).is_some_and(
                        |((old_styles, old_sql), (new_styles, new_sql))| {
                            old_styles != new_styles && old_sql == new_sql
                        },
                    );
                run |= !only_styles;
                continue;
            }
            match watched(&root, &self.target.files, path) {
                Some(Watched::Project(relative)) => {
                    match self.target.files.manifest().role(&relative) {
                        Some(Role::Module(_)) => {
                            let Ok(text) = std::fs::read_to_string(path) else {
                                // A module that went away changes the
                                // project's files.
                                return self.reopen().await;
                            };
                            let target = &mut self.target;
                            match target.loader.reload(&relative, text.clone()).await {
                                Ok((tables, state)) => {
                                    target.analysis.project_mut().set_texts([(relative, text)]);
                                    target.analysis.apply(&state);
                                    changes.extend(tables);
                                }
                                // A new module, which the loader lacks, changes the
                                // project's files.
                                Err(_) => return self.reopen().await,
                            }
                        }
                        Some(Role::Stylesheet) => {
                            restyle = true;
                            relist_styles |= self.target.files.stylesheets().contains(&relative)
                                != path.is_file();
                        }
                        _ => {}
                    }
                }
                Some(Watched::Data(relative)) => data.push(relative),
                None => {}
            }
        }
        if !data.is_empty() {
            if let Some((reload, state)) = self.target.loader.reload_files(&data).await {
                self.target.analysis.apply(&state);
                reading.extend(reload.charts);
            }
        }
        if relist_styles {
            // Reload the listing once per burst. Reopening the session would
            // needlessly redraw samples and reset the running graph.
            match ProjectFiles::open(self.target.files.source().clone()).await {
                Ok(files) => {
                    self.target
                        .analysis
                        .project_mut()
                        .set_styles(&files.manifest().style.root, files.stylesheets());
                    self.target.files = files;
                }
                Err(error) => return vec![Outcome::StyleFailed(error.to_string())],
            }
        }
        let target = &self.target;
        if !changes.is_empty() || !reading.is_empty() {
            let chart = [(target.path.as_str(), target.text.as_str())];
            run |= !charts_to_run(chart, &changes, &reading).is_empty();
        }
        let mut outcomes = Vec::new();
        if restyle {
            let styles = match target.analysis.project().document(&target.script) {
                Some(doc) => {
                    let imports = avenger_sql::analysis::stylesheet_imports(&doc.root());
                    target
                        .files
                        .check_styles(imports)
                        .await
                        .and_then(avenger_sql_project::CheckedStyles::for_render)
                }
                None => target.files.load_script_styles(&target.text).await,
            };
            match styles {
                Ok(stylesheet) => {
                    self.target.stylesheet = stylesheet.clone();
                    outcomes.push(Outcome::Restyled(stylesheet));
                }
                Err(error) => outcomes.push(Outcome::StyleFailed(error.to_string())),
            }
        }
        if run {
            outcomes.push(self.run().await);
        }
        outcomes
    }

    /// Reads the chart's own file again: a script, whose statement is found again by its key, so
    /// it follows edits around it, or the document of a cell, whose statement is found again as
    /// the target names it: a cell's value by its label or its number, or the statement at a
    /// line.
    fn own_text_changed(&mut self, path: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let target = &mut self.target;
        // A key that finds no statement keeps the statement before, so a later run runs it.
        let before = (target.path.clone(), target.text.clone());
        match &target.document {
            None => {
                let project = target.analysis.project_mut();
                project.set_texts([(target.script.clone(), text.clone())]);
                target.path = target.script.clone();
                target.text = text;
            }
            Some(_) => {
                let document = Qmd::parse(text.as_str());
                let pick = target.moved_pick(&document)?;
                let aim = cell_aim(&document, &target.display_name(), &pick)?;
                target.analysis.set_document(&target.script, Some(text));
                target.document = Some(document);
                target.pick = Some(pick);
                target.retarget(aim);
                return Ok(());
            }
        }
        if let Err(error) = target.point_again() {
            (target.path, target.text) = before;
            return Err(error);
        }
        Ok(())
    }
}

/// What the window shows of `planned`, the rows of `target`'s text, unrun: a result with charts
/// collects, through the project's store of results, and a table without charts reads its rows
/// from their frame as the window scrolls, so a large table never collects.
pub(crate) async fn outcome(target: &Target, planned: Planned) -> Outcome {
    let charts = (planned.frame().schema().fields().iter()).any(|field| is_chart_field(field));
    if !charts {
        let frame = planned.into_frame();
        return Outcome::Rows(Arc::new(FrameRows { frame }));
    }
    match collect_target(target, planned).await {
        Ok(result) => Outcome::Ran(Arc::new(result)),
        Err(Failure::Reports(reports)) => Outcome::Failed(lines(&reports)),
        Err(Failure::Usage(error)) => Outcome::Failed(vec![error]),
    }
}

/// The lines of the errors of `failure`, as [`lines`] gives the lines of reports.
fn failed(failure: Failure) -> Vec<String> {
    match failure {
        Failure::Reports(reports) => lines(&reports),
        Failure::Usage(error) => vec![error],
    }
}

/// The lines of `reports`, as `check` prints the first line of each: `path:line:column:
/// severity: message`, with the path relative to the current directory under it.
pub(crate) fn lines(reports: &[Report]) -> Vec<String> {
    let current = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .unwrap_or_default();
    (reports.iter())
        .map(|report| {
            let path = report.path.strip_prefix(&current).unwrap_or(&report.path);
            let place = match &report.range {
                Some(range) => format!(":{}:{}", range.start.line, range.start.column),
                None => String::new(),
            };
            let severity = match report.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            format!("{}{place}: {severity}: {}", path.display(), report.message)
        })
        .collect()
}

/// The rows of a chart script's frame, which a window reads a page at a time: one run of the
/// frame's query read forward, and its count beside it.
struct FrameRows {
    frame: DataFrame,
}

impl RowSource for FrameRows {
    fn schema(&self) -> SchemaRef {
        self.frame.schema().inner().clone()
    }

    fn count(&self) -> LocalBoxFuture<'static, Result<usize, String>> {
        let frame = self.frame.clone();
        Box::pin(async move { frame.count().await.map_err(|error| error.to_string()) })
    }

    fn stream(&self) -> RowStream {
        let frame = self.frame.clone();
        Box::pin(async move {
            let stream = (frame.execute_stream().await).map_err(|error| error.to_string())?;
            Ok(stream
                .map(|batch| batch.map_err(|error| error.to_string()))
                .boxed_local())
        })
    }
}
