//! `avenger render`: the chart of a chart script, or of a cell of a Quarto document, drawn to
//! PNG, SVG, or PDF by the chart app of `avenger view`, offscreen, with its widgets.
//!
//! The script runs through its project, and its
//! result decides the image: one row of one column of charts is that chart, and any other result
//! is a table, with a header of the column names, a row for each result row, each chart in its
//! cell, and the other columns as text, a row of text alone one line tall. `--size` is the size of a chart,
//! of the chart alone or of each cell of a table, and without it a chart takes its own size or
//! its natural size, and a table's columns and rows the largest natural sizes of their charts.
//! The image waits for the images of its charts, such as the tiles of a map, up to a timeout.

use avenger_sql::analysis::Overrides;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use avenger_chart::{
    results::{QueryResult, Shape},
    Chart,
};
use avenger_chart_app::{ChartApp, ChartUpdates};
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_common::canvas::CanvasDimensions;
use avenger_image::{ImageCache, ImageResolver};
use avenger_scenegraph::{
    marks::{group::SceneGroup, mark::SceneMark, rule::SceneRuleMark, text::SceneTextMark},
    scene_graph::SceneGraph,
};
use avenger_sql_language::FileRole;
use avenger_sql_project::{
    charts::label_engine,
    find_root,
    qmd::{is_document, Cell, Qmd},
    Analysis, ChartError, ChartQuery, Loader, Part, ProjectFiles, ProjectStylesheet, Role,
};
use avenger_style::{Cascade, ColorScheme, HostInputs, ParseOptions, Sheet, SourceId};
use avenger_typst_label::{LabelEngine, LabelOptions, LabelWidth, TextStyle};
use avenger_wgpu::canvas::{Canvas, CanvasConfig, PngCanvas};
use datafusion::{
    arrow::array::RecordBatch, common::DataFusionError, dataframe::DataFrame,
    prelude::SessionContext,
};

use crate::{
    cells,
    check::{failure_reports, first_line, part_reports, File, Place},
    images::ProjectImages,
    project::{load_files, targets},
    report::{Output, Report, Severity},
    statement::{at_line, by_key, cell_at_line, split_line, Script, Shows, Statement},
    Status,
};

/// The path in the analysis of the text that runs a statement other than a script's value, a
/// chart script of its own.
const STATEMENT_PATH: &str = "<statement>";

/// The path in a target's analysis of a part of its script that runs on its own, such as the rows
/// that enter an operator of its query, apart from [`STATEMENT_PATH`], which its statement keeps.
const PART_PATH: &str = "<part>";

/// The options of a render.
pub struct Options {
    /// The size of a chart, either side of which can be unset.
    pub size: [Option<f32>; 2],
    /// The pixel density of PNG.
    pub scale: f32,
    /// Opt in to WGPU for native PNG exports.
    pub wgpu: bool,
    /// The reader's color scheme, light or dark, with its background.
    pub color_scheme: ColorScheme,
    /// Draw on a transparent background, which the surface around the image shows through: a
    /// chart's own background is transparent unless the project's stylesheets set it, and the
    /// color scheme's background stays the stylesheets' `env(background)`.
    pub transparent: bool,
    /// A stylesheet after the project's.
    pub style: Option<PathBuf>,
    /// The modes of the chart to turn on.
    pub modes: Vec<String>,
    /// The cell of a table to render alone, as `ROW[.COLUMN]`.
    pub chart: Option<String>,
    /// The most rows of a table.
    pub rows: usize,
    /// How long to wait for the images of the charts.
    pub timeout: Duration,
    /// A multi-thread runtime, on which the chart apps prepare their charts, which the caller
    /// owns, since a runtime starts and ends outside the futures of others.
    pub runtime: tokio::runtime::Handle,
}

/// The format of an image, by the extension of its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Svg,
    Pdf,
}

impl Format {
    /// The format of the file `path`, by its extension.
    pub fn of(path: &Path) -> Result<Format, String> {
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        match extension.to_ascii_lowercase().as_str() {
            "png" => Ok(Format::Png),
            "svg" => Ok(Format::Svg),
            "pdf" => Ok(Format::Pdf),
            _ => Err(format!(
                "{}: the image is PNG, SVG, or PDF, by the extension `.png`, `.svg`, or `.pdf`",
                path.display()
            )),
        }
    }

    pub(crate) fn validate(self, options: &Options) -> Result<(), String> {
        if options.wgpu && self != Format::Png {
            return Err("`--wgpu` requires PNG output".into());
        }
        let scale = options.scale;
        if self == Format::Png && (!scale.is_finite() || scale <= 0.0) {
            return Err(format!(
                "PNG scale must be finite and positive, got {scale}"
            ));
        }
        Ok(())
    }

    fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Svg => "svg",
            Format::Pdf => "pdf",
        }
    }
}

/// Why a chart did not render: the reports of its errors, which fail the command, or an error
/// that keeps it from running.
pub(crate) enum Failure {
    Reports(Vec<Report>),
    Usage(String),
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Failure::Usage(error)
    }
}

/// Renders the chart `chart` to `out`.
pub async fn run(
    chart: &str,
    out: &Path,
    options: &Options,
    output: &Output,
) -> Result<Status, String> {
    let format = Format::of(out)?;
    format.validate(options)?;
    let rendered = async {
        let target = load(chart).await?;
        let renderer = Renderer::new(options, &target.files)?;
        let rendered = render_target(&target, out, format, options, &renderer).await;
        renderer.print_warnings();
        rendered
    };
    match rendered.await {
        Ok(()) => {
            output.written(&[out.to_path_buf()]);
            Ok(Status::Ok)
        }
        Err(Failure::Reports(reports)) => {
            output.diagnostics(reports);
            Ok(Status::Failed)
        }
        Err(Failure::Usage(error)) => Err(error),
    }
}

/// Renders every chart script and cell of the project of `path` into the directory `out`, one
/// file for each, named after its path, with `/` and `#` as `-`.
pub async fn run_all(
    path: &Path,
    out: &Path,
    format: Format,
    options: &Options,
    output: &Output,
) -> Result<Status, String> {
    format.validate(options)?;
    let canonical =
        std::fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let root = find_root(&canonical)
        .ok_or_else(|| avenger_sql_project::ProjectError::NotInProject(path.into()).to_string())?;
    let mut project = Project::open_root(&root).await?;
    let targets = targets(&project.files, &project.analysis);
    std::fs::create_dir_all(out).map_err(|error| format!("{}: {error}", out.display()))?;
    let renderer = Renderer::new(options, &project.files)?;
    let (mut written, mut reports) = (Vec::new(), Vec::new());
    for target in targets {
        let name = format!("{}.{}", target.replace(['/', '#'], "-"), format.extension());
        let file = out.join(name);
        let chart = root.join(&target).to_string_lossy().into_owned();
        let rendered = match project.aim(&chart) {
            Ok(aim) => match project.styles_for(&aim.script).await {
                Err(error) => Err(Failure::Usage(error)),
                Ok(()) => {
                    let target = aim.target(project);
                    let rendered = render_target(&target, &file, format, options, &renderer).await;
                    project = target.into_project();
                    rendered
                }
            },
            Err(failure) => Err(failure),
        };
        match rendered {
            Ok(()) => written.push(file),
            Err(Failure::Reports(failed)) => reports.extend(failed),
            Err(Failure::Usage(error)) => {
                let path = root.join(target.split('#').next().unwrap_or(&target));
                reports.push(Report::file(&path, Severity::Error, error, "render"));
            }
        }
    }
    renderer.print_warnings();
    output.written(&written);
    let failed = !reports.is_empty();
    output.diagnostics(reports);
    Ok(match failed {
        true => Status::Failed,
        false => Status::Ok,
    })
}

/// What every chart of a run shares: the label engine, the extra stylesheet, the image cache, whose
/// fetcher reads the path of a file from the image root of the project, the runtime that the chart
/// apps prepare their charts on, and the warnings of the charts' images.
pub(crate) struct Renderer {
    pub(crate) engine: LabelEngine,
    pub(crate) extra: Option<Sheet>,
    pub(crate) images: ImageCache,
    runtime: tokio::runtime::Handle,
    // Keep the URL after delivering its warning so later frames stay quiet.
    warnings: Mutex<BTreeMap<String, Option<String>>>,
}

impl Renderer {
    /// The renderer of the charts of the project of `files`.
    pub(crate) fn new(options: &Options, files: &ProjectFiles) -> Result<Renderer, String> {
        let extra = match &options.style {
            Some(path) => Some(load_sheet(path)?),
            None => None,
        };
        Ok(Renderer {
            engine: label_engine(),
            extra,
            images: ImageCache::with_options(ProjectImages::of(files)?.options()),
            runtime: options.runtime.clone(),
            warnings: Mutex::default(),
        })
    }

    /// Wait for all resources, including map tiles. Report failures only for
    /// external image marks, while the cache still holds the requested images.
    /// A timeout stops the renderer's refresh loop, but the scene can still draw.
    pub(crate) fn wait_for_images<'a>(
        &self,
        urls: &[&str],
        marks: impl IntoIterator<Item = &'a str>,
        timeout: Duration,
    ) -> bool {
        let result = self.images.wait(urls, timeout);
        for url in marks {
            if let Some(reason) = self.images.failure(url) {
                self.warn(url, &reason);
            } else if let Err(error) = &result {
                if error.pending.iter().any(|item| item == url) {
                    self.warn(url, &format!("timed out after {timeout:?}"));
                }
            }
        }
        result.is_ok()
    }

    /// A URL can occur in several cells or schemes, or fail differently on retry.
    fn warn(&self, url: &str, reason: &str) {
        self.warnings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(url.to_owned())
            .or_insert_with(|| Some(crate::images::warning(url, reason)));
    }

    /// The image mark warnings since the last call, once per URL.
    pub(crate) fn warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values_mut()
            .filter_map(Option::take)
            .collect()
    }

    /// Prints the warnings of the charts' images to the standard error.
    pub(crate) fn print_warnings(&self) {
        for warning in self.warnings() {
            eprintln!("warning: {warning}");
        }
    }
}

/// The stylesheet at `path`, alone, without imports of other files.
fn load_sheet(path: &Path) -> Result<Sheet, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    // Below the source ids that avenger-style reserves for its own stylesheets.
    let source = SourceId(u32::MAX - 5);
    let (sheet, diagnostics) = Sheet::load(&text, None, source, options, &mut no_files);
    if let Some(error) = diagnostics.first() {
        return Err(format!("{}: {}", path.display(), error.message));
    }
    Ok(sheet)
}

/// A chart script or a cell, ready to run: the analysis path of its text, the text, and its
/// file on disk, with the place of the text in the file.
pub(crate) struct Target {
    pub(crate) loader: Loader,
    pub(crate) analysis: Analysis,
    pub(crate) stylesheet: ProjectStylesheet,
    pub(crate) path: String,
    pub(crate) text: String,
    /// The path in the analysis of the target's file: its script, or its document, which a
    /// target's run keeps when it runs a statement at [`STATEMENT_PATH`].
    pub(crate) script: String,
    /// The file on disk, and for a cell, the text of its document.
    pub(crate) file: PathBuf,
    pub(crate) document: Option<Qmd>,
    pub(crate) cell: Option<usize>,
    /// The part of the text that the target runs: the last query of the text, or the query of
    /// the target's statement, with its cell.
    pub(crate) part: Part,
    /// For a cell, its document's script cut after its statement, whose stages a debugger
    /// runs, and how the target names it, which finds it again after the document changes.
    pub(crate) cut: Option<String>,
    pub(crate) pick: Option<Pick>,
    /// The files of the project, and its root on disk.
    pub(crate) files: ProjectFiles,
    pub(crate) root: PathBuf,
    /// The line of the file that the target names, from 1, and its statement, when the target
    /// names one as `FILE:LINE`.
    pub(crate) line: Option<usize>,
    pub(crate) statement: Option<Statement>,
}

impl Target {
    /// The project of the target, which another target can take.
    pub(crate) fn into_project(self) -> Project {
        Project {
            loader: self.loader,
            analysis: self.analysis,
            stylesheet: self.stylesheet,
            files: self.files,
            root: self.root,
        }
    }

    /// The report of the error `message` of the target: of its whole file, or of a cell's first
    /// line.
    pub(crate) fn report(&self, message: String) -> Report {
        match (&self.document, self.cell) {
            (Some(document), Some(index)) => {
                let line = first_line(&document.text, &document.cells[index]);
                Report::at(
                    &self.file,
                    &document.text,
                    line,
                    Severity::Error,
                    message,
                    "render",
                )
            }
            _ => Report::file(&self.file, Severity::Error, message, "render"),
        }
    }

    /// How the target of a cell names its statement in `document`, its document after a change: a
    /// cell's value as before, and a statement at a line at the same line of its cell, which keeps
    /// its label or its number, so the target follows edits around the cell.
    pub(crate) fn moved_pick(&self, document: &Qmd) -> Result<Pick, String> {
        let (Some(Pick::Line(line)), Some(old), Some(cell)) =
            (&self.pick, &self.document, self.cell())
        else {
            return Ok(self.pick.clone().unwrap_or(Pick::Only));
        };
        let line_of = |text: &str, offset: usize| text[..offset].matches('\n').count() + 1;
        let within = line - line_of(&old.text, cell.range.start);
        let name = self.cell_name().unwrap_or_else(|| "1".to_string());
        let (_, moved) = (document.cell(&name))
            .ok_or_else(|| format!("`{}` has no cell `{name}` any more", self.display_name()))?;
        Ok(Pick::Line(
            line_of(&document.text, moved.range.start) + within,
        ))
    }

    /// Points the target of a cell at what `aim` runs in its document, after the document
    /// changed.
    pub(crate) fn retarget(&mut self, aim: CellAim) {
        self.cell = Some(aim.cell);
        self.cut = Some(aim.cut);
        self.show(aim.statement);
    }

    /// Points the target at its statement again, by the statement's key, after its text changed:
    /// its script's text, or its cell's. The target's line follows the statement.
    pub(crate) fn point_again(&mut self) -> Result<(), String> {
        let Some(statement) = &self.statement else {
            return Ok(());
        };
        let script = self.script_kind();
        let file = self.display_name();
        let statement = by_key(&self.text, &statement.key, 0, script, &file)?;
        self.show(statement);
        Ok(())
    }

    /// Shows the statement `statement` of the target's script. A query runs as a part of the
    /// script: the query with what it reads, at the script's path. A statement that makes a
    /// table runs a text of its own at [`STATEMENT_PATH`]: the script cut after the statement,
    /// with a query of the table.
    pub(crate) fn show(&mut self, statement: Statement) {
        let cell = (self.document.as_ref().zip(self.cell))
            .and_then(|(document, cell)| cells::cell_range(document, cell));
        match &statement.shows {
            Shows::Value | Shows::Query(_) => {
                if let Some(document) = &self.document {
                    self.text = document.script.text.clone();
                }
                self.path = self.script.clone();
                self.part = Part {
                    statement: Some(statement.range),
                    cell,
                };
            }
            Shows::Table(_) => {
                // The text of a cell's statement is its document's script, whose cells can
                // start with `DECLARE`s.
                let role = (self.document.as_ref()).map(|document| FileRole::Cells {
                    cells: document.script.cell_starts(),
                });
                let text = statement.text(self.cut.as_deref().unwrap_or(&self.text));
                let project = self.analysis.project_mut();
                project.add(
                    STATEMENT_PATH,
                    role.unwrap_or(FileRole::Chart),
                    text.as_str(),
                );
                self.path = STATEMENT_PATH.to_string();
                self.text = text;
                self.part = Part {
                    statement: None,
                    cell,
                };
            }
        }
        self.line = Some(statement.line);
        self.statement = Some(statement);
    }

    /// Only SQL-written selections require a coordinated producer pass.
    pub(crate) fn has_writers(&self) -> bool {
        self.analysis
            .project()
            .document(&self.script)
            .and_then(|doc| doc.analysis())
            .is_some_and(|analysis| {
                analysis
                    .statements
                    .iter()
                    .any(|s| matches!(s.plan, avenger_sql::analysis::StatementPlan::Clause(_)))
            })
    }

    /// The units of the target's file, in order: the cells of its document that have values,
    /// or the queries of its chart script.
    pub(crate) fn units(&self) -> Vec<Unit> {
        let Some(document) = &self.document else {
            let queries = crate::statement::queries(self.source());
            return (queries.into_iter().enumerate())
                .map(|(index, statement)| Unit {
                    key: format!("query {}", index + 1),
                    caption: None,
                    cell: None,
                    cut: None,
                    statement,
                })
                .collect();
        };
        let name = self.display_name();
        let mut units: Vec<Unit> = Vec::new();
        for (index, cell) in document.cells.iter().enumerate() {
            let number = (index + 1).to_string();
            let Ok(aim) = cell_aim(document, &name, &Pick::Name(number.clone())) else {
                continue;
            };
            // A label that another cell has names no one cell.
            let label = (cell.options.label.clone())
                .filter(|label| units.iter().all(|unit| unit.key != *label));
            units.push(Unit {
                key: label.unwrap_or(format!("cell {number}")),
                caption: cell.options.fig_cap.clone(),
                cell: Some(aim.cell),
                cut: Some(aim.cut),
                statement: aim.statement,
            });
        }
        units
    }

    /// The index among `units`, the units of the target's file, of the unit that the target
    /// runs, or `None` for a target whose statement is no unit: a statement that makes a table,
    /// or a query of a cell that is not the value of the cell. A chart script without a
    /// statement runs its value, its last query.
    pub(crate) fn unit(&self, units: &[Unit]) -> Option<usize> {
        match &self.statement {
            None => units.len().checked_sub(1),
            Some(statement) => units
                .iter()
                .position(|unit| unit.cell == self.cell && unit.statement.range == statement.range),
        }
    }

    /// Points the target at `unit`, a unit of its file, which the target then runs.
    pub(crate) fn point(&mut self, unit: &Unit) {
        self.cell = unit.cell;
        self.cut = unit.cut.clone();
        self.show(unit.statement.clone());
    }

    /// What the target runs, which [`Target::aim_again`] gives it again after it ran other
    /// units of its file.
    pub(crate) fn aimed(&self) -> Aimed {
        Aimed {
            path: self.path.clone(),
            text: self.text.clone(),
            part: self.part,
            cut: self.cut.clone(),
            cell: self.cell,
            line: self.line,
            statement: self.statement.clone(),
        }
    }

    /// Points the target at `place` again.
    pub(crate) fn aim_again(&mut self, place: Aimed) {
        self.path = place.path;
        self.text = place.text;
        self.part = place.part;
        self.cut = place.cut;
        self.cell = place.cell;
        self.line = place.line;
        self.statement = place.statement;
    }

    /// The kind of the target's script.
    pub(crate) fn script_kind(&self) -> Script {
        Script::Chart
    }

    pub(crate) fn display_name(&self) -> String {
        self.script.clone()
    }

    /// The name of the target's cell, its label, or its number from 1, which finds it again after
    /// its document changes.
    pub(crate) fn cell_name(&self) -> Option<String> {
        let index = self.cell?;
        let cell = self.cell()?;
        Some((cell.options.label.clone()).unwrap_or_else(|| (index + 1).to_string()))
    }

    /// The window's title of the target: its file, with the line of its statement, its cell, and
    /// what its statement shows, as `overview.av.qmd:40 · cell 2 · query 1`.
    pub(crate) fn title(&self) -> String {
        let line = self.line.map(|line| format!(":{line}")).unwrap_or_default();
        let mut parts = vec![format!("{}{line}", self.display_name())];
        parts.extend(self.cell_name().map(|name| format!("cell {name}")));
        if let (Some(_), Some(statement)) = (self.line, &self.statement) {
            parts.push(statement.shows.describe());
        }
        parts.join(" · ")
    }

    /// The reports of the error `error` of a run of the target, at their places in its file.
    pub(crate) fn failure(&self, error: DataFusionError) -> Failure {
        let place = |offset| self.to_file(offset);
        Failure::Reports(failure_reports(&error, &self.on_disk(&place)))
    }

    /// Maps an offset in a script or a cell back to the source file.
    fn to_file(&self, offset: usize) -> usize {
        match (&self.document, &self.statement) {
            (Some(document), _) => document.script.to_document(offset),
            (None, _) => offset,
        }
    }

    /// The reports of a cell's errors `reports`, or when one is of an earlier cell that the
    /// cell's statement reads, one report at the cell's first line that names that cell and the
    /// error's line, since the errors that follow in the cell are that error's.
    fn earlier(&self, reports: Vec<Report>) -> Vec<Report> {
        let (Some(document), Some(cell)) = (&self.document, self.cell) else {
            return reports;
        };
        let script = &document.script;
        let cell_of = |report: &Report| {
            let range = report.range.as_ref()?;
            script.cell_at(script.to_script(range.bytes.0)?)
        };
        let earlier = (reports.iter()).find_map(|report| {
            let other = cell_of(report).filter(|other| *other != cell)?;
            (report.severity == Severity::Error).then_some((report, other))
        });
        let Some((earlier, other)) = earlier else {
            return reports;
        };
        let line = earlier.range.as_ref().map_or(0, |range| range.start.line);
        let message = format!(
            "the cell reads cell {}, whose statement at line {line} has an error: {}",
            other + 1,
            earlier.message
        );
        vec![self.report(message)]
    }

    /// The cell of the target, for a cell of a document.
    fn cell(&self) -> Option<&Cell> {
        (self.document.as_ref().zip(self.cell)).map(|(document, index)| &document.cells[index])
    }

    /// The text of the target's script in the analysis, which a statement's run keeps.
    fn source(&self) -> &str {
        (self.analysis.project().document(&self.script))
            .map_or(self.text.as_str(), |document| document.text())
    }

    /// The text of the target's script, whose statements a statement's run runs: the script's,
    /// or for a cell, its document's script cut after the cell's statement.
    pub(crate) fn script_text(&self) -> String {
        match &self.cut {
            Some(cut) => cut.clone(),
            None => self.source().to_string(),
        }
    }

    /// The range of the target's cell in its document's script.
    pub(crate) fn cell_range(&self) -> Option<avenger_sql_syntax::TextRange> {
        let (document, cell) = self.document.as_ref().zip(self.cell)?;
        cells::cell_range(document, cell)
    }

    /// The file on disk of the target, whose reports `check` places with `place`.
    fn on_disk<'a>(&'a self, place: Place<'a>) -> File<'a> {
        let text = match &self.document {
            Some(document) => document.text.as_str(),
            None => self.source(),
        };
        File {
            path: &self.file,
            text,
            place,
            first_line: self.cell().map(|cell| first_line(text, cell)),
        }
    }
}

/// Checks the target as `check` does, runs its chart script, and gives its result, or the reports
/// of its errors.
pub(crate) async fn run_target(target: &Target) -> Result<QueryResult, Failure> {
    collect_target(target, plan_target(target).await?).await
}

/// A unit of a target's file, which a window shows as a section of a column: the value of a
/// cell of a document, or a query of a chart script.
#[derive(Clone, Debug)]
pub(crate) struct Unit {
    /// What finds the unit again after its file changes: the label of its cell, or the cell's
    /// number, or the ordinal of its query.
    pub(crate) key: String,
    /// The caption of its cell.
    pub(crate) caption: Option<String>,
    /// Its cell, for a unit of a document.
    pub(crate) cell: Option<usize>,
    cut: Option<String>,
    statement: Statement,
}

/// What a target runs: see [`Target::aimed`].
pub(crate) struct Aimed {
    path: String,
    text: String,
    part: Part,
    cut: Option<String>,
    cell: Option<usize>,
    line: Option<usize>,
    statement: Option<Statement>,
}

/// A target query that the host can inspect before collecting its rows.
#[derive(Clone, Debug)]
pub(crate) enum Planned {
    Query(Box<ChartQuery>),
}

impl Planned {
    /// The rows as a frame, unrun, which a host reads to limit, explain, or stream them.
    pub(crate) fn frame(&self) -> &DataFrame {
        match self {
            Planned::Query(query) => query.frame(),
        }
    }

    pub(crate) fn into_frame(self) -> DataFrame {
        match self {
            Planned::Query(query) => (*query).into_frame(),
        }
    }

    /// The rows, collected through the project's store for a chart script's query.
    pub(crate) async fn collect(&self) -> datafusion::common::Result<Vec<RecordBatch>> {
        match self {
            Planned::Query(query) => query.collect().await,
        }
    }
}

/// Runs the planned rows `planned` of the target, and gives its result, or the reports of its
/// errors.
pub(crate) async fn collect_target(
    target: &Target,
    planned: Planned,
) -> Result<QueryResult, Failure> {
    // The columns come from the query's schema, so a result without rows still has its header.
    let schema = planned.frame().schema().inner().clone();
    let batches = (planned.collect().await).map_err(|error| target.failure(error))?;
    QueryResult::new(schema, batches)
        .map_err(|error| Failure::Reports(vec![target.report(error.to_string())]))
}

/// Checks the target as `check` does, and gives the rows of its chart script, unrun, or the
/// reports of its errors. [`Target::failure`] gives the reports of an error of their run.
pub(crate) async fn plan_target(target: &Target) -> Result<Planned, Failure> {
    plan_target_with(target, &Overrides::new()).await
}

/// The rows of the target, as [`plan_target`] gives them, where the variables that `overrides`
/// names take its values in place of their own, as the values that a window's widgets set.
pub(crate) async fn plan_target_with(
    target: &Target,
    overrides: &Overrides,
) -> Result<Planned, Failure> {
    plan_chart(target, &target.path, &target.text, target.part, overrides).await
}

/// Checks `text`, a chart script that a stage of the target's script runs, such as the rows that
/// enter an operator of its query, and gives the rows of its last query, unrun, or the reports of
/// its errors. The text is the target's script cut at the stage, so it keeps the offsets of the
/// script, and its reports have their places in the file. The variables that `overrides` names
/// take its values in place of their own.
pub(crate) async fn plan_text(
    target: &mut Target,
    text: &str,
    overrides: &Overrides,
) -> Result<Planned, Failure> {
    let role = (target.document.as_ref()).map(|document| FileRole::Cells {
        cells: document.script.cell_starts(),
    });
    let project = target.analysis.project_mut();
    project.add(PART_PATH, role.unwrap_or(FileRole::Chart), text);
    let part = Part {
        statement: None,
        cell: target.cell_range(),
    };
    plan_chart(target, PART_PATH, text, part, overrides).await
}

/// The variables of `text`, a chart script that runs a part of the target's script, and their
/// values as its last query reads them, or the reports of an error of their run.
pub(crate) async fn text_variables(
    target: &Target,
    text: &str,
    overrides: &Overrides,
) -> Result<Vec<(String, datafusion::common::ScalarValue)>, Failure> {
    let variables = target
        .loader
        .chart_variables(PART_PATH, text, overrides)
        .await;
    variables.map_err(|error| target.failure(error))
}

/// Gives the rows of the part `part` of the chart script `text` at `path` of the target's
/// analysis, unrun, or the reports of the errors of the part, as `check` reports them. An error
/// of a statement that is no statement of the part does not stop it. The variables that
/// `overrides` names take its values in place of their own.
async fn plan_chart(
    target: &Target,
    path: &str,
    text: &str,
    part: Part,
    overrides: &Overrides,
) -> Result<Planned, Failure> {
    check_part(target, path, text, part).await?;
    let query = target.loader.run_part(path, text, part, overrides).await;
    match query {
        Ok(query) => Ok(Planned::Query(Box::new(query))),
        Err(ChartError::Run(error)) => Err(target.failure(error)),
    }
}

async fn check_part(target: &Target, path: &str, text: &str, part: Part) -> Result<(), Failure> {
    let loader = &target.loader;
    // The errors of the part, as `check` reports them, keep it from running.
    let place = |offset| target.to_file(offset);
    let file = target.on_disk(&place);
    let ranges = (loader.part_text(path, text, part).await).map_err(|e| target.failure(e))?;
    let reports = part_reports(&target.analysis, path, text, &ranges, &file);
    if (reports.iter()).any(|report| report.severity == Severity::Error) {
        return Err(Failure::Reports(target.earlier(reports)));
    }
    Ok(())
}

/// Plan valid units together so a producer shared by several cells runs once.
/// Keep independent diagnostics for units that cannot join the binding.
pub(crate) async fn plan_units(
    target: &mut Target,
    units: &[Unit],
) -> Vec<Result<Planned, Failure>> {
    let aimed = target.aimed();
    if !target.has_writers() {
        let mut plans = Vec::with_capacity(units.len());
        for unit in units {
            target.point(unit);
            plans.push(plan_target(target).await);
        }
        target.aim_again(aimed);
        return plans;
    }
    let mut checked = Vec::with_capacity(units.len());
    for unit in units {
        target.point(unit);
        let check = check_part(target, &target.path, &target.text, target.part).await;
        checked.push(check.map(|_| target.part));
    }
    target.aim_again(aimed);

    let overrides = Overrides::new();
    let mut parts: Vec<_> = checked
        .iter()
        .filter_map(|p| p.as_ref().ok().copied())
        .collect();
    let mut bound = target
        .loader
        .run_parts(&target.path, &target.text, &parts, &overrides)
        .await;
    if bound.is_err() {
        // Isolate run errors, then rebind the survivors together. Independently
        // planned readers could otherwise publish different samples.
        parts.clear();
        for (unit, check) in units.iter().zip(&mut checked) {
            let Ok(&part) = check.as_ref() else { continue };
            if let Err(ChartError::Run(error)) = target
                .loader
                .run_part(&target.path, &target.text, part, &overrides)
                .await
            {
                let aimed = target.aimed();
                target.point(unit);
                *check = Err(target.failure(error));
                target.aim_again(aimed);
            } else {
                parts.push(part);
            }
        }
        bound = target
            .loader
            .run_parts(&target.path, &target.text, &parts, &overrides)
            .await;
    }
    match bound {
        Ok(queries) => {
            let mut queries = queries.into_iter();
            checked
                .into_iter()
                .map(|check| {
                    check.map(|_| {
                        Planned::Query(Box::new(queries.next().expect("one query per part")))
                    })
                })
                .collect()
        }
        Err(ChartError::Run(error)) => checked
            .into_iter()
            .map(|check| check.and_then(|_| Err(Failure::Usage(error.to_string()))))
            .collect(),
    }
}

/// Renders the target `target` to the file `out`, in the format `format`.
async fn render_target(
    target: &Target,
    out: &Path,
    format: Format,
    options: &Options,
    renderer: &Renderer,
) -> Result<(), Failure> {
    let image = image(target, format, options, renderer).await?;
    std::fs::write(out, image.bytes).map_err(|e| Failure::Usage(format!("{}: {e}", out.display())))
}

/// An image of a target: its bytes, and its size in CSS pixels, which for a PNG is its size in
/// pixels over its density.
pub(crate) struct Image {
    pub(crate) bytes: Vec<u8>,
    pub(crate) size: [f32; 2],
}

/// Runs the target `target` and draws its result in the format `format`, one chart alone or a
/// table of its rows.
pub(crate) async fn image(
    target: &Target,
    format: Format,
    options: &Options,
    renderer: &Renderer,
) -> Result<Image, Failure> {
    let planned = plan_target(target).await?;
    if matches!(
        &planned,
        Planned::Query(query) if query.viewport_subscription().is_active()
    ) {
        return settle_static_image(target, format, options, renderer).await;
    }
    let result = collect_target(target, planned).await?;
    result_image(target, &result, format, options, renderer).await
}

async fn settle_static_image(
    target: &Target,
    format: Format,
    options: &Options,
    renderer: &Renderer,
) -> Result<Image, Failure> {
    use avenger_chart::events::frame;
    use avenger_chart_app::{viewport_oscillation_warning, MAX_SETTLE_PASSES};

    let mut spec = target.file.to_string_lossy().into_owned();
    if let Some(cell) = target.cell_name() {
        spec.push('#');
        spec.push_str(&cell);
    } else if let Some(line) = target.line {
        spec.push(':');
        spec.push_str(&line.to_string());
    }
    let clock = avenger_query_graph::ReplayClock::new(avenger_common::time::UNIX_EPOCH.into());
    let events = avenger_streaming::EventQueue::new(avenger_chart::events::schema())
        .map_err(|error| error.to_string())?;
    let (mut session, outcome) = crate::view::Session::open_replay(&spec, &clock, events).await?;
    let mut current = match outcome {
        crate::view::Outcome::Ran(result) => result,
        crate::view::Outcome::Failed(errors) => return Err(Failure::Usage(errors.join("\n"))),
        _ => {
            return result_image(
                target,
                &run_target(target).await?,
                format,
                options,
                renderer,
            )
            .await
        }
    };
    let Some(first_chart) = current.chart(0, 0).cloned() else {
        return result_image(target, &current, format, options, renderer).await;
    };
    let sheets = target.stylesheet.sheet.iter().chain(&renderer.extra);
    let cascade = avenger_style::chart_cascade(
        options.color_scheme.background(),
        options.transparent,
        sheets,
    );
    let size = match options.size {
        [Some(w), Some(h)] => [w, h],
        sides => natural_size(&first_chart, &cascade, options, renderer, sides)?,
    };
    let updates = ChartUpdates::new();
    updates.capture_events(true);
    updates.set_viewport_subscription(session.viewport_subscription());
    let pixel_ratio = if matches!(format, Format::Png) {
        options.scale
    } else {
        1.0
    };
    updates.set_pixel_ratio(pixel_ratio);
    updates.set_preferences(options.color_scheme.preferences());
    for mode in &options.modes {
        updates.set_mode(mode.clone(), true);
    }
    let mut app = ChartApp::new(first_chart, cascade, renderer.engine.clone())
        .images(renderer.images.clone())
        .updates(&updates)
        .size(size)
        .build()
        .await
        .map_err(|error| error.to_string())?
        .with_runtime(renderer.runtime.clone())
        .map_err(|error| error.to_string())?;
    let now = std::time::Instant::now();
    app.refresh_at(now).await;
    for pass in 0..=MAX_SETTLE_PASSES {
        let vp_rows = app.state_mut().take_viewport_events();
        if vp_rows.is_empty() {
            break;
        }
        if pass == MAX_SETTLE_PASSES {
            let mut ids = std::collections::BTreeSet::new();
            for row in &vp_rows {
                if let Some(id) = &row.mark_id {
                    ids.insert(id.clone());
                }
            }
            let ids: Vec<String> = ids.into_iter().collect();
            eprintln!("warning: {}", viewport_oscillation_warning(&ids));
            break;
        }
        if let Some(outcome) = session.pushed(vec![frame(&vp_rows)]).await {
            match outcome {
                crate::view::Outcome::Ran(result) => {
                    current = result;
                    if let Some(next_chart) = current.chart(0, 0).cloned() {
                        updates.send(
                            avenger_chart_app::ChartUpdate::new(next_chart)
                                .layout(avenger_chart_app::Layout::Hold),
                        );
                        let deadline = std::time::Instant::now()
                            .checked_add(options.timeout)
                            .ok_or_else(|| Failure::Usage("timeout out of range".into()))?;
                        updates.settle(deadline);
                        app.refresh_at(now).await;
                    }
                }
                crate::view::Outcome::Failed(errors) => {
                    return Err(Failure::Usage(errors.join("\n")));
                }
                _ => {}
            }
        }
    }
    result_image(target, &current, format, options, renderer).await
}

/// Draws `result`, the result of the target `target`, in the format `format`, one chart alone or a
/// table of its rows, so a result that runs once draws in each color scheme.
pub(crate) async fn result_image(
    target: &Target,
    result: &QueryResult,
    format: Format,
    options: &Options,
    renderer: &Renderer,
) -> Result<Image, Failure> {
    let sheets = target.stylesheet.sheet.iter().chain(&renderer.extra);
    let cascade = avenger_style::chart_cascade(
        options.color_scheme.background(),
        options.transparent,
        sheets,
    );
    let single = (result.shape() == Shape::Chart)
        .then(|| result.chart(0, 0))
        .flatten();
    let scene = match (&options.chart, single) {
        (Some(picked), _) => {
            let chart = pick(result, picked)
                .map_err(|error| Failure::Reports(vec![target.report(error)]))?;
            chart_scene(chart.clone(), &cascade, options, renderer, options.size).await?
        }
        (None, Some(chart)) => {
            chart_scene(chart.clone(), &cascade, options, renderer, options.size).await?
        }
        (None, None) => table_scene(result, &cascade, options, renderer).await?,
    };
    let bytes = draw(&scene, format, options, renderer)
        .await
        .map_err(Failure::Usage)?;
    Ok(Image {
        bytes,
        size: [scene.width, scene.height],
    })
}

/// Loads the project of the chart `chart`, a path of a chart script or `doc.av.qmd#NAME`, and finds its text. A target at a line,
/// `FILE:LINE`, names the statement at a line of a script or of a document's cell.
pub(crate) async fn load(chart: &str) -> Result<Target, Failure> {
    load_in(chart, crate::execution_session(Default::default())).await
}

pub(crate) async fn load_in(chart: &str, session: SessionContext) -> Result<Target, Failure> {
    let (file, line) = split_line(chart)?;
    let (file, _) = split_name(file);
    let file = std::fs::canonicalize(file).map_err(|error| format!("{file}: {error}"))?;
    let project = Project::open_in(&file, line.is_some(), None, session).await?;
    Ok(project.aim(chart)?.target(project))
}

/// Loads the project of the chart `chart` for a window, as [`load`] does, and tells whether
/// `chart` names a file alone, without a cell and without a line. A window shows every query of
/// such a file, so a document alone is a target, whose statement is the value of its first cell
/// that has one.
pub(crate) async fn load_for_window(
    chart: &str,
    session: SessionContext,
) -> Result<(Target, bool), Failure> {
    let (path, line) = split_line(chart)?;
    let (path, name) = split_name(path);
    let alone = line.is_none() && name.is_none();
    let file = std::fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
    let project = Project::open_in(&file, line.is_some(), None, session).await?;
    let target = project.aim_with(chart, Pick::First)?.target(project);
    Ok((target, alone))
}

/// The file and the name of a cell, `#NAME`, of a target's path.
fn split_name(chart: &str) -> (&str, Option<&str>) {
    match chart.rsplit_once('#') {
        Some((document, name)) if is_document(document) => (document, Some(name)),
        _ => (chart, None),
    }
}

/// A batch reuses the loaded modules across targets. Each script selects
/// its own stylesheets before rendering.
pub(crate) struct Project {
    pub(crate) loader: Loader,
    pub(crate) analysis: Analysis,
    pub(crate) stylesheet: ProjectStylesheet,
    pub(crate) files: ProjectFiles,
    /// The root of the project on disk.
    pub(crate) root: PathBuf,
}

impl Project {
    /// A Quarto request supplies the current document text in place of its text on disk.
    pub(crate) async fn open(
        file: &Path,
        statement: bool,
        text: Option<String>,
    ) -> Result<Project, String> {
        Self::open_in(
            file,
            statement,
            text,
            crate::execution_session(Default::default()),
        )
        .await
    }

    async fn open_in(
        file: &Path,
        statement: bool,
        text: Option<String>,
        session: SessionContext,
    ) -> Result<Project, String> {
        let root = find_root(file).ok_or_else(|| {
            avenger_sql_project::ProjectError::NotInProject(file.into()).to_string()
        })?;
        let files =
            (ProjectFiles::find(&root).await).map_err(|e| format!("{}: {e}", root.display()))?;
        let relative = relative(&root, file);
        match files.manifest().role(&relative) {
            Some(role @ (Role::ChartScript | Role::Document)) => {
                let mut project = Project::load(files, root, session).await?;
                if let (Some(text), Role::Document) = (text, role) {
                    project.analysis.set_document(&relative, Some(text));
                }
                project
                    .styles_for(&relative)
                    .await
                    .map_err(|error| format!("{relative}: {error}"))?;
                Ok(project)
            }
            Some(Role::Module(_)) if statement => Err(format!(
                "{}: a statement of a module is no target",
                file.display()
            )),
            _ => Err(format!(
                "{}: expected a project script (.av.sql) or document (.av.qmd)",
                file.display()
            )),
        }
    }

    async fn styles_for(&mut self, path: &str) -> Result<(), String> {
        let imports = self
            .analysis
            .project()
            .document(path)
            .map(|doc| avenger_sql::analysis::stylesheet_imports(&doc.root()))
            .unwrap_or_default();
        self.stylesheet = self
            .files
            .check_styles(imports)
            .await
            .and_then(avenger_sql_project::CheckedStyles::for_render)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Loads the project whose root is `root`.
    pub(crate) async fn open_root(root: &Path) -> Result<Project, String> {
        let files =
            (ProjectFiles::find(root).await).map_err(|e| format!("{}: {e}", root.display()))?;
        Project::load(
            files,
            root.to_path_buf(),
            crate::execution_session(Default::default()),
        )
        .await
    }

    async fn load(
        files: ProjectFiles,
        root: PathBuf,
        session: SessionContext,
    ) -> Result<Project, String> {
        let (analysis, loader, _) = load_files(&files, session).await?;
        let stylesheet = files.load_stylesheet().await.map_err(|e| e.to_string())?;
        Ok(Project {
            loader,
            analysis,
            stylesheet,
            files,
            root,
        })
    }

    /// The path in the project of the file `file`, a canonical path, or `None` for a file that
    /// the project doesn't hold.
    fn path_of(&self, file: &Path) -> Option<String> {
        file.starts_with(&self.root)
            .then(|| relative(&self.root, file))
    }

    /// What the target of the chart `chart`, as [`load`] names it, runs in the project: its
    /// script, its cell, and the statement of its line, or the reason that `chart` is no target
    /// of the project.
    pub(crate) fn aim(&self, chart: &str) -> Result<Aim, Failure> {
        self.aim_with(chart, Pick::Only)
    }

    /// What the target of `chart` runs, as [`Project::aim`], where a document that `chart`
    /// names alone, without a cell and without a line, runs the cell that `alone` picks.
    pub(crate) fn aim_with(&self, chart: &str, alone: Pick) -> Result<Aim, Failure> {
        let (chart, line) = split_line(chart)?;
        let (path, name) = split_name(chart);
        if let (Some(name), Some(_)) = (name, line) {
            return Err(Failure::Usage(format!(
                "{chart}: a target names a cell by its line or as `#{name}`, not both"
            )));
        }
        let file = std::fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
        let relative = (self.path_of(&file))
            .ok_or_else(|| format!("{}: not a file of the project", file.display()))?;
        if let Some(document) = self.analysis.qmd(&relative) {
            let pick = match (name, line) {
                (_, Some(line)) => Pick::Line(line),
                (Some(name), None) => Pick::Name(name.to_string()),
                (None, None) => alone,
            };
            let aim =
                cell_aim(document, &file.display().to_string(), &pick).map_err(
                    |error| match line {
                        Some(line) => format!("{chart}:{line}: {error}"),
                        None => error,
                    },
                )?;
            return Ok(Aim {
                path: relative.clone(),
                text: document.script.text.clone(),
                script: relative,
                file,
                document: Some(document.clone()),
                cell: Some(aim.cell),
                cut: Some(aim.cut),
                pick: Some(pick),
                statement: Some(aim.statement),
            });
        }
        let path = relative.clone();
        let text = (self.analysis.project().document(&relative))
            .map(|document| document.text().to_string())
            .ok_or_else(|| format!("{}: not a chart script", file.display()))?;
        let statement = match line {
            Some(line) => {
                let script = Script::Chart;
                let statement = (at_line(&text, line, 0, script))
                    .map_err(|error| format!("{chart}:{line}: {error}"))?;
                Some(statement)
            }
            None => None,
        };
        Ok(Aim {
            path,
            text,
            script: relative,
            file,
            document: None,
            cell: None,
            cut: None,
            pick: None,
            statement,
        })
    }
}

/// How a target names the statement of a cell that it runs: the value of a cell by its number or
/// its label, the statement at a line, or the value of a document's one cell with a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    Name(String),
    Line(usize),
    Only,
    /// The value of the first cell that has one, of a target that names a document alone for
    /// a window, which shows every cell of the document.
    First,
}

/// What a target of a cell runs: the cell's index, the statement in the document's script, and
/// the script cut after the statement, in which the statement is the last.
pub(crate) struct CellAim {
    pub(crate) cell: usize,
    pub(crate) cut: String,
    pub(crate) statement: Statement,
}

impl CellAim {
    /// The part of the document's script that the aim runs: its statement, with its cell.
    pub(crate) fn part(&self, document: &Qmd) -> Part {
        Part {
            statement: Some(self.statement.range),
            cell: cells::cell_range(document, self.cell),
        }
    }
}

/// What the target that `pick` names in `document`, the file `file`, runs: a statement of a
/// cell, which runs as a part of the document's script.
pub(crate) fn cell_aim(document: &Qmd, file: &str, pick: &Pick) -> Result<CellAim, String> {
    let statements = cells::statements(document);
    let values: Vec<usize> = (0..document.cells.len())
        .filter(|index| cells::value(&statements, *index).is_some())
        .collect();
    let numbers = || {
        let numbers: Vec<String> = values.iter().map(|index| (index + 1).to_string()).collect();
        match numbers.is_empty() {
            true => "no cell has one".to_string(),
            false => format!("the cells with values are {}", numbers.join(", ")),
        }
    };
    let at = match pick {
        Pick::Name(name) => {
            let (index, _) = (document.cell(name))
                .ok_or_else(|| format!("{file}: no `{{avenger-sql}}` cell `{name}`"))?;
            cells::value(&statements, index).ok_or_else(|| {
                format!(
                    "{file}: cell `{name}` has no value, since it makes no query; {}",
                    numbers()
                )
            })?
        }
        Pick::Line(line) => {
            cell_at_line(document, *line)?;
            let statement = at_line(&document.script.text, *line, 0, Script::Chart)?;
            (statements.iter())
                .position(|at| at.start == statement.start)
                .ok_or_else(|| format!("no statement of a cell at line {line}"))?
        }
        Pick::First => match values.first() {
            Some(index) => cells::value(&statements, *index).expect("a cell with a value"),
            None => return Err(format!("{file}: no cell of the document has a value")),
        },
        Pick::Only => match values[..] {
            [index] => cells::value(&statements, index).expect("a cell with a value"),
            _ => {
                return Err(format!(
                    "{file}: the document has {} cells, and {}; name one as `#NUMBER` or \
                     `#LABEL`, or by a line as `:LINE`",
                    document.cells.len(),
                    numbers()
                ))
            }
        },
    };
    // The statement is the last of the script cut after it, so a query is the value of that
    // text, and its key finds it again as the value.
    let cut = document.script.text[..statements[at].end].to_string();
    let statement = Statement {
        range: statements[at].range,
        ..crate::statement::at_start(&cut, statements[at].start)?
    };
    Ok(CellAim {
        cell: statements[at].cell.expect("a statement of a cell"),
        cut,
        statement,
    })
}

/// What a target runs in its project: its path in the analysis and its text, its file, and the
/// statement of the line that it names.
pub(crate) struct Aim {
    path: String,
    text: String,
    script: String,
    file: PathBuf,
    document: Option<Qmd>,
    cell: Option<usize>,
    cut: Option<String>,
    pick: Option<Pick>,
    statement: Option<Statement>,
}

impl Aim {
    /// The target of the aim in `project`, which it takes.
    pub(crate) fn target(self, project: Project) -> Target {
        let mut target = Target {
            loader: project.loader,
            analysis: project.analysis,
            stylesheet: project.stylesheet,
            files: project.files,
            root: project.root,
            path: self.path,
            text: self.text,
            script: self.script,
            file: self.file,
            document: self.document,
            cell: self.cell,
            part: Part::default(),
            cut: self.cut,
            pick: self.pick,
            line: None,
            statement: None,
        };
        if let Some(statement) = self.statement {
            target.show(statement);
        }
        target
    }
}

/// The path of the file `file` under the project's root `root`, with `/` between its parts.
fn relative(root: &Path, file: &Path) -> String {
    (file.strip_prefix(root).ok())
        .and_then(|path| path.to_str())
        .map(|path| path.replace('\\', "/"))
        .unwrap_or_default()
}

/// A cell of a result, as a table shows it: a chart, a value as text, or a null.
enum Value<'a> {
    Chart(&'a Chart),
    Text(String),
    Null,
}

/// The cell of `result` at `row` and `column`.
fn value(result: &QueryResult, row: usize, column: usize) -> Value<'_> {
    match result.is_chart_column(column) {
        true => result.chart(row, column).map_or(Value::Null, Value::Chart),
        false => result
            .value_text(row, column)
            .map_or(Value::Null, Value::Text),
    }
}

/// The chart of `result` that `pick`, `ROW[.COLUMN]`, names: its row from 1, and its column by
/// name, or the only column of charts.
pub(crate) fn pick<'a>(result: &'a QueryResult, pick: &str) -> Result<&'a Chart, String> {
    let (row, column) = match pick.split_once('.') {
        Some((row, column)) => (row, Some(column)),
        None => (pick, None),
    };
    let rows = result.num_rows();
    let row: usize = (row.parse().ok())
        .filter(|row| (1..=rows).contains(row))
        .ok_or_else(|| format!("`--chart {pick}`: the rows are 1 to {rows}"))?;
    let fields = result.schema().fields();
    let charts = result.chart_columns();
    let index = match column {
        Some(name) => (charts.iter().copied())
            .find(|index| fields[*index].name() == name)
            .ok_or_else(|| format!("`--chart {pick}`: no column of charts `{name}`"))?,
        None if charts.len() == 1 => charts[0],
        None if charts.is_empty() => {
            return Err(format!(
                "`--chart {pick}`: the result has no column of charts"
            ))
        }
        None => {
            let names: Vec<&str> = charts.iter().map(|i| fields[*i].name().as_str()).collect();
            return Err(format!(
                "`--chart {pick}`: name a column of charts, one of {}",
                names.join(", ")
            ));
        }
    };
    (result.chart(row - 1, index))
        .ok_or_else(|| format!("`--chart {pick}`: the cell holds no chart"))
}

/// The natural size of `chart`, at the sides of `size` that are set.
pub(crate) fn natural_size(
    chart: &Chart,
    cascade: &Arc<Cascade>,
    options: &Options,
    renderer: &Renderer,
    size: [Option<f32>; 2],
) -> Result<[f32; 2], Failure> {
    let mut evaluator = ChartEvaluator::new(
        chart.clone(),
        cascade.clone(),
        renderer.engine.clone(),
        Registry::new(),
    )
    .map_err(|error| error.to_string())?;
    let host = HostInputs {
        width: size[0],
        height: size[1],
        preferences: options.color_scheme.preferences(),
        theme: None,
    };
    let evaluated = evaluator
        .evaluate(&host)
        .map_err(|error| error.to_string())?;
    Ok([evaluated.scene.width, evaluated.scene.height])
}

/// The marks of `chart` drawn by its app at `size`, or at its natural size at the sides that
/// `size` leaves unset, and the size.
async fn chart_marks(
    chart: Chart,
    cascade: &Arc<Cascade>,
    options: &Options,
    renderer: &Renderer,
    size: [Option<f32>; 2],
) -> Result<(Vec<SceneMark>, [f32; 2]), Failure> {
    let size = match size {
        [Some(width), Some(height)] => [width, height],
        size => natural_size(&chart, cascade, options, renderer, size)?,
    };
    let modes: Vec<String> = (chart.message().modes.iter())
        .map(|mode| mode.name.clone())
        .collect();
    for mode in &options.modes {
        if !modes.contains(mode) {
            return Err(Failure::Usage(match modes.is_empty() {
                true => format!("the chart has no modes, so no mode `{mode}`"),
                false => format!(
                    "the chart has no mode `{mode}`; its modes are {}",
                    modes.join(", ")
                ),
            }));
        }
    }
    let updates = ChartUpdates::new();
    updates.set_preferences(options.color_scheme.preferences());
    for mode in &options.modes {
        updates.set_mode(mode.clone(), true);
    }
    let mut app = ChartApp::new(chart, cascade.clone(), renderer.engine.clone())
        .images(renderer.images.clone())
        .updates(&updates)
        .size(size)
        .build()
        .await
        .map_err(|error| error.to_string())?
        .with_runtime(renderer.runtime.clone())
        .map_err(|error| error.to_string())?;
    // The app applies the modes and the preferences, then waits for the images of its scenes,
    // which can draw more images, such as the tiles of a map at a new zoom.
    let mut waited = Vec::new();
    for _ in 0..8 {
        app.refresh().await;
        for _ in 0..200 {
            if !updates.pending() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            app.refresh().await;
        }
        if let Some(error) = updates.error() {
            return Err(Failure::Usage(error.to_string()));
        }
        let urls: Vec<String> = (app.scenes().iter())
            .flat_map(|scene| {
                scene
                    .image_urls()
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|url| !waited.contains(url))
            .collect();
        if urls.is_empty() {
            break;
        }
        let refs: Vec<&str> = urls.iter().map(String::as_str).collect();
        let marks = app
            .scenes()
            .iter()
            .flat_map(|scene| scene.external_image_mark_urls());
        if !renderer.wait_for_images(&refs, marks, options.timeout) {
            break;
        }
        waited.extend(urls);
    }
    let marks = (app.scenes().iter())
        .flat_map(|scene| scene.marks.clone())
        .collect();
    Ok((marks, size))
}

/// The scene of `chart` alone.
async fn chart_scene(
    chart: Chart,
    cascade: &Arc<Cascade>,
    options: &Options,
    renderer: &Renderer,
    size: [Option<f32>; 2],
) -> Result<SceneGraph, Failure> {
    let (marks, [width, height]) = chart_marks(chart, cascade, options, renderer, size).await?;
    Ok(SceneGraph {
        width,
        height,
        origin: [0.0, 0.0],
        marks,
    })
}

/// The padding of a cell of a table: on each side of a column, and above and below a row of
/// charts.
const PADDING: f32 = 8.0;
/// The padding above and below a row of text alone, and the header, so that rows of text read
/// as the lines of a table.
const TEXT_PADDING: f32 = 4.0;
/// The widest text column of a table.
const TEXT_WIDTH: f32 = 300.0;
/// The size of the text of a table.
const FONT_SIZE: f32 = 12.0;

/// The scene of a table of charts: a header of the column names, then each row, its charts at
/// their cells' sizes and its other values as text.
async fn table_scene(
    result: &QueryResult,
    cascade: &Arc<Cascade>,
    options: &Options,
    renderer: &Renderer,
) -> Result<SceneGraph, Failure> {
    let shown = result.num_rows().min(options.rows.max(1));
    let names: Vec<&str> = (result.schema().fields().iter())
        .map(|f| f.name().as_str())
        .collect();
    // The cells of the shown rows, by row and column.
    let rows: Vec<Vec<Value>> = (0..shown)
        .map(|row| {
            (0..names.len())
                .map(|column| value(result, row, column))
                .collect()
        })
        .collect();
    let engine = &renderer.engine;
    let measure = |text: &str, bold: bool| -> [f32; 2] {
        let style = TextStyle {
            font_size: FONT_SIZE,
            font_weight: match bold {
                true => avenger_typst_label::FontWeight::BOLD,
                false => avenger_typst_label::FontWeight::REGULAR,
            },
            ..TextStyle::default()
        };
        let label = LabelOptions {
            text: style,
            width: LabelWidth::Max(TEXT_WIDTH),
            max_lines: std::num::NonZeroUsize::new(1),
            ellipsis: true,
            ..LabelOptions::default()
        };
        (engine.measure_text(text, &label)).map_or([0.0, FONT_SIZE], |m| [m.width, m.height])
    };
    // A row of text is one line tall: the height of a line of the table's font, as the label
    // engine lays out one line, which is the same for every text, whatever its letters.
    let line_height = measure("Mg", false)[1];
    // The size of each column and row: the natural sizes of the charts, or `--size`, and the
    // widths of the texts.
    let mut widths: Vec<f32> = names.iter().map(|name| measure(name, true)[0]).collect();
    let mut heights = vec![line_height; rows.len()];
    let mut pads = vec![TEXT_PADDING; rows.len()];
    for (r, row) in rows.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            let [width, height] = match value {
                Value::Chart(chart) => {
                    pads[r] = PADDING;
                    match options.size {
                        [Some(width), Some(height)] => [width, height],
                        size => natural_size(chart, cascade, options, renderer, size)?,
                    }
                }
                Value::Text(text) => [measure(text, false)[0], line_height],
                Value::Null => [measure("NULL", false)[0], line_height],
            };
            widths[c] = widths[c].max(width);
            heights[r] = heights[r].max(height);
        }
    }
    let width = widths.iter().map(|w| w + 2.0 * PADDING).sum::<f32>();
    let header_height = line_height + 2.0 * TEXT_PADDING;
    let rows_height: f32 = (heights.iter().zip(&pads))
        .map(|(h, pad)| h + 2.0 * pad)
        .sum();
    let mut height = header_height + rows_height;
    let more = result.num_rows() - shown;
    if more > 0 || rows.is_empty() {
        height += header_height;
    }
    let (color, rule) = match options.color_scheme {
        ColorScheme::Dark => ([0.88, 0.88, 0.88, 1.0], [1.0, 1.0, 1.0, 0.15]),
        ColorScheme::Light => ([0.13, 0.13, 0.13, 1.0], [0.0, 0.0, 0.0, 0.12]),
    };
    let mut marks = Vec::new();
    let mut texts: Vec<(f32, f32, String, bool)> = Vec::new();
    let mut x = 0.0;
    for (c, name) in names.iter().enumerate() {
        texts.push((x + PADDING, TEXT_PADDING, name.to_string(), true));
        x += widths[c] + 2.0 * PADDING;
    }
    let mut y = header_height;
    let mut rules = vec![y];
    for (r, row) in rows.iter().enumerate() {
        let mut x = 0.0;
        let pad = pads[r];
        for (c, value) in row.iter().enumerate() {
            let cell = [widths[c], heights[r]];
            match value {
                Value::Chart(chart) => {
                    let size = [Some(cell[0]), Some(cell[1])];
                    let (chart_marks, _) =
                        chart_marks((*chart).clone(), cascade, options, renderer, size).await?;
                    marks.push(SceneMark::Group(SceneGroup {
                        name: format!("cell-{}-{}", r + 1, c + 1),
                        origin: [x + PADDING, y + pad],
                        marks: chart_marks,
                        ..Default::default()
                    }));
                }
                Value::Text(text) => texts.push((x + PADDING, y + pad, text.clone(), false)),
                Value::Null => texts.push((x + PADDING, y + pad, "NULL".into(), false)),
            }
            x += widths[c] + 2.0 * PADDING;
        }
        y += heights[r] + 2.0 * pad;
        rules.push(y);
    }
    if rows.is_empty() {
        texts.push((PADDING, y + TEXT_PADDING, "No rows".to_string(), false));
    }
    if more > 0 {
        let note = format!("{more} more rows; `--rows` shows more");
        texts.push((PADDING, y + TEXT_PADDING, note, false));
        eprintln!(
            "warning: the image shows {shown} of {} rows",
            result.num_rows()
        );
    }
    marks.push(SceneMark::Rule(SceneRuleMark {
        len: rules.len() as u32,
        x: 0.0.into(),
        x2: width.into(),
        y: rules.clone().into(),
        y2: rules.into(),
        stroke: avenger_color::ColorOrGradient::Color(rule).into(),
        stroke_width: 1.0.into(),
        ..Default::default()
    }));
    marks.push(SceneMark::Text(Arc::new(SceneTextMark {
        len: texts.len() as u32,
        x: texts.iter().map(|t| t.0).collect::<Vec<_>>().into(),
        y: texts.iter().map(|t| t.1).collect::<Vec<_>>().into(),
        text: texts.iter().map(|t| t.2.clone()).collect::<Vec<_>>().into(),
        font_weight: (texts.iter())
            .map(|t| match t.3 {
                true => avenger_common::types::FontWeight::BOLD,
                false => avenger_common::types::FontWeight::NORMAL,
            })
            .collect::<Vec<_>>()
            .into(),
        // Each text is as wide as it measured, up to the widest column of text, where it ends in an
        // ellipsis, so a text that fits its column never cuts short.
        width: LabelWidth::Max(TEXT_WIDTH).into(),
        max_lines: std::num::NonZeroUsize::new(1),
        ellipsis: true,
        baseline: avenger_common::types::TextBaseline::Top.into(),
        color: color.into(),
        font_size: FONT_SIZE.into(),
        ..Default::default()
    })));
    Ok(SceneGraph {
        width,
        height,
        origin: [0.0, 0.0],
        marks,
    })
}

/// A PNG export uses this once. A recording keeps it for every sampled frame.
pub(crate) enum Rasterizer {
    Cpu(avenger_png::PngRenderer),
    Wgpu(Box<PngCanvas>),
}

impl Rasterizer {
    pub(crate) async fn new(
        dimensions: CanvasDimensions,
        options: &Options,
        renderer: &Renderer,
    ) -> Result<Self, String> {
        let background = (!options.transparent).then(|| options.color_scheme.background_rgba());
        let images: Arc<dyn ImageResolver> = Arc::new(renderer.images.clone());
        if !options.wgpu {
            return Ok(Self::Cpu(
                avenger_png::PngRenderer::new()
                    .with_options(avenger_png::PngRenderOptions {
                        scale: dimensions.scale,
                        background,
                        allow_unready_images: true,
                    })
                    .with_images(images),
            ));
        }
        // PngCanvas requests WGPU's default native limits. Reject invalid
        // extents before texture creation can trigger a validation panic.
        let limit = avenger_wgpu::wgpu::Limits::default().max_texture_dimension_2d;
        let width = dimensions.to_physical_width();
        let height = dimensions.to_physical_height();
        if !(1..=limit).contains(&width) || !(1..=limit).contains(&height) {
            return Err(format!(
                "invalid WGPU PNG size {width}x{height}, each side must be 1 to {limit} pixels"
            ));
        }
        let config = CanvasConfig {
            images: Some(images),
            ..Default::default()
        };
        let mut canvas = PngCanvas::new(dimensions, config).await.map_err(|e| {
            format!("cannot initialize WGPU ({e}), omit `--wgpu` to render on the CPU")
        })?;
        canvas.set_background(background.unwrap_or([0.0; 4]));
        Ok(Self::Wgpu(Box::new(canvas)))
    }

    pub(crate) async fn rgba(
        &mut self,
        scene: &SceneGraph,
        engine: &LabelEngine,
    ) -> Result<image::RgbaImage, String> {
        match self {
            Self::Cpu(cpu) => {
                let frame = cpu.render_rgba(scene, engine).map_err(|e| e.to_string())?;
                image::RgbaImage::from_raw(frame.width, frame.height, frame.data)
                    .ok_or_else(|| "invalid CPU frame buffer".into())
            }
            Self::Wgpu(canvas) => {
                canvas.set_scene(scene, engine).map_err(|e| e.to_string())?;
                canvas.render().await.map_err(|e| e.to_string())
            }
        }
    }
}

/// The bytes of `scene` drawn in `format`, on the background of the color scheme, or on a
/// transparent one.
pub(crate) async fn draw(
    scene: &SceneGraph,
    format: Format,
    options: &Options,
    renderer: &Renderer,
) -> Result<Vec<u8>, String> {
    let background = (!options.transparent).then(|| options.color_scheme.background_rgba());
    let images = || Arc::new(renderer.images.clone());
    match format {
        Format::Png => {
            let dimensions = CanvasDimensions {
                size: [scene.width, scene.height],
                scale: options.scale,
            };
            let mut raster = Rasterizer::new(dimensions, options, renderer).await?;
            if let Rasterizer::Cpu(cpu) = &raster {
                return cpu
                    .render_scene_graph(scene, &renderer.engine)
                    .map_err(|e| e.to_string());
            }
            let image = raster.rgba(scene, &renderer.engine).await?;
            let mut bytes = std::io::Cursor::new(Vec::new());
            image
                .write_to(&mut bytes, image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
            Ok(bytes.into_inner())
        }
        Format::Svg => {
            let svg = avenger_svg::SvgRenderer::new()
                .with_options(avenger_svg::SvgRenderOptions {
                    background,
                    allow_unready_images: true,
                    ..Default::default()
                })
                .with_images(images())
                .render_scene_graph(scene, &renderer.engine)
                .map_err(|e| e.to_string())?;
            Ok(svg.into_bytes())
        }
        Format::Pdf => avenger_pdf::PdfRenderer::new()
            .with_options(avenger_pdf::PdfRenderOptions {
                background,
                allow_unready_images: true,
            })
            .with_images(images())
            .render_scene_graph(scene, &renderer.engine)
            .map_err(|e| e.to_string()),
    }
}
