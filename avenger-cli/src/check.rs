//! `avenger check`: the errors and warnings of the selected files. A project loads as an editor
//! loads it, so the loader supplies file schemas, and each file has the
//! diagnostics of its analysis, the project's, and the loader's. With `--events`, list stream
//! sources, stages and reader triggers. A stylesheet has the errors of
//! the load of the entry stylesheet. Each `{avenger-sql}` cell of a Quarto document is a chart
//! script of the document's project, whose diagnostics are at their places in the document. With
//! `--run`, each chart script and cell without errors runs too.

use std::path::{Path, PathBuf};

use avenger_sql::ScriptError;
use avenger_sql_language::{Code, Diagnostic, Document, Severity as LanguageSeverity};
use avenger_sql_project::{
    qmd::{Cell, Qmd},
    Analysis, ChartError, Loader, Part, ProjectStylesheet, Role,
};
use datafusion::common::DataFusionError;

use crate::{
    files::{select, ProjectSelection},
    project::read_chart_files,
    render::{cell_aim, Pick},
    report::{EventRead, Output, Range, Report, Severity},
    Status,
};

/// The offsets of a file of the language analysis in the file on disk that holds it: the same
/// for a script or a module, and in its document for a cell.
pub(crate) type Place<'a> = &'a dyn Fn(usize) -> usize;

pub(crate) fn same(offset: usize) -> usize {
    offset
}

/// Checks the files of `paths`, runs the charts when `run`, and lists the reads of
/// `avenger.events` when `events`.
pub async fn run(
    paths: &[PathBuf],
    run: bool,
    events: bool,
    output: &Output,
) -> Result<Status, String> {
    let selection = select(paths).await?;
    let mut reports = Vec::new();
    let mut reads = Vec::new();
    for project in &selection {
        reports.extend(check_project(project, run, &mut reads).await?);
    }
    let failed = reports
        .iter()
        .any(|report| report.severity == Severity::Error);
    output.check(reports, reads, events);
    Ok(match failed {
        true => Status::Failed,
        false => Status::Ok,
    })
}

/// The reads of `avenger.events` of `document`, at their places in `file`.
fn event_reads(document: &Document, file: &File) -> Vec<EventRead> {
    let range = |range: avenger_sql_syntax::TextRange| {
        let bytes = (
            (file.place)(usize::from(range.start())),
            (file.place)(usize::from(range.end())),
        );
        Range::at(file.text, bytes)
    };
    let Some(analysis) = document.analysis() else {
        return Vec::new();
    };
    let mut reads: Vec<_> = analysis
        .event_descriptions
        .iter()
        .map(|(read, description)| EventRead {
            path: file.path.to_path_buf(),
            range: range(*read),
            outcome: "stream",
            text: description.clone(),
        })
        .collect();
    for statement in &analysis.input_statements {
        let current = !statement.initial_only;
        let detail = if current {
            "runs when its inputs change"
        } else {
            "runs once at startup. To repeat, read a current input or set every"
        };
        reads.push(EventRead {
            path: file.path.to_path_buf(),
            range: range(statement.range),
            outcome: if current { "input" } else { "initial" },
            text: format!("{} {detail}", statement.names.join(", ")),
        });
    }
    reads
}

/// The reports of the selected files of a project, after its load, with the reads of
/// `avenger.events` of its chart scripts and its documents added to `reads`.
async fn check_project(
    project: &ProjectSelection,
    run: bool,
    reads: &mut Vec<EventRead>,
) -> Result<Vec<Report>, String> {
    let files = &project.files;
    let error = |error: &dyn std::fmt::Display| format!("{}: {error}", project.root.display());
    let mut analysis = Analysis::new(files).await.map_err(|e| error(&e))?;
    let (loader, state) =
        (Loader::load(files.clone(), crate::execution_session(Default::default())).await)
            .map_err(|e| error(&e))?;
    analysis.apply(&state);
    let stylesheets = (project.paths.iter()).any(|(_, role)| *role == Role::Stylesheet);
    let stylesheet = match stylesheets {
        true => Some(files.load_stylesheet().await.map_err(|e| error(&e))?),
        false => None,
    };

    let mut reports = Vec::new();
    let checks_modules = project
        .paths
        .iter()
        .any(|(_, role)| matches!(role, Role::Module(_)));
    for (path, role) in &project.paths {
        let file = project.root.join(path);
        if *role == Role::Stylesheet {
            let text = (files.source().read_text(path).await).map_err(|e| error(&e))?;
            let stylesheet = stylesheet.as_ref().expect("the loaded stylesheet");
            reports.extend(style_reports(stylesheet, path, &file, &text));
            continue;
        }
        if matches!(role, Role::ChartScript | Role::Document) {
            reports.extend(imported_styles(project, &analysis, path, &file, checks_modules).await?);
            read_chart_files(&mut analysis, &loader, path).await?;
        }
        if matches!(role, Role::Module(_)) {
            reports.extend(declared_styles(project, &analysis, path, &file).await?);
        }
        reports.extend(check_file(&analysis, &loader, path, role, &file, run, reads).await);
    }
    // The same CSS file can occur in the default sheet and in several scripts.
    let mut seen = std::collections::HashSet::new();
    reports.retain(|r| {
        r.source != "style"
            || seen.insert((
                r.path.clone(),
                r.range.as_ref().map(|r| r.bytes),
                r.message.clone(),
            ))
    });
    Ok(reports)
}

/// Report CSS problems for module-level and component-level stylesheets declared in a module.
async fn declared_styles(
    project: &ProjectSelection,
    analysis: &Analysis,
    path: &str,
    file: &Path,
) -> Result<Vec<Report>, String> {
    let Some(doc) = analysis.project().document(path) else {
        return Ok(vec![]);
    };
    let files = &project.files;
    if files
        .declared_component_stylesheets(path, &doc.root())
        .is_empty()
    {
        return Ok(vec![]);
    }
    let error = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
    let styles = files
        .load_declared_styles(path, analysis)
        .await
        .map_err(|e| error(&e))?;
    collect_checked_style_reports(project, analysis, path, file, doc, styles).await
}

/// Report CSS problems even when the user selected only the importing script.
async fn imported_styles(
    project: &ProjectSelection,
    analysis: &Analysis,
    path: &str,
    file: &Path,
    checks_modules: bool,
) -> Result<Vec<Report>, String> {
    let Some(doc) = analysis.project().document(path) else {
        return Ok(vec![]);
    };
    let imports = avenger_sql::analysis::stylesheet_imports(&doc.root());
    let has_components = doc
        .analysis()
        .is_some_and(|a| !a.component_stylesheets.is_empty());
    if imports.is_empty() && !has_components {
        return Ok(vec![]);
    }
    let files = &project.files;
    let error = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
    let styles = files
        .load_document_styles(path, analysis)
        .await
        .map_err(|e| error(&e))?;
    let mut reports =
        collect_checked_style_reports(project, analysis, path, file, doc, styles).await?;
    if checks_modules {
        // Errors from module-declared stylesheets have range 0..0 on the caller and are reported
        // at their real OPTIONS range when checking the module file itself.
        reports.retain(|r| {
            !(r.source == "style"
                && r.path == file
                && r.range.as_ref().is_some_and(|rg| rg.bytes == (0, 0)))
        });
    }
    Ok(reports)
}

async fn collect_checked_style_reports(
    project: &ProjectSelection,
    analysis: &Analysis,
    path: &str,
    file: &Path,
    doc: &avenger_sql_language::Document,
    styles: avenger_sql_project::CheckedStyles,
) -> Result<Vec<Report>, String> {
    let mut reports = vec![];
    let files = &project.files;
    let error = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
    let stylesheet = &styles.stylesheet;
    let paths: std::collections::BTreeSet<_> = stylesheet
        .diagnostics
        .iter()
        .filter_map(|d| stylesheet.path(d.span.source))
        .collect();
    for css in paths {
        let text = files.source().read_text(css).await.map_err(|e| error(&e))?;
        reports.extend(style_reports(
            stylesheet,
            css,
            &project.root.join(css),
            &text,
        ));
    }
    if !styles.import_errors.is_empty() {
        // The language project already reports missing paths at their SQL ranges.
        let diagnostics = analysis.project().diagnostics(path);
        let qmd = analysis.qmd(path);
        let text = qmd.map_or(doc.text(), |q| q.text.as_str());
        let place = |offset| qmd.map_or(offset, |q| q.script.to_document(offset));
        for (range, message) in styles.import_errors {
            if !diagnostics.iter().any(|d| d.range == range) {
                let span = (place(range.start().into()), place(range.end().into()));
                reports.push(Report::at(
                    file,
                    text,
                    span,
                    Severity::Error,
                    message,
                    "style",
                ));
            }
        }
    }
    Ok(reports)
}

/// The reports of the file at `path` of the analysis, a script, a module, or a document, whose
/// role is `role` and whose file on disk is `file`, with its reads of `avenger.events` added to
/// `reads`. With `run`, a chart script without errors runs too, and so does each cell of a
/// document whose script has none.
async fn check_file(
    analysis: &Analysis,
    loader: &Loader,
    path: &str,
    role: &Role,
    file: &Path,
    run: bool,
    reads: &mut Vec<EventRead>,
) -> Vec<Report> {
    let mut reports = Vec::new();
    match role {
        Role::Stylesheet => {}
        Role::ChartScript | Role::Module(_) => {
            let Some(document) = analysis.project().document(path) else {
                return reports;
            };
            let text = document.text();
            let chart = run && *role == Role::ChartScript;
            let file = File {
                path: file,
                text,
                place: &same,
                first_line: None,
            };
            reads.extend(event_reads(document, &file));
            reports.extend(check_text(analysis, loader, path, text, chart, &file).await);
        }
        Role::Document => {
            let Some(document) = analysis.qmd(path) else {
                return reports;
            };
            let place = |offset| document.script.to_document(offset);
            let script = File {
                path: file,
                text: &document.text,
                place: &place,
                first_line: None,
            };
            let text = &document.script.text;
            if let Some(cells) = analysis.project().document(path) {
                reads.extend(event_reads(cells, &script));
            }
            let checked = check_text(analysis, loader, path, text, false, &script).await;
            let errors = (checked.iter()).any(|report| report.severity == Severity::Error);
            reports.extend(checked);
            reports.extend(option_reports(document, file));
            if run && !errors {
                reports.extend(run_cells(loader, path, document, file).await);
            }
        }
    }
    reports
}

/// The reports of the runs of the values of the cells of `document`, at `path` in the project,
/// whose file on disk is `file`: each runs as a part of its document's script, and a failure is
/// at the cell's first line or at the errors of its script.
async fn run_cells(loader: &Loader, path: &str, document: &Qmd, file: &Path) -> Vec<Report> {
    let mut reports = Vec::new();
    let statements = crate::cells::statements(document);
    for (index, cell) in document.cells.iter().enumerate() {
        // A cell without a value, which only defines what later cells read, runs nothing.
        if crate::cells::value(&statements, index).is_none() {
            continue;
        }
        let line = first_line(&document.text, cell);
        let pick = Pick::Name((index + 1).to_string());
        let aim = match cell_aim(document, path, &pick) {
            Ok(aim) => aim,
            Err(error) => {
                let text = &document.text;
                reports.push(Report::at(file, text, line, Severity::Error, error, "run"));
                continue;
            }
        };
        let place = |offset| document.script.to_document(offset);
        let on_disk = File {
            path: file,
            text: &document.text,
            place: &place,
            first_line: Some(line),
        };
        let text = &document.script.text;
        reports.extend(run_chart(loader, path, text, aim.part(document), &on_disk).await);
    }
    reports
}

/// A file on disk, whose text holds the text of a file of the analysis at `place`.
pub(crate) struct File<'a> {
    pub path: &'a Path,
    pub text: &'a str,
    pub place: Place<'a>,
    /// The bytes of the first line of a cell, where the errors of the whole cell are, or `None`
    /// for a whole file.
    pub first_line: Option<(usize, usize)>,
}

/// The bytes of the first line of `cell` in its document's text `text`.
pub(crate) fn first_line(text: &str, cell: &Cell) -> (usize, usize) {
    let start = cell.range.start;
    let line = text[start..cell.range.end]
        .lines()
        .next()
        .unwrap_or_default();
    (start, start + line.len())
}

/// The reports of the file at `path` of the analysis, with `text`, in `file`, and when `run` and
/// it has no errors, of a run of it as a chart script.
pub(crate) async fn check_text(
    analysis: &Analysis,
    loader: &Loader,
    path: &str,
    text: &str,
    run: bool,
    file: &File<'_>,
) -> Vec<Report> {
    let diagnostics = analysis.project().diagnostics(path);
    let errors =
        (diagnostics.iter()).any(|diagnostic| diagnostic.severity == LanguageSeverity::Error);
    let mut reports: Vec<Report> = (diagnostics.iter())
        .map(|diagnostic| language_report(file, diagnostic))
        .collect();
    if run && !errors {
        reports.extend(run_chart(loader, path, text, Part::default(), file).await);
    }
    reports
}

/// The reports of the part of the file at `path` of the analysis, with `text`, in `file`: the
/// diagnostics of the file that start in `ranges`, the ranges of the text of the part, as the
/// loader's `part_text` gives them. A diagnostic at the end of the text belongs to a part whose
/// text ends there.
pub(crate) fn part_reports(
    analysis: &Analysis,
    path: &str,
    text: &str,
    ranges: &[avenger_sql_syntax::TextRange],
    file: &File<'_>,
) -> Vec<Report> {
    let in_part = |diagnostic: &Diagnostic| {
        let start = diagnostic.range.start();
        let at_end = usize::from(start) == text.len();
        (ranges.iter()).any(|range| range.contains(start) || (at_end && range.end() == start))
    };
    (analysis.project().diagnostics(path).iter())
        .filter(|diagnostic| in_part(diagnostic))
        .map(|diagnostic| language_report(file, diagnostic))
        .collect()
}

/// The reports of the stylesheet at `path`, the file `file` with `text`, from the load of the
/// entry stylesheet.
fn style_reports(
    stylesheet: &ProjectStylesheet,
    path: &str,
    file: &Path,
    text: &str,
) -> Vec<Report> {
    (stylesheet.diagnostics.iter())
        .filter(|diagnostic| stylesheet.path(diagnostic.span.source) == Some(path))
        .map(|diagnostic| {
            let severity = match diagnostic.severity {
                avenger_style::Severity::Error => Severity::Error,
                avenger_style::Severity::Warning => Severity::Warning,
            };
            let span = (diagnostic.span.start, diagnostic.span.end);
            Report::at(
                file,
                text,
                span,
                severity,
                diagnostic.message.clone(),
                "style",
            )
            .with_help(diagnostic.help.clone())
        })
        .collect()
}

/// The reports of the errors of the options of `document` and of its cells, at their places in
/// its file `file`.
fn option_reports(document: &Qmd, file: &Path) -> Vec<Report> {
    let reports = |diagnostics: Vec<Diagnostic>, place: Place| -> Vec<Report> {
        let file = File {
            path: file,
            text: &document.text,
            place,
            first_line: None,
        };
        (diagnostics.iter())
            .map(|diagnostic| language_report(&file, diagnostic))
            .collect()
    };
    let mut all = reports(document.option_diagnostics(), &|offset| offset);
    for cell in &document.cells {
        all.extend(reports(cell.option_diagnostics(), &|offset| {
            cell.to_document(offset)
        }));
    }
    all
}

/// The report of the diagnostic `diagnostic`, at its place in `file`.
fn language_report(file: &File, diagnostic: &Diagnostic) -> Report {
    let severity = match diagnostic.severity {
        LanguageSeverity::Error => Severity::Error,
        LanguageSeverity::Warning => Severity::Warning,
    };
    let source = match diagnostic.source {
        avenger_sql_language::Source::Syntax => "syntax",
        avenger_sql_language::Source::Analysis => "analysis",
        avenger_sql_language::Source::Project => "project",
        avenger_sql_language::Source::Loader => "loader",
        avenger_sql_language::Source::Typst => "typst",
        avenger_sql_language::Source::Options => "options",
    };
    let range = diagnostic.range;
    let bytes = (
        (file.place)(usize::from(range.start())),
        (file.place)(usize::from(range.end())),
    );
    let message = diagnostic.message.clone();
    let code = match diagnostic.code {
        Some(Code::Events(kind)) => Some(kind),
        Some(Code::Syntax(_)) | None => None,
    };
    Report::at(file.path, file.text, bytes, severity, message, source)
        .with_help(diagnostic.help.clone())
        .with_code(code)
}

/// The errors of a run of the part `part` of the chart script at `path`, with `text`, in `file`:
/// the errors of its script, at their ranges, or the error of its query, of the whole file. A
/// read of a table that did not load has the project's error already, so it reports nothing
/// more.
async fn run_chart(
    loader: &Loader,
    path: &str,
    text: &str,
    part: Part,
    file: &File<'_>,
) -> Vec<Report> {
    let overrides = avenger_sql::analysis::Overrides::new();
    let error = match loader.run_part(path, text, part, &overrides).await {
        Ok(query) => match query.collect().await {
            Ok(_) => return Vec::new(),
            Err(error) => error,
        },

        Err(ChartError::Run(error)) => error,
    };
    failure_reports(&error, file)
}

/// The reports of the error `error` of a run of a chart in `file`: the errors of its script, at
/// their ranges, or the error of its query, of the whole file or of a cell's first line.
pub(crate) fn failure_reports(error: &DataFusionError, file: &File<'_>) -> Vec<Report> {
    if let DataFusionError::External(external) = error {
        if let Some(script) = external.downcast_ref::<ScriptError>() {
            return (script.diagnostics.iter())
                .map(|diagnostic| {
                    let range = diagnostic.range;
                    let bytes = (
                        (file.place)(usize::from(range.start())),
                        (file.place)(usize::from(range.end())),
                    );
                    let message = diagnostic.message.clone();
                    Report::at(file.path, file.text, bytes, Severity::Error, message, "run")
                        .with_help(diagnostic.help.clone())
                })
                .collect();
        }
    }
    let message = format!("the chart's query fails: {error}");
    vec![match file.first_line {
        Some(line) => Report::at(file.path, file.text, line, Severity::Error, message, "run"),
        None => Report::file(file.path, Severity::Error, message, "run"),
    }]
}
