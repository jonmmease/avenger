//! The results of the commands, as text for people or as JSON for programs: diagnostics as
//! `path:line:column: severity: message` with the line of the text, and the files that
//! formatting changes. With `avenger check --events`, also the reads of `avenger.events` as
//! `path:line:column: events: outcome: front or causes`, with the call of a read in a body
//! after the outcome.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use avenger_sql_syntax::{line_column, Offset};
use serde_json::json;

/// The version of the JSON output, which changes when its shape does.
const JSON_VERSION: u32 = 1;

/// How bad a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    fn name(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

/// A place in a text: its line and its column, each from 1, the column in characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

/// The range of a diagnostic in its file, with the line of its start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: Position,
    pub end: Position,
    /// The bytes of the range in the file.
    pub bytes: (usize, usize),
    /// The text of the line of the start, which the text output shows.
    pub line: String,
}

impl Range {
    /// The range of the bytes `start..end` of `text`.
    pub fn at(text: &str, (start, end): (usize, usize)) -> Range {
        let position = |offset: usize| {
            let (line, column) = line_column(text, Offset::from(offset.min(text.len()) as u32));
            Position { line, column }
        };
        let line_start = text[..start.min(text.len())]
            .rfind('\n')
            .map_or(0, |at| at + 1);
        let line_end = text[line_start..]
            .find('\n')
            .map_or(text.len(), |at| line_start + at);
        Range {
            start: position(start),
            end: position(end),
            bytes: (start, end),
            line: text[line_start..line_end]
                .trim_end_matches('\r')
                .to_string(),
        }
    }

    fn value(&self) -> serde_json::Value {
        let position = |p: Position| json!({"line": p.line, "column": p.column});
        json!({
            "start": position(self.start),
            "end": position(self.end),
            "bytes": [self.bytes.0, self.bytes.1],
        })
    }
}

/// A cause for which a read of `avenger.events` is not `fast`, at the place of its warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventCause {
    /// The kind of the cause, as `window`.
    pub code: &'static str,
    /// `grows` or `unsupported` for a reason of a `batch` read, and `hazard` for a cost of a
    /// read with a front.
    pub class: &'static str,
    pub range: Range,
    pub message: String,
    pub help: String,
}

/// A read of `avenger.events` of a file, with how it runs frame by frame of events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRead {
    /// The file on disk.
    pub path: PathBuf,
    /// The read, or the call whose body holds it.
    pub range: Range,
    /// `fast`, `grows`, or `batch` for a log read. `input` or `initial` for held state.
    pub outcome: &'static str,
    /// The kind of the front over the read, or `None` for a `batch` read.
    pub front: Option<&'static str>,
    /// The variables that the front reads.
    pub variables: Vec<String>,
    /// The variables among them that the front reads only as a lower bound.
    pub bounds: Vec<String>,
    pub causes: Vec<EventCause>,
    /// The outcome with the front or the causes, as the text output shows the read.
    pub text: String,
}

/// An error or a warning of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The file on disk.
    pub path: PathBuf,
    /// Where in the file, or `None` for an error of the whole file.
    pub range: Option<Range>,
    pub severity: Severity,
    pub message: String,
    pub help: Option<String>,
    /// What found it: `syntax`, `analysis`, `project`, `loader`, `style`, or `run`.
    pub source: &'static str,
    /// The kind of the cause of a warning of a read of `avenger.events`, as `window`, and `None`
    /// for another report.
    pub code: Option<&'static str>,
}

impl Report {
    /// A report at the bytes `start..end` of `text`, the text of the file at `path`.
    pub fn at(
        path: &Path,
        text: &str,
        (start, end): (usize, usize),
        severity: Severity,
        message: String,
        source: &'static str,
    ) -> Report {
        Report {
            path: path.to_path_buf(),
            range: Some(Range::at(text, (start, end))),
            severity,
            message,
            help: None,
            source,
            code: None,
        }
    }

    /// A report of the whole file at `path`.
    pub fn file(path: &Path, severity: Severity, message: String, source: &'static str) -> Report {
        Report {
            path: path.to_path_buf(),
            range: None,
            severity,
            message,
            help: None,
            source,
            code: None,
        }
    }

    pub fn with_help(mut self, help: Option<String>) -> Report {
        self.help = help;
        self
    }

    pub fn with_code(mut self, code: Option<&'static str>) -> Report {
        self.code = code;
        self
    }
}

/// Where the results go, and how.
pub struct Output {
    json: bool,
    color: bool,
    current: PathBuf,
}

impl Output {
    /// The output to standard output: JSON when `json`, and otherwise text, with colors on a
    /// terminal unless `NO_COLOR` is set.
    pub fn new(json: bool) -> Output {
        let color = !json
            && std::io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
        let current = std::env::current_dir()
            .and_then(std::fs::canonicalize)
            .unwrap_or_default();
        Output {
            json,
            color,
            current,
        }
    }

    /// The path `path` as the output writes it: relative to the current directory when it is
    /// under it, and otherwise as it is.
    pub fn display(&self, path: &Path) -> String {
        let path = path.strip_prefix(&self.current).unwrap_or(path);
        path.to_string_lossy().replace('\\', "/")
    }

    fn paint(&self, text: &str, code: &str) -> String {
        match self.color {
            true => format!("\x1b[{code}m{text}\x1b[0m"),
            false => text.to_string(),
        }
    }

    /// Prints `reports`, in the order of their paths and their positions, and as text, a count
    /// of the errors and the warnings on standard error.
    pub fn diagnostics(&self, reports: Vec<Report>) {
        if self.json {
            let value =
                json!({"version": JSON_VERSION, "diagnostics": self.diagnostic_values(reports)});
            println!("{value}");
            return;
        }
        self.write_diagnostics(&mut std::io::stdout().lock(), reports);
    }

    /// Prints the result of `avenger check`: `reports` as [`Output::diagnostics`] prints them,
    /// and the reads of `avenger.events` of the run, `reads`. With `list`, a line for each read
    /// follows the diagnostics, or as JSON, the array `events`. Without it, when a report is a
    /// warning of the events, a line after the counts tells how many reads are not `fast` and
    /// names the flag that lists them.
    pub fn check(&self, reports: Vec<Report>, mut reads: Vec<EventRead>, list: bool) {
        reads.sort_by_key(|read| (self.display(&read.path), read.range.start));
        if self.json {
            let mut object = serde_json::Map::new();
            object.insert("version".into(), json!(JSON_VERSION));
            object.insert("diagnostics".into(), json!(self.diagnostic_values(reports)));
            if list {
                let events: Vec<serde_json::Value> =
                    reads.iter().map(|read| self.event_value(read)).collect();
                object.insert("events".into(), json!(events));
            }
            println!("{}", serde_json::Value::Object(object));
            return;
        }
        let warned = reports.iter().any(|report| report.code.is_some());
        let mut out = std::io::stdout().lock();
        self.write_diagnostics(&mut out, reports);
        if list {
            for read in &reads {
                let start = read.range.start;
                let place = format!(
                    "{}:{}:{}",
                    self.display(&read.path),
                    start.line,
                    start.column
                );
                let _ = writeln!(out, "{}: events: {}", self.paint(&place, "1"), read.text);
            }
        } else if warned {
            reads.retain(|r| !matches!(r.outcome, "initial" | "input"));
            let slow = reads.iter().filter(|read| read.outcome != "fast").count();
            let total = reads.len();
            let noun = match total {
                1 => "read",
                _ => "reads",
            };
            let verb = match slow {
                1 => "is",
                _ => "are",
            };
            eprintln!(
                "{slow} of {total} {noun} of avenger.events {verb} not on the fast path: `avenger check \
                 --events` lists every read"
            );
        }
    }

    /// `read` as a value of JSON's `events`.
    fn event_value(&self, read: &EventRead) -> serde_json::Value {
        let causes: Vec<serde_json::Value> = (read.causes.iter())
            .map(|cause| {
                json!({
                    "code": cause.code,
                    "class": cause.class,
                    "range": cause.range.value(),
                    "message": cause.message,
                    "help": cause.help,
                })
            })
            .collect();
        json!({
            "path": self.display(&read.path),
            "range": read.range.value(),
            "outcome": read.outcome,
            "front": read.front,
            "variables": read.variables,
            "bounds": read.bounds,
            "causes": causes,
            "text": read.text,
        })
    }

    /// `reports` as the values of JSON's `diagnostics`, in the order of their paths and their
    /// positions.
    pub fn diagnostic_values(&self, reports: Vec<Report>) -> Vec<serde_json::Value> {
        (self.sorted(reports).iter())
            .map(|report| {
                let range = report.range.as_ref().map(Range::value);
                let mut value = json!({
                    "path": self.display(&report.path),
                    "range": range,
                    "severity": report.severity.name(),
                    "message": report.message,
                    "help": report.help,
                    "source": report.source,
                });
                // Only a warning of the events has a code, so the others keep their fields.
                if let Some(code) = report.code {
                    value["code"] = json!(code);
                }
                value
            })
            .collect()
    }

    fn sorted(&self, mut reports: Vec<Report>) -> Vec<Report> {
        reports.sort_by(|a, b| {
            (
                self.display(&a.path),
                a.range.as_ref().map(|r| r.start),
                a.severity,
            )
                .cmp(&(
                    self.display(&b.path),
                    b.range.as_ref().map(|r| r.start),
                    b.severity,
                ))
        });
        reports
    }

    /// Writes `reports` to `out` as text, in the order of their paths and their positions, and a
    /// count of the errors and the warnings on standard error.
    pub fn write_diagnostics(&self, out: &mut dyn Write, reports: Vec<Report>) {
        let reports = self.sorted(reports);
        for report in &reports {
            let severity = match report.severity {
                Severity::Error => self.paint("error", "1;31"),
                Severity::Warning => self.paint("warning", "1;33"),
            };
            let place = match &report.range {
                Some(range) => format!(
                    "{}:{}:{}",
                    self.display(&report.path),
                    range.start.line,
                    range.start.column
                ),
                None => self.display(&report.path),
            };
            let _ = writeln!(
                out,
                "{}: {severity}: {}",
                self.paint(&place, "1"),
                report.message
            );
            if let Some(range) = &report.range {
                let number = range.start.line.to_string();
                let gutter = " ".repeat(number.len());
                let width = match range.end.line == range.start.line {
                    true => range.end.column.saturating_sub(range.start.column).max(1),
                    false => 1,
                };
                let marker = format!(
                    "{}{}",
                    " ".repeat(range.start.column - 1),
                    "^".repeat(width)
                );
                let _ = writeln!(out, " {number} | {}", range.line);
                let _ = writeln!(out, " {gutter} | {}", self.paint(&marker, "1;34"));
            }
            if let Some(help) = &report.help {
                let _ = writeln!(out, "  = help: {help}");
            }
        }
        let count = |severity| reports.iter().filter(|r| r.severity == severity).count();
        let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
        if errors + warnings > 0 {
            let plural = |n: usize, word: &str| match n {
                1 => format!("1 {word}"),
                n => format!("{n} {word}s"),
            };
            eprintln!(
                "{}, {}",
                plural(errors, "error"),
                plural(warnings, "warning")
            );
        }
    }

    /// Whether the output is JSON.
    pub fn json(&self) -> bool {
        self.json
    }

    /// Prints the JSON object of `fields`, with the output's version, and the field `key` of the
    /// JSON text `raw` as it is, which a writer of its own wrote.
    pub fn object_with(
        &self,
        key: &str,
        raw: &[u8],
        fields: serde_json::Map<String, serde_json::Value>,
    ) {
        let mut object = serde_json::Map::new();
        object.insert("version".into(), json!(JSON_VERSION));
        object.extend(fields);
        let text = serde_json::Value::Object(object).to_string();
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&text.as_bytes()[..text.len() - 1]);
        let _ = write!(out, ",{}:", json!(key));
        let _ = out.write_all(raw);
        let _ = writeln!(out, "}}");
    }

    /// Prints the JSON object of `fields`, with the output's version.
    pub fn object(&self, fields: serde_json::Map<String, serde_json::Value>) {
        let mut object = serde_json::Map::new();
        object.insert("version".into(), json!(JSON_VERSION));
        object.extend(fields);
        println!("{}", serde_json::Value::Object(object));
    }

    /// Prints the images `paths` that a render wrote.
    pub fn written(&self, paths: &[PathBuf]) {
        let paths: Vec<String> = paths.iter().map(|path| self.display(path)).collect();
        match self.json {
            true => println!("{}", json!({"version": JSON_VERSION, "written": paths})),
            false => paths.iter().for_each(|path| println!("{path}")),
        }
    }

    /// Prints the files `paths` that formatting changed, or with `check`, would change.
    pub fn formatted(&self, paths: &[PathBuf], check: bool) {
        let paths: Vec<String> = paths.iter().map(|path| self.display(path)).collect();
        if self.json {
            let key = match check {
                true => "unformatted",
                false => "formatted",
            };
            println!("{}", json!({"version": JSON_VERSION, key: paths}));
            return;
        }
        for path in &paths {
            println!("{path}");
        }
        if check && !paths.is_empty() {
            let files = match paths.len() {
                1 => "1 file needs".to_string(),
                n => format!("{n} files need"),
            };
            eprintln!("{files} formatting: run `avenger fmt`");
        }
    }
}
