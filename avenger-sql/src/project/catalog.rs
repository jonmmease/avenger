//! The catalog of a project: the tables that its data scripts define, over a base catalog.

use std::{fmt, sync::Arc};

use datafusion::{catalog::TableProvider, datasource::empty::EmptyTable};

use super::NameKind;
use crate::{
    catalog::{
        in_catalog, same_path, Catalog, FilesTable, InformationSchema, Table, TableDefinition,
    },
    data::{DataAnalysis, Definition, DefinitionKind, Files},
};

/// The catalog of a project, which the analysis of its chart scripts and of its data scripts
/// reads: the tables, views, and schemas that the data scripts define without `TEMP`, each with
/// the place that defines it, the tables of the file sets that the data scripts read, and the
/// modules, over a base catalog of the host's tables, or of a session's tables when a loader
/// loads the project.
///
/// A lookup finds the names of the data scripts first, and then the base's, so a script's table
/// hides a table of the base at the same path, and so does a script's definition that has no
/// table, after an error. A name that two data scripts define, which the project's
/// [`super::Graph`] reports, finds the one added first. A path of one name that is both a table
/// and a schema finds the table's definition.
///
/// A catalog with the project's name, as [`ProjectCatalog::with_name`] gives it, takes a path of
/// three names whose first name is the project's as the path of its other two names, and finds
/// no table at a path of three names with another first name.
#[derive(Clone)]
pub struct ProjectCatalog {
    tables: crate::data::ModuleTables,
    base: Arc<dyn Catalog + Send + Sync>,
    /// The project's name, the name of its catalog.
    name: Option<String>,
    /// The tables of `INFORMATION_SCHEMA`, which a query of `avenger query` reads.
    information_schema: InformationSchema,
    /// Each table, view, and schema of the data scripts, in the order that they were added.
    definitions: Vec<ScriptName>,
    files: Vec<(Files, FilesTable)>,
    modules: Vec<(Vec<String>, String)>,
}

impl ProjectCatalog {
    pub fn with_module_tables(mut self, tables: crate::data::ModuleTables) -> Self {
        self.tables = tables;
        self
    }
    /// The catalog of the tables of `base` alone.
    pub fn new(base: Arc<dyn Catalog + Send + Sync>) -> ProjectCatalog {
        ProjectCatalog {
            tables: base.module_tables(),
            base,
            name: None,
            information_schema: InformationSchema::default(),
            definitions: Vec::new(),
            files: Vec::new(),
            modules: Vec::new(),
        }
    }

    /// The catalog with the name `name`, the name of the project, as its catalog's name.
    pub fn with_name(mut self, name: impl Into<String>) -> ProjectCatalog {
        self.name = Some(name.into());
        self
    }

    /// The catalog with `schema`, the tables of `INFORMATION_SCHEMA`, as only the query of the
    /// command line of `avenger query` reads them.
    pub fn with_information_schema(mut self, schema: InformationSchema) -> ProjectCatalog {
        self.information_schema = schema;
        self
    }

    /// The path `names` without the project's catalog, or `None` for a path of three names whose
    /// first name is another, which names no table of the project.
    fn local<'a>(&self, names: &'a [String]) -> Option<&'a [String]> {
        let names = in_catalog(names, self.name.as_deref());
        match (&self.name, names.len()) {
            (Some(_), 3) => None,
            _ => Some(names),
        }
    }

    /// Adds the definitions that the analysis `analysis` of the data script at `path` exports,
    /// each table as an empty table of its schema.
    pub fn with_analysis(self, path: &str, analysis: &DataAnalysis) -> ProjectCatalog {
        (analysis.exported()).fold(self, |catalog, definition| {
            catalog.with_definition(path, definition, None)
        })
    }

    /// Adds `definition`, a definition of the data script at `path`, with `provider` as its
    /// table, or an empty table of its schema without one. A table whose schema is unknown, after
    /// an error of its statement, and that has no `provider`, has a definition and no table, and
    /// hides a table of the base at its path.
    pub fn with_definition(
        mut self,
        path: &str,
        definition: &Definition,
        provider: Option<Arc<dyn TableProvider>>,
    ) -> ProjectCatalog {
        let place = TableDefinition {
            file: path.to_string(),
            range: definition.range,
            description: definition.description.clone(),
            columns: definition.columns.clone(),
        };
        let kind = match definition.kind {
            DefinitionKind::Schema => NameKind::Schema,
            _ => NameKind::Table,
        };
        let table = match kind {
            NameKind::Table => provider
                .or_else(|| {
                    (definition.schema.clone())
                        .map(|schema| Arc::new(EmptyTable::new(schema)) as Arc<dyn TableProvider>)
                })
                .map(|provider| Table {
                    names: definition.names.clone(),
                    provider,
                }),
            NameKind::Schema => None,
        };
        self.definitions.push(ScriptName {
            names: definition.names.clone(),
            kind,
            place,
            table,
        });
        self
    }

    /// Adds `table` as the table that reads the files `files`, or the error of reading them.
    pub fn with_files(mut self, files: Files, table: FilesTable) -> ProjectCatalog {
        self.files.push((files, table));
        self
    }

    /// Adds the module of the text `text` at the path `names`.
    pub fn with_module(mut self, names: Vec<String>, text: String) -> ProjectCatalog {
        self.modules.push((names, text));
        self
    }

    /// The first definition of the kind `kind` at the path `names`, with a path of a table of
    /// one name in the base's default schema.
    fn script_name(&self, kind: NameKind, names: &[String]) -> Option<&ScriptName> {
        let default_schema = self.base.default_schema();
        (self.definitions.iter())
            .find(|name| name.kind == kind && kind.same(&name.names, names, &default_schema))
    }

    /// The tables of the data scripts.
    fn script_tables(&self) -> impl Iterator<Item = &Table> {
        self.definitions
            .iter()
            .filter_map(|name| name.table.as_ref())
    }
}

/// A table, a view, or a schema of a data script: its path, its kind, the place that defines it,
/// and its table, which a schema, and a table after an error of its statement, lack.
#[derive(Clone, Debug)]
struct ScriptName {
    names: Vec<String>,
    kind: NameKind,
    place: TableDefinition,
    table: Option<Table>,
}

impl fmt::Debug for ProjectCatalog {
    /// The catalog without its base, whose catalog need not be `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectCatalog")
            .field("name", &self.name)
            .field("definitions", &self.definitions)
            .field("files", &self.files)
            .field("modules", &self.modules)
            .finish_non_exhaustive()
    }
}

impl Catalog for ProjectCatalog {
    fn mounts(&self) -> &[crate::catalog::ModuleMount] {
        self.base.mounts()
    }
    fn module_tables(&self) -> crate::data::ModuleTables {
        self.tables.clone()
    }
    /// The table of the first definition of a table or a view of the data scripts at `names`,
    /// which has none after an error, or else the base's.
    fn table(&self, names: &[String]) -> Option<Table> {
        let names = self.local(names)?;
        match self.script_name(NameKind::Table, names) {
            Some(name) => name.table.clone(),
            None => self.base.table(names),
        }
    }

    /// The tables of the data scripts, and then the tables of the base that their definitions do
    /// not hide.
    fn tables(&self) -> Vec<Table> {
        let mut tables: Vec<Table> = self.script_tables().cloned().collect();
        tables.extend(
            (self.base.tables().into_iter())
                .filter(|table| (self.script_name(NameKind::Table, &table.names)).is_none()),
        );
        tables
    }

    fn module(&self, names: &[String]) -> Option<String> {
        (self.modules.iter())
            .find(|(path, _)| same_path(path, names))
            .map(|(_, text)| text.clone())
            .or_else(|| self.base.module(names))
    }

    fn default_schema(&self) -> String {
        self.base.default_schema()
    }

    fn files(&self, files: &Files) -> Option<FilesTable> {
        (self.files.iter())
            .find(|(held, _)| held == files)
            .map(|(_, table)| table.clone())
            .or_else(|| self.base.files(files))
    }

    /// Whether a data script creates the schema `names`, or holds a table in it, or the base
    /// holds it.
    fn has_schema(&self, names: &[String]) -> bool {
        let Some(names) = self.local(names) else {
            return false;
        };
        self.script_name(NameKind::Schema, names).is_some()
            || self.script_tables().any(|table| {
                table.names.len() == names.len() + 1
                    && same_path(&table.names[..names.len()], names)
            })
            || self.base.has_schema(names)
    }

    /// The definition of a table or a view of the data scripts, then of a schema of the data
    /// scripts, then of the base.
    fn definition(&self, names: &[String]) -> Option<TableDefinition> {
        let names = self.local(names)?;
        (self.script_name(NameKind::Table, names))
            .or_else(|| self.script_name(NameKind::Schema, names))
            .map(|name| name.place.clone())
            .or_else(|| self.base.definition(names))
    }

    fn catalog_name(&self) -> Option<String> {
        self.name.clone()
    }

    fn allows_qualified_reads(&self) -> bool {
        !self.information_schema.tables.is_empty()
    }
    fn information_schema(&self) -> InformationSchema {
        self.information_schema.clone()
    }
}
