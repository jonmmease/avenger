//! A project of avenger-sql in a page: its files in memory, the data scripts loaded into a session
//! of DataFusion, the charts of its chart scripts, and the features of an editor at a position of
//! a file. Positions and ranges count UTF-16 code units, as the strings of JavaScript do.

use std::{cell::RefCell, sync::Arc};

use avenger_chart::results::is_chart_field;
use avenger_sql_language::{
    CompletionKind, Diagnostic as LanguageDiagnostic, FileRole, Offset, Severity,
    Symbol as Outline, TextEdit, TextRange,
};
use avenger_sql_project::{Analysis, FileSource, Loader, ProjectFiles};
use datafusion::{
    arrow::array::{Array, AsArray, RecordBatch},
    arrow::datatypes::DataType,
    prelude::{SessionConfig, SessionContext},
};
use serde::Serialize;

/// A project of avenger-sql whose files a page holds in memory.
pub struct SqlProject {
    loader: Option<Loader>,
    analysis: RefCell<Analysis>,
    schemas: RefCell<Snapshot>,
    charts: Vec<String>,
    modules: Vec<String>,
}

/// A range of a file's text, in UTF-16 code units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Range {
    pub start: u32,
    pub end: u32,
}

/// An error or a warning of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub range: Range,
    /// `error` or `warning`.
    pub severity: &'static str,
    pub message: String,
    pub help: Option<String>,
    /// What found it: `syntax`, `analysis`, `project`, or `typst`, as avenger-sql-language's
    /// `Source` names it, in lower case.
    pub source: String,
    /// The edits that fix it, which an editor offers as quick fixes.
    pub fixes: Vec<Fix>,
}

/// A fix of a diagnostic: its label and its edits of the diagnostic's file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Fix {
    pub label: String,
    pub edits: Vec<Edit>,
}

/// An edit of a file: the text that replaces a range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Edit {
    pub range: Range,
    pub text: String,
}

/// The edits of a file, by its path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileEdits {
    pub path: String,
    pub edits: Vec<Edit>,
}

/// A range of a file and its class, by avenger-sql-language's `Highlight`, such as `Keyword`,
/// `Name(Column)`, or `Typst(Emph)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Highlight {
    pub range: Range,
    pub kind: String,
    /// Whether the range is a name that defines what it names, such as an alias.
    pub definition: bool,
}

/// The definition of the name at a position: the name's range, and the file and the range that
/// define it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Definition {
    pub origin: Range,
    pub path: String,
    pub target: Range,
}

/// A use of a definition, or the name that defines it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reference {
    pub path: String,
    pub range: Range,
    pub definition: bool,
}

/// A range that an editor folds, and whether it is a comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Folding {
    pub range: Range,
    pub comment: bool,
}

/// The completions at a position, which replace `range`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Completions {
    pub range: Range,
    pub items: Vec<CompletionItem>,
}

/// A completion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompletionItem {
    pub label: String,
    /// The kind, as avenger-sql-language's `CompletionKind` names it, such as `Column` or
    /// `Function(Aggregate)`.
    pub kind: String,
    pub detail: Option<String>,
    /// Markdown.
    pub documentation: Option<String>,
    /// The text that replaces the range.
    pub insert: String,
    /// The text that an editor matches what the reader typed against, when it is not the label.
    pub filter: Option<String>,
    /// The key that orders the items, as an editor's sort text.
    pub sort: String,
}

/// The hover at a position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Hover {
    pub range: Range,
    pub markdown: String,
}

/// The forms of the call at a position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SignatureHelp {
    pub signatures: Vec<Signature>,
    pub active_signature: usize,
}

/// A form of a function.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Signature {
    pub label: String,
    pub documentation: Option<String>,
    /// The range of each parameter in `label`, in UTF-16 code units.
    pub parameters: Vec<Parameter>,
    pub active_parameter: Option<usize>,
}

/// One parameter in a signature label, in UTF-16 code units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Parameter {
    pub start: u32,
    pub end: u32,
    pub documentation: Option<String>,
}

/// An item of a file's outline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Symbol {
    pub name: String,
    /// The kind, as avenger-sql-language's `SymbolKind` names it, such as `Query`.
    pub kind: String,
    pub detail: Option<String>,
    pub range: Range,
    pub name_range: Range,
    pub children: Vec<Symbol>,
}

/// The byte offset of the UTF-16 position `position` of `text`, or the text's end past it.
fn offset(text: &str, position: u32) -> Offset {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        if units >= position {
            return Offset::from(index as u32);
        }
        units += character.len_utf16() as u32;
    }
    Offset::from(text.len() as u32)
}

/// The UTF-16 position of the byte offset `offset` of `text`.
fn position(text: &str, offset: usize) -> u32 {
    let offset = offset.min(text.len());
    text[..offset].encode_utf16().count() as u32
}

fn range(text: &str, range: TextRange) -> Range {
    Range {
        start: position(text, range.start().into()),
        end: position(text, range.end().into()),
    }
}

fn kind(kind: CompletionKind) -> String {
    format!("{kind:?}")
}

fn symbol(text: &str, symbol: Outline) -> Symbol {
    Symbol {
        name: symbol.name,
        kind: format!("{:?}", symbol.kind),
        detail: symbol.detail,
        range: range(text, symbol.range),
        name_range: range(text, symbol.name_range),
        children: (symbol.children.into_iter())
            .map(|child| self::symbol(text, child))
            .collect(),
    }
}

fn edits(text: &str, edits: Vec<TextEdit>) -> Vec<Edit> {
    (edits.into_iter())
        .map(|edit| Edit {
            range: range(text, edit.range),
            text: edit.replacement,
        })
        .collect()
}

fn diagnostic(text: &str, diagnostic: LanguageDiagnostic) -> Diagnostic {
    Diagnostic {
        fixes: (diagnostic.fixes.into_iter())
            .map(|fix| Fix {
                label: fix.label,
                edits: edits(text, fix.edits),
            })
            .collect(),
        range: range(text, diagnostic.range),
        severity: match diagnostic.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        },
        message: diagnostic.message,
        help: diagnostic.help,
        source: format!("{:?}", diagnostic.source).to_lowercase(),
    }
}

/// The bytes of each chart of the column of charts of `batches`, by row.
fn charts(batches: &[RecordBatch]) -> Vec<Vec<u8>> {
    let mut charts = Vec::new();
    for batch in batches {
        let schema = batch.schema();
        let Some(column) = (schema.fields().iter()).position(|field| is_chart_field(field)) else {
            continue;
        };
        let column = batch.column(column);
        for row in 0..column.len() {
            if column.is_null(row) {
                continue;
            }
            charts.push(match column.data_type() {
                DataType::BinaryView => column.as_binary_view().value(row).to_vec(),
                DataType::LargeBinary => column.as_binary::<i64>().value(row).to_vec(),
                _ => column.as_binary::<i32>().value(row).to_vec(),
            });
        }
    }
    charts
}

impl SqlProject {
    /// Opens the project of `files`, each a path relative to the project's root and its bytes,
    /// in a store in memory named `name`, such as `sales`, and loads its data scripts, in a
    /// session of one partition, since a page runs one task at a time.
    pub async fn open(name: &str, files: Vec<(String, Vec<u8>)>) -> Result<SqlProject, String> {
        let files = embedded(name, files).await?;
        let mut project = Self::analyze(&files).await?;
        let (loader, mut state) = load(files).await?;
        {
            let analysis = project.analysis.get_mut();
            for path in analysis.project().files() {
                if let Some(text) = analysis.chart_input(path) {
                    state = loader
                        .read_chart_files(path, text)
                        .await
                        .map_err(|error| error.to_string())?;
                }
            }
            analysis.apply(&state);
        }
        project.loader = Some(loader);
        Ok(project)
    }

    /// Opens only the language service. Data files need directory entries but no bytes.
    pub async fn language(name: &str, files: Vec<(String, Vec<u8>)>) -> Result<Self, String> {
        Self::analyze(&embedded(name, files).await?).await
    }

    async fn analyze(files: &ProjectFiles) -> Result<Self, String> {
        let charts = files.chart_scripts().to_vec();

        let modules = files
            .modules()
            .iter()
            .map(|module| module.path.clone())
            .collect();
        let analysis = Analysis::new(files)
            .await
            .map_err(|error| error.to_string())?;
        Ok(SqlProject {
            loader: None,
            analysis: RefCell::new(analysis),
            schemas: RefCell::default(),
            charts,
            modules,
        })
    }

    /// Updates the schema view of a language session without opening a data file.
    pub fn apply_schemas(&self, bytes: &[u8]) -> Result<Vec<String>, String> {
        if self.loader.is_some() {
            return Err("Only language sessions accept schemas".into());
        }
        let snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if *self.schemas.borrow() == snapshot {
            return Ok(Vec::new());
        }
        let tables = snapshot
            .iter()
            .cloned()
            .map(|(files, schema)| {
                let table = schema.map(|schema| {
                    Arc::new(datafusion::datasource::empty::EmptyTable::new(schema))
                        as Arc<dyn datafusion::catalog::TableProvider>
                });
                (files, table)
            })
            .collect();
        self.schemas.replace(snapshot);
        Ok(self
            .analysis
            .borrow_mut()
            .set_file_tables(tables)
            .into_iter()
            .collect())
    }

    /// The paths of the project's chart scripts.
    pub fn chart_scripts(&self) -> &[String] {
        &self.charts
    }

    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// The text of the file at `path`, as the editor's last change left it.
    pub fn text(&self, path: &str) -> Option<String> {
        let analysis = self.analysis.borrow();
        let document = analysis.project().document(path)?;
        Some(document.text().to_string())
    }

    /// The bytes of the charts of the last query of the chart script at `path`, with its text, one
    /// for each row of the query's rows.
    pub async fn charts(&self, path: &str) -> Result<Vec<Vec<u8>>, String> {
        let text = self
            .text(path)
            .ok_or_else(|| format!("the project has no chart script {path}"))?;
        let loader = self
            .loader
            .as_ref()
            .ok_or("Language sessions cannot run queries")?;
        run_charts(loader, path, &text).await
    }

    /// Sets the text of the file at `path` to `text`, as an editor changes it: the analysis of
    /// every file reads it, and a data script or a module loads again, with the scripts
    /// downstream of it.
    pub async fn set_text(&self, path: &str, text: String) -> Result<(), String> {
        let role = self.analysis.borrow().project().role(path).cloned();
        let Some(role) = role else {
            return Err(format!("the project has no script {path}"));
        };
        (self.analysis.borrow_mut().project_mut()).set_texts([(path, text.clone())]);
        let Some(loader) = &self.loader else {
            return Ok(());
        };
        if matches!(role, FileRole::Module { .. }) {
            let (_, state) =
                (loader.reload(path, text).await).map_err(|error| error.to_string())?;
            self.analysis.borrow_mut().apply(&state);
        } else {
            // Release the editor borrow before the asynchronous metadata read.
            let input = self.analysis.borrow().chart_input(path).map(str::to_owned);
            if let Some(input) = input {
                let state = loader
                    .read_chart_files(path, &input)
                    .await
                    .map_err(|error| error.to_string())?;
                let mut analysis = self.analysis.borrow_mut();
                if analysis.chart_input(path) == Some(input.as_str()) {
                    analysis.apply(&state);
                }
            }
        }
        Ok(())
    }

    /// The errors and the warnings of the file at `path`.
    pub fn diagnostics(&self, path: &str) -> Vec<Diagnostic> {
        let analysis = self.analysis.borrow();
        let Some(text) = self.text(path) else {
            return Vec::new();
        };
        (analysis.project().diagnostics(path).into_iter())
            .map(|found| diagnostic(&text, found))
            .collect()
    }

    /// The completions at the position `at` of the file at `path`.
    pub fn completions(&self, path: &str, at: u32) -> Option<Completions> {
        let text = self.text(path)?;
        let analysis = self.analysis.borrow();
        let completions = analysis.project().completions(path, offset(&text, at));
        Some(Completions {
            range: range(&text, completions.range),
            items: (completions.items.into_iter())
                .map(|item| CompletionItem {
                    label: item.label,
                    kind: kind(item.kind),
                    detail: item.detail,
                    documentation: item.documentation,
                    insert: item.insert,
                    filter: item.filter,
                    sort: item.sort,
                })
                .collect(),
        })
    }

    /// The hover at the position `at` of the file at `path`.
    pub fn hover(&self, path: &str, at: u32) -> Option<Hover> {
        let text = self.text(path)?;
        let analysis = self.analysis.borrow();
        let hover = analysis.project().hover(path, offset(&text, at))?;
        Some(Hover {
            range: range(&text, hover.range),
            markdown: hover.markdown,
        })
    }

    /// The forms of the call at the position `at` of the file at `path`.
    pub fn signature_help(&self, path: &str, at: u32) -> Option<SignatureHelp> {
        let text = self.text(path)?;
        let analysis = self.analysis.borrow();
        let help = analysis.project().signature_help(path, offset(&text, at))?;
        Some(SignatureHelp {
            signatures: (help.signatures.into_iter())
                .map(|form| Signature {
                    parameters: (form.parameters.iter())
                        .map(|parameter| Parameter {
                            documentation: parameter.documentation.clone(),
                            start: position(&form.label, parameter.range.start),
                            end: position(&form.label, parameter.range.end),
                        })
                        .collect(),
                    label: form.label,
                    documentation: form.documentation,
                    active_parameter: form.active_parameter,
                })
                .collect(),
            active_signature: help.active_signature,
        })
    }

    /// The outline of the file at `path`.
    pub fn symbols(&self, path: &str) -> Vec<Symbol> {
        let Some(text) = self.text(path) else {
            return Vec::new();
        };
        let analysis = self.analysis.borrow();
        let Some(document) = analysis.project().document(path) else {
            return Vec::new();
        };
        (document.symbols().into_iter())
            .map(|item| symbol(&text, item))
            .collect()
    }

    /// The classes of the tokens of the file at `path`, which the analysis refines, in the order
    /// of the text.
    pub fn highlights(&self, path: &str) -> Vec<Highlight> {
        let Some(text) = self.text(path) else {
            return Vec::new();
        };
        let analysis = self.analysis.borrow();
        let Some(document) = analysis.project().document(path) else {
            return Vec::new();
        };
        (document.highlights().into_iter())
            .map(|highlight| Highlight {
                range: range(&text, highlight.range),
                kind: format!("{:?}", highlight.highlight),
                definition: highlight.definition,
            })
            .collect()
    }

    /// The definition of the name at the position `at` of the file at `path`, in any file of the
    /// project.
    pub fn definition(&self, path: &str, at: u32) -> Option<Definition> {
        let text = self.text(path)?;
        let analysis = self.analysis.borrow();
        let link = analysis.project().definition(path, offset(&text, at))?;
        let target = self.text(&link.path)?;
        Some(Definition {
            origin: range(&text, link.origin),
            target: range(&target, link.target),
            path: link.path,
        })
    }

    /// The uses of the definition of the name at the position `at` of the file at `path`, and the
    /// names that define it, in every file of the project.
    pub fn references(&self, path: &str, at: u32) -> Vec<Reference> {
        let Some(text) = self.text(path) else {
            return Vec::new();
        };
        let analysis = self.analysis.borrow();
        let found = analysis.project().references(path, offset(&text, at));
        (found.into_iter())
            .filter_map(|reference| {
                let text = self.text(&reference.path)?;
                Some(Reference {
                    range: range(&text, reference.range),
                    path: reference.path,
                    definition: reference.definition,
                })
            })
            .collect()
    }

    /// The range of the name at the position `at` of the file at `path` that a rename renames, or
    /// why it can't be renamed.
    pub fn prepare_rename(&self, path: &str, at: u32) -> Result<Range, String> {
        let text = self.text(path).ok_or_else(|| format!("no file {path}"))?;
        let analysis = self.analysis.borrow();
        let renamed = analysis.project().prepare_rename(path, offset(&text, at))?;
        Ok(range(&text, renamed))
    }

    /// The edits of each file that rename the name at the position `at` of the file at `path` to
    /// `name`, or why it can't be renamed. The editor applies them, then sets each file's text.
    pub fn rename(&self, path: &str, at: u32, name: &str) -> Result<Vec<FileEdits>, String> {
        let text = self.text(path).ok_or_else(|| format!("no file {path}"))?;
        let analysis = self.analysis.borrow();
        let renamed = analysis.project().rename(path, offset(&text, at), name)?;
        Ok((renamed.into_iter())
            .filter_map(|(path, found)| {
                let text = self.text(&path)?;
                Some(FileEdits {
                    edits: edits(&text, found),
                    path,
                })
            })
            .collect())
    }

    /// The edits that format the file at `path`, as `avenger fmt` formats it.
    pub fn formatting(&self, path: &str) -> Vec<Edit> {
        let Some(text) = self.text(path) else {
            return Vec::new();
        };
        let analysis = self.analysis.borrow();
        let Some(document) = analysis.project().document(path) else {
            return Vec::new();
        };
        edits(&text, document.formatting())
    }

    /// The ranges of the file at `path` that an editor folds.
    pub fn folding_ranges(&self, path: &str) -> Vec<Folding> {
        let Some(text) = self.text(path) else {
            return Vec::new();
        };
        let analysis = self.analysis.borrow();
        let Some(document) = analysis.project().document(path) else {
            return Vec::new();
        };
        (document.folding_ranges().into_iter())
            .map(|folding| Folding {
                range: range(&text, folding.range),
                comment: folding.comment,
            })
            .collect()
    }
}

pub(crate) async fn embedded(
    name: &str,
    files: Vec<(String, Vec<u8>)>,
) -> Result<ProjectFiles, String> {
    let source = FileSource::embedded(name, files)
        .await
        .map_err(|error| error.to_string())?;
    ProjectFiles::open(source)
        .await
        .map_err(|error| error.to_string())
}

async fn load(files: ProjectFiles) -> Result<(Loader, avenger_sql_project::LoadState), String> {
    let ctx = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    Loader::load(files, ctx).await.map_err(|e| e.to_string())
}

async fn run_charts(loader: &Loader, path: &str, text: &str) -> Result<Vec<Vec<u8>>, String> {
    let query = (loader.run_chart(path, text).await).map_err(|error| error.to_string())?;
    let batches = query.collect().await.map_err(|error| error.to_string())?;
    Ok(charts(&batches))
}

// The provider stays with DataFusion. The language service can plan against its schema.
type Snapshot = Vec<(
    avenger_sql::data::Files,
    Result<datafusion::arrow::datatypes::SchemaRef, String>,
)>;

/// Query side of a split project. The editor supplies the current chart text.
pub struct Queries {
    loader: Loader,
    modules: Vec<String>,
    charts: Vec<String>,
}

impl Queries {
    /// Loads the modules and discovers file schemas.
    pub async fn open(files: ProjectFiles) -> Result<Self, String> {
        let modules = files.modules().iter().map(|m| m.path.clone()).collect();
        let charts = files.chart_scripts().to_vec();
        let source = files.source().clone();
        let (loader, _) = load(files).await?;
        for path in &charts {
            let text = source.read_text(path).await.map_err(|e| e.to_string())?;
            if avenger_sql_syntax::parse(&text)
                .syntax()
                .descendants()
                .any(|n| {
                    matches!(
                        n.kind(),
                        avenger_sql_syntax::SyntaxKind::CREATE_EXTERNAL_TABLE_STMT
                            | avenger_sql_syntax::SyntaxKind::LOAD_DATA_STMT
                    )
                })
            {
                loader
                    .read_chart_files(path, &text)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(Self {
            loader,
            modules,
            charts,
        })
    }

    /// Reloads a module or discovers schemas referenced by a chart.
    pub async fn update(&self, path: &str, text: String) -> Result<(), String> {
        if self.modules.iter().any(|m| m == path) {
            self.loader
                .reload(path, text)
                .await
                .map_err(|e| e.to_string())?;
        } else if self.charts.iter().any(|p| p == path) {
            self.loader
                .read_chart_files(path, &text)
                .await
                .map_err(|e| e.to_string())?;
        } else {
            return Err(format!("the project has no script {path}"));
        }
        Ok(())
    }

    /// Returns a snapshot for a language session running the same build.
    pub async fn schemas(&self) -> Result<Vec<u8>, String> {
        let snapshot: Snapshot = self
            .loader
            .file_tables()
            .await
            .into_iter()
            .map(|(files, table)| {
                (
                    files,
                    table.map(|t| {
                        Arc::new(datafusion::arrow::datatypes::Schema::new(
                            t.schema().fields().clone(),
                        ))
                    }),
                )
            })
            .collect();
        serde_json::to_vec(&snapshot).map_err(|e| e.to_string())
    }

    /// Runs a preview against the loaded modules.
    pub async fn charts(&self, path: &str, text: &str) -> Result<Vec<Vec<u8>>, String> {
        if !self.charts.iter().any(|chart| chart == path) {
            return Err(format!("the project has no chart script {path}"));
        }
        run_charts(&self.loader, path, text).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_count_utf16_code_units() {
        let text = "é𝄞x";
        assert_eq!(position(text, 2), 1);
        assert_eq!(position(text, 6), 3);
        assert_eq!(offset(text, 3), Offset::from(6));
        assert_eq!(offset(text, 9), Offset::from(text.len() as u32));
    }
}
