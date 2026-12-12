//! The tables that a script reads, and where they come from.
//!
//! The pass looks up tables through a [`Catalog`]. Before it analyzes a script, it collects the
//! paths of the tables and modules that the script names with [`references`], and a catalog
//! fetches those tables, which can be asynchronous, as [`SessionCatalog::load`] does from a
//! DataFusion session. The analysis then looks them up synchronously. [`MemoryCatalog`] holds
//! tables for tests.
//!
//! A data script's external tables and `LOAD DATA` statements read files, whose schemas a
//! loader reads before the analysis, as [`crate::data::file_reads`] collects them: the catalog
//! gives the table of each [`Files`] with [`Catalog::files`]. A catalog of a project also gives
//! the place that defines each table with [`Catalog::definition`].
//!
//! Names match without regard to case, as in GoogleSQL. A path of one name is a table of the
//! default schema, a path of two a schema and a table, and a path of three a catalog, a schema
//! and a table.

use std::sync::Arc;

use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxNode, TextRange,
};
use datafusion::{
    arrow::datatypes::SchemaRef, catalog::TableProvider, common::Result,
    datasource::empty::EmptyTable, logical_expr::Expr, prelude::SessionContext,
};

use crate::{
    analysis::{ModuleItem, StatementTarget},
    data::Files,
};

/// A path that a script names, and the range of its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The names of the path, without backticks.
    pub names: Vec<String>,
    pub range: TextRange,
}

/// The tables and modules that a script names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct References {
    /// The paths of the tables in `FROM`, joins, and `TABLE` arguments, in the order of the text,
    /// without the reads of a table that an earlier statement of the script defines, such as a
    /// temporary table or a chart script's own table of files. Some of them name a pipe `WITH`
    /// name, or a table that doesn't exist, which a catalog doesn't find.
    pub tables: Vec<Reference>,
    /// The paths of the modules of `IMPORT MODULE`. The path of an import of one item, such as
    /// `IMPORT MODULE m.f`, names a module or an item of the module at its prefix, so both paths
    /// are here, and a catalog finds the one that exists.
    pub modules: Vec<Reference>,
}

impl References {
    /// The references, with each path of a table in the project's catalog `catalog` as
    /// [`in_catalog`] gives it.
    pub fn in_catalog(mut self, catalog: Option<&str>) -> References {
        for table in &mut self.tables {
            table.names = in_catalog(&table.names, catalog).to_vec();
        }
        self
    }

    /// The references, with the tables that the texts of `modules`, the modules of the script's
    /// imports as [`imported_modules`] finds them, and any standard library modules that the
    /// script or its modules import, name: a function, component, or tool of a module reads them
    /// in the script's session, as a component reads `avenger.events`. The range of such a
    /// reference is in the text of its module.
    pub fn with_module_tables(mut self, modules: &[(Vec<String>, String)]) -> References {
        let mut seen: Vec<Vec<String>> = Vec::new();
        let mut pending: Vec<Vec<String>> = (self.modules.iter())
            .filter(|reference| crate::library::standard::is_standard(&reference.names))
            .map(|reference| reference.names.clone())
            .collect();
        for (_, text) in modules {
            let parse = avenger_sql_syntax::parse_module(text);
            let refs = references(&parse.syntax());
            self.tables.extend(refs.tables);
            pending.extend(
                refs.modules
                    .into_iter()
                    .filter(|reference| crate::library::standard::is_standard(&reference.names))
                    .map(|reference| reference.names),
            );
        }
        while let Some(names) = pending.pop() {
            if seen.iter().any(|path| same_path(path, &names)) {
                continue;
            }
            let Some(text) = crate::library::standard::text(&names) else {
                continue;
            };
            seen.push(names);
            let parse = avenger_sql_syntax::parse_module(&text);
            let refs = references(&parse.syntax());
            self.tables.extend(refs.tables);
            pending.extend(
                refs.modules
                    .into_iter()
                    .filter(|reference| crate::library::standard::is_standard(&reference.names))
                    .map(|reference| reference.names),
            );
        }
        self
    }
}

/// The path `names` of a table without the project's catalog `catalog`: a path of three names
/// whose first name is `catalog`, without regard to case, is the path of its other two names.
/// Any other path, and any path without a catalog, is itself.
pub fn in_catalog<'a>(names: &'a [String], catalog: Option<&str>) -> &'a [String] {
    match (names, catalog) {
        ([first, rest @ ..], Some(catalog)) if rest.len() == 2 && same_name(first, catalog) => rest,
        _ => names,
    }
}

/// The tables and modules that the tree `root` names. When `root` is a script, a read of a table
/// that an earlier statement defines reads that statement's table, and is not a reference.
pub fn references(root: &SyntaxNode) -> References {
    let mut references = References::default();
    let reference = |path: Option<ast::Path>| {
        let path = path?;
        Some(Reference {
            names: path.names()?,
            range: path.range(),
        })
    };
    let mut add = |node: &SyntaxNode, defined: &[Vec<String>]| {
        for node in node.descendants() {
            let table = if let Some(source) = ast::TableSource::cast(node.clone()) {
                reference(source.path())
            } else if let Some(arg) = ast::TableArg::cast(node.clone()) {
                reference(arg.path())
            } else if let Some(arg) = ast::NamedTableArg::cast(node.clone()) {
                reference(arg.path())
            } else {
                if let Some(import) = ast::ImportStmt::cast(node.clone()) {
                    references.modules.extend(import_candidates(&import));
                }
                None
            };
            let table =
                table.filter(|table| !defined.iter().any(|names| same_path(names, &table.names)));
            references.tables.extend(table);
        }
    };
    match ast::Script::cast(root.clone()) {
        Some(_) => {
            let mut defined = Vec::new();
            for child in root.children() {
                add(&child, &defined);
                let statement = ast::Stmt::cast(child);
                match statement.as_ref().and_then(StatementTarget::of) {
                    Some(target) if !target.schema => defined.push(target.names),
                    _ => {}
                }
            }
        }
        None => add(root, &[]),
    }
    references
}

/// A table of a catalog: the names it has in the catalog, and its provider.
#[derive(Clone, Debug)]
pub struct Table {
    /// The names of the table in its catalog, which can differ in case from the names that a
    /// script writes.
    pub names: Vec<String>,
    pub provider: Arc<dyn TableProvider>,
}

impl Table {
    pub fn schema(&self) -> SchemaRef {
        self.provider.schema()
    }
}

/// The table that reads a set of files, or the error of reading them, such as a file that
/// doesn't exist.
pub type FilesTable = std::result::Result<Arc<dyn TableProvider>, String>;

/// The place that defines a table, a view, or a schema of a catalog, such as the statement of a
/// project's data script that creates it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableDefinition {
    /// The file that holds the definition, as its host names it, such as a path in a project.
    pub file: String,
    /// The range of the statement that defines it, in the text of `file`.
    pub range: TextRange,
    pub description: Option<String>,
    /// The options of the columns of a table that have any.
    pub columns: Vec<ColumnOptions>,
}

/// The options of a column of a table that its definition gives: its description, and the title
/// and the options of a channel that a mark channel showing the column takes, as if the chart's
/// channel function wrote them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnOptions {
    /// The name of the column, as its table names it.
    pub name: String,
    pub description: Option<String>,
    /// The title, planned: a string.
    pub title: Option<Expr>,
    /// The options `scale`, `axis`, and `legend` of a channel function that it sets, planned, in
    /// the order that its definition writes them.
    pub options: Vec<(&'static str, Expr)>,
}

impl ColumnOptions {
    /// The options of the column `name` with only the description `description`.
    pub fn described(name: &str, description: &str) -> Self {
        ColumnOptions {
            name: name.to_string(),
            description: Some(description.to_string()),
            ..ColumnOptions::default()
        }
    }

    /// Whether it sets nothing.
    pub fn is_empty(&self) -> bool {
        self.description.is_none() && self.title.is_none() && self.options.is_empty()
    }

    /// These options over `under`: `under` gives the title and the options of a channel that
    /// these leave unset.
    pub(crate) fn over(mut self, under: ColumnOptions) -> Self {
        self.title = self.title.or(under.title);
        let rest: Vec<_> = (under.options.into_iter())
            .filter(|(name, _)| !self.options.iter().any(|(own, _)| own == name))
            .collect();
        self.options.extend(rest);
        self
    }
}

/// The options of the column `name` among `columns`, matched without regard to case.
pub fn column_options<'c>(columns: &'c [ColumnOptions], name: &str) -> Option<&'c ColumnOptions> {
    (columns.iter()).find(|column| column.name.eq_ignore_ascii_case(name))
}

/// Where the pass looks up the tables of a script. The catalog of a data script's analysis holds
/// the tables outside the script: those of the host and of the other data scripts of its
/// project.
pub trait Catalog {
    fn mounts(&self) -> &[ModuleMount] {
        &[]
    }
    /// Cache for this generation of the host's module definitions.
    fn module_tables(&self) -> crate::data::ModuleTables {
        Default::default()
    }
    /// The table at the path `names`, matched without regard to case.
    fn table(&self, names: &[String]) -> Option<Table>;

    /// The tables of the catalog, which an editor offers where a script names a table.
    fn tables(&self) -> Vec<Table>;

    /// The text of the module at the path `names` of an `IMPORT MODULE`.
    fn module(&self, _names: &[String]) -> Option<String> {
        None
    }

    /// The schema that holds a table of a path of one name, as [`same_table`] compares tables:
    /// the default schema of the session, or DataFusion's, `public`, without one.
    fn default_schema(&self) -> String {
        datafusion::common::config::CatalogOptions::default().default_schema
    }

    /// The table that reads the files `files`, of an external table or a `LOAD DATA`: a table
    /// of the files' schema, or the error of reading it. `None` when the catalog reads no
    /// files.
    fn files(&self, _files: &Files) -> Option<FilesTable> {
        None
    }

    /// Whether the catalog holds the schema at the path `names`, which a data script's tables
    /// can be in. By default, whether a table of the catalog is in it.
    fn has_schema(&self, names: &[String]) -> bool {
        in_schema(&self.tables(), names)
    }

    /// The place that defines the table, the view, or the schema at the path `names`, and its
    /// description.
    fn definition(&self, _names: &[String]) -> Option<TableDefinition> {
        None
    }

    /// The name of the project's catalog, which a path of three names takes as its first name,
    /// or `None` when the catalog is not a project's.
    fn catalog_name(&self) -> Option<String> {
        None
    }

    /// The tables of the schema [`INFORMATION_SCHEMA`], which only a query of the command line
    /// of `avenger query` reads. Every other catalog has none.
    /// Only the ad hoc query catalog accepts a full path without an import.
    fn allows_qualified_reads(&self) -> bool {
        false
    }

    fn information_schema(&self) -> InformationSchema {
        InformationSchema::default()
    }
}

/// The tables of the schema [`INFORMATION_SCHEMA`] of a project, and the schemas that their
/// rows are in, which a path of a schema's `INFORMATION_SCHEMA` names.
#[derive(Clone, Debug, Default)]
pub struct InformationSchema {
    /// The tables, each at a path of the schema and its name.
    pub tables: Vec<Table>,
    /// The schemas of the rows, the values of the second column of every table: the schemas of
    /// `SCHEMATA` and the modules of `MODULES`.
    pub schemas: Vec<String>,
}

/// The schema of the tables that describe a project's definitions, as BigQuery's views of the
/// same name do. A path whose name before the last is this name names one of its tables, and no
/// definition of a data script is in it.
pub const INFORMATION_SCHEMA: &str = "INFORMATION_SCHEMA";

/// Whether the names `a` and `b` are the same name in GoogleSQL, which ignores case.
fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Whether the paths `a` and `b` name the same table or module, without regard to case.
pub fn same_path(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_name(a, b))
}

/// Whether the paths `a` and `b` of tables name the same table, without regard to case, with a
/// path of one name in the schema `default_schema`, as DataFusion reads it: `t` and `public.t`
/// name the same table when the default schema is `public`. A host without a session takes
/// DataFusion's default schema.
pub fn same_table(a: &[String], b: &[String], default_schema: &str) -> bool {
    match (a, b) {
        ([name], [schema, other]) | ([schema, other], [name]) => {
            same_name(schema, default_schema) && same_name(name, other)
        }
        _ => same_path(a, b),
    }
}

/// The paths of the modules that `import` can read: its path, and for an import of one item, the
/// prefix of its path, at the range of its path.
fn import_candidates(import: &ast::ImportStmt) -> Vec<Reference> {
    let Some(path) = import.path() else {
        return Vec::new();
    };
    let Some(names) = path.names() else {
        return Vec::new();
    };
    let range = path.range();
    (1..=names.len())
        .rev()
        .map(|len| Reference {
            names: names[..len].to_vec(),
            range,
        })
        .collect()
}

/// A name that a module gives the importers of its items: a public function or constant of its
/// own, or one that a public import of the module binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    /// The name that an importer reads, as the text writes it.
    pub name: String,
    /// The module that defines the item, and the item's name there.
    pub item: ModuleItem,
}

/// The names that the module at `names` gives its importers, from the texts that `modules`
/// gives, as its text reads before an analysis: its public functions and constants, and the
/// names that its public imports bind, of the modules that those read in turn. A module that
/// `modules` lacks, and a public import that comes back to a module that it reads already, give
/// nothing.
pub fn module_exports(
    names: &[String],
    modules: &dyn Fn(&[String]) -> Option<String>,
) -> Vec<Export> {
    exports_of(names, modules, &mut Vec::new())
}

/// The names that `import` binds in its scope, from the texts that `modules` gives: with `.*`,
/// each name that the module gives its importers, and for an import of one item, the item under
/// its name or the import's alias. An import of a module binds none, since its names are
/// qualified.
pub fn import_exports(
    import: &ast::ImportStmt,
    modules: &dyn Fn(&[String]) -> Option<String>,
) -> Vec<Export> {
    bound_by(import, modules, &mut Vec::new())
}

fn bound_by(
    import: &ast::ImportStmt,
    modules: &dyn Fn(&[String]) -> Option<String>,
    reading: &mut Vec<Vec<String>>,
) -> Vec<Export> {
    let Some(path) = import.path().and_then(|path| path.names()) else {
        return Vec::new();
    };
    if import.star().is_some() {
        return exports_of(&path, modules, reading);
    }
    let [prefix @ .., last] = path.as_slice() else {
        return Vec::new();
    };
    if modules(&path).is_some() {
        return Vec::new();
    }
    let alias = (import.alias().and_then(|alias| alias.name())).and_then(|name| name.text());
    (exports_of(prefix, modules, reading).into_iter())
        .filter(|export| export.name.eq_ignore_ascii_case(last))
        .map(|export| Export {
            name: alias.clone().unwrap_or(export.name),
            ..export
        })
        .collect()
}

fn exports_of(
    names: &[String],
    modules: &dyn Fn(&[String]) -> Option<String>,
    reading: &mut Vec<Vec<String>>,
) -> Vec<Export> {
    if (reading.iter()).any(|path| same_path(path, names)) {
        return Vec::new();
    }
    let Some(text) = modules(names) else {
        return Vec::new();
    };
    let parse = avenger_sql_syntax::parse_module(&text);
    parsed_exports(names, &parse, modules, reading)
}

pub(crate) fn parsed_exports(
    names: &[String],
    parse: &avenger_sql_syntax::Parse,
    modules: &dyn Fn(&[String]) -> Option<String>,
    reading: &mut Vec<Vec<String>>,
) -> Vec<Export> {
    let Some(module) = ast::Module::cast(parse.syntax()) else {
        return Vec::new();
    };
    reading.push(names.to_vec());
    // The module's own items, then the names of its imports of one item, then those of its
    // imports of all items, which a name of a higher level hides, as the analysis reads them.
    let (mut own, mut items, mut all) = (Vec::new(), Vec::new(), Vec::new());
    for builtin in crate::library::standard::module_builtins(names) {
        own.push(Export {
            name: builtin.to_string(),
            item: ModuleItem {
                module: names.to_vec(),
                name: builtin.to_string(),
            },
        });
    }
    for stmt in module.stmts() {
        let create = |path: Option<ast::Path>, scope: Option<ast::Scope>| {
            let name = path?.names()?.join(".");
            (scope == Some(ast::Scope::Public)).then(|| Export {
                name: name.clone(),
                item: ModuleItem {
                    module: names.to_vec(),
                    name,
                },
            })
        };
        match stmt {
            ast::Stmt::CreateTableStmt(t) => own.extend(create(t.name_path(), t.scope_kind())),
            ast::Stmt::CreateExternalTableStmt(t) => {
                own.extend(create(t.name_path(), t.scope_kind()))
            }
            ast::Stmt::CreateViewStmt(t) => own.extend(create(t.name_path(), t.scope_kind())),
            ast::Stmt::CreateSchemaStmt(t) => own.extend(create(t.name_path(), t.scope_kind())),
            ast::Stmt::CreateFunctionStmt(create_stmt) => {
                own.extend(create(create_stmt.name_path(), create_stmt.scope_kind()))
            }
            ast::Stmt::CreateConstantStmt(create_stmt) => {
                own.extend(create(create_stmt.name_path(), create_stmt.scope_kind()))
            }
            ast::Stmt::CreateComponentStmt(create_stmt) => {
                own.extend(create(create_stmt.path(), create_stmt.scope_kind()))
            }
            ast::Stmt::ImportStmt(import) if import.public_kw().is_some() => {
                let bound = bound_by(&import, modules, reading);
                match import.star() {
                    Some(_) => all.extend(bound),
                    None => items.extend(bound),
                }
            }
            _ => {}
        }
    }
    reading.pop();
    let higher: Vec<String> = (own.iter().chain(&items))
        .map(|export| export.name.to_lowercase())
        .collect();
    all.retain(|export| !higher.contains(&export.name.to_lowercase()));
    own.extend(items);
    own.extend(all);
    own
}

/// The modules that `references` imports, and those that they import in turn, each once, with
/// the text that `modules` gives for each, in the order that the imports find them. `modules`
/// returns the text of the module at a path, or `None` when it has none, so an import of a
/// module that `modules` lacks finds nothing.
pub fn imported_modules(
    references: &References,
    modules: &dyn Fn(&[String]) -> Option<String>,
) -> Vec<(Vec<String>, String)> {
    let mut found: Vec<(Vec<String>, String)> = Vec::new();
    let mut pending: Vec<Vec<String>> = (references.modules.iter())
        .map(|reference| reference.names.clone())
        .collect();
    while let Some(names) = pending.pop() {
        if (found.iter()).any(|(path, _)| same_path(path, &names)) {
            continue;
        }
        let Some(text) = modules(&names) else {
            continue;
        };
        let parse = avenger_sql_syntax::parse_module(&text);
        let imports = self::references(&parse.syntax()).modules;
        pending.extend(imports.into_iter().map(|reference| reference.names));
        found.push((names, text));
    }
    found
}

/// A catalog of the tables that a script names, loaded from a DataFusion session.
#[derive(Clone, Debug)]
pub struct SessionCatalog {
    mounts: Vec<ModuleMount>,
    tables: Vec<Table>,
    modules: Vec<(Vec<String>, String)>,
    default_schema: String,
}

impl SessionCatalog {
    pub fn with_mounts(mut self, mounts: Vec<ModuleMount>) -> Self {
        self.mounts = mounts;
        self
    }
    pub fn imports_only(mounts: Vec<ModuleMount>) -> Self {
        Self {
            mounts,
            tables: vec![],
            modules: vec![],
            default_schema: String::new(),
        }
    }
    /// The tables of `ctx` that `references` names. A path that names no table of `ctx` has no
    /// table in the catalog.
    pub async fn load(ctx: &SessionContext, references: &References) -> Result<Self> {
        let state = ctx.state();
        let options = state.config().options();
        let default_catalog = options.catalog.default_catalog.clone();
        let default_schema = options.catalog.default_schema.clone();
        let mut catalog = SessionCatalog {
            mounts: vec![],
            tables: Vec::new(),
            modules: Vec::new(),
            default_schema: default_schema.clone(),
        };
        for reference in &references.tables {
            let (catalog_name, schema_name, table_name) = match reference.names.as_slice() {
                [table] => (default_catalog.as_str(), default_schema.as_str(), table),
                [schema, table] => (default_catalog.as_str(), schema.as_str(), table),
                [catalog, schema, table] => (catalog.as_str(), schema.as_str(), table),
                _ => continue,
            };
            if catalog.table(&reference.names).is_some() {
                continue;
            }
            let Some(catalog_name) = find(ctx.catalog_names(), catalog_name) else {
                continue;
            };
            let Some(catalog_provider) = ctx.catalog(&catalog_name) else {
                continue;
            };
            let Some(schema_name) = find(catalog_provider.schema_names(), schema_name) else {
                continue;
            };
            let Some(schema) = catalog_provider.schema(&schema_name) else {
                continue;
            };
            let Some(table_name) = find(schema.table_names(), table_name) else {
                continue;
            };
            let Some(provider) = schema.table(&table_name).await? else {
                continue;
            };
            // The names that a script writes, so a lookup by them finds the table.
            catalog.tables.push(Table {
                names: reference.names.clone(),
                provider,
            });
        }
        Ok(catalog)
    }

    /// The catalog with `modules`, the path and the text of each module that the script imports,
    /// directly or through other modules, as [`imported_modules`] finds them.
    pub fn with_modules(mut self, modules: Vec<(Vec<String>, String)>) -> Self {
        self.modules.extend(modules);
        self
    }
}

/// The name in `names` that is `name` without regard to case, preferring the one with its case.
pub fn find(names: Vec<String>, name: &str) -> Option<String> {
    if names.iter().any(|candidate| candidate == name) {
        return Some(name.to_string());
    }
    names
        .into_iter()
        .find(|candidate| same_name(candidate, name))
}

impl Catalog for SessionCatalog {
    fn mounts(&self) -> &[ModuleMount] {
        &self.mounts
    }
    fn table(&self, names: &[String]) -> Option<Table> {
        lookup(&self.tables, names)
    }

    /// The tables that the catalog loaded, which are those that the script names.
    fn tables(&self) -> Vec<Table> {
        self.tables.clone()
    }

    fn module(&self, names: &[String]) -> Option<String> {
        if let Some(m) = self.mounts.iter().find(|m| same_path(&m.names, names)) {
            return Some(m.declaration());
        }
        (self.modules.iter())
            .find(|(path, _)| same_path(path, names))
            .map(|(_, text)| text.clone())
    }

    fn default_schema(&self) -> String {
        self.default_schema.clone()
    }
}

fn lookup(tables: &[Table], names: &[String]) -> Option<Table> {
    (tables.iter())
        .find(|table| same_path(&table.names, names))
        .cloned()
}

/// Whether a table of `tables` is in the schema at the path `names`.
fn in_schema(tables: &[Table], names: &[String]) -> bool {
    (tables.iter()).any(|table| {
        table.names.len() == names.len() + 1 && same_path(&table.names[..names.len()], names)
    })
}

/// A catalog of tables, modules, schemas, tables of files, and definitions that a test or a
/// host adds.
#[derive(Clone, Debug, Default)]
pub struct MemoryCatalog {
    tables: Vec<Table>,
    modules: Vec<(Vec<String>, String)>,
    schemas: Vec<Vec<String>>,
    files: Vec<(Files, FilesTable)>,
    definitions: Vec<(Vec<String>, TableDefinition)>,
}

fn path(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

impl MemoryCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the table `provider` at the path `names`, which is one name, or a schema and a table,
    /// or a catalog, a schema and a table.
    pub fn with_table(mut self, names: &[&str], provider: Arc<dyn TableProvider>) -> Self {
        self.tables.push(Table {
            names: names.iter().map(|name| name.to_string()).collect(),
            provider,
        });
        self
    }

    /// Adds an empty table of `schema` at the path `names`.
    pub fn with_schema(self, names: &[&str], schema: SchemaRef) -> Self {
        self.with_table(names, Arc::new(EmptyTable::new(schema)))
    }

    /// Adds the module of the text `text` at the path `names`.
    pub fn with_module(mut self, names: &[&str], text: &str) -> Self {
        self.modules.push((path(names), text.to_string()));
        self
    }

    /// Adds the schema at the path `names`, a namespace of tables, without tables.
    pub fn with_namespace(mut self, names: &[&str]) -> Self {
        self.schemas.push(path(names));
        self
    }

    /// Adds `provider` as the table that reads the files `files`.
    pub fn with_files(mut self, files: Files, provider: Arc<dyn TableProvider>) -> Self {
        self.files.push((files, Ok(provider)));
        self
    }

    /// Adds an empty table of `schema` as the table that reads the files `files`.
    pub fn with_files_schema(self, files: Files, schema: SchemaRef) -> Self {
        self.with_files(files, Arc::new(EmptyTable::new(schema)))
    }

    /// Adds `error` as the error of reading the files `files`.
    pub fn with_files_error(mut self, files: Files, error: &str) -> Self {
        self.files.push((files, Err(error.to_string())));
        self
    }

    /// Adds `definition` as the place that defines the table, the view, or the schema at the
    /// path `names`.
    pub fn with_definition(mut self, names: &[&str], definition: TableDefinition) -> Self {
        self.definitions.push((path(names), definition));
        self
    }
}

impl Catalog for MemoryCatalog {
    fn table(&self, names: &[String]) -> Option<Table> {
        lookup(&self.tables, names)
    }

    fn tables(&self) -> Vec<Table> {
        self.tables.clone()
    }

    fn module(&self, names: &[String]) -> Option<String> {
        (self.modules.iter())
            .find(|(path, _)| same_path(path, names))
            .map(|(_, text)| text.clone())
    }

    /// The table of `files` that the catalog holds. A catalog that holds no tables of files
    /// reads no files.
    fn files(&self, files: &Files) -> Option<FilesTable> {
        (self.files.iter())
            .find(|(held, _)| held == files)
            .map(|(_, provider)| provider.clone())
    }

    fn has_schema(&self, names: &[String]) -> bool {
        (self.schemas.iter()).any(|schema| same_path(schema, names))
            || in_schema(&self.tables, names)
    }

    fn definition(&self, names: &[String]) -> Option<TableDefinition> {
        (self.definitions.iter())
            .find(|(path, _)| same_path(path, names))
            .map(|(_, definition)| definition.clone())
    }
}

/// Tables a host exposes through a single SQL module. Item paths are
/// relative to the mount. Their proper prefixes are public schemas.
#[derive(Clone, Debug)]
pub struct ModuleMount {
    names: Vec<String>,
    tables: Vec<Table>,
}
impl ModuleMount {
    pub fn new(names: Vec<String>, tables: Vec<Table>) -> datafusion::common::Result<Self> {
        let invalid = |p: &[String]| {
            p.is_empty()
                || p.iter()
                    .any(|s| s.is_empty() || s.contains(['`', '\\', '\n', '\r']))
        };
        if invalid(&names) || crate::library::standard::is_standard(&names) {
            return datafusion::common::plan_err!("Invalid or reserved module {}", names.join("."));
        }
        for (i, t) in tables.iter().enumerate() {
            if invalid(&t.names)
                || tables[..i].iter().any(|s| {
                    let n = t.names.len().min(s.names.len());
                    same_path(&s.names[..n], &t.names[..n])
                })
            {
                return datafusion::common::plan_err!(
                    "Invalid or conflicting mounted path {}",
                    t.names.join(".")
                );
            }
        }
        Ok(Self { names, tables })
    }

    /// Snapshot the providers registered in a DataFusion schema.
    pub async fn from_schema(
        ctx: &SessionContext,
        names: Vec<String>,
        schema: &str,
    ) -> datafusion::common::Result<Self> {
        let default = ctx
            .state()
            .config()
            .options()
            .catalog
            .default_catalog
            .clone();
        let Some(source) = ctx.catalog(&default).and_then(|c| c.schema(schema)) else {
            return datafusion::common::plan_err!("No session schema {schema}");
        };
        let mut tables = Vec::new();
        for name in source.table_names() {
            if let Some(provider) = source.table(&name).await? {
                tables.push(Table {
                    names: vec![name],
                    provider,
                })
            }
        }
        Self::new(names, tables)
    }
    pub fn names(&self) -> &[String] {
        &self.names
    }
    pub fn tables(&self) -> &[Table] {
        &self.tables
    }

    pub fn validate(
        mounts: &[Self],
        module: &dyn Fn(&[String]) -> Option<String>,
    ) -> datafusion::common::Result<()> {
        for (i, m) in mounts.iter().enumerate() {
            if mounts[..i]
                .iter()
                .any(|other| same_path(&m.names, &other.names))
                || module(&m.names).is_some()
            {
                return datafusion::common::plan_err!("Conflicting module {}", m.names.join("."));
            }
        }
        Ok(())
    }
    fn declaration(&self) -> String {
        let path = self
            .names
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(".");
        format!("MODULE {path};")
    }
}
