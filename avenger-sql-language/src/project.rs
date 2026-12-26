//! The files of a project together: a document for each file, the dependency graph of the data
//! scripts and the catalog of their tables, the project's diagnostics, and the requests that
//! cross files.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use avenger_sql::{
    analysis::Options,
    catalog::{imported_modules, references, same_path, Catalog, FilesTable, InformationSchema},
    data::{uri_kind, DefinitionKind, Files, UriKind},
    library::Library,
    project::{table_paths, ProjectCatalog},
};
use avenger_sql_syntax::{ast, ast::AstNode, DiagnosticCode, Fix, TextEdit, TextRange};

use crate::{
    data::{file_string, FileString},
    navigation::{check_name, TableName, TableOwner},
    quote, Code, Diagnostic, Document, Offset, Reference, Role, Severity, Source,
};

/// The role of a file of a project, as its host finds it: a chart script, a document, or a
/// module with the path that `IMPORT MODULE` names it by, which the host takes from the file's
/// path under the project's modules root, as `["a", "b"]` for `a/b.av.sql`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileRole {
    Chart,
    /// The chart script that holds the cells of a Quarto document, whose cells start at `cells`,
    /// each of which can start with `DECLARE`s.
    Cells {
        cells: Arc<[Offset]>,
    },
    Module {
        names: Vec<String>,
    },
}

impl FileRole {
    /// The role that the file's text parses in.
    pub fn role(&self) -> Role {
        match self {
            FileRole::Chart | FileRole::Cells { .. } => Role::Script,
            FileRole::Module { .. } => Role::Module,
        }
    }
}

/// A name of a file of a project and the range that defines it, in the file at `path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectLink {
    /// The range of the name, which an editor underlines as the link.
    pub origin: TextRange,
    /// The path of the file that defines the name.
    pub path: String,
    /// The range that defines the name, in the text of the file at `path`.
    pub target: TextRange,
}

/// A use of a definition, or the name that defines it, in the file at `path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectReference {
    pub path: String,
    pub range: TextRange,
    /// Whether the range is a name that defines the definition, such as the name of a data
    /// script's statement that creates or loads a table, rather than a use of it.
    pub definition: bool,
}

/// Documents and their module imports. The host supplies file schemas.
pub struct Project {
    pub(crate) styles: BTreeMap<String, String>,
    pub(crate) style_root: String,
    pub(crate) all_styles: BTreeSet<String>,
    base: Arc<dyn Catalog + Send + Sync>,
    pub(crate) library: Arc<Library>,
    options: Options,
    tables: HashMap<Files, FilesTable>,
    paths: Arc<[String]>,
    files: BTreeMap<String, File>,
    catalog: Arc<ProjectCatalog>,
    /// The directory of the project's modules, relative to its root, when the host gave it.
    modules_root: Option<String>,
    /// The tables of `INFORMATION_SCHEMA`, which only a query of `avenger query` reads.
    information_schema: InformationSchema,
}

const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Project>();
};

struct File {
    role: FileRole,
    document: Document,
}

/// A change of the files of a project, which [`Project::update`] applies.
#[derive(Default)]
struct Change {
    /// The new texts of files, with their roles.
    texts: BTreeMap<String, (FileRole, String)>,
    removed: BTreeSet<String>,
    /// Whether every module analyzes again, after a change of the tables of files.
    all_data: bool,
}

impl Project {
    /// A project without files, whose tables come from `base`, the host's catalog, and whose
    /// functions come from `library`.
    pub fn new(
        base: Arc<dyn Catalog + Send + Sync>,
        library: Arc<Library>,
        options: Options,
    ) -> Project {
        let catalog = Arc::new(ProjectCatalog::new(base.clone()));
        Project {
            base,
            library,
            options,
            tables: HashMap::new(),
            paths: Arc::from([]),
            files: BTreeMap::new(),
            catalog,
            styles: Default::default(),
            style_root: Default::default(),
            all_styles: Default::default(),
            modules_root: None,
            information_schema: InformationSchema::default(),
        }
    }

    /// Gives the catalog `schema`, the tables of `INFORMATION_SCHEMA`, for the files that the
    /// project analyzes after the call, such as the query of `avenger query`. The files that it
    /// analyzed before keep their analyses.
    pub fn set_information_schema(&mut self, schema: InformationSchema) {
        self.information_schema = schema.clone();
        let catalog = (*self.catalog).clone().with_information_schema(schema);
        self.catalog = Arc::new(catalog);
        for file in self.files.values_mut() {
            file.document.catalog = self.catalog.clone();
        }
    }

    /// The project with the modules root `root`, the directory of its modules relative to its
    /// root, as `modules`, so that its diagnostics name the file of a module.
    pub fn with_modules_root(mut self, root: impl Into<String>) -> Self {
        self.modules_root = Some(root.into());
        self
    }

    /// The project with `tables`, the table of each set of files that its modules read, or
    /// the error of reading it, which the host's loader reads.
    pub fn with_file_tables(
        mut self,
        tables: impl IntoIterator<Item = (Files, FilesTable)>,
    ) -> Self {
        self.set_file_tables(tables);
        self
    }

    /// Resolve stylesheet imports relative to the project's styles root.
    pub fn with_styles(mut self, root: &str, paths: &[String]) -> Self {
        self.set_styles(root, paths);
        self
    }

    /// Refresh stylesheet names without reparsing the SQL or replacing its tables.
    pub fn set_styles(&mut self, root: &str, paths: &[String]) {
        self.style_root = root.to_string();
        self.all_styles = paths.iter().cloned().collect();
        self.styles = paths
            .iter()
            .filter_map(|p| {
                let relative = if root.is_empty() {
                    p.as_str()
                } else {
                    p.strip_prefix(root)?.strip_prefix('/')?
                };
                Some((relative.to_string(), p.clone()))
            })
            .collect();
    }

    /// Set the files under the data root, as [`Project::set_paths`] takes them.
    pub fn with_paths(mut self, paths: Arc<[String]>) -> Self {
        self.set_paths(paths);
        self
    }

    /// The project with the files `files`, each a path relative to the project's root, its
    /// role, and its text, which it analyzes together.
    pub fn with_files<P: Into<String>, T: Into<String>>(
        mut self,
        files: impl IntoIterator<Item = (P, FileRole, T)>,
    ) -> Self {
        let mut change = Change::default();
        for (path, role, text) in files {
            change.texts.insert(path.into(), (role, text.into()));
        }
        self.update(change);
        self
    }

    /// The document of the file at `path`.
    pub fn document(&self, path: &str) -> Option<&Document> {
        Some(&self.files.get(path)?.document)
    }

    /// The role of the file at `path`.
    pub fn role(&self, path: &str) -> Option<&FileRole> {
        Some(&self.files.get(path)?.role)
    }

    /// The paths of the files, sorted.
    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// Adds the file at `path` with `role` and `text`, or replaces the file at `path`, and
    /// returns the files that the change reaches, as [`Project::set_texts`] gives them.
    pub fn add(
        &mut self,
        path: impl Into<String>,
        role: FileRole,
        text: impl Into<String>,
    ) -> BTreeSet<String> {
        let mut change = Change::default();
        change.texts.insert(path.into(), (role, text.into()));
        self.update(change)
    }

    /// Removes the file at `path`, and returns the files that the change reaches, the removed
    /// file with them, or none when the project lacks it.
    pub fn remove(&mut self, path: &str) -> BTreeSet<String> {
        if !self.files.contains_key(path) {
            return BTreeSet::new();
        }
        let mut change = Change::default();
        change.removed.insert(path.to_string());
        self.update(change)
    }

    /// Sets the texts of files of the project, each a path and its text, together, as the edits
    /// of [`Project::rename`] change them, each with its role. A path that the project lacks
    /// changes nothing. The loader's errors of each file are left out, since their ranges are in
    /// the text before the edit, until the host sets them again.
    ///
    /// The result is the files that the change reaches: those that it analyzes again, whose
    /// diagnostics, symbols, and other requests can change, and those that it removes. Another
    /// file keeps its analysis, so its diagnostics stay as they were.
    pub fn set_texts<P: Into<String>, T: Into<String>>(
        &mut self,
        texts: impl IntoIterator<Item = (P, T)>,
    ) -> BTreeSet<String> {
        let mut change = Change::default();
        for (path, text) in texts {
            let path = path.into();
            if let Some(file) = self.files.get(&path) {
                (change.texts).insert(path, (file.role.clone(), text.into()));
            }
        }
        match change.texts.is_empty() {
            true => BTreeSet::new(),
            false => self.update(change),
        }
    }

    /// Sets the tables of the files that the modules and the chart scripts' own tables of
    /// files read, as [`Project::with_file_tables`] takes them, and returns the files that the
    /// change reaches, as [`Project::set_texts`] gives them.
    pub fn set_file_tables(
        &mut self,
        tables: impl IntoIterator<Item = (Files, FilesTable)>,
    ) -> BTreeSet<String> {
        self.tables = tables.into_iter().collect();
        self.update(Change {
            all_data: true,
            ..Change::default()
        })
    }

    /// Sets the paths of the files under the project's data root, relative to it and separated
    /// by `/`, which completion offers in a URI, as [`Document::with_paths`] takes them.
    pub fn set_paths(&mut self, paths: Arc<[String]>) {
        for file in self.files.values_mut() {
            file.document.paths = paths.clone();
        }
        self.paths = paths;
    }

    /// Diagnostics from the current documents and the host's file schemas.
    pub fn diagnostics(&self, path: &str) -> Vec<Diagnostic> {
        let Some(file) = self.files.get(path) else {
            return Vec::new();
        };
        let mut diagnostics = file.document.diagnostics();
        self.module_statement(path, file, &mut diagnostics);
        let project =
            |range: TextRange, message: String, help: Option<String>, severity| Diagnostic {
                range,
                message,
                help,
                severity,
                source: Source::Project,
                code: None,
                fixes: Vec::new(),
            };
        for (url, range) in avenger_sql::analysis::stylesheet_imports(&file.document.root()) {
            if !avenger_style::resolve_sql_stylesheet(&url, path, &self.style_root, true)
                .is_ok_and(|resolved| {
                    resolved.starts_with("std:") || self.all_styles.contains(&resolved)
                })
            {
                diagnostics.push(project(
                    range,
                    format!("Stylesheet not found: {url}"),
                    Some("Use a CSS file under the styles root, a relative path (`./` or `../`), or a standard stylesheet".into()),
                    Severity::Error,
                ));
            }
        }
        for (url, range) in declared_stylesheets(&file.document.root()) {
            if !avenger_style::resolve_sql_stylesheet(&url, path, &self.style_root, false)
                .is_ok_and(|resolved| self.all_styles.contains(&resolved))
            {
                diagnostics.push(project(
                    range,
                    format!("Stylesheet not found: {url}"),
                    Some("Use a CSS file under the styles root or a relative path (`./` or `../`) inside the project".into()),
                    Severity::Error,
                ));
            }
        }

        self.suggest_imports(file, &mut diagnostics);
        for (range, uri) in uris(&file.document) {
            let outside = matches!(
                uri_kind(&uri),
                UriKind::AboveRoot | UriKind::Absolute | UriKind::FileUrl
            );
            if outside {
                let message = format!(
                        "The URI '{uri}' is outside the project's data root, which holds the files that the project reads, so another machine may not have its files"
                    );
                let help = "Keep the files under the data root, and write the path relative to it, as 'sales.csv'";
                let warning = project(range, message, Some(help.to_string()), Severity::Warning);
                diagnostics.push(warning);
            }
        }
        diagnostics.sort_by_key(|diagnostic| diagnostic.range.start());
        diagnostics
    }

    /// What the project knows of the `MODULE` statement of `file`, the file at `path`, in
    /// `diagnostics`, those of its document. A module's name is its file's path under the
    /// modules root, so a statement that names another module is an error, with a fix that
    /// writes the name of the path, and the error of a module that starts with no statement
    /// has a fix that writes it. In a script, the error of a `MODULE` statement has help that
    /// names the file of that module, when the host gave the modules root.
    fn module_statement(&self, path: &str, file: &File, diagnostics: &mut Vec<Diagnostic>) {
        let written =
            |names: &[String]| (names.iter().map(|name| quote(name)).collect::<Vec<_>>()).join(".");
        let file_of = |names: &[String]| {
            let root = self.modules_root.as_ref()?;
            if root.is_empty()
                || names.is_empty()
                || avenger_sql::library::standard::is_standard(names)
                || names
                    .iter()
                    .any(|s| s.is_empty() || s.starts_with('.') || s.contains(['/', '\\']))
            {
                return None;
            }
            Some(format!("{root}/{}.av.sql", names.join("/")))
        };
        let FileRole::Module { names } = &file.role else {
            let text = file.document.text();
            for diagnostic in diagnostics.iter_mut().filter(|diagnostic| {
                diagnostic.code == Some(Code::Syntax(DiagnosticCode::Unsupported))
                    && text[diagnostic.range].eq_ignore_ascii_case("MODULE")
            }) {
                // The parser of a module reads the path that the statement names.
                let rest = &text[usize::from(diagnostic.range.start())..];
                let module = avenger_sql_syntax::parse_module(rest).module();
                let stated = (module.and_then(|module| module.module_stmt()))
                    .and_then(|stmt| stmt.path())
                    .and_then(|path| path.names());
                let place = stated.and_then(|stated| Some((written(&stated), file_of(&stated)?)));
                if let Some((module, file)) = place {
                    diagnostic.help = Some(format!(
                        "In this project, the module {module} is the file '{file}'"
                    ));
                }
            }
            return;
        };
        let name = written(names);
        let Some(statement) =
            ast::Module::cast(file.document.root()).and_then(|module| module.module_stmt())
        else {
            return;
        };
        let Some(stated) = statement.path() else {
            // An incomplete MODULE statement already has its keyword. Inserting
            // a second declaration would leave two syntax errors.
            if statement
                .syntax()
                .children_with_tokens()
                .any(|node| node.kind() == avenger_sql_syntax::SyntaxKind::MODULE_KW)
            {
                return;
            }
            let missing = diagnostics
                .iter_mut()
                .find(|diagnostic| diagnostic.code == Some(Code::Syntax(DiagnosticCode::Expected)));
            if let Some(diagnostic) = missing {
                diagnostic.help = Some(format!(
                    "A file under the modules root is a module, which starts with its name, `MODULE {name};`"
                ));
                diagnostic.fixes = vec![Fix {
                    label: format!("Start the module with MODULE {name}"),
                    edits: vec![TextEdit::new(
                        TextRange::empty(Offset::from(0)),
                        format!("MODULE {name};\n"),
                    )],
                }];
            }
            return;
        };
        let Some(other) = stated.names().filter(|other| !same_path(other, names)) else {
            return;
        };
        let range = stated.syntax().text_range();
        let moved = file_of(&other).map_or(String::new(), |file| {
            format!(", or move the file to '{file}'")
        });
        diagnostics.push(Diagnostic {
            range,
            message: format!(
                "The file '{path}' is the module {name}, and its MODULE statement names {}",
                written(&other)
            ),
            help: Some(format!(
                "A module's name is the path of its file under the modules root: write `MODULE {name};`{moved}"
            )),
            severity: Severity::Error,
            source: Source::Project,
            code: None,
            fixes: vec![Fix {
                label: format!("Name the module {name}"),
                edits: vec![TextEdit::new(range, name.clone())],
            }],
        });
    }

    fn suggest_imports(&self, file: &File, diagnostics: &mut [Diagnostic]) {
        for d in diagnostics
            .iter_mut()
            .filter(|d| d.message.starts_with("Table not found:"))
        {
            let root = file.document.root();
            let Some(t) = references(&root)
                .tables
                .into_iter()
                .find(|t| t.range == d.range)
            else {
                continue;
            };
            let path =
                |items: &[String]| items.iter().map(|s| quote(s)).collect::<Vec<_>>().join(".");
            let mut choices = BTreeSet::new();
            for other in self.files.values() {
                let FileRole::Module { names } = &other.role else {
                    continue;
                };
                if file.role == other.role {
                    continue;
                }
                let Some(module) = other.document.module_analysis() else {
                    continue;
                };
                for (public, def) in &module.relations {
                    if !public || matches!(def.kind, DefinitionKind::Schema) {
                        continue;
                    }
                    let full = [names.as_slice(), &def.names].concat();
                    if t.names.len() > full.len()
                        || !same_path(&full[full.len() - t.names.len()..], &t.names)
                    {
                        continue;
                    }
                    let imported = path(&full[..full.len() - t.names.len() + 1]);
                    let replacement = if t.names.len() > def.names.len() + 1 {
                        Some(path(&full[names.len() - 1..]))
                    } else {
                        None
                    };
                    choices.insert((
                        path(&full),
                        if replacement.is_some() {
                            path(names)
                        } else {
                            imported
                        },
                        replacement,
                    ));
                }
            }
            if choices.is_empty() {
                // Public imports can rename a table or an entire schema. For
                // a qualified read, check the proposed import with the planner
                // instead of duplicating its rules for aliases and visibility.
                for split in 1..t.names.len() {
                    let names = &t.names[..split];
                    let Some((_, module)) = self.module_file(names) else {
                        continue;
                    };
                    if matches!(&file.role, FileRole::Module { names: own } if same_path(own, names))
                        || !module
                            .root()
                            .descendants()
                            .filter_map(ast::ImportStmt::cast)
                            .any(|import| import.public_kw().is_some())
                    {
                        continue;
                    }
                    let imported = path(names);
                    let read = path(&t.names[split - 1..]);
                    let sql = format!("IMPORT MODULE {imported}; FROM {read}");
                    let probe = self.document_of(&sql, &FileRole::Chart, self.catalog.clone());
                    if probe
                        .analysis()
                        .is_some_and(|a| a.plan.is_some() && a.diagnostics.is_empty())
                    {
                        choices.insert((path(&t.names), imported, (split > 1).then_some(read)));
                    }
                }
            }
            if choices.is_empty() {
                continue;
            }
            if choices.len() > 1 {
                d.help = Some(format!(
                    "Import one of {}",
                    choices
                        .into_iter()
                        .map(|c| c.0)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                continue;
            }
            let (_, imported, replacement) = choices.into_iter().next().unwrap();
            let insert = match &file.role {
                FileRole::Module { .. } => root
                    .children_with_tokens()
                    .filter_map(|c| c.into_token())
                    .find(|t| t.text() == ";")
                    .map(|t| t.text_range().end()),
                FileRole::Cells { cells } => cells
                    .iter()
                    .copied()
                    .filter(|s| *s <= d.range.start())
                    .max()
                    .map(|start| {
                        // Offsets here use the de-indented script. The LSP
                        // maps them back to the cell's original indentation.
                        let before =
                            &file.document.text()[usize::from(start)..usize::from(d.range.start())];
                        let options: usize = before
                            .split_inclusive('\n')
                            .take_while(|line| {
                                line.trim_start_matches([' ', '\t']).starts_with("#|")
                            })
                            .map(str::len)
                            .sum();
                        start + Offset::from(options as u32)
                    }),
                FileRole::Chart => Some(Offset::from(0)),
            };
            let Some(start) = insert else { continue };
            let prefix = if matches!(file.role, FileRole::Module { .. }) {
                "\n"
            } else {
                ""
            };
            let statement = format!("IMPORT MODULE {imported};");
            d.help = Some(match &replacement {
                Some(path) => format!("Add `{statement}` and use `{path}` here."),
                None => format!("Add `{statement}` before this query."),
            });
            let mut edits = vec![TextEdit::new(
                TextRange::empty(start),
                format!("{prefix}{statement}\n"),
            )];
            if let Some(replacement) = replacement {
                edits.push(TextEdit::new(t.range, replacement));
            }
            d.fixes.push(Fix {
                label: format!("Import {imported}"),
                edits,
            });
        }
    }
    pub fn definition(&self, path: &str, offset: Offset) -> Option<ProjectLink> {
        let document = self.document(path)?;
        // A module's member, by a qualified name, before a name of the document.
        for (url, origin) in avenger_sql::analysis::stylesheet_imports(&document.root()) {
            if origin.contains(offset) {
                let resolved =
                    avenger_style::resolve_sql_stylesheet(&url, path, &self.style_root, true)
                        .ok()?;
                if !resolved.starts_with("std:") && self.all_styles.contains(&resolved) {
                    return Some(ProjectLink {
                        origin,
                        path: resolved,
                        target: TextRange::default(),
                    });
                }
            }
        }
        for (url, origin) in declared_stylesheets(&document.root()) {
            if origin.contains(offset) {
                let resolved =
                    avenger_style::resolve_sql_stylesheet(&url, path, &self.style_root, false)
                        .ok()?;
                if self.all_styles.contains(&resolved) {
                    return Some(ProjectLink {
                        origin,
                        path: resolved,
                        target: TextRange::default(),
                    });
                }
            }
        }
        if let Some(link) = self.member_definition(path, offset) {
            return Some(link);
        }
        if let Some(link) = self.module_definition(document, offset) {
            return Some(link);
        }
        if let Some(table) = document.table_at(offset) {
            let (path, target) = match table.own {
                Some(index) => (path.to_string(), document.definitions()[index].name_range),
                None => return None,
            };
            return Some(ProjectLink {
                origin: table.range,
                path,
                target,
            });
        }
        let link = document.definition(offset)?;
        Some(ProjectLink {
            origin: link.origin,
            path: path.to_string(),
            target: link.target,
        })
    }

    /// The link of the path of an `IMPORT MODULE` at `offset` in `document` to its module file.
    fn module_definition(&self, document: &Document, offset: Offset) -> Option<ProjectLink> {
        let offset = document.clamp(offset);
        let import = (document.root().descendants())
            .filter_map(ast::ImportStmt::cast)
            .find_map(|import| {
                import
                    .path()
                    .filter(|path| path.range().contains_inclusive(offset))
            })?;
        let names = import.names()?;
        let (path, document) = self.module_file(&names)?;
        let module = ast::Module::cast(document.root())
            .and_then(|module| module.module_stmt())
            .map(|stmt| crate::trimmed(stmt.syntax()));
        Some(ProjectLink {
            origin: import.range(),
            path: path.to_string(),
            target: module.unwrap_or_default(),
        })
    }

    /// The path and the document of the module whose path is `names`.
    pub(crate) fn module_file(&self, names: &[String]) -> Option<(&str, &Document)> {
        let (path, file) = self.files.iter().find(|(_, file)| {
            matches!(&file.role, FileRole::Module { names: module } if same_path(module, names))
        })?;
        Some((path, &file.document))
    }

    /// The uses of the definition of the name at `offset` in the file at `path`, and the names
    /// that define it, by the files in the order of their paths and in each in the order of its
    /// text. A script-local table has references only in the file that defines it.
    pub fn references(&self, path: &str, offset: Offset) -> Vec<ProjectReference> {
        let Some(document) = self.document(path) else {
            return Vec::new();
        };
        let reference = |path: &str, reference: Reference| ProjectReference {
            path: path.to_string(),
            range: reference.range,
            definition: reference.definition,
        };
        // A module's member: its names across the project.
        if let Some(found) = self.member_at(path, offset) {
            if !matches!(found.at, Some((_, crate::members::Part::Qualifier))) {
                let references = self.member_references(&found.module, &found.member);
                return references.into_values().flatten().collect();
            }
        }
        match document.table_at(offset) {
            Some(table) => (self.table_references(path, &table).into_iter())
                .flat_map(|(path, references)| {
                    (references.into_iter()).map(move |found| reference(path, found))
                })
                .collect(),
            None => (document.references(offset).into_iter())
                .map(|found| reference(path, found))
                .collect(),
        }
    }

    /// Find definitions and reads, restricting a local table to its own file.
    fn table_references<'a>(
        &'a self,
        path: &'a str,
        table: &TableName,
    ) -> Vec<(&'a str, Vec<Reference>)> {
        let document = &self.files[path].document;
        if temp_table(document, table) {
            let owner = TableOwner::Own { temp: true };
            return vec![(path, document.table_names(&table.names, owner))];
        }
        (self.files.iter())
            .map(|(path, file)| {
                let owner = match defines(&file.document, &table.names, false) {
                    true => TableOwner::Own { temp: false },
                    false => TableOwner::Catalog,
                };
                (
                    path.as_str(),
                    file.document.table_names(&table.names, owner),
                )
            })
            .filter(|(_, references)| !references.is_empty())
            .collect()
    }

    /// Whether the table `table`, which a name of a file names, is a table of the host, which no
    /// module defines.
    fn host_table(&self, table: &TableName) -> bool {
        table.own.is_none()
            && !(self.files.values()).any(|file| defines(&file.document, &table.names, false))
    }

    /// The range of the name at `offset` in the file at `path` when a rename can change it: the
    /// last name of a table's path, of a table that a module defines, or a name that
    /// [`Document::prepare_rename`] renames. Otherwise the reason that it can't.
    pub fn prepare_rename(&self, path: &str, offset: Offset) -> Result<TextRange, String> {
        let document = self
            .document(path)
            .ok_or_else(|| format!("No file {path} in the project"))?;
        if let Some(range) = self.member_rename_range(path, offset) {
            return Ok(range);
        }
        let Some(table) = document.table_at(offset) else {
            return document.prepare_rename(offset);
        };
        if self.host_table(&table) {
            return Err(match self.catalog.table(&table.names) {
                Some(_) => "A table of the host has no rename".to_string(),
                None => format!("No table {} to rename", table.names.join(".")),
            });
        }
        let last = document
            .last_name(table.range)
            .ok_or("The table's name has no rename")?;
        match last.contains_inclusive(document.clamp(offset)) {
            true => Ok(last),
            false => Err("A schema has no rename".to_string()),
        }
    }

    /// The edits that rename the definition at `offset` in the file at `path` and each use of it
    /// to `name`, grouped by file. A rename to an existing table name, a rename
    /// that adds an error to a file of the project, such as a rename of a column that a chart
    /// reads, and a rename that changes the table that a read reads, are errors.
    pub fn rename(
        &self,
        path: &str,
        offset: Offset,
        name: &str,
    ) -> Result<BTreeMap<String, Vec<TextEdit>>, String> {
        self.prepare_rename(path, offset)?;
        let document = &self.files[path].document;
        let table = document.table_at(offset);
        let edits = match (self.member_edits(path, offset, name), &table) {
            (Some(edits), _) => edits?,
            (None, Some(table)) => self.table_edits(path, table, name)?,
            (None, None) => BTreeMap::from([(path.to_string(), document.rename(offset, name)?)]),
        };

        // The renamed project must mean what the project means: no new error in any file,
        // besides the loader's, which the renamed project lacks, and the renamed names of a
        // table name the renamed table.
        let renamed = self.renamed(&edits);
        let errors = |project: &Project, path: &str| -> Vec<Diagnostic> {
            (project.diagnostics(path).into_iter())
                .filter(|diagnostic| diagnostic.severity == Severity::Error)
                .filter(|diagnostic| diagnostic.source != Source::Loader)
                .collect()
        };
        // An error of a file that the rename edits matches by its message, since the edits
        // move the ranges, and an error of another file by its range too.
        for file in renamed.files() {
            // A generic parameter can capture an imported type without introducing a diagnostic.
            if let Some(changes) = edits.get(file) {
                let aliases = |project: &Project, edits: &[TextEdit]| {
                    project.files[file]
                        .document
                        .model()
                        .names
                        .iter()
                        .filter_map(|usage| {
                            let avenger_sql::analysis::Definition::TypeAlias {
                                definition,
                                ref item,
                                ..
                            } = usage.definition
                            else {
                                return None;
                            };
                            Some((
                                crate::navigation::moved(edits, usage.range),
                                definition.map(|r| crate::navigation::moved(edits, r)),
                                item.as_ref().map(|item| item.module.clone()),
                            ))
                        })
                        .collect::<Vec<_>>()
                };
                if aliases(self, changes) != aliases(&renamed, &[]) {
                    return Err(format!(
                        "The rename to `{name}` changes which names refer to type aliases"
                    ));
                }
            }
            let mut before = errors(self, file);
            let edited = edits.contains_key(file);
            for error in errors(&renamed, file) {
                let found = (before.iter()).position(|old| {
                    old.message == error.message && (edited || old.range == error.range)
                });
                match found {
                    Some(at) => {
                        before.remove(at);
                    }
                    None => {
                        let message = error.message;
                        return Err(format!("The rename to `{name}` makes an error: {message}"));
                    }
                }
            }
        }
        if let Some(table) = table {
            let count = |found: Vec<(&str, Vec<Reference>)>| -> Vec<(String, usize)> {
                (found.into_iter())
                    .map(|(path, references)| (path.to_string(), references.len()))
                    .collect()
            };
            let before = count(self.table_references(path, &table));
            let mut names = table.names.clone();
            *names.last_mut().expect("a path of names") = name.to_string();
            let renamed_table = TableName { names, ..table };
            if count(renamed.table_references(path, &renamed_table)) != before {
                return Err(format!(
                    "The rename to `{name}` changes the table that a name refers to"
                ));
            }
        }
        Ok(edits)
    }

    /// The edits that rename the table `table`, which a name of the file at `path` names, to
    /// `name`, by file, or the error of a name that another table has.
    fn table_edits(
        &self,
        path: &str,
        table: &TableName,
        name: &str,
    ) -> Result<BTreeMap<String, Vec<TextEdit>>, String> {
        check_name(name)?;
        let document = &self.files[path].document;
        let mut renamed = table.names.clone();
        *renamed.last_mut().expect("a path of names") = name.to_string();
        let references = self.table_references(path, table);
        // A local name can conflict only in its own script. Also check for
        // shadowing in the files that read a shared table.
        let taken = match temp_table(document, table) {
            true => defines(document, &renamed, true),
            false => (self.files.iter()).any(|(path, file)| {
                let reads = (references.iter()).any(|(found, _)| found == path);
                defines(&file.document, &renamed, reads)
            }),
        } || self.catalog.table(&renamed).is_some();
        if taken && !same_path(&renamed, &table.names) {
            return Err(format!(
                "The rename to `{name}` makes the name of another table, {}",
                renamed.join(".")
            ));
        }
        // The functions of a module read the table where a script calls them, and a rename
        // changes no module.
        if !temp_table(document, table) {
            for (module, file) in &self.files {
                let reads = (table_paths(&file.document.root()).into_iter())
                    .any(|read| document.same_table(&read.names, &table.names));
                if matches!(file.role, FileRole::Module { .. }) && reads {
                    return Err(format!(
                        "The module {module} reads {}, and a rename changes no module",
                        table.names.join(".")
                    ));
                }
            }
        }
        let replacement = quote(name);
        let edits = (references.into_iter())
            .map(|(path, references)| {
                let document = &self.files[path].document;
                let edits = (references.iter())
                    .filter_map(|reference| document.last_name(reference.range))
                    .map(|range| TextEdit::new(range, &replacement))
                    .collect();
                (path.to_string(), edits)
            })
            .collect();
        Ok(edits)
    }

    /// The project with `edits` applied to the texts of its files.
    fn renamed(&self, edits: &BTreeMap<String, Vec<TextEdit>>) -> Project {
        let files = (self.files.iter()).map(|(path, file)| {
            let text = match edits.get(path) {
                Some(edits) => crate::navigation::apply(file.document.text(), edits),
                None => file.document.text().to_string(),
            };
            (path.clone(), file.role.clone(), text)
        });
        let project = Project::new(
            self.base.clone(),
            self.library.clone(),
            self.options.clone(),
        );
        let project = match &self.modules_root {
            Some(root) => project.with_modules_root(root.clone()),
            None => project,
        };
        project
            .with_file_tables(self.tables.clone())
            .with_paths(self.paths.clone())
            .with_files(files)
    }

    /// Applies `change`, analyzes the files that it changes and their dependents again, and
    /// returns the paths of the files that it analyzed again or removed.
    fn update(&mut self, change: Change) -> BTreeSet<String> {
        let Change {
            texts,
            removed,
            all_data,
        } = change;
        let mut modules: Vec<Vec<String>> = Vec::new();
        for path in texts.keys().chain(&removed) {
            let before = self.files.get(path).map(|file| &file.role);
            let after = texts.get(path).map(|(role, _)| role);
            for role in before.into_iter().chain(after) {
                match role {
                    FileRole::Module { names } => modules.push(names.clone()),
                    FileRole::Chart | FileRole::Cells { .. } => {}
                }
            }
        }
        // The texts of the modules before the change, by module path.
        let modules_before =
            module_texts((self.files.values()).map(|file| (&file.role, file.document.text())));
        let mut reached: BTreeSet<String> = removed.clone();
        for path in &removed {
            self.files.remove(path);
        }

        let mut pending = texts;
        let unchanged = (self.files.iter())
            .filter(|(path, _)| !pending.contains_key(*path))
            .map(|(_, file)| (&file.role, file.document.text()));
        let changed = (pending.values()).map(|(role, text)| (role, text.as_str()));
        let modules_after = module_texts(unchanged.chain(changed));
        let mut catalog = ProjectCatalog::new(self.base.clone());
        catalog = catalog.with_information_schema(self.information_schema.clone());
        for (files, table) in &self.tables {
            catalog = catalog.with_files(files.clone(), table.clone());
        }
        for (names, text) in &modules_after {
            catalog = catalog.with_module(names.clone(), text.clone());
        }

        self.catalog = Arc::new(catalog);
        for (path, file) in &self.files {
            if pending.contains_key(path) {
                continue;
            }
            if all_data
                || (!modules.is_empty()
                    && [&modules_before, &modules_after]
                        .into_iter()
                        .any(|texts| imports(&file.document.root(), &modules, texts)))
            {
                pending.insert(
                    path.clone(),
                    (file.role.clone(), file.document.text().to_owned()),
                );
            }
        }
        for (path, (role, text)) in pending {
            let document = self.document_of(&text, &role, self.catalog.clone());
            reached.insert(path.clone());
            self.files.insert(path, File { role, document });
        }
        // The other chart scripts and modules complete the names of the catalog after the change.
        for file in self.files.values_mut() {
            file.document.catalog = self.catalog.clone();
        }
        reached
    }

    fn document_of(
        &self,
        text: &str,
        role: &FileRole,
        catalog: Arc<dyn Catalog + Send + Sync>,
    ) -> Document {
        let (library, options) = (self.library.clone(), self.options.clone());
        let document = match role {
            FileRole::Cells { cells } => {
                Document::new_cells(text, cells.clone(), catalog, library, options)
            }
            _ => Document::new(text, role.role(), catalog, library, options),
        };
        document.with_paths(self.paths.clone())
    }
}
/// Whether this file defines `names`, including local definitions when `temp` is true.
fn defines(document: &Document, names: &[String], temp: bool) -> bool {
    (document.definitions().iter()).any(|definition| {
        (temp || !definition.temp)
            && !matches!(definition.kind, DefinitionKind::Schema)
            && document.same_table(&definition.names, names)
    })
}

/// Whether this file defines `table` locally.
fn temp_table(document: &Document, table: &TableName) -> bool {
    table
        .own
        .is_some_and(|index| document.definitions()[index].temp)
}
fn module_texts<'a>(
    files: impl Iterator<Item = (&'a FileRole, &'a str)>,
) -> Vec<(Vec<String>, String)> {
    (files.filter_map(|(role, text)| match role {
        FileRole::Module { names } => Some((names.clone(), text.to_string())),
        _ => None,
    }))
    .collect()
}

/// The text of the module at the path `names` among `texts`, by module path.
fn module_text(texts: &[(Vec<String>, String)], names: &[String]) -> Option<String> {
    (texts.iter())
        .find(|(module, _)| same_path(module, names))
        .map(|(_, text)| text.clone())
}

/// Whether the script `root` imports one of the modules `modules`, directly or through other
/// modules, with the texts of the modules `texts`, as [`imported_modules`] reads the imports.
fn imports(
    root: &avenger_sql_syntax::SyntaxNode,
    modules: &[Vec<String>],
    texts: &[(Vec<String>, String)],
) -> bool {
    let imported = imported_modules(&references(root), &|names| module_text(texts, names));
    (imported.iter()).any(|(names, _)| (modules.iter()).any(|module| same_path(module, names)))
}

/// The URIs of the statements of the module `document` that read files, each at the range
/// of its string.
fn uris(document: &Document) -> Vec<(TextRange, String)> {
    let root = document.root();
    (root.descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .filter(|token| {
            matches!(
                file_string(token, document.role()),
                Some(FileString::Uri(..))
            )
        })
        .filter_map(|token| {
            let literal = ast::Literal::cast(token.parent()?)?;
            Some((literal.range(), literal.string_value()?))
        })
        .collect()
}

/// Module-level and component/tool-level `OPTIONS (stylesheet = '...')` paths in `root`.
fn declared_stylesheets(root: &avenger_sql_syntax::SyntaxNode) -> Vec<(String, TextRange)> {
    avenger_sql::analysis::module_stylesheet(root)
        .into_iter()
        .chain(
            avenger_sql::analysis::declared_component_stylesheets(root)
                .into_iter()
                .map(|(_, _, css, range)| (css, range)),
        )
        .collect()
}
