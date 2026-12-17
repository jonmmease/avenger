//! Project modules and the script queries that read them. A reload replaces the
//! generation of materialized rows without registering a table in the session.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use avenger_sql::{
    analysis::Options,
    catalog::{imported_modules, references, FilesTable, SessionCatalog},
    data::{file_reads, file_table, file_urls, uri_kind, Files, ScriptTables, UriKind},
    project::ProjectCatalog,
};
use avenger_sql_syntax::TextRange;
use datafusion::{
    common::{DataFusionError, ScalarValue},
    prelude::SessionContext,
};

use avenger_sql::analysis::Overrides;

use crate::project::{ProjectError, ProjectFiles};
use crate::query::ChartQuery;

#[cfg(test)]
mod writer_tests;

/// Session option for hosts that inspect script variables between chart updates.
#[derive(Debug)]
pub struct InspectVariables;

/// Module schemas, shared materializations and per-script plans for one session.
pub struct LoadedProject {
    module_files: Vec<(Files, FilesTable)>,
    mounts: Vec<avenger_sql::catalog::ModuleMount>,
    module_tables: avenger_sql::data::ModuleTables,
    files: ProjectFiles,
    ctx: SessionContext,
    /// The text of each module, by path, as the last load or reload of the module read it.
    modules: BTreeMap<String, String>,
    /// The own tables of files of each chart script that ran, by path.
    charts: std::sync::Mutex<BTreeMap<String, ChartTables>>,
    /// The results of the chart queries' runs, which later runs reuse.
    store: avenger_query_graph::ResultStore,
    /// The log of the events of the project's charts, which is the session's table
    /// `avenger.events`.
    events: avenger_streaming::EventLog,
    /// The tables of `INFORMATION_SCHEMA`, which only a query of `avenger query` reads.
    information_schema: avenger_sql::catalog::InformationSchema,
}

/// What the project keeps of a chart script by its path: its own tables of files, as its last
/// run read and built them, which a run of the chart reuses while its statements of files stay
/// the same, and the analysis of its text, which the runs of the parts of one text share.
#[derive(Clone, Default)]
struct ChartTables {
    /// The table of each set of files that the chart's statements read, in the order of its
    /// text, or the error of reading it.
    reads: Option<Vec<Files>>,
    files: Vec<(Files, FilesTable)>,
    /// The texts of the chart's statements of files, and the tables that the runs of its parts
    /// built of them so far, which the chart's plans read.
    built: Option<(Vec<String>, ScriptTables)>,
    /// The analysis of the text of the chart's last run, while every read of its files is a
    /// table: a read that failed, such as of a file that did not exist yet, reads again.
    analyzed: Option<AnalyzedChart>,
}

/// The analysis of the text of a chart script, with its errors, and the catalog that it read.
#[derive(Clone)]
struct AnalyzedChart {
    text: String,
    script: Arc<avenger_sql::AnalyzedScript>,
    catalog: ProjectCatalog,
}

/// A part of a chart script, which a run of the script chooses: one query with what it reads,
/// as [`avenger_sql::AnalyzedScript`] describes a part. The default is the last query of the
/// text, which a whole chart script runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Part {
    /// The range of the statement of the query, or `None` for the last query of the text.
    pub statement: Option<TextRange>,
    /// The range of the cell of a document that holds the query. The part of a cell's value
    /// fails for an error of any statement that starts in the cell.
    pub cell: Option<TextRange>,
}

/// A table of the session that a load changed, which the charts that read it show again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableChange {
    /// The path of the changed module.
    pub names: Vec<String>,
    pub change: Change,
}

/// The scripts that read a file or a directory, as [`LoadedProject::scripts_reading`] finds them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileReaders {
    /// Module files that declare a matching URI.
    pub modules: Vec<String>,
    /// The chart scripts whose own tables of files read it in their last runs, by path.
    pub charts: Vec<String>,
}

impl FileReaders {
    /// Whether no script reads it.
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty() && self.charts.is_empty()
    }
}

/// What [`LoadedProject::reload_files`] changed after files changed on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesReload {
    /// Scripts that read the changed files, including through module relations.
    pub charts: Vec<String>,
}

/// How a table of the session changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// A table that the session lacked.
    Registered,
    /// A table that a module registered again, with the rows and the files of the load.
    Replaced,
    /// A table that its module no longer registers.
    Removed,
}
/// Why a chart script fails.
#[derive(Debug, thiserror::Error)]
pub enum ChartError {
    #[error(transparent)]
    Run(DataFusionError),
}

impl LoadedProject {
    /// Gives the catalogs of the chart scripts that run after the call `schema`, the tables of
    /// `INFORMATION_SCHEMA`, as only a query of `avenger query` reads them.
    pub fn set_information_schema(&mut self, schema: avenger_sql::catalog::InformationSchema) {
        self.information_schema = schema;
    }

    /// Opens module sources and discovers their file schemas. Rows load on demand.
    pub async fn load(files: ProjectFiles, ctx: SessionContext) -> Result<Self, ProjectError> {
        Self::load_with_mounts(files, ctx, vec![]).await
    }
    pub async fn load_with_mounts(
        files: ProjectFiles,
        ctx: SessionContext,
        mounts: Vec<avenger_sql::catalog::ModuleMount>,
    ) -> Result<Self, ProjectError> {
        avenger_sql::register(&ctx).map_err(ProjectError::Session)?;
        let events = avenger_sql::register_events(&ctx).map_err(ProjectError::Session)?;
        files.source().register(&ctx);
        let modules = read(&files).await?;
        avenger_sql::catalog::ModuleMount::validate(&mounts, &|n| module_text(&files, &modules, n))
            .map_err(ProjectError::Session)?;
        let mut project = LoadedProject {
            module_files: vec![],
            mounts,
            module_tables: Default::default(),
            files,
            ctx,
            modules,
            charts: Default::default(),
            store: crate::query::store(),
            events,
            information_schema: Default::default(),
        };
        project.refresh_modules().await;
        Ok(project)
    }

    pub fn files(&self) -> &ProjectFiles {
        &self.files
    }

    /// The session that holds the tables of the project.
    pub fn session(&self) -> &SessionContext {
        &self.ctx
    }

    /// The log of the events of the project's charts, which the session holds as the table
    /// `avenger.events`. The scripts of the project that read the events scan its table, also
    /// after a reload, so a host that captures the events of a chart pushes them to the chart's
    /// graph, which appends them to this log, and the graph of a script that loads again reads
    /// the log from its start.
    pub fn events(&self) -> &avenger_streaming::EventLog {
        &self.events
    }

    /// Takes `events` as the log of the events of the project's charts, in place of the log of
    /// the load, and registers its table in the session. A host that opens its project again,
    /// as after a change of the manifest, gives the new project the log of the project before
    /// it, so the charts keep their events. The charts that ran before read the log before.
    pub fn set_events(&mut self, events: avenger_streaming::EventLog) -> Result<(), ProjectError> {
        avenger_sql::register_event_log(&self.ctx, &events).map_err(ProjectError::Session)?;
        self.events = events;
        // The kept analyses of the charts scan the log before, so they go.
        for chart in (self.charts.get_mut().expect("the tables of the charts")).values_mut() {
            chart.analyzed = None;
        }
        Ok(())
    }

    pub fn file_tables(&self) -> Vec<(Files, FilesTable)> {
        let mut tables = self.module_files.clone();
        let charts = self.charts.lock().expect("the tables of the charts");
        for pair in charts.values().flat_map(|c| &c.files) {
            if !tables.iter().any(|(files, _)| files == &pair.0) {
                tables.push(pair.clone());
            }
        }
        tables
    }

    /// Includes patterns that can match a file created since the last query.
    pub fn scripts_reading(&self, path: &str) -> FileReaders {
        let Ok(changed) = self.files.source().url(path) else {
            return FileReaders::default();
        };
        let base = self.files.data_url();
        let state = self.ctx.state();
        let ignore_subdirectory =
            (state.config_options().execution).listing_table_ignore_subdirectory;

        let reads = |files: &Files| {
            file_urls(files, base.as_str())
                .into_iter()
                .flatten()
                .any(|uri| uri.changed_by(&changed, ignore_subdirectory))
        };
        let modules = self
            .modules
            .iter()
            .filter(|(_, text)| {
                file_reads(&avenger_sql_syntax::parse_module(text).syntax())
                    .iter()
                    .any(|r| reads(&r.files))
            })
            .map(|(path, _)| path.clone())
            .collect();
        let charts = self.charts.lock().expect("the tables of the charts");
        let charts = (charts.iter())
            .filter(|(_, chart)| match &chart.reads {
                Some(files) => files.iter().any(reads),
                None => chart.files.iter().any(|(files, _)| reads(files)),
            })
            .map(|(path, _)| path.clone())
            .collect();
        FileReaders { modules, charts }
    }

    pub async fn reload_files(&mut self, paths: &[&str]) -> FilesReload {
        let mut scripts = BTreeSet::new();
        let mut charts = BTreeSet::new();
        for path in paths {
            let readers = self.scripts_reading(path);
            scripts.extend(readers.modules);
            charts.extend(readers.charts);
        }
        let tables = self.charts.get_mut().expect("the tables of the charts");
        for path in &charts {
            tables.remove(path);
        }

        if !scripts.is_empty() {
            self.refresh_modules().await;
        }
        FilesReload {
            charts: charts.into_iter().collect(),
        }
    }

    /// The text of the module at `path`, as the last load read it.
    pub fn text(&self, path: &str) -> Option<&str> {
        self.modules.get(path).map(String::as_str)
    }

    /// The last query of the chart script at `path`, whose text is `text`, which reads the
    /// tables of the session and its own tables of files, and imports the project's modules: it
    /// analyzes the chart with a catalog of the tables that it reads, its tables of files, and
    /// the modules that it imports, plans its statements, and evaluates the variables that the
    /// query reads. The query runs as a part of the script, as [`LoadedProject::run_part`]
    /// runs any query of the text, so it fails for the errors of the statements that it reads,
    /// and not for an error of another statement. The [`ChartQuery`] gives the query's frame,
    /// unrun, and collects its rows through the project's store of results, which keeps them
    /// for later runs of the project's charts. An error of the part is an
    /// [`avenger_sql::ScriptError`], and a statement of files that the query reads and that
    /// fails, such as a `LOAD DATA` whose rows don't load, is an error at the statement.
    ///
    /// The chart's tables of files are its own: they register in no session. The project keeps
    /// them by `path`, and builds them again when the chart's statements of files change, or
    /// when [`LoadedProject::reload_files`] finds that a file that they read changed, so a run
    /// that changes only the chart's query reuses them, and a `LOAD DATA` reads its files once.
    ///
    pub async fn run_chart(&self, path: &str, text: &str) -> Result<ChartQuery, ChartError> {
        self.run_chart_with(path, text, &Overrides::new()).await
    }

    /// The query of the chart script at `path`, as [`LoadedProject::run_chart`] plans it, with
    /// the values of `overrides` in place of the values of the variables that they name, as
    /// [`avenger_sql::analysis::Analysis::planned_statement`] binds them.
    pub async fn run_chart_with(
        &self,
        path: &str,
        text: &str,
        overrides: &Overrides,
    ) -> Result<ChartQuery, ChartError> {
        self.run_part(path, text, Part::default(), overrides).await
    }

    /// The query of the part `part` of the chart script at `path`, whose text is `text`, as
    /// [`LoadedProject::run_chart`] plans the last query, with the values of `overrides` in place
    /// of the values of the variables that they name, as
    /// [`avenger_sql::analysis::Analysis::planned_statement`] binds them.
    ///
    /// The project analyzes a text once, and the runs of its parts share the analysis, so a
    /// mark or a widget has one id in every part, and the checks over the whole script reach
    /// each part. A part fails only for the errors that belong to it, as
    /// [`avenger_sql::AnalyzedScript::errors`] lists them, and its error holds each of them. It
    /// evaluates the variables that its query reads and no other, and it builds the script's
    /// own tables of files that its plans read and no other, so a table that fails to build
    /// fails the parts that read it. The project keeps the tables that the parts of a path
    /// built, so two parts that read one table build it once.
    ///
    /// The errors of [`ChartError::Unloaded`] are at the reads of the statements of the part.
    pub async fn run_part(
        &self,
        path: &str,
        text: &str,
        part: Part,
        overrides: &Overrides,
    ) -> Result<ChartQuery, ChartError> {
        let mut queries = self.run_parts(path, text, &[part], overrides).await?;
        Ok(queries.pop().expect("one part"))
    }
    /// The ranges of the text of the part `part` of the chart script at `path`, whose text is
    /// `text`, in order: of each statement whose errors belong to the part, with the `;` after
    /// it, as [`avenger_sql::AnalyzedScript::part_text`] gives them, so a host tells the errors
    /// of its own analysis of the text that belong to the part. A text without a query is one
    /// range, the whole text.
    pub async fn part_text(
        &self,
        path: &str,
        text: &str,
        part: Part,
    ) -> Result<Vec<TextRange>, DataFusionError> {
        let chart = self.analyzed_chart(path, text).await?;
        Ok(match part.statement.or_else(|| chart.script.last_query()) {
            Some(statement) => chart.script.part_text(statement, part.cell),
            None => vec![TextRange::up_to((text.len() as u32).into())],
        })
    }

    /// Reads the table of each set of files that the chart script at `path`, whose text is
    /// `text`, reads through its own tables of files, without a run of it: the project keeps
    /// them by `path`, as a run does, so [`LoadedProject::file_tables`] holds them, with the
    /// error of a set of files that does not read, and a later run of the same text takes them.
    pub async fn read_chart_files(&self, path: &str, text: &str) -> Result<(), DataFusionError> {
        self.analyzed_chart(path, text).await.map(|_| ())
    }

    /// The chart script at `path`, whose text is `text`, as the script that its lifted calls
    /// plan, with the tables of the session, its own tables of files, and the project's modules,
    /// as [`LoadedProject::run_chart`] analyzes it and [`avenger_sql::analysis::Analysis::lift`]
    /// prints it. A text with an error in any statement is an error.
    pub async fn lift(
        &self,
        path: &str,
        text: &str,
    ) -> Result<avenger_sql::analysis::Lifted, DataFusionError> {
        let chart = self.analyzed_chart(path, text).await?;
        script_errors(text, chart.script.diagnostics())?;
        let lifted = chart.script.analysis.lift(text);
        Ok(lifted.expect("a script without errors lifts"))
    }

    /// Plan queries of one script or document with one evaluation of shared producers.
    /// Results follow the requested order, independent of the order of evaluation.
    pub async fn run_parts(
        &self,
        path: &str,
        text: &str,
        parts: &[Part],
        overrides: &Overrides,
    ) -> Result<Vec<ChartQuery>, ChartError> {
        let chart = self
            .analyzed_chart(path, text)
            .await
            .map_err(ChartError::Run)?;
        self.plan_parts(path, text, parts, overrides, &chart)
            .await
            .map_err(ChartError::Run)
    }

    async fn prepare<'a>(
        &self,
        chart: &'a AnalyzedChart,
        ranges: Option<&[(TextRange, Option<TextRange>)]>,
        wanted: &[usize],
    ) -> Result<std::borrow::Cow<'a, AnalyzedChart>, DataFusionError> {
        use std::borrow::Cow;
        let inputs = chart.script.analysis.javascript_inputs(ranges, wanted)?;
        if inputs.functions.is_empty() {
            return Ok(Cow::Borrowed(chart));
        }
        let config = self.ctx.state().config().clone();
        if config
            .get_extension::<avenger_sql_js_functions::Policy>()
            .is_none()
        {
            return datafusion::common::exec_err!("JavaScript execution is disabled. Use --allow-js only for a trusted project and its dependencies.");
        }
        let Some(service) = config.get_extension::<crate::JavaScriptPreparer>() else {
            return datafusion::common::exec_err!("This host does not support inline npm libraries. Enable npm or use a self-contained AS FILE module.");
        };
        #[cfg(not(target_arch = "wasm32"))]
        let root = self.files.source().disk.clone();
        #[cfg(target_arch = "wasm32")]
        let root = None;
        let modules = (service.0)(root, inputs.functions.clone()).await?;
        let mut copy = chart.clone();
        Arc::make_mut(&mut copy.script)
            .analysis
            .prepare_javascript(inputs, &modules)?;
        Ok(Cow::Owned(copy))
    }

    async fn plan_parts(
        &self,
        path: &str,
        text: &str,
        parts: &[Part],
        overrides: &Overrides,
        chart: &AnalyzedChart,
    ) -> Result<Vec<ChartQuery>, DataFusionError> {
        let analysis = &chart.script.analysis;
        let mut wanted = BTreeSet::new();
        let inspect = self
            .ctx
            .state_ref()
            .read()
            .config()
            .get_extension::<InspectVariables>()
            .is_some();
        let mut ranges = Vec::with_capacity(parts.len());
        for part in parts {
            let Some(statement) = part.statement.or_else(|| chart.script.last_query()) else {
                script_errors(text, chart.script.diagnostics())?;
                return datafusion::common::plan_err!("The script has no query");
            };
            script_errors(text, chart.script.errors(statement, part.cell))?;
            // In a document, inspection exposes variables of the query's own cell.
            let scope = inspect.then(|| {
                part.cell
                    .unwrap_or_else(|| TextRange::up_to(statement.start()))
            });
            wanted.extend(analysis.part_file_tables_with_inspection(statement, scope));
            ranges.push((statement, scope));
        }
        let wanted = wanted.into_iter().collect::<Vec<_>>();
        let chart = self.prepare(chart, Some(&ranges), &wanted).await?;
        let prepared = matches!(chart, std::borrow::Cow::Owned(_));
        let tables = self
            .chart_tables(path, text, &chart, &wanted, prepared)
            .await?;
        let queries = chart
            .script
            .analysis
            .planned_statements(&ranges, &tables, &self.ctx, overrides)
            .await?;

        {
            let mut charts = self.charts.lock().expect("the tables of the charts");
            let entry = charts.entry(path.to_owned()).or_default();
            if entry
                .analyzed
                .as_ref()
                .is_some_and(|current| current.text == text)
            {
                let reads = entry.reads.get_or_insert_with(Vec::new);
                for (files, table) in &entry.files {
                    if !reads.contains(files)
                        && (file_reads(&avenger_sql_syntax::parse(text).syntax())
                            .iter()
                            .any(|r| r.files == *files)
                            || table.as_ref().is_ok_and(|provider| {
                                queries.iter().any(|query| {
                                    avenger_sql::data::ModuleTables::reads(query, provider)
                                })
                            }))
                    {
                        reads.push(files.clone());
                    }
                }
            }
        }
        let mut results = Vec::with_capacity(queries.len());
        // A new preparation may refer to different module bytes even
        // when both the query text and the input data are unchanged.
        let fresh = prepared.then(crate::query::store);
        let store = fresh.as_ref().unwrap_or(&self.store);
        for query in queries {
            results.push(ChartQuery::new(query, &self.ctx, store, &self.events).await?);
        }
        Ok(results)
    }

    /// The variables of the chart script at `path`, whose text is `text`, and their values as its
    /// last query reads them, as [`avenger_sql::analysis::Analysis::variables`] evaluates them,
    /// with the tables that [`LoadedProject::run_chart`] gives the script. The list fails for
    /// the errors of the part of the last query, or for any error of a text without a query.
    pub async fn chart_variables(
        &self,
        path: &str,
        text: &str,
        overrides: &Overrides,
    ) -> Result<Vec<(String, ScalarValue)>, DataFusionError> {
        let chart = self.analyzed_chart(path, text).await?;
        let analysis = &chart.script.analysis;
        let errors = match chart.script.last_query() {
            Some(statement) => chart.script.errors(statement, None),
            None => chart.script.diagnostics(),
        };
        script_errors(text, errors)?;
        let wanted = analysis.variable_file_tables();
        let chart = self.prepare(&chart, None, &wanted).await?;
        let prepared = matches!(chart, std::borrow::Cow::Owned(_));
        let tables = self
            .chart_tables(path, text, &chart, &wanted, prepared)
            .await?;
        chart
            .script
            .analysis
            .variables(&tables, &self.ctx, overrides)
            .await
    }

    /// The chart's own tables of files at the indices `wanted` of the definitions of `chart`,
    /// the analysis of the text `text` of the chart script at `path`: the tables that the runs
    /// of the parts of the text built so far, with those of `wanted` that they lack, which
    /// build now. The tables build again when the chart's statements of files change. A table
    /// that fails to build is an error at its statement.
    async fn chart_tables(
        &self,
        path: &str,
        text: &str,
        chart: &AnalyzedChart,
        wanted: &[usize],
        prepared: bool,
    ) -> Result<ScriptTables, DataFusionError> {
        let definitions = &chart.script.analysis.file_tables;
        if wanted.is_empty() {
            return Ok(ScriptTables::default());
        }
        let statements: Vec<String> = (definitions.iter())
            .map(|definition| text[definition.range].to_string())
            .collect();
        let built = if prepared {
            None
        } else {
            self.chart(path).built
        };
        let mut tables = (built.filter(|(texts, _)| *texts == statements))
            .map(|(_, tables)| tables)
            .unwrap_or_default();
        let built = tables
            .build_more(&self.ctx, definitions, &chart.catalog, wanted)
            .await;
        if !prepared {
            let mut charts = self.charts.lock().expect("the tables of the charts");
            let kept = charts.entry(path.to_string()).or_default();
            kept.built = Some((statements, tables.clone()));
        }
        if let Err(errors) = built {
            let diagnostics = (errors.into_iter())
                .map(|error| {
                    avenger_sql::analysis::Diagnostic::new(
                        definitions[error.definition].range,
                        error.message,
                    )
                })
                .collect();
            script_errors(text, diagnostics)?;
        }
        Ok(tables)
    }

    /// The analysis of the chart script at `path`, whose text is `text`, with its errors, and
    /// its catalog, as [`LoadedProject::script_catalog`] gives it, with the table of each set
    /// of files of its own tables that the chart keeps from its last run, or reads. The project
    /// keeps the analysis by `path`, and the next run of the same text takes it, until a reload
    /// changes what the text reads.
    async fn analyzed_chart(
        &self,
        path: &str,
        text: &str,
    ) -> Result<AnalyzedChart, DataFusionError> {
        let kept = self.chart(path);
        if let Some(chart) = kept.analyzed.filter(|chart| chart.text == text) {
            return Ok(chart);
        }
        let parse = avenger_sql_syntax::parse(text);
        let (catalog, files) = self.script_catalog(&parse.syntax(), &kept.files).await?;
        let script = avenger_sql::AnalyzedScript::new(&parse, &catalog, &Options::default());
        let chart = AnalyzedChart {
            text: text.to_string(),
            script: Arc::new(script),
            catalog,
        };
        let mut charts = self.charts.lock().expect("the tables of the charts");
        let kept = charts.entry(path.to_string()).or_default();
        kept.reads = None;
        kept.analyzed = (files.iter().all(|(_, table)| table.is_ok())).then(|| chart.clone());
        kept.files = files;
        if kept.files.is_empty() {
            kept.built = None;
        }
        Ok(chart)
    }

    /// The catalog of the script `root`, with its imported modules, and the table of each
    /// set of files that it reads, in the order of its text: the tables of the session that it
    /// reads, the project's modules that it imports, directly or through other modules, and the
    /// tables of its files, each the table of `kept`, an earlier read of the same files, or a
    /// read of the files now. A read of `kept` that failed, such as of a file that did not exist
    /// yet, reads again.
    async fn file_provider(&self, files: &Files) -> FilesTable {
        for uri in &files.uris {
            if matches!(uri_kind(uri), UriKind::Absolute | UriKind::FileUrl) {
                self.files
                    .data_file_url(uri)
                    .map_err(|error| error.to_string())?;
            }
        }
        file_table(&self.ctx.state(), files, self.files.data_url().as_str()).await
    }

    async fn script_catalog(
        &self,
        root: &avenger_sql_syntax::SyntaxNode,
        kept: &[(Files, FilesTable)],
    ) -> Result<(ProjectCatalog, Vec<(Files, FilesTable)>), DataFusionError> {
        let module = |names: &[String]| module_text(&self.files, &self.modules, names);
        let mut references = references(root);
        if !self.information_schema.tables.is_empty() {
            for t in &references.tables {
                for n in 1..t.names.len() {
                    let names = t.names[..n].to_vec();
                    if self.files.module(&names).is_some() {
                        references.modules.push(avenger_sql::catalog::Reference {
                            names,
                            range: t.range,
                        });
                    }
                }
            }
        }
        let modules = imported_modules(&references, &module);
        let mut trees = Vec::new();
        let mut reads = file_reads(root);
        for (_, text) in &modules {
            let tree = avenger_sql_syntax::parse_module(text).syntax();
            reads.extend(file_reads(&tree));
            trees.push(tree);
        }

        // An imported component can read the event log even when the script
        // has no event reference of its own. No other session table is visible.
        references.tables = vec![avenger_sql::catalog::Reference {
            names: vec!["avenger".into(), "events".into()],
            range: root.text_range(),
        }];
        let base = (SessionCatalog::load(&self.ctx, &references).await?)
            .with_modules(modules)
            .with_mounts(self.mounts.clone());
        let mut catalog = ProjectCatalog::new(Arc::new(base))
            .with_module_tables(self.module_tables.clone())
            .with_information_schema(self.information_schema.clone());
        self.files.resolve_functions(root, &mut catalog).await;
        for tree in trees {
            self.files.resolve_functions(&tree, &mut catalog).await;
        }
        let mut files: Vec<(Files, FilesTable)> = Vec::new();
        for file_read in reads {
            if (files.iter()).any(|(read, _)| *read == file_read.files) {
                continue;
            }
            let kept = kept
                .iter()
                .chain(self.module_files.iter())
                .find(|(read, table)| *read == file_read.files && table.is_ok());
            let table = match kept {
                Some((_, table)) => table.clone(),
                None => self.file_provider(&file_read.files).await,
            };
            files.push((file_read.files.clone(), table.clone()));
            catalog = catalog.with_files(file_read.files, table);
        }
        Ok((catalog, files))
    }

    /// The own tables of files of the chart script at `path`, as its last run left them.
    fn chart(&self, path: &str) -> ChartTables {
        let charts = self.charts.lock().expect("the tables of the charts");
        charts.get(path).cloned().unwrap_or_default()
    }

    /// A module edit starts a fresh generation for subsequent readers.
    pub async fn reload(
        &mut self,
        path: &str,
        text: String,
    ) -> Result<Vec<TableChange>, ProjectError> {
        let module = (self.files.modules().iter())
            .find(|module| module.path == path)
            .map(|module| module.names.clone());

        let Some(names) = module else {
            return Err(ProjectError::NotScript(path.to_owned()));
        };
        self.modules.insert(path.to_owned(), text);
        self.refresh_modules().await;
        Ok(vec![TableChange {
            names,
            change: Change::Replaced,
        }])
    }
    pub async fn reload_all(&mut self) -> Result<Vec<TableChange>, ProjectError> {
        let files = ProjectFiles::open(self.files.source().clone()).await?;
        let modules = read(&files).await?;
        avenger_sql::catalog::ModuleMount::validate(&self.mounts, &|n| {
            module_text(&files, &modules, n)
        })
        .map_err(ProjectError::Session)?;

        let before: BTreeSet<_> = self
            .files
            .modules()
            .iter()
            .map(|m| m.names.clone())
            .collect();
        let after: BTreeSet<_> = files.modules().iter().map(|m| m.names.clone()).collect();
        self.files = files;
        self.modules = modules;
        self.charts
            .get_mut()
            .expect("the tables of the charts")
            .clear();
        self.refresh_modules().await;
        Ok(before
            .union(&after)
            .map(|names| TableChange {
                names: names.clone(),
                change: if !before.contains(names) {
                    Change::Registered
                } else if !after.contains(names) {
                    Change::Removed
                } else {
                    Change::Replaced
                },
            })
            .collect())
    }

    async fn refresh_modules(&mut self) {
        self.module_tables = Default::default();
        // Discover schemas for the editor and metadata without scanning any CTAS.
        let previous = std::mem::take(&mut self.module_files);
        for text in self.modules.values() {
            for read in file_reads(&avenger_sql_syntax::parse_module(text).syntax()) {
                if self.module_files.iter().any(|(f, _)| f == &read.files) {
                    continue;
                }
                let table = self.file_provider(&read.files).await;
                self.module_files.push((read.files, table));
            }
        }
        // The charts read the tables and the modules that change, so their analyses go.
        for chart in (self.charts.get_mut().expect("the tables of the charts")).values_mut() {
            chart.analyzed = None;
            chart.built = None;
            // Keep schemas discovered for a chart's own files. A changed file
            // already evicts its reader in reload_files. A changed module must
            // discard providers inherited from its previous definition.
            chart
                .files
                .retain(|(file, _)| !previous.iter().any(|(old, _)| old == file));
        }
    }
}

/// The error of the errors `diagnostics` of the script `text`, when it has one.
fn script_errors(
    text: &str,
    diagnostics: Vec<avenger_sql::analysis::Diagnostic>,
) -> Result<(), DataFusionError> {
    match diagnostics.is_empty() {
        true => Ok(()),
        false => {
            let error = avenger_sql::ScriptError::new(text, diagnostics);
            Err(DataFusionError::External(Box::new(error)))
        }
    }
}

async fn read(files: &ProjectFiles) -> Result<BTreeMap<String, String>, ProjectError> {
    let source = files.source();
    let mut modules = BTreeMap::new();
    for module in files.modules() {
        modules.insert(module.path.clone(), source.read_text(&module.path).await?);
    }
    Ok(modules)
}

/// The text of the module of `files` at the module path `names`, with the texts of the modules
/// `modules`, by path.
fn module_text(
    files: &ProjectFiles,
    modules: &BTreeMap<String, String>,
    names: &[String],
) -> Option<String> {
    modules.get(&files.module(names)?.path).cloned()
}
