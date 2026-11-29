//! The chart of a window, without the window: its project, loaded as `render` loads it, its runs,
//! and what each change of the project's files does to it. A change of the chart's own text runs
//! it again, and a change of a data script whose statement the window shows loads the script
//! again first. A change of a data script or a module loads it again, and runs the chart again when
//! a table that it reads changed or it imports a module. A change of a data file loads the data
//! scripts that read it, and runs the chart again on the same terms. A change of a stylesheet
//! restyles the chart without running it, and a change of the manifest opens the project again.
//! A change of another chart does nothing.
//!
//! A window follows its brushes and its widgets through the live graph of its chart, as a page
//! follows them through the baked graph. A run of the chart plans its query, builds the graph of
//! the query, and runs the graph. A brush that writes a selection that the graph reads, and a
//! widget that sets a variable that the rows of the graph depend on, directly or through a
//! `SET`, run the graph again with the clauses of the selections and the values of the variables:
//! the run builds no plan of the script and no graph, and it computes each `SET` and `DEFAULT` that
//! reads the variable again. A result without a chart is a table, which holds no brush and no
//! widget: it builds no graph and follows no change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use avenger_chart::results::QueryResult;
use avenger_query_graph::chart_graph::ChartGraph;
use avenger_sql_project::{
    charts_to_run,
    qmd::Qmd,
    watch::{watched, Watched},
    ProjectStylesheet, Role, MANIFEST,
};

use avenger_chart::results::is_chart_field;
use avenger_chart_app::ChartChange;
use avenger_results_egui::{RowSource, RowStream};
use avenger_selection::Clause;
use avenger_sql::analysis::variable_value;
use datafusion::{arrow::datatypes::SchemaRef, common::ScalarValue, dataframe::DataFrame};
use futures::{future::LocalBoxFuture, StreamExt};

use crate::render::{cell_aim, collect_target, load, plan_target, Failure, Planned, Target};
use crate::report::{Report, Severity};
use crate::statement::split_line;

/// What a change did to the chart.
pub enum Outcome {
    /// The chart ran, with its result, which has charts.
    Ran(Arc<QueryResult>),
    /// The chart planned a table without charts, whose rows read as the window shows them.
    Rows(Arc<dyn RowSource>),
    /// The chart did not run, with its errors, each a line as `check` prints it, so the window
    /// keeps the result before.
    Failed(Vec<String>),
    /// The project's stylesheets changed, with their new load.
    Restyled(ProjectStylesheet),
}

/// The chart of a window: the chart's name, as the command took it, its loaded project, the
/// clauses of its selections, as the brushes of its charts wrote them, the values of its
/// variables, as the widgets of its charts set them, and the live graph of its chart, which its
/// runs run with them.
pub struct Session {
    chart: String,
    target: Target,
    /// The clauses of each selection that a chart's brush wrote, which every run keeps, through
    /// the edits of the chart's files.
    selections: BTreeMap<String, Vec<Clause>>,
    /// The value of each variable that a chart's widget set, by the variable's name, which every
    /// run binds in place of the variable's `DEFAULT`, through the edits of the chart's files. A
    /// run takes the values of the variables that the widgets of its script set, and no others.
    variables: BTreeMap<String, ScalarValue>,
    /// The live graph of the chart of the last run, or `None` for a table without charts, for a
    /// data script's step, and after a run that failed.
    live: Option<Live>,
}

/// The live graph of a chart, as a window keeps it between the changes of the chart's files.
struct Live {
    graph: ChartGraph,
    /// The schema of the chart's query, of a result without rows.
    schema: SchemaRef,
    /// The selections that the graph reads.
    reads: BTreeSet<String>,
    /// The variables that the rows of the graph depend on.
    variable_reads: BTreeSet<String>,
}

impl Session {
    /// Opens the project of `chart`, a chart script, `doc.qmd#NAME`, or the statement at a line
    /// of either as `FILE:LINE`, and runs the chart. A chart whose project does not open fails,
    /// and a chart with errors opens with them.
    pub async fn open(chart: &str) -> Result<(Session, Outcome), String> {
        Self::open_with(chart, BTreeMap::new(), BTreeMap::new()).await
    }

    /// Opens the project of `chart`, as [`Session::open`] does, with the clauses `selections` of
    /// its selections and the values `variables` of its variables.
    async fn open_with(
        chart: &str,
        selections: BTreeMap<String, Vec<Clause>>,
        variables: BTreeMap<String, ScalarValue>,
    ) -> Result<(Session, Outcome), String> {
        let target = load(chart).await.map_err(|failure| match failure {
            Failure::Usage(error) => error,
            Failure::Reports(reports) => lines(&reports).join("\n"),
        })?;
        let mut session = Session {
            chart: chart.to_string(),
            target,
            selections,
            variables,
            live: None,
        };
        let outcome = session.run().await;
        Ok((session, outcome))
    }

    /// What the changes `changes` of the gestures on the charts do to the chart, by the
    /// selections that their brushes wrote and the variables that their widgets set. New clauses
    /// of a selection that the graph of the chart reads, and a new value of a variable that its
    /// rows depend on, run the graph again, with the clauses of the selections and the values of
    /// the variables. Another change does nothing, since the charts restyle by their selections
    /// and the widgets show their values on their own. A table without charts follows no change.
    pub async fn gestured(&mut self, changes: Vec<ChartChange>) -> Option<Outcome> {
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
        let live = self.live.as_ref()?;
        let reads =
            !selections.is_disjoint(&live.reads) || !variables.is_disjoint(&live.variable_reads);
        match reads {
            true => Some(self.run_graph(live).await),
            false => None,
        }
    }

    /// Runs the graph `live` of the chart with the clauses of the selections and the values of
    /// the variables. It builds no plan of the script and cuts no graph: the graph binds the
    /// clauses and the values in the plans that it holds, and plans the nodes that run again.
    async fn run_graph(&self, live: &Live) -> Outcome {
        let failed = |failure| match failure {
            Failure::Reports(reports) => Outcome::Failed(lines(&reports)),
            Failure::Usage(error) => Outcome::Failed(vec![error]),
        };
        let ran = live.graph.run(&self.selections, &self.variables).await;
        let batches = match ran {
            Ok(mut charts) => charts.remove(0),
            Err(error) => return failed(self.target.failure(error)),
        };
        // The graph plans before a run binds its variables, so its batches say of nulls what
        // the query's frame may not: the schema of the result is that of its rows.
        let schema = (batches.first()).map_or_else(|| live.schema.clone(), |batch| batch.schema());
        match QueryResult::new(schema, batches) {
            Ok(result) => Outcome::Ran(Arc::new(result)),
            Err(error) => failed(Failure::Reports(vec![self
                .target
                .report(error.to_string())])),
        }
    }

    /// The directory that the window watches: the project's root, or the directory of a loose
    /// file.
    pub fn watched_directory(&self) -> PathBuf {
        match &self.target.root {
            Some(root) => root.clone(),
            None => {
                (self.target.file.parent()).map_or_else(|| PathBuf::from("."), Path::to_path_buf)
            }
        }
    }

    /// The chart's target: its project, its text, and its file.
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }

    pub(crate) fn target_mut(&mut self) -> &mut Target {
        &mut self.target
    }

    /// The stylesheet of the project, as it loaded.
    pub fn stylesheet(&self) -> &ProjectStylesheet {
        &self.target.stylesheet
    }

    /// The window's title of the chart: its file, with the line of its statement, its cell, and
    /// what its statement shows.
    pub fn title(&self) -> String {
        self.target.title()
    }

    /// The chart's file on disk.
    pub fn file(&self) -> &Path {
        &self.target.file
    }

    /// Runs the chart: a result with charts runs from the live graph of its query, which this
    /// builds, and a table without charts reads its rows as the window scrolls, so a large table
    /// never collects. A graph that does not build fails the run.
    pub async fn run(&mut self) -> Outcome {
        let failed = |failure| match failure {
            Failure::Reports(reports) => Outcome::Failed(lines(&reports)),
            Failure::Usage(error) => Outcome::Failed(vec![error]),
        };
        self.live = None;
        let query = match plan_target(&self.target).await {
            Ok(Planned::Query(query)) => query,
            Ok(planned) => return outcome(&self.target, planned).await,
            Err(failure) => return failed(failure),
        };
        let schema = query.schema();
        if !(schema.fields().iter()).any(|field| is_chart_field(field)) {
            return outcome(&self.target, Planned::Query(query)).await;
        }
        let graph = match query.chart_graph() {
            Ok(graph) => graph,
            Err(error) => return failed(self.target.failure(error)),
        };
        // A value of another type than its variable is the value of a widget of an earlier
        // text, whose `DECLARE` an edit changed. The run would take the first value of the
        // variable in its place, and the widget of the new chart shows that value, so the
        // session keeps the value no longer: an edit that brings the type back starts from the
        // `DEFAULT` too.
        for variable in graph.variables() {
            let declared = variable.value.data_type();
            let fits = (self.variables.get(&variable.name))
                .is_none_or(|value| variable_value(value, &declared).is_some());
            if !fits {
                self.variables.remove(&variable.name);
            }
        }
        let live = Live {
            reads: graph.reads(),
            variable_reads: graph.variable_reads(),
            graph,
            schema,
        };
        let outcome = self.run_graph(&live).await;
        self.live = Some(live);
        outcome
    }

    /// Opens the project again and runs the chart, as after its manifest changes.
    async fn reopen(&mut self) -> Vec<Outcome> {
        // A target at a line opens at its statement's line now.
        if let (Ok((file, Some(_))), Some(line)) = (split_line(&self.chart), self.target.line) {
            self.chart = format!("{file}:{line}");
        }
        let (selections, variables) = (self.selections.clone(), self.variables.clone());
        match Session::open_with(&self.chart, selections, variables).await {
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
        let Some(root) = self.target.root.clone() else {
            // A loose file is a project of one file, which opens again when it changes.
            return match paths.contains(&self.target.file) {
                true => self.reopen().await,
                false => Vec::new(),
            };
        };
        if paths.iter().any(|path| *path == root.join(MANIFEST)) {
            return self.reopen().await;
        }
        let (mut run, mut restyle) = (false, false);
        let mut data = Vec::new();
        let mut changes = Vec::new();
        let mut reading = Vec::new();
        for path in paths {
            if *path == self.target.file && self.target.data {
                // A data script's statement shows its table after the script loads again.
                let Ok(text) = std::fs::read_to_string(path) else {
                    return self.reopen().await;
                };
                let target = &mut self.target;
                match target.loader.reload(&target.script, text.clone()).await {
                    Ok((tables, state)) => {
                        let project = target.analysis.project_mut();
                        project.set_texts([(target.script.clone(), text.clone())]);
                        target.analysis.apply(&state);
                        changes.extend(tables);
                    }
                    Err(_) => return self.reopen().await,
                }
                match self.own_text_changed(path) {
                    Ok(()) => run = true,
                    Err(error) => return vec![Outcome::Failed(vec![error])],
                }
                continue;
            }
            if *path == self.target.file {
                match self.own_text_changed(path) {
                    Ok(()) => run = true,
                    Err(error) => return vec![Outcome::Failed(vec![error])],
                }
                continue;
            }
            match watched(&root, &self.target.files, path) {
                Some(Watched::Project(relative)) => {
                    match self.target.files.manifest().role(&relative) {
                        Ok(Some(Role::DataScript | Role::Module(_))) => {
                            let Ok(text) = std::fs::read_to_string(path) else {
                                // A data script or a module that went away changes the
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
                                // A new data script, which the loader lacks, changes the
                                // project's files.
                                Err(_) => return self.reopen().await,
                            }
                        }
                        Ok(Some(Role::Stylesheet)) => restyle = true,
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
                changes.extend(reload.tables);
                reading.extend(reload.charts);
            }
        }
        let target = &self.target;
        // A data script's statement runs again when a load changes a table, since a step builds
        // its table from the script and its files, which a chart's reads don't show.
        run |= target.data && !changes.is_empty();
        if !changes.is_empty() || !reading.is_empty() {
            let schema = target.loader.default_schema().await;
            let chart = [(target.path.as_str(), target.text.as_str())];
            run |= !charts_to_run(chart, &changes, &reading, &schema).is_empty();
        }
        let mut outcomes = Vec::new();
        if restyle {
            match target.files.load_stylesheet().await {
                Ok(stylesheet) => {
                    self.target.stylesheet = stylesheet.clone();
                    outcomes.push(Outcome::Restyled(stylesheet));
                }
                Err(error) => outcomes.push(Outcome::Failed(vec![error.to_string()])),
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
