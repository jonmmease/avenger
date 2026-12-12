//! Editor features of avenger-sql scripts: diagnostics, semantic highlighting, the outline,
//! folding and selection ranges, go to definition, references, rename, hover, completion,
//! signature help, and formatting.
//!
//! A [`Document`] parses and analyzes the text of a file once, in the mode of its [`Role`]: a
//! chart script, a data script, or a module. Each of its requests reads that parse and analysis.
//! A [`Project`] holds a document for each file of a project, the dependency graph of its data
//! scripts, and the catalog of their tables, and answers the requests that cross files:
//! diagnostics, go to definition, references, and rename.
//! The requests mirror those of the Language Server Protocol, without the protocol: positions
//! and ranges are byte offsets of the text, [`Offset`] and [`TextRange`], and a host converts
//! them to its own units, such as the UTF-16 positions of the protocol or the character indices
//! of a text widget. A request takes an offset at a character boundary of the text, and an offset
//! past the end reads as the end.
//!
//! ```
//! use std::sync::Arc;
//!
//! use avenger_sql::{analysis::Options, catalog::MemoryCatalog, library::Library};
//! use avenger_sql_language::{CompletionKind, Document, Role};
//! use datafusion::arrow::datatypes::{DataType, Field, Schema};
//!
//! let schema = Schema::new(vec![Field::new("species", DataType::Utf8, true)]);
//! let catalog = MemoryCatalog::new().with_schema(&["penguins"], Arc::new(schema));
//! let text = "FROM penguins |> WHERE ";
//! let document = Document::new(
//!     text,
//!     Role::Script,
//!     Arc::new(catalog),
//!     Arc::new(Library::new()),
//!     Options::default(),
//! );
//! let completions = document.completions((text.len() as u32).into());
//! let species = completions.items.iter().find(|item| item.label == "species").unwrap();
//! assert_eq!(species.kind, CompletionKind::Column);
//! assert_eq!(species.detail.as_deref(), Some("STRING"));
//! ```

mod completion;
mod data;
mod embedded;
mod hover;
mod markup;
mod members;
mod navigation;
mod on_type;
mod outline;
mod project;
mod signature;

use std::sync::Arc;

use avenger_sql::{
    analysis::{Analysis, Model, ModuleAnalysis, Options},
    catalog::Catalog,
    data::{DataAnalysis, Definition},
    library::Library,
};
use avenger_sql_syntax::{
    ast, ast::AstNode, highlight, Parse, SyntaxKind, SyntaxNode, SyntaxToken,
};

pub use avenger_sql_syntax::{
    DiagnosticCode, Fix, Highlight, HighlightRange, Offset, Role, TextEdit, TextRange, TypstTag,
};
pub use completion::{CompletionItem, CompletionKind, Completions};
pub use embedded::{Embedded, EmbeddedString};
pub use hover::Hover;
pub use navigation::{DefinitionLink, Reference};
pub use on_type::ON_TYPE_TRIGGERS;
pub use outline::{FoldingRange, Symbol, SymbolKind};
pub use project::{FileRole, Project, ProjectLink, ProjectReference};
pub use signature::{ParameterInfo, SignatureHelp, SignatureInfo};

/// The text of a file, its role, its parse, and its analysis, which the requests of an editor
/// read.
///
/// A `Document` is `Send` and `Sync`, so a host can analyze a text off its main thread and answer
/// requests from several threads. Every edit of the text makes a new `Document`.
pub struct Document {
    text: String,
    role: Role,
    /// The starts of the cells of a script of a Quarto document's cells, or none.
    cells: Arc<[Offset]>,
    parse: Parse,
    analysis: Analyzed,
    catalog: Arc<dyn Catalog + Send + Sync>,
    library: Arc<Library>,
    options: Options,
    /// The paths of the files under the project's data root, relative to it, which completion
    /// offers in a URI.
    paths: Arc<[String]>,
}

/// The analysis of a text by its role.
enum Analyzed {
    /// A chart script's analysis, which is much larger than the others.
    Script(Box<Analysis>),
    Data(DataAnalysis),
    Module(ModuleAnalysis),
}

// A `Document` crosses threads. It keeps the green tree of its parse, and each request makes the
// root node of the tree, whose nodes cannot cross threads.
const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Document>();
};

/// An error or a warning of a script: of its syntax, of its analysis, or of its project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub range: TextRange,
    pub message: String,
    /// What to do about the error, beyond its message.
    pub help: Option<String>,
    pub severity: Severity,
    pub source: Source,
    /// The code of an error of the syntax or of a warning of a read of the events. Another
    /// diagnostic has none.
    pub code: Option<Code>,
    /// The edits that fix the error, which an editor offers as code actions.
    pub fixes: Vec<Fix>,
}

/// The kind of a diagnostic, for a host that handles a kind itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Code {
    /// An error of the syntax.
    Syntax(DiagnosticCode),
    /// A warning of a read of `avenger.events` that does not run incrementally, or that runs
    /// incrementally at a cost that grows, with the name of the kind of its cause, as `window`
    /// or `group-per-event`.
    Events(&'static str),
}

/// Whether a diagnostic is an error, or a warning of a text that works here and can fail
/// elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    Error,
    Warning,
}

/// What found an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// The lexer, the parser, or the validation of the syntax tree.
    Syntax,
    /// The analysis, which resolves names and types and plans the queries.
    Analysis,
    /// A [`Project`], from its files together: the names that two data scripts define, the
    /// cycles of data scripts, the reads of the tables of data scripts that would not load, and
    /// the URIs outside the project's data root.
    Project,
    /// The host's loader of the project, which reads files and runs the data scripts: the errors
    /// that the host passes to [`Project::set_loader_diagnostics`].
    Loader,
    /// Typst's parser of the strings of Typst markup, such as a title, whose errors fail the
    /// chart's render.
    Typst,
    /// The options of a cell of a Quarto document, its leading `#|` lines, which avenger reads
    /// as YAML.
    Options,
}

impl Document {
    /// The function of the call, table function source, or pipe `CALL` `call`: a constructor of a
    /// chart's option, by the name that the parameter of its argument gives it, an imported
    /// standard-module tool or widget, or a function of the library.
    fn called(&self, call: &SyntaxNode) -> Option<avenger_sql::library::context::Called<'_>> {
        use avenger_sql::library::context::{called_with, Called};
        called_with(&self.library, call, &|names| self.imported_builtin(names)).or_else(|| {
            let function = self.library.get(&hover::callee(call)?)?;
            Some(Called {
                function,
                name: function.name.clone(),
                fills: None,
            })
        })
    }

    /// The library descriptor of a Rust-implemented standard-module built-in (`avenger.tools` or
    /// `avenger.controls`) imported under `names` in this document, if any.
    fn imported_builtin(&self, names: &[String]) -> Option<&avenger_sql::library::Function> {
        use avenger_sql::catalog::{import_exports, module_exports};
        use avenger_sql::library::standard;
        use avenger_sql_syntax::ast::{self, AstNode};

        let modules = |path: &[String]| {
            if standard::is_standard(path) {
                standard::text(path)
            } else {
                self.catalog.module(path)
            }
        };
        let root = self.root();
        let imports: Vec<ast::ImportStmt> = root
            .descendants()
            .filter_map(ast::ImportStmt::cast)
            .collect();
        match names {
            [name] => {
                for import in &imports {
                    for export in import_exports(import, &modules) {
                        if export.name.eq_ignore_ascii_case(name) {
                            if let Some(function) = self
                                .library
                                .standard_builtin(&export.item.module, &export.item.name)
                            {
                                return Some(function);
                            }
                        }
                    }
                }
                None
            }
            [alias, member] => {
                for import in &imports {
                    if import.star().is_some() {
                        continue;
                    }
                    let Some(path) = import.path().and_then(|p| p.names()) else {
                        continue;
                    };
                    if modules(&path).is_none() {
                        continue;
                    }
                    let Some(bound_alias) = import
                        .alias()
                        .and_then(|a| a.name()?.text())
                        .or_else(|| path.last().cloned())
                    else {
                        continue;
                    };
                    if !bound_alias.eq_ignore_ascii_case(alias) {
                        continue;
                    }
                    for export in module_exports(&path, &modules) {
                        if export.name.eq_ignore_ascii_case(member) {
                            if let Some(function) = self
                                .library
                                .standard_builtin(&export.item.module, &export.item.name)
                            {
                                return Some(function);
                            }
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Every Rust-implemented standard-module built-in (`avenger.tools` or `avenger.controls`)
    /// bound as a bare name in this document via single-item or wildcard `IMPORT MODULE`.
    pub(crate) fn imported_builtins(
        &self,
    ) -> Vec<(
        String,
        &'static avenger_sql::library::standard::StandardBuiltin,
        &avenger_sql::library::Function,
    )> {
        use avenger_sql::catalog::import_exports;
        use avenger_sql::library::standard;
        use avenger_sql_syntax::ast::{self, AstNode};

        let modules = |path: &[String]| {
            if standard::is_standard(path) {
                standard::text(path)
            } else {
                self.catalog.module(path)
            }
        };
        let mut found = Vec::new();
        for import in self.root().descendants().filter_map(ast::ImportStmt::cast) {
            for export in import_exports(&import, &modules) {
                let Some(builtin) =
                    standard::builtin_in_module(&export.item.module, &export.item.name)
                else {
                    continue;
                };
                let Some(function) = self
                    .library
                    .standard_builtin(&export.item.module, &export.item.name)
                else {
                    continue;
                };
                found.push((export.name, builtin, function));
            }
        }
        found
    }

    /// Parses and analyzes `text`, a file of the role `role`, whose tables come from `catalog`
    /// and whose functions come from `library`. A chart script analyzes with
    /// [`avenger_sql::analyze`], a data script with [`avenger_sql::analyze_data`], and a module
    /// with [`avenger_sql::analyze_module`], whose catalog gives the modules that it imports. The
    /// catalog of a chart script and a data script gives the tables of their files, as
    /// [`Catalog::files`].
    pub fn new(
        text: impl Into<String>,
        role: Role,
        catalog: Arc<dyn Catalog + Send + Sync>,
        library: Arc<Library>,
        options: Options,
    ) -> Self {
        Document::build(text.into(), role, Arc::from([]), catalog, library, options)
    }

    /// Parses and analyzes `text`, a chart script that holds the cells of a Quarto document,
    /// whose cells start at `cells`, as [`Document::new`] does a script, with each cell able to
    /// start with `DECLARE`s, as [`avenger_sql_syntax::parse_cells`] reads it.
    pub fn new_cells(
        text: impl Into<String>,
        cells: Arc<[Offset]>,
        catalog: Arc<dyn Catalog + Send + Sync>,
        library: Arc<Library>,
        options: Options,
    ) -> Self {
        Document::build(text.into(), Role::Script, cells, catalog, library, options)
    }

    fn build(
        text: String,
        role: Role,
        cells: Arc<[Offset]>,
        catalog: Arc<dyn Catalog + Send + Sync>,
        library: Arc<Library>,
        options: Options,
    ) -> Self {
        let (parse, analysis) = match role {
            Role::Script => {
                let parse = match cells.is_empty() {
                    true => avenger_sql_syntax::parse(&text),
                    false => avenger_sql_syntax::parse_cells(&text, &cells),
                };
                let analysis =
                    avenger_sql::analyze(&parse.syntax(), catalog.as_ref(), &library, &options);
                (parse, Analyzed::Script(Box::new(analysis)))
            }
            Role::Data => {
                let parse = avenger_sql_syntax::parse_data(&text);
                let analysis = avenger_sql::analyze_data(
                    &parse.syntax(),
                    catalog.as_ref(),
                    &library,
                    &options,
                );
                (parse, Analyzed::Data(analysis))
            }
            Role::Module => {
                let parse = avenger_sql_syntax::parse_module(&text);
                let analysis = avenger_sql::analyze_module(
                    &parse.syntax(),
                    catalog.as_ref(),
                    &library,
                    &options,
                );
                (parse, Analyzed::Module(analysis))
            }
        };
        Self {
            text,
            role,
            cells,
            parse,
            analysis,
            catalog,
            library,
            options,
            paths: Arc::from([]),
        }
    }

    /// The document with `paths`, the paths of the files under the data root of its project,
    /// relative to that root and separated by `/`, as `sales.csv` or `regions/west.csv`.
    /// Completion in a URI offers them, and the directories that hold them. The host lists the
    /// files, since a document reads none.
    pub fn with_paths(mut self, paths: Arc<[String]>) -> Self {
        self.paths = paths;
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The role of the text, which its parse and its analysis follow.
    pub fn role(&self) -> Role {
        self.role
    }

    /// The starts of the cells of a script of a Quarto document's cells, or none.
    pub fn cells(&self) -> &[Offset] {
        &self.cells
    }

    /// The analysis of a chart script: the plans of its statements, which a host runs, and its
    /// model. `None` for a text of another role.
    pub fn analysis(&self) -> Option<&Analysis> {
        match &self.analysis {
            Analyzed::Script(analysis) => Some(analysis.as_ref()),
            Analyzed::Data(_) | Analyzed::Module(_) => None,
        }
    }

    /// The analysis of a data script: the tables, views, and schemas that it defines, the reads
    /// that leave it, and its model. `None` for a text of another role.
    pub fn data_analysis(&self) -> Option<&DataAnalysis> {
        match &self.analysis {
            Analyzed::Data(analysis) => Some(analysis),
            Analyzed::Script(_) | Analyzed::Module(_) => None,
        }
    }

    /// The analysis of a module: its functions and constants with their types, and its model.
    /// `None` for a text of another role.
    pub fn module_analysis(&self) -> Option<&ModuleAnalysis> {
        match &self.analysis {
            Analyzed::Module(analysis) => Some(analysis),
            Analyzed::Script(_) | Analyzed::Data(_) => None,
        }
    }

    /// The statements of the text that define a table, a view, or a schema, or load files into a
    /// table, in the order of the text: a data script's, and a chart script's own tables of
    /// files. A module has none.
    pub(crate) fn definitions(&self) -> &[Definition] {
        match &self.analysis {
            Analyzed::Script(analysis) => &analysis.file_tables,
            Analyzed::Data(analysis) => &analysis.definitions,
            Analyzed::Module(_) => &[],
        }
    }

    /// The text of a chart script as the script that its lifted calls plan: each pipe
    /// `AGGREGATE` with a mark call that computes statistics in its channels becomes its staged
    /// pipe query, and the ranges that the printer wrote mark it. `None` for a text with an
    /// error, and for a text of another role.
    pub fn lifted(&self) -> Option<avenger_sql::analysis::Lifted> {
        self.analysis()?.lift(&self.text)
    }

    /// The semantic model of the text's queries.
    fn model(&self) -> &Model {
        match &self.analysis {
            Analyzed::Script(analysis) => &analysis.model,
            Analyzed::Data(analysis) => &analysis.model,
            Analyzed::Module(analysis) => &analysis.model,
        }
    }

    /// The errors of the analysis.
    fn analysis_diagnostics(&self) -> &[avenger_sql::analysis::Diagnostic] {
        match &self.analysis {
            Analyzed::Script(analysis) => &analysis.diagnostics,
            Analyzed::Data(analysis) => &analysis.diagnostics,
            Analyzed::Module(analysis) => &analysis.diagnostics,
        }
    }

    /// The errors of the text, in the order of their ranges. An error of the analysis inside a
    /// statement with an error of the syntax is left out: the analysis reads what the parser
    /// could make of the statement, so its errors there repeat the syntax's. An error of the
    /// syntax belongs to the statement before it, as an error at the `;` that ends it does.
    ///
    /// An error of the analysis that comes from a schema that the catalog doesn't know is left
    /// out too, so that a table without a schema has its error once, where its schema fails. A
    /// read of files whose table the catalog doesn't give, as [`Catalog::files`], in a data
    /// script or a chart script, has no error at its URIs, and a statement that reads a table
    /// whose schema is unknown has no errors of the analysis: a table of this script whose
    /// statement has an error, or a table that the catalog defines, as
    /// [`Catalog::definition`], and holds no table of, such as a table of a project's data
    /// script with an error. A [`Project`] gives a document such a catalog, and reports each
    /// read of such a table with an error that names the data script that defines it.
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let root = self.root();
        let syntax = self.parse.diagnostics();
        let statements: Vec<ast::Stmt> = statements(&root).collect();
        let end = Offset::from(self.text.len() as u32);
        let ranges: Vec<TextRange> = (statements.iter().enumerate())
            .map(|(i, stmt)| {
                let next = statements.get(i + 1);
                let next = next.map_or(end, |next| next.syntax().text_range().start());
                TextRange::new(stmt.syntax().text_range().start(), next)
            })
            .collect();
        let broken: Vec<TextRange> = (ranges.iter().enumerate())
            .filter(|(i, range)| {
                (syntax.iter()).any(|diagnostic| range.contains_inclusive(diagnostic.range.start()))
                    || self.reads_unknown(&statements[*i])
            })
            .map(|(_, range)| *range)
            .collect();
        let unread: Vec<TextRange> = match self.role {
            Role::Data | Role::Script => (avenger_sql::data::file_reads(&root).into_iter())
                .filter(|read| self.catalog.files(&read.files).is_none())
                .map(|read| read.uris)
                .collect(),
            Role::Module => Vec::new(),
        };
        let mut diagnostics: Vec<Diagnostic> = (syntax.iter())
            .map(|diagnostic| Diagnostic {
                range: diagnostic.range,
                message: diagnostic.message.clone(),
                help: diagnostic.help.clone(),
                severity: Severity::Error,
                source: Source::Syntax,
                code: Some(Code::Syntax(diagnostic.code)),
                fixes: diagnostic.fixes.clone(),
            })
            .collect();
        diagnostics.extend(
            (self.analysis_diagnostics().iter())
                .filter(|diagnostic| {
                    !(broken.iter()).any(|range| range.intersect(diagnostic.range).is_some())
                        && !unread.contains(&diagnostic.range)
                })
                .map(|diagnostic| Diagnostic {
                    range: diagnostic.range,
                    message: diagnostic.message.clone(),
                    help: diagnostic.help.clone(),
                    severity: Severity::Error,
                    source: Source::Analysis,
                    code: None,
                    fixes: diagnostic.fixes.clone(),
                }),
        );
        if let Analyzed::Script(analysis) = &self.analysis {
            diagnostics.extend((analysis.warnings.iter()).map(|warning| Diagnostic {
                range: warning.range,
                message: warning.message.clone(),
                help: warning.help.clone(),
                severity: Severity::Warning,
                source: Source::Analysis,
                code: match warning.code {
                    Some(avenger_sql::analysis::DiagnosticCode::Events(kind)) => {
                        Some(Code::Events(kind))
                    }
                    _ => None,
                },
                fixes: Vec::new(),
            }));
        }
        diagnostics.extend(self.markup_diagnostics());
        diagnostics.sort_by_key(|diagnostic| diagnostic.range.start());
        diagnostics
    }

    /// Whether the statement `statement` reads a table whose schema is unknown: a table of this
    /// script whose statement has an error, or a table that the catalog defines and holds no
    /// table of.
    fn reads_unknown(&self, statement: &ast::Stmt) -> bool {
        let tables = avenger_sql::catalog::references(statement.syntax()).tables;
        (tables.iter()).any(
            |read| match self.own_table(&read.names, read.range.start()) {
                Some(index) => self.definitions()[index].schema.is_none(),
                None => {
                    self.catalog.table(&read.names).is_none()
                        && self.catalog.definition(&read.names).is_some()
                        && !self.catalog.has_schema(&read.names)
                }
            },
        )
    }

    /// The edits that format the text in the style of `avenger-sql/STYLE.md`: one edit of the
    /// range between the text's longest common prefix and suffix with the formatted text, or none
    /// when the text is already formatted. A statement with an error stays as written.
    pub fn formatting(&self) -> Vec<TextEdit> {
        let formatted = avenger_sql_syntax::format::format(&self.text, self.role);
        let (old, new) = (self.text.as_bytes(), formatted.as_bytes());
        let mut prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        while !self.text.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let limit = old.len().min(new.len()) - prefix;
        let mut suffix = (old.iter().rev().zip(new.iter().rev()))
            .take(limit)
            .take_while(|(a, b)| a == b)
            .count();
        while !self.text.is_char_boundary(old.len() - suffix) {
            suffix -= 1;
        }
        if prefix == old.len() && prefix == new.len() {
            return Vec::new();
        }
        let range = TextRange::new(
            Offset::from(prefix as u32),
            Offset::from((old.len() - suffix) as u32),
        );
        vec![TextEdit::new(range, &formatted[prefix..new.len() - suffix])]
    }

    /// The classes of the tokens, for semantic highlighting: the classes of the syntax, which the
    /// analysis refines where it resolved a name, a function, or a value of a set, and in a string
    /// of Typst markup, the classes that Typst gives its ranges, between ranges of the string. The
    /// ranges are in the order of the text, without overlaps.
    pub fn highlights(&self) -> Vec<HighlightRange> {
        let mut ranges = highlight(&self.root());
        self.model().refine_highlights(&mut ranges);
        self.split_markup(ranges)
    }

    /// The root of the syntax tree, made for each request.
    pub fn root(&self) -> SyntaxNode {
        self.parse.syntax()
    }

    /// `offset`, or the end of the text for an offset past it.
    fn clamp(&self, offset: Offset) -> Offset {
        offset.min(Offset::from(self.text.len() as u32))
    }

    fn slice(&self, range: TextRange) -> &str {
        &self.text[std::ops::Range::<usize>::from(range)]
    }
}

/// The statements of the script `root`.
fn statements(root: &SyntaxNode) -> impl Iterator<Item = ast::Stmt> {
    ast::Script::cast(root.clone())
        .into_iter()
        .flat_map(|script| script.stmts())
}

/// The range of `node` from its first token to its last, without the whitespace and comments
/// around them, which a statement's node holds.
pub(crate) fn trimmed(node: &SyntaxNode) -> TextRange {
    let mut tokens = (node.descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia());
    match tokens.next() {
        Some(first) => {
            let last = tokens.last().unwrap_or_else(|| first.clone());
            TextRange::new(first.text_range().start(), last.text_range().end())
        }
        None => node.text_range(),
    }
}

/// The last token of `root` that is not whitespace or a comment and ends at or before `offset`.
pub(crate) fn token_before(root: &SyntaxNode, offset: Offset) -> Option<SyntaxToken> {
    if offset == Offset::from(0) {
        return None;
    }
    let mut token = root.token_at_offset(offset).left_biased()?;
    loop {
        if !token.kind().is_trivia() && token.text_range().end() <= offset {
            return Some(token);
        }
        token = token.prev_token()?;
    }
}

/// The node of `root` whose range is `range`, of the kind `kind`.
fn node_at(root: &SyntaxNode, range: TextRange, kind: SyntaxKind) -> Option<SyntaxNode> {
    let element = root.covering_element(range);
    let node = match element {
        avenger_sql_syntax::SyntaxElement::Node(node) => node,
        avenger_sql_syntax::SyntaxElement::Token(token) => token.parent()?,
    };
    node.ancestors()
        .take_while(|node| node.text_range() == range)
        .find(|node| node.kind() == kind)
}

/// `name` as a script writes it: as it is when it is a plain name, and in backticks when it is
/// not, or when it is a reserved word, as completion inserts a name. A host that inserts a name of
/// its own, such as a column that a list of tables shows, writes it the same way.
pub fn quote(name: &str) -> String {
    let plain = (name.chars().next()).is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match plain && !avenger_sql_syntax::is_reserved(name) {
        true => name.to_string(),
        false => format!("`{}`", escape(name)),
    }
}

/// `name` as the inside of a quoted name writes it, with `\` before a backslash or a backtick.
pub(crate) fn escape(name: &str) -> String {
    name.replace('\\', "\\\\").replace('`', "\\`")
}

/// `text` with each run of whitespace as one space.
pub(crate) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first line of `text`, without the whitespace around it, shortened to `max` characters.
fn first_line(text: &str, max: usize) -> String {
    let line = text.trim().lines().next().unwrap_or_default().trim();
    match line.chars().count() > max {
        true => format!("{}…", line.chars().take(max).collect::<String>()),
        false => line.to_string(),
    }
}
