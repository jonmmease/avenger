//! A project that stays loaded while its files change: the [`Loader`], which loads the data
//! scripts into a session and runs the chart scripts, and the [`Analysis`], the language project
//! that analyzes every script and module with the tables that the loader read, kept in step.
//!
//! The analysis also holds the project's Quarto documents, whose `{avenger-sql}` cells it
//! analyzes as one chart script at the document's path, the document's
//! [`DocumentScript`](crate::qmd::DocumentScript).
//!
//! The futures of the loader are not `Send`, so a tool runs them on one thread, apart from the
//! analysis. Each load sends back a [`LoadState`], which [`Analysis::apply`] takes, so that the
//! analysis never waits for the loader.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use avenger_sql::{
    analysis::{Lifted, Options},
    catalog::{references, Catalog, FilesTable, MemoryCatalog, Table},
    data::Files,
    library::Library,
};
use avenger_sql_language::{FileRole, Project};
use datafusion::{common::DataFusionError, prelude::SessionContext};
use tokio::sync::RwLock;

use crate::{
    load::{ChartError, FilesReload, LoadedProject, TableChange},
    project::{ProjectError, ProjectFiles},
    qmd::{role, set_script, Qmd},
    query::ChartQuery,
};

/// Chart runs share a read lock. Module and file updates replace a generation under
/// a write lock so readers see one consistent set of providers.
pub struct Loader {
    project: RwLock<LoadedProject>,
}

/// File providers and schema errors passed to the language service.
#[derive(Clone, Debug)]
pub struct LoadState {
    pub file_tables: Vec<(Files, FilesTable)>,
}
impl LoadState {
    pub fn of(project: &LoadedProject) -> Self {
        Self {
            file_tables: project.file_tables(),
        }
    }
}

impl Loader {
    /// Opens a project and discovers file schemas.
    pub async fn load(
        files: ProjectFiles,
        ctx: SessionContext,
    ) -> Result<(Loader, LoadState), ProjectError> {
        Self::load_with_mounts(files, ctx, vec![]).await
    }
    pub async fn load_with_mounts(
        files: ProjectFiles,
        ctx: SessionContext,
        mounts: Vec<avenger_sql::catalog::ModuleMount>,
    ) -> Result<(Loader, LoadState), ProjectError> {
        let project = LoadedProject::load_with_mounts(files, ctx, mounts).await?;
        let state = LoadState::of(&project);
        let project = RwLock::new(project);
        Ok((Loader { project }, state))
    }

    /// Replaces a module and returns the new load state.
    pub async fn reload(
        &self,
        path: &str,
        text: String,
    ) -> Result<(Vec<TableChange>, LoadState), ProjectError> {
        let mut project = self.project.write().await;
        let changes = project.reload(path, text).await?;
        Ok((changes, LoadState::of(&project)))
    }

    /// Refreshes providers for changed files and returns the affected charts.
    pub async fn reload_files(&self, paths: &[String]) -> Option<(FilesReload, LoadState)> {
        let mut project = self.project.write().await;
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        if (paths.iter()).all(|path| project.scripts_reading(path).is_empty()) {
            return None;
        }
        let reload = project.reload_files(&paths).await;
        Some((reload, LoadState::of(&project)))
    }

    /// Rediscovers the project after a file is added or removed.
    pub async fn reload_all(&self) -> Result<(Vec<TableChange>, LoadState), ProjectError> {
        let mut project = self.project.write().await;
        let changes = project.reload_all().await?;
        Ok((changes, LoadState::of(&project)))
    }

    /// The log of the events of the project's charts, as [`LoadedProject::events`] gives it.
    pub async fn events(&self) -> avenger_streaming::EventLog {
        self.project.read().await.events().clone()
    }

    /// Takes `events` as the log of the events of the project's charts, as
    /// [`LoadedProject::set_events`] does.
    pub async fn set_events(
        &self,
        events: avenger_streaming::EventLog,
    ) -> Result<(), ProjectError> {
        self.project.write().await.set_events(events)
    }

    /// The query of the chart script at `path`, whose text is `text`, as
    /// [`LoadedProject::run_chart`] plans it.
    pub async fn run_chart(&self, path: &str, text: &str) -> Result<ChartQuery, ChartError> {
        self.project.read().await.run_chart(path, text).await
    }

    /// The variables of the chart script at `path`, whose text is `text`, and their values as
    /// its last query reads them, as [`LoadedProject::chart_variables`] gives them.
    pub async fn chart_variables(
        &self,
        path: &str,
        text: &str,
        overrides: &avenger_sql::analysis::Overrides,
    ) -> Result<Vec<(String, datafusion::common::ScalarValue)>, DataFusionError> {
        (self.project.read().await)
            .chart_variables(path, text, overrides)
            .await
    }

    /// The query of the chart script at `path`, as [`LoadedProject::run_chart_with`] plans it
    /// with `overrides`.
    pub async fn run_chart_with(
        &self,
        path: &str,
        text: &str,
        overrides: &avenger_sql::analysis::Overrides,
    ) -> Result<ChartQuery, ChartError> {
        (self.project.read().await)
            .run_chart_with(path, text, overrides)
            .await
    }

    /// The query of the part `part` of the chart script at `path`, whose text is `text`, as
    /// [`LoadedProject::run_part`] plans it with `overrides`.
    pub async fn run_part(
        &self,
        path: &str,
        text: &str,
        part: crate::Part,
        overrides: &avenger_sql::analysis::Overrides,
    ) -> Result<ChartQuery, ChartError> {
        (self.project.read().await)
            .run_part(path, text, part, overrides)
            .await
    }

    /// Bind linked outputs against one generation of providers and producers.
    pub async fn run_parts(
        &self,
        path: &str,
        text: &str,
        parts: &[crate::Part],
        overrides: &avenger_sql::analysis::Overrides,
    ) -> Result<Vec<ChartQuery>, ChartError> {
        self.project
            .read()
            .await
            .run_parts(path, text, parts, overrides)
            .await
    }

    /// The ranges of the text of the part `part` of the chart script at `path`, whose text is
    /// `text`, as [`LoadedProject::part_text`] gives them.
    pub async fn part_text(
        &self,
        path: &str,
        text: &str,
        part: crate::Part,
    ) -> Result<Vec<avenger_sql_syntax::TextRange>, DataFusionError> {
        (self.project.read().await)
            .part_text(path, text, part)
            .await
    }

    /// The lifted form of the chart script at `path`, whose text is `text`, as
    /// [`LoadedProject::lift`] gives it.
    pub async fn lift(&self, path: &str, text: &str) -> Result<Lifted, DataFusionError> {
        self.project.read().await.lift(path, text).await
    }

    /// Reads the tables of the files that the chart script at `path`, whose text is `text`,
    /// reads through its own tables of files, without a run of it, as
    /// [`LoadedProject::read_chart_files`] does, and returns the state of the load, whose tables
    /// of files hold them, so that [`Analysis::apply`] gives them to the analysis before the
    /// chart runs.
    pub async fn read_chart_files(
        &self,
        path: &str,
        text: &str,
    ) -> Result<LoadState, DataFusionError> {
        let project = self.project.read().await;
        project.read_chart_files(path, text).await?;
        Ok(LoadState::of(&project))
    }

    /// Providers for module files and the files read by charts.
    pub async fn file_tables(&self) -> Vec<(Files, FilesTable)> {
        self.project.read().await.file_tables()
    }

    /// Gives the chart scripts that run after the call `schema`, the tables of
    /// `INFORMATION_SCHEMA`, as only a query of `avenger query` reads them.
    pub async fn set_information_schema(&self, schema: avenger_sql::catalog::InformationSchema) {
        self.project.write().await.set_information_schema(schema);
    }
}

/// Language analysis of project scripts, modules and Quarto cells.
pub struct Analysis {
    project: Project,
    /// The documents, by path, with the texts whose cells the language project holds.
    documents: BTreeMap<String, Qmd>,
    /// The table of each set of files that the loader read, as the language project has them.
    file_tables: Vec<(Files, FilesTable)>,
}

/// Keep source snapshots across editor revisions. Each revision needs the
/// default fresh module table cache, even when its JavaScript is unchanged.
struct EditorSources {
    scripts: avenger_sql::project::ProjectCatalog,
    binaries: std::sync::Mutex<avenger_sql::project::ProjectCatalog>,
    files: ProjectFiles,
}

impl Catalog for EditorSources {
    fn javascript(&self, path: &str) -> Option<&str> {
        self.scripts.javascript(path)
    }
    fn wasm(&self, path: &str) -> Option<Result<Arc<avenger_wasm::Module>, String>> {
        use futures::FutureExt;
        let mut catalog = self.binaries.lock().ok()?;
        if let Some(entry) = catalog.wasm(path) {
            return Some(entry);
        }
        // New references from an edit can read local or embedded bytes
        // immediately. The synchronous analyzer never waits on a network.
        let bytes = self
            .files
            .wasm_bytes(path, catalog.wasm_limit())
            .now_or_never()?;
        // A half-typed path is not a snapshot. Do not grow this cache with
        // every keystroke or retain a miss after the file appears.
        let data = match bytes {
            Ok(data) => data,
            Err(e) => return Some(Err(e)),
        };
        catalog.insert_wasm(path.to_owned(), Ok(data));
        catalog.wasm(path)
    }

    fn table(&self, _: &[String]) -> Option<Table> {
        None
    }

    fn tables(&self) -> Vec<Table> {
        Vec::new()
    }
}

impl Analysis {
    /// Analyzes the files of `files`, the chart scripts, the modules, and the
    /// cells of the documents, with their texts from its file source, before any load: a set of
    /// files has no table, so it has an unknown schema until [`Analysis::apply`] takes a
    /// [`LoadState`].
    pub async fn new(files: &ProjectFiles) -> Result<Analysis, ProjectError> {
        Self::with_staged_wasm(files, None).await
    }
    /// Analyze an explicit rebuild before it replaces an existing module.
    pub async fn with_staged_wasm(
        files: &ProjectFiles,
        staged: Option<(&str, Vec<u8>)>,
    ) -> Result<Analysis, ProjectError> {
        let source = files.source();
        let roles = files
            .chart_scripts()
            .iter()
            .map(|path| (path, FileRole::Chart))
            .chain((files.modules().iter()).map(|module| {
                let role = FileRole::Module {
                    names: module.names.clone(),
                };
                (&module.path, role)
            }));
        let mut texts = Vec::new();
        for (path, role) in roles {
            texts.push((path.clone(), role, source.read_text(path).await?));
        }
        let mut documents = BTreeMap::new();
        for path in files.documents() {
            let document = Qmd::parse(source.read_text(path).await?);
            texts.push((path.clone(), role(&document), document.script.text.clone()));
            documents.insert(path.clone(), document);
        }
        let mut base = avenger_sql::project::ProjectCatalog::new(Arc::new(MemoryCatalog::new()));
        if let Some((path, bytes)) = staged {
            base.insert_wasm(path.to_owned(), Ok(bytes));
        }
        for (_, role, text) in &texts {
            let tree = if matches!(role, FileRole::Module { .. }) {
                avenger_sql_syntax::parse_module(text)
            } else {
                avenger_sql_syntax::parse(text)
            };
            files.resolve_functions(&tree.syntax(), &mut base).await;
        }
        // An editor can introduce a reference after startup. Give declarations
        // already present first claim on the project source budget.
        files
            .snapshot_js(
                files
                    .files()
                    .iter()
                    .filter(|p| p.ends_with(".mjs") || p.ends_with(".js"))
                    .cloned(),
                &mut base,
            )
            .await;
        let project = Project::new(
            Arc::new(EditorSources {
                scripts: base.clone(),
                binaries: std::sync::Mutex::new(base),
                files: files.clone(),
            }),
            Arc::new(Library::new()),
            Options::default(),
        )
        .with_modules_root(files.manifest().modules.root.clone())
        .with_styles(&files.manifest().style.root, files.stylesheets())
        .with_paths(files.data_paths().into())
        .with_files(texts);
        Ok(Analysis {
            project,
            documents,
            file_tables: Vec::new(),
        })
    }

    /// The document at `path`, with the text that the analysis has of it.
    pub fn qmd(&self, path: &str) -> Option<&Qmd> {
        self.documents.get(path)
    }

    /// The documents, by path, in the order of their paths.
    pub fn documents(&self) -> impl Iterator<Item = (&str, &Qmd)> {
        (self.documents.iter()).map(|(path, document)| (path.as_str(), document))
    }

    /// Sets the text of the document at `path`, as an editor or a change on disk gives it, which
    /// adds the document when the analysis lacks it, or removes the document without a text.
    /// The result is the files that the change reaches, as [`Project::add`] gives them, with the
    /// document's own path.
    pub fn set_document(&mut self, path: &str, text: Option<String>) -> BTreeSet<String> {
        self.documents.remove(path);
        let new = text.map(Qmd::parse);
        let mut reached = set_script(&mut self.project, path, new.as_ref());
        reached.insert(path.to_string());
        if let Some(new) = new {
            self.documents.insert(path.to_string(), new);
        }
        reached
    }

    /// The SQL to pass to the loader for file schema checks. A document's
    /// cells share one script.
    pub fn chart_input(&self, path: &str) -> Option<&str> {
        if !matches!(
            self.project.role(path)?,
            FileRole::Chart | FileRole::Cells { .. }
        ) {
            return None;
        }
        let document = self.project.document(path)?;
        (!document.analysis()?.file_tables.is_empty()).then(|| document.text())
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    /// The language project, which a tool edits as its files change.
    pub fn project_mut(&mut self) -> &mut Project {
        &mut self.project
    }

    /// Apply file schemas and return paths whose diagnostics may have changed.
    pub fn apply(&mut self, state: &LoadState) -> BTreeSet<String> {
        self.set_file_tables(state.file_tables.clone())
    }

    /// Takes the table of each set of files that the loader read, which a load or a chart's run
    /// can change, and analyzes the language project with them when they changed: another set of
    /// files, another table, or another error. The result is the files that the change analyzes
    /// again, as `Project::set_file_tables` gives them, or none when the tables did not change.
    pub fn set_file_tables(&mut self, tables: Vec<(Files, FilesTable)>) -> BTreeSet<String> {
        let same = |(a, ta): &(Files, FilesTable), (b, tb): &(Files, FilesTable)| {
            a == b
                && match (ta, tb) {
                    (Ok(ta), Ok(tb)) => Arc::ptr_eq(ta, tb),
                    (Err(ta), Err(tb)) => ta == tb,
                    _ => false,
                }
        };
        let changed = tables.len() != self.file_tables.len()
            || !(tables.iter().zip(&self.file_tables)).all(|(a, b)| same(a, b));
        if !changed {
            return BTreeSet::new();
        }
        self.file_tables = tables.clone();
        self.project.set_file_tables(tables)
    }
}

/// Rerun direct and transitive file readers. A module change can affect
/// any importing script, including through another module's functions.
pub fn charts_to_run<'a>(
    charts: impl IntoIterator<Item = (&'a str, &'a str)>,
    changes: &[TableChange],
    reading: &[String],
) -> Vec<String> {
    charts
        .into_iter()
        .filter(|(path, text)| {
            reading.iter().any(|chart| chart == path)
                || (!changes.is_empty()
                    && !references(&avenger_sql_syntax::parse(text).syntax())
                        .modules
                        .is_empty())
        })
        .map(|(path, _)| path.to_string())
        .collect()
}
