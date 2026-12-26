//! `avenger lsp`: the Language Server Protocol server of avenger-sql scripts and modules
//! (`.av.sql`) and the `{avenger-sql}` cells of Quarto documents (`.av.qmd`), over
//! avenger-sql-language.
//!
//! The server keeps every project that holds an open file live: the language analysis of every
//! script and module of the project, with the text of an open file in place of the text on disk,
//! on the main loop, and the loader of its modules on a thread of its own, whose loads come
//! back to the main loop. An edit analyzes the file and the files that it reaches, and the server
//! publishes the diagnostics of those files alone. Saving a module or changing a data file
//! triggers a reload.
//!
//! Each cell of a document of a project is a chart script of the project's analysis, and the
//! server answers for positions inside cells and nothing else, so other servers of a document
//! answer for the rest of it.

pub(crate) mod convert;
mod loader;
mod requests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use avenger_sql_language::{Code, Diagnostic, FileRole};
use avenger_sql_project::{
    find_root,
    watch::{watched, Burst, Watch, Watched},
    Analysis, ProjectFiles, Role as ManifestRole, MANIFEST,
};
use crossbeam_channel::{never, select, Receiver, Sender};
use lsp_server::{Connection, Message, Notification, Request};
use lsp_types::{
    notification::{
        DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument,
        DidSaveTextDocument, Notification as _, PublishDiagnostics,
    },
    request::{RegisterCapability, Request as _},
    CodeActionKind, CodeActionProviderCapability, CompletionOptions, DidChangeTextDocumentParams,
    DidChangeWatchedFilesParams, DidChangeWatchedFilesRegistrationOptions,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    FileSystemWatcher, GlobPattern, InitializeParams, InitializeResult, OneOf,
    PositionEncodingKind, PublishDiagnosticsParams, Registration, RegistrationParams,
    RenameOptions, SaveOptions, SelectionRangeProviderCapability, SemanticTokensFullOptions,
    SemanticTokensLegend, SemanticTokensOptions, SemanticTokensServerCapabilities,
    ServerCapabilities, ServerInfo, SignatureHelpOptions, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextDocumentSyncOptions, TextDocumentSyncSaveOptions, Url,
    WorkDoneProgressOptions,
};

use self::convert::{Encoding, LineIndex, Place};
use self::loader::{Load, Loaded, LoaderThread};
use avenger_sql_project::qmd::{is_document, Qmd};

/// Serves the protocol on standard input and standard output until the client exits.
pub fn serve_stdio() -> Result<(), String> {
    let (connection, threads) = Connection::stdio();
    serve(connection)?;
    threads.join().map_err(|error| error.to_string())
}

/// Serves the protocol on `connection`, from the client's `initialize` to its `exit`.
pub fn serve(connection: Connection) -> Result<(), String> {
    let error = |error: &dyn std::fmt::Display| error.to_string();
    let (id, params) = connection.initialize_start().map_err(|e| error(&e))?;
    let init: InitializeParams = serde_json::from_value(params).map_err(|e| error(&e))?;
    let capabilities = &init.capabilities;
    let encodings = capabilities
        .general
        .as_ref()
        .and_then(|general| general.position_encodings.as_deref())
        .unwrap_or_default();
    let encoding = if encodings.contains(&PositionEncodingKind::UTF8) {
        Encoding::Utf8
    } else if encodings.contains(&PositionEncodingKind::UTF32)
        && !encodings.contains(&PositionEncodingKind::UTF16)
    {
        Encoding::Utf32
    } else {
        Encoding::Utf16
    };
    let client_watches = (capabilities.workspace.as_ref())
        .and_then(|workspace| workspace.did_change_watched_files.as_ref())
        .and_then(|watched| watched.dynamic_registration)
        .unwrap_or(false);
    let insert_replace = (capabilities.text_document.as_ref())
        .and_then(|text| text.completion.as_ref())
        .and_then(|completion| completion.completion_item.as_ref())
        .and_then(|item| item.insert_replace_support)
        .unwrap_or(false);
    let result = InitializeResult {
        capabilities: server_capabilities(encoding),
        server_info: Some(ServerInfo {
            name: "avenger".to_string(),
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }),
    };
    let result = serde_json::to_value(result).map_err(|e| error(&e))?;
    connection
        .initialize_finish(id, result)
        .map_err(|e| error(&e))?;
    let mut server = Server::new(connection.sender.clone(), encoding, insert_replace);
    server.client_watches = client_watches;
    server.per_signature_active = capabilities
        .text_document
        .as_ref()
        .and_then(|t| t.signature_help.as_ref())
        .and_then(|s| s.signature_information.as_ref())
        .and_then(|s| s.active_parameter_support)
        .unwrap_or(false);
    server.label_offsets = capabilities
        .text_document
        .as_ref()
        .and_then(|t| t.signature_help.as_ref())
        .and_then(|s| s.signature_information.as_ref())
        .and_then(|s| s.parameter_information.as_ref())
        .and_then(|p| p.label_offset_support)
        .unwrap_or(false);
    if client_watches {
        server.register_watcher();
    }
    server.run(&connection)
}

/// The capabilities of the server, with the position encoding of `encoding`.
fn server_capabilities(encoding: Encoding) -> ServerCapabilities {
    let mut types = convert::TOKEN_TYPES.to_vec();
    types.push(convert::NAMESPACE);
    ServerCapabilities {
        position_encoding: Some(match encoding {
            Encoding::Utf8 => PositionEncodingKind::UTF8,
            Encoding::Utf16 => PositionEncodingKind::UTF16,
            Encoding::Utf32 => PositionEncodingKind::UTF32,
        }),
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::INCREMENTAL),
                save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions {
                    include_text: Some(false),
                })),
                ..Default::default()
            },
        )),
        hover_provider: Some(true.into()),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some([".", "'", "/", "@", "("].map(String::from).to_vec()),
            ..Default::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(["(", ","].map(String::from).to_vec()),
            retrigger_characters: None,
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        document_symbol_provider: Some(OneOf::Left(true)),
        folding_range_provider: Some(true.into()),
        selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: types,
                    token_modifiers: convert::TOKEN_MODIFIERS.to_vec(),
                },
                full: Some(SemanticTokensFullOptions::Bool(true)),
                range: None,
                work_done_progress_options: WorkDoneProgressOptions::default(),
            },
        )),
        document_formatting_provider: Some(OneOf::Left(true)),
        // Indentation as the user types: Return, and a line's first `)`, `]`, or `|>`.
        document_on_type_formatting_provider: Some(lsp_types::DocumentOnTypeFormattingOptions {
            first_trigger_character: avenger_sql_language::ON_TYPE_TRIGGERS[0].to_string(),
            more_trigger_character: Some(
                (avenger_sql_language::ON_TYPE_TRIGGERS[1..].iter())
                    .map(char::to_string)
                    .collect(),
            ),
        }),
        code_action_provider: Some(CodeActionProviderCapability::Options(
            lsp_types::CodeActionOptions {
                code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
                ..Default::default()
            },
        )),
        ..Default::default()
    }
}

/// A file that the client has open: its text, which the client edits, and its version.
struct OpenFile {
    text: String,
    version: i32,
}

/// A project that holds an open file, which the server keeps live.
struct ProjectState {
    /// The id of the project's loads, new each time the project opens.
    id: u64,
    /// Whether the first load came back. Until it does, the project's tables of files have no
    /// schemas, so the server publishes none of its diagnostics.
    loaded: bool,
    files: ProjectFiles,
    /// The analysis, with the client's texts of the open files and the texts on disk of the
    /// others.
    analysis: Analysis,
    /// The watch of the project's root, when the client watches no files for the server.
    watch: Option<Watch>,
}

/// Where a file of the client is to the server.
enum Located {
    /// A script or a module of the project at `root`, at `path` relative to the root.
    Project {
        root: PathBuf,
        path: String,
        role: FileRole,
    },
    /// A document of the project at `root`, at `path` relative to the root.
    Document {
        root: PathBuf,
        path: String,
    },
    /// A file that no project gives a role.
    Ignored,
    Missing,
}

/// Unsaved buffers have the same roles as files listed on disk.
fn script_role(role: ManifestRole) -> Option<FileRole> {
    match role {
        ManifestRole::Module(names) => Some(FileRole::Module { names }),
        ManifestRole::ChartScript => Some(FileRole::Chart),
        ManifestRole::Document | ManifestRole::Stylesheet => None,
    }
}

/// Only send scripts with file definitions to the background loader.
fn chart_inputs(analysis: &Analysis) -> BTreeMap<String, String> {
    let project = analysis.project();
    project
        .files()
        .filter_map(|path| {
            let text = analysis.chart_input(path)?;
            Some((path.to_owned(), text.to_owned()))
        })
        .collect()
}

struct Server {
    sender: Sender<Message>,
    encoding: Encoding,
    /// Whether the client takes a completion's insert and replace ranges.
    insert_replace: bool,
    /// Whether the client watches the files for the server.
    client_watches: bool,
    label_offsets: bool,
    per_signature_active: bool,
    /// The runtime of the reads of projects on the main loop.
    runtime: tokio::runtime::Runtime,
    open: HashMap<PathBuf, OpenFile>,
    projects: BTreeMap<PathBuf, ProjectState>,
    /// Open files awaiting a manifest. No language analysis runs for them.
    missing: BTreeSet<PathBuf>,
    loader: LoaderThread,
    loaded: Receiver<Loaded>,
    wake: Sender<()>,
    wakes: Receiver<()>,
    next_request: i32,
    /// The id of the next project that opens.
    next_project: u64,
}

impl Server {
    fn new(sender: Sender<Message>, encoding: Encoding, insert_replace: bool) -> Server {
        let (results, loaded) = crossbeam_channel::unbounded();
        let (wake, wakes) = crossbeam_channel::unbounded();
        Server {
            sender,
            encoding,
            insert_replace,
            label_offsets: false,
            per_signature_active: false,
            client_watches: false,
            runtime: tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("a runtime of the main loop"),
            open: HashMap::new(),
            projects: BTreeMap::new(),
            missing: BTreeSet::new(),
            loader: LoaderThread::start(results),
            loaded,
            wake,
            wakes,
            next_request: 0,
            next_project: 0,
        }
    }

    /// The main loop: the client's messages, the loader's results, and the watches' changes,
    /// until the client shuts the server down.
    fn run(&mut self, connection: &Connection) -> Result<(), String> {
        loop {
            let wait = self.poll_watches();
            let timeout = match wait {
                Some(wait) => crossbeam_channel::after(wait),
                None => never(),
            };
            select! {
                recv(connection.receiver) -> message => {
                    let Ok(message) = message else {
                        return Ok(());
                    };
                    match message {
                        Message::Request(request) => {
                            let shutdown = connection.handle_shutdown(&request);
                            if shutdown.map_err(|error| error.to_string())? {
                                return Ok(());
                            }
                            self.request(request);
                        }
                        Message::Notification(notification) => self.notification(notification),
                        Message::Response(_) => {}
                    }
                }
                recv(self.loaded) -> loaded => {
                    if let Ok(loaded) = loaded {
                        self.apply(loaded);
                    }
                }
                recv(self.wakes) -> _ => {}
                recv(timeout) -> _ => {}
            }
        }
    }

    fn send_notification<N: lsp_types::notification::Notification>(&self, params: N::Params) {
        let notification = Notification::new(N::METHOD.to_string(), params);
        let _ = self.sender.send(Message::Notification(notification));
    }

    /// Asks the client to watch every file of its workspace for the server.
    fn register_watcher(&mut self) {
        let options = DidChangeWatchedFilesRegistrationOptions {
            watchers: vec![FileSystemWatcher {
                glob_pattern: GlobPattern::String("**/*".to_string()),
                kind: None,
            }],
        };
        let params = RegistrationParams {
            registrations: vec![Registration {
                id: "avenger-files".to_string(),
                method: DidChangeWatchedFiles::METHOD.to_string(),
                register_options: serde_json::to_value(options).ok(),
            }],
        };
        self.next_request += 1;
        let request = Request::new(
            format!("avenger-{}", self.next_request).into(),
            RegisterCapability::METHOD.to_string(),
            params,
        );
        let _ = self.sender.send(Message::Request(request));
    }

    fn notification(&mut self, notification: Notification) {
        let method = notification.method.as_str();
        let params = notification.params;
        match method {
            DidOpenTextDocument::METHOD => {
                if let Ok(params) = serde_json::from_value::<DidOpenTextDocumentParams>(params) {
                    let document = params.text_document;
                    self.open_file(&document.uri, document.text, document.version);
                }
            }
            DidChangeTextDocument::METHOD => {
                if let Ok(params) = serde_json::from_value::<DidChangeTextDocumentParams>(params) {
                    self.change_file(params);
                }
            }
            DidSaveTextDocument::METHOD => {
                if let Ok(params) = serde_json::from_value::<DidSaveTextDocumentParams>(params) {
                    self.save_file(&params.text_document.uri);
                }
            }
            DidCloseTextDocument::METHOD => {
                if let Ok(params) = serde_json::from_value::<DidCloseTextDocumentParams>(params) {
                    self.close_file(&params.text_document.uri);
                }
            }
            DidChangeWatchedFiles::METHOD => {
                if let Ok(params) = serde_json::from_value::<DidChangeWatchedFilesParams>(params) {
                    let paths = (params.changes.iter())
                        .filter_map(|change| file_path(&change.uri))
                        .collect();
                    self.files_changed(paths);
                }
            }
            _ => {}
        }
    }

    /// Where the file at `path` is: a script, a module, or a document of its project, whose
    /// project the server opens, or a file that no project gives a role.
    fn locate(&mut self, path: &Path) -> Located {
        let Some(root) = find_root(path) else {
            return Located::Missing;
        };
        let Some(relative) = relative(&root, path) else {
            return Located::Ignored;
        };
        if !self.open_project(&root) {
            return Located::Ignored;
        }
        let state = &self.projects[&root];
        match state.files.manifest().role(&relative) {
            Some(ManifestRole::Document) => Located::Document {
                root,
                path: relative,
            },
            Some(role) => match script_role(role) {
                Some(role) => Located::Project {
                    root,
                    path: relative,
                    role,
                },
                None => Located::Ignored,
            },
            _ => Located::Ignored,
        }
    }

    /// Opens the project at `root`, unless it is open, and starts its load, and whether it is
    /// open. A project that does not open, such as one whose manifest has an error, shows its
    /// error, and its files are those of no project.
    fn open_project(&mut self, root: &Path) -> bool {
        if self.projects.contains_key(root) {
            return true;
        }
        let opened = self.runtime.block_on(async {
            let files = ProjectFiles::find(root).await?;
            let analysis = Analysis::new(&files).await?;
            Ok::<_, avenger_sql_project::ProjectError>((files, analysis))
        });
        let (files, mut analysis) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.show_error(format!("{}: {error}", root.display()));
                return false;
            }
        };
        // The open files of the project analyze with the client's texts.
        let mut texts = Vec::new();
        for (path, file) in &self.open {
            if find_root(path).as_deref() != Some(root) {
                continue;
            }
            let Some(path) = relative(root, path) else {
                continue;
            };
            match files.manifest().role(&path) {
                Some(ManifestRole::Document) => {
                    drop(analysis.set_document(&path, Some(file.text.clone())))
                }
                Some(role) => {
                    if let Some(role) = script_role(role) {
                        if analysis.project().document(&path).is_some() {
                            texts.push((path, file.text.clone()));
                        } else {
                            analysis.project_mut().add(path, role, file.text.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        analysis.project_mut().set_texts(texts);
        let watch = match self.client_watches {
            true => None,
            false => {
                let wake = self.wake.clone();
                Watch::new(root, move || {
                    let _ = wake.send(());
                })
                .ok()
            }
        };
        let id = self.next_project;
        self.next_project += 1;
        self.loader.send(Load::Project {
            project: id,
            files: Box::new(files.clone()),
            charts: chart_inputs(&analysis),
        });
        self.projects.insert(
            root.to_path_buf(),
            ProjectState {
                id,
                loaded: false,
                files,
                analysis,
                watch,
            },
        );
        true
    }

    fn open_file(&mut self, uri: &Url, text: String, version: i32) {
        let Some(path) = file_path(uri) else {
            return;
        };
        let name = path.to_string_lossy();
        if !name.ends_with(avenger_sql_project::SCRIPT_SUFFIX) && !is_document(&name) {
            return;
        }
        self.open.insert(
            path.clone(),
            OpenFile {
                text: text.clone(),
                version,
            },
        );
        self.analyze(&path, text);
    }

    /// Analyzes the file at `path` with `text`, and publishes the diagnostics of the files that
    /// the change reaches.
    fn analyze(&mut self, path: &Path, text: String) {
        let was_missing = self.missing.remove(path);
        match self.locate(path) {
            Located::Missing => {
                let report =
                    !is_document(&path.to_string_lossy()) || !Qmd::parse(text).cells.is_empty();
                let mut diagnostics = Vec::new();
                if report {
                    self.missing.insert(path.to_path_buf());
                    diagnostics.push(lsp_types::Diagnostic {
                        message: "No avenger.toml in this directory or its ancestors. Create an empty avenger.toml to start a project.".into(),
                        severity: Some(lsp_types::DiagnosticSeverity::ERROR),
                        source: Some("avenger".into()),
                        ..Default::default()
                    });
                }
                if report || was_missing {
                    if let Ok(uri) = Url::from_file_path(path) {
                        self.publish_diagnostics(
                            uri,
                            diagnostics,
                            self.open.get(path).map(|file| file.version),
                        );
                    }
                }
            }
            Located::Ignored => {
                if was_missing {
                    if let Ok(uri) = Url::from_file_path(path) {
                        self.publish_diagnostics(uri, Vec::new(), None);
                    }
                }
            }
            Located::Project { root, path, role } => {
                let state = self.projects.get_mut(&root).expect("an open project");
                let project = state.analysis.project_mut();
                let reached = match project.document(&path) {
                    Some(doc) if doc.text() == text => BTreeSet::from([path.clone()]),
                    Some(_) => project.set_texts([(path.clone(), text)]),
                    None => project.add(path.clone(), role, text),
                };
                self.read_chart(&root, &path);
                self.publish(&root, &reached);
            }
            Located::Document { root, path } => {
                let reached = self.set_document(&root, &path, Some(text));
                self.read_chart(&root, &path);
                self.publish(&root, &reached);
            }
        }
    }

    fn read_chart(&self, root: &Path, path: &str) {
        let state = &self.projects[root];
        if let Some(text) = state.analysis.chart_input(path) {
            self.loader.send(Load::Chart {
                project: state.id,
                path: path.to_owned(),
                text: text.to_owned(),
            });
        }
    }

    /// Sets the text of the document at `path` of the project at `root` to `text`, or removes
    /// the document without one, and returns the files that the change reaches, the document
    /// with them.
    fn set_document(&mut self, root: &Path, path: &str, text: Option<String>) -> BTreeSet<String> {
        let state = self.projects.get_mut(root).expect("an open project");
        state.analysis.set_document(path, text)
    }

    fn change_file(&mut self, params: DidChangeTextDocumentParams) {
        let Some(path) = file_path(&params.text_document.uri) else {
            return;
        };
        let Some(file) = self.open.get_mut(&path) else {
            return;
        };
        for change in params.content_changes {
            match change.range {
                Some(range) => {
                    let range = LineIndex::new(&file.text, self.encoding).text_range(range);
                    let range = usize::from(range.start())..usize::from(range.end());
                    file.text.replace_range(range, &change.text);
                }
                None => file.text = change.text,
            }
        }
        file.version = params.text_document.version;
        let text = file.text.clone();
        self.analyze(&path, text);
    }

    /// Refresh the saved file and its dependencies.
    fn save_file(&mut self, uri: &Url) {
        let Some(path) = file_path(uri) else {
            return;
        };
        let Some(text) = self.open.get(&path).map(|file| file.text.clone()) else {
            return;
        };
        // Clients without workspace events can still create a manifest between saves.
        if self.missing.contains(&path) {
            self.analyze(&path, text);
            return;
        }
        if let Located::Project { root, path, .. } | Located::Document { root, path } =
            self.locate(&path)
        {
            // A first save adds a registration that the original loader lacks.
            if !self.projects[&root].files.files().contains(&path) && root.join(&path).is_file() {
                self.reopen(&root);
                return;
            }
            self.read_chart(&root, &path);
            let state = &self.projects[&root];
            let role = state.analysis.project().role(&path).cloned();
            if matches!(role, Some(FileRole::Module { .. })) {
                let project = state.id;
                self.loader.send(Load::Script {
                    project,
                    path,
                    text,
                });
            }
        }
    }

    /// Takes the text on disk of a file that the client closes, and clears the diagnostics of a
    /// file that no project gives a role.
    fn close_file(&mut self, uri: &Url) {
        let Some(path) = file_path(uri) else {
            return;
        };
        if self.open.remove(&path).is_none() {
            return;
        }
        if self.missing.remove(&path) || find_root(&path).is_none() {
            self.publish_diagnostics(uri.clone(), Vec::new(), None);
            return;
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => self.analyze(&path, text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A discarded draft or a file deleted while open must stop
                // supplying definitions to other files.
                if let Some(root) = find_root(&path).filter(|root| self.projects.contains_key(root))
                {
                    self.reopen(&root);
                }
            }
            Err(_) => {}
        }
    }

    /// Follows the files at `paths` that changed on disk: a data file reloads the tables
    /// that read it again, a script or a module that the client has not open analyzes its text
    /// on disk, and a changed manifest opens its project again.
    fn files_changed(&mut self, paths: Vec<PathBuf>) {
        let manifests: Vec<_> = paths
            .iter()
            .filter(|path| path.ends_with(MANIFEST))
            .filter_map(|path| path.parent())
            .collect();
        let roots: Vec<PathBuf> = self.projects.keys().cloned().collect();
        for root in roots {
            let changed: Vec<&PathBuf> = (paths.iter()).filter(|p| p.starts_with(&root)).collect();
            if changed.is_empty() {
                continue;
            }
            let files = &self.projects[&root].files;
            if changed.iter().any(|path| {
                path.ends_with(MANIFEST)
                    || matches!(watched(&root, files, path), Some(Watched::Project(relative))
                        if relative.ends_with(".mjs") || relative.ends_with(".js") || relative.ends_with(".wasm") || files.manifest().role(&relative) == Some(ManifestRole::Stylesheet))
            }) {
                self.reopen(&root);
                continue;
            }
            let mut data = Vec::new();
            let mut listed = false;
            for path in changed {
                if self.open.contains_key(path.as_path()) {
                    continue;
                }
                let state = self.projects.get_mut(&root).expect("an open project");
                match watched(&root, &state.files, path) {
                    Some(Watched::Lock | Watched::Vendor(_)) => {}
                    Some(Watched::Data(relative)) => data.push(relative),
                    Some(Watched::Project(relative)) => {
                        let role = state.files.manifest().role(&relative);
                        // A document, new, changed, or removed, registers nothing, so the
                        // project need not open again.
                        if let Some(ManifestRole::Document) = role {
                            let text = std::fs::read_to_string(path).ok();
                            let reached = self.set_document(&root, &relative, text);
                            self.read_chart(&root, &relative);
                            self.publish(&root, &reached);
                            continue;
                        }
                        let script = matches!(
                            role,
                            Some(ManifestRole::ChartScript | ManifestRole::Module(_))
                        );
                        if !script {
                            continue;
                        }
                        let id = state.id;
                        let project = state.analysis.project_mut();
                        let known = project.document(&relative).is_some();
                        match (std::fs::read_to_string(path), known) {
                            (Ok(text), true) => {
                                let reached = project.set_texts([(relative.clone(), text.clone())]);
                                let role = project.role(&relative).cloned();
                                self.read_chart(&root, &relative);
                                self.publish(&root, &reached);
                                if matches!(role, Some(FileRole::Module { .. })) {
                                    self.loader.send(Load::Script {
                                        project: id,
                                        path: relative,
                                        text,
                                    });
                                }
                            }
                            // A new script or module, and a removed one, change the files of the
                            // project, which opens again.
                            _ => listed = true,
                        }
                    }
                    None => {}
                }
            }
            if listed {
                self.reopen(&root);
            } else if !data.is_empty() {
                let project = self.projects[&root].id;
                self.loader.send(Load::Files {
                    project,
                    paths: data,
                    charts: chart_inputs(&self.projects[&root].analysis),
                });
            }
        }
        // A manifest can transfer open buffers between an outer and an inner project.
        let moved: Vec<_> = self
            .open
            .iter()
            .filter(|(path, _)| manifests.iter().any(|dir| path.starts_with(dir)))
            .map(|(path, file)| (path.clone(), file.text.clone()))
            .collect();
        for (path, text) in moved {
            self.analyze(&path, text);
        }
    }

    /// Opens the project at `root` again, with its files as they are on disk now.
    fn reopen(&mut self, root: &Path) {
        let Some(old) = self.projects.remove(root) else {
            self.open_project(root);
            return;
        };
        self.loader.send(Load::Close { project: old.id });
        if root.join(MANIFEST).is_file() {
            self.open_project(root);
        }
        // The diagnostics of files that the project no longer holds. The others stay until the
        // first load of the project replaces them.
        let state = self.projects.get(root);
        for path in client_files(&old) {
            let held = state.is_some_and(|state| {
                state.analysis.qmd(&path).is_some()
                    || state.analysis.project().document(&path).is_some()
            });
            if held {
                continue;
            }
            if let Ok(uri) = Url::from_file_path(root.join(&path)) {
                self.publish_diagnostics(uri, Vec::new(), None);
            }
        }
    }

    /// The paths of the bursts of the watches that ended, which the server follows, and the
    /// time until the next burst would end.
    fn poll_watches(&mut self) -> Option<Duration> {
        let mut ended = Vec::new();
        let mut wait: Option<Duration> = None;
        for state in self.projects.values_mut() {
            let Some(watch) = &mut state.watch else {
                continue;
            };
            match watch.changed() {
                Burst::Ended(paths) => ended.extend(paths),
                Burst::Waiting(time) => wait = Some(wait.map_or(time, |wait| wait.min(time))),
                Burst::Quiet => {}
            }
        }
        if !ended.is_empty() {
            let paths = ended.iter().filter_map(|path| canonical(path)).collect();
            self.files_changed(paths);
        }
        wait
    }

    /// Applies a load of a project that is open, and publishes the diagnostics of the files that
    /// it reaches, or of all the project's files after its first load.
    fn apply(&mut self, loaded: Loaded) {
        let Some((root, state)) =
            (self.projects.iter_mut()).find(|(_, state)| state.id == loaded.project)
        else {
            return;
        };
        // A chart can change again while its file metadata is being read.
        // A project reload is already guarded by the project id above.
        if let Some((path, text)) = loaded.chart {
            if state.analysis.chart_input(&path) != Some(text.as_str()) {
                return;
            }
        }
        let root = root.clone();
        let first = !state.loaded;
        state.loaded = true;
        let mut reached = match loaded.state {
            Ok(load) => state.analysis.apply(&load),
            Err(error) => {
                self.show_error(format!("{}: {error}", root.display()));
                BTreeSet::new()
            }
        };
        if first {
            reached = client_files(&self.projects[&root]);
        }
        self.publish(&root, &reached);
    }

    fn show_error(&self, message: String) {
        self.send_notification::<lsp_types::notification::ShowMessage>(
            lsp_types::ShowMessageParams {
                typ: lsp_types::MessageType::ERROR,
                message,
            },
        );
    }

    /// Publishes the diagnostics of the files of the client that hold the files at `paths` of
    /// the analysis of the project at `root`: a document with those of its cells' script and of
    /// its cells' options. A file that the project no longer holds has none.
    fn publish(&self, root: &Path, paths: &BTreeSet<String>) {
        let Some(state) = self.projects.get(root).filter(|state| state.loaded) else {
            return;
        };
        for path in paths {
            let file = root.join(path);
            let Ok(uri) = Url::from_file_path(&file) else {
                continue;
            };
            let version = self.open.get(&file).map(|file| file.version);
            self.publish_diagnostics(uri, self.diagnostics(state, path), version);
        }
    }

    /// The diagnostics of the file of the client that holds the file at `path` of the analysis
    /// of `state`: a document with those of its cells' script and of its cells' options.
    fn diagnostics(&self, state: &ProjectState, path: &str) -> Vec<lsp_types::Diagnostic> {
        let project = state.analysis.project();
        let mut diagnostics = Vec::new();
        let mut reports = project.diagnostics(path);
        // The language service can resolve names without I/O. Check transitive
        // CSS imports against the same file source that renders this document.
        if let Some(doc) = project.document(path) {
            let root = doc.root();
            let imports = avenger_sql::analysis::stylesheet_imports(&root);
            let declared = state.files.declared_component_stylesheets(path, &root);
            let used_components = doc
                .analysis()
                .is_some_and(|a| !a.component_stylesheets.is_empty());
            let first = imports
                .first()
                .map(|(_, r)| *r)
                .or_else(|| declared.iter().find_map(|(_, c)| c.range))
                .or_else(|| {
                    used_components.then(|| {
                        doc.analysis()
                            .and_then(|a| a.component_stylesheets.iter().find_map(|c| c.range))
                            .unwrap_or_default()
                    })
                });
            if let Some(first) = first {
                let mut report = |range, message, direct: bool| {
                    if !reports
                        .iter()
                        .any(|d| d.range == range && (direct || d.message == message))
                    {
                        reports.push(Diagnostic {
                            range,
                            message,
                            help: None,
                            source: avenger_sql_language::Source::Project,
                            severity: avenger_sql_language::Severity::Error,
                            code: None,
                            fixes: vec![],
                        });
                    }
                };
                let mut checks = Vec::new();
                if !imports.is_empty() || used_components {
                    checks.push(
                        self.runtime
                            .block_on(state.files.load_document_styles(path, &state.analysis)),
                    );
                }
                if !declared.is_empty() {
                    checks.push(
                        self.runtime
                            .block_on(state.files.load_declared_styles(path, &state.analysis)),
                    );
                }
                for result in checks {
                    match result {
                        Err(error) => report(first, error.to_string(), true),
                        Ok(styles) => {
                            for d in styles
                                .stylesheet
                                .diagnostics
                                .iter()
                                .filter(|d| d.is_error())
                            {
                                if let Some(css) = styles.stylesheet.path(d.span.source) {
                                    if let Some(&range) = styles.origins.get(css) {
                                        report(range, format!("{css}: {}", d.message), false);
                                    }
                                }
                            }
                            for (range, message) in styles.import_errors {
                                report(range, message, true);
                            }
                        }
                    }
                }
            }
        }
        if let Some(document) = state.analysis.qmd(path) {
            let place = Place::new(&document.text, Some(document), self.encoding);
            diagnostics.extend(option_diagnostics(&place, document));
            diagnostics.extend(reports.iter().map(|d| lsp_diagnostic(&place, d)));
        } else if let Some(document) = project.document(path) {
            let place = Place::new(document.text(), None, self.encoding);
            diagnostics.extend(reports.iter().map(|d| lsp_diagnostic(&place, d)));
        }
        diagnostics
    }

    fn publish_diagnostics(
        &self,
        uri: Url,
        diagnostics: Vec<lsp_types::Diagnostic>,
        version: Option<i32>,
    ) {
        self.send_notification::<PublishDiagnostics>(PublishDiagnosticsParams {
            uri,
            diagnostics,
            version,
        });
    }
}

/// The paths of the files of the client that the project of `state` holds: its scripts and
/// modules, and its documents.
fn client_files(state: &ProjectState) -> BTreeSet<String> {
    (state.analysis.project().files().map(str::to_string)).collect()
}

/// The diagnostics of the errors of the options of `document` and of its cells, whose place in
/// the client's file is `place`.
fn option_diagnostics(place: &Place, document: &Qmd) -> Vec<lsp_types::Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut push = |diagnostic: Diagnostic, to_document: &dyn Fn(usize) -> usize| {
        let range = diagnostic.range;
        let at = |offset: avenger_sql_language::Offset| {
            place.document_position(to_document(usize::from(offset)))
        };
        diagnostics.push(lsp_types::Diagnostic {
            range: lsp_types::Range::new(at(range.start()), at(range.end())),
            severity: Some(convert::severity(diagnostic.severity)),
            source: Some(convert::source(diagnostic.source).to_string()),
            message: diagnostic.message,
            ..Default::default()
        });
    };
    for diagnostic in document.option_diagnostics() {
        push(diagnostic, &|offset| offset);
    }
    for cell in &document.cells {
        for diagnostic in cell.option_diagnostics() {
            push(diagnostic, &|offset| cell.to_document(offset));
        }
    }
    diagnostics
}

fn lsp_diagnostic(place: &Place, diagnostic: &Diagnostic) -> lsp_types::Diagnostic {
    let message = match &diagnostic.help {
        Some(help) => format!("{}\n\nhelp: {help}", diagnostic.message),
        None => diagnostic.message.clone(),
    };
    let code = match diagnostic.code {
        Some(Code::Events(code)) => Some(lsp_types::NumberOrString::String(code.to_string())),
        _ => None,
    };
    lsp_types::Diagnostic {
        range: place.range(diagnostic.range),
        severity: Some(convert::severity(diagnostic.severity)),
        code,
        source: Some(convert::source(diagnostic.source).to_string()),
        message,
        ..Default::default()
    }
}

/// The path on disk of the file of `uri`: canonical, or for a file that does not exist, the
/// canonical path of its directory with its name.
fn file_path(uri: &Url) -> Option<PathBuf> {
    canonical(&uri.to_file_path().ok()?)
}

fn canonical(path: &Path) -> Option<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Some(path),
        Err(_) => Some(
            std::fs::canonicalize(path.parent()?)
                .ok()?
                .join(path.file_name()?),
        ),
    }
}

/// The path `path` relative to `root`, with its names separated by `/`.
fn relative(root: &Path, path: &Path) -> Option<String> {
    let names: Option<Vec<&str>> = (path.strip_prefix(root).ok()?.components())
        .map(|component| component.as_os_str().to_str())
        .collect();
    Some(names?.join("/"))
}

#[cfg(test)]
mod tests {
    use avenger_sql::{catalog::MemoryCatalog, library::Library};
    use avenger_sql_language::{Document, Role};
    use lsp_types::NumberOrString;
    use std::sync::Arc;

    use super::{convert::Encoding, lsp_diagnostic, Place};

    #[test]
    fn lsp_diagnostic_forwards_event_code() {
        let text = "FROM avenger.events";
        let place = Place::new(text, None, Encoding::Utf16);
        let document = Document::new(
            text,
            Role::Script,
            Arc::new(MemoryCatalog::new()),
            Arc::new(Library::new()),
            Default::default(),
        );
        let diagnostics = document.diagnostics();
        assert_eq!(diagnostics.len(), 1);
        let lsp = lsp_diagnostic(&place, &diagnostics[0]);
        assert_eq!(
            lsp.code,
            Some(NumberOrString::String("raw-stream".to_string()))
        );
        assert_eq!(lsp.range.start.character, 5);
        assert_eq!(lsp.range.end.character, 19);
        assert!(lsp.message.contains("STREAM_NEW(avenger.events)"));
    }
}
