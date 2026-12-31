//! `avenger lsp` in process, over `lsp-server`'s connection in memory, on copies of
//! avenger-sql-project's fixture project: the capabilities, diagnostics that an edit publishes in
//! another file, the requests, positions in UTF-16, missing manifests, a saved data script, a data
//! file that changes on disk, under the server's watch and the client's, and the program over its
//! standard input and output, and the cells of Quarto documents. The ignored test `lsp_latency`
//! times edits in a generated project.

use std::path::Path;
use std::time::{Duration, Instant};

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::{
    notification::{
        DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument,
        DidSaveTextDocument, Exit, Initialized, Notification as _, PublishDiagnostics,
    },
    request::{
        CodeActionRequest, Completion, DocumentSymbolRequest, FoldingRangeRequest, Formatting,
        GotoDefinition, HoverRequest, Initialize, OnTypeFormatting, PrepareRenameRequest,
        References, RegisterCapability, Rename, Request as _, SelectionRangeRequest,
        SemanticTokensFullRequest, Shutdown, SignatureHelpRequest,
    },
    ClientCapabilities, GeneralClientCapabilities, InitializeParams, InitializeResult, Position,
    PositionEncodingKind, PublishDiagnosticsParams, Url,
};
use serde_json::{json, Value};

const SUMMARIES: &str = "modules/summaries.av.sql";
const ORIGINS: &str = "charts/origins.av.sql";

use crate::common;
use common::project;

/// A client of a server that runs in a thread.
struct Client {
    connection: Connection,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
    next: i32,
    /// The latest diagnostics of each file that the server published.
    diagnostics: std::collections::HashMap<Url, Vec<lsp_types::Diagnostic>>,
    /// The methods of the requests of the server, which the client answers with no result.
    requests: Vec<String>,
    result: InitializeResult,
}

impl Client {
    /// A server, initialized with `capabilities`.
    fn start(capabilities: ClientCapabilities) -> Client {
        let (server, connection) = Connection::memory();
        let thread = std::thread::spawn(move || avenger_cli::lsp::serve(server));
        let mut client = Client {
            connection,
            thread: Some(thread),
            next: 0,
            diagnostics: Default::default(),
            requests: Vec::new(),
            result: InitializeResult::default(),
        };
        let params = InitializeParams {
            capabilities,
            ..Default::default()
        };
        let result = client.request::<Initialize>(serde_json::to_value(params).unwrap());
        client.result = serde_json::from_value(result).unwrap();
        client.notify::<Initialized>(json!({}));
        client
    }

    fn notify<N: lsp_types::notification::Notification>(&self, params: Value) {
        let notification = Notification::new(N::METHOD.to_string(), params);
        let _ = (self.connection.sender).send(Message::Notification(notification));
    }

    /// The result of the request, after the messages before it, which the client takes.
    fn request<R: lsp_types::request::Request>(&mut self, params: Value) -> Value {
        self.next += 1;
        let id = RequestId::from(self.next);
        let request = Request::new(id.clone(), R::METHOD.to_string(), params);
        self.connection
            .sender
            .send(Message::Request(request))
            .unwrap();
        loop {
            match self.receive(Duration::from_secs(30)) {
                Some(Message::Response(response)) if response.id == id => {
                    return match response.error {
                        Some(error) => json!({"error": error.message}),
                        None => response.result.unwrap_or(Value::Null),
                    }
                }
                Some(_) => {}
                None => panic!("no response to {}", R::METHOD),
            }
        }
    }

    /// The next message, which updates the diagnostics, or none within `timeout`. The client
    /// answers a request of the server.
    fn receive(&mut self, timeout: Duration) -> Option<Message> {
        let message = self.connection.receiver.recv_timeout(timeout).ok()?;
        match &message {
            Message::Notification(notification)
                if notification.method == PublishDiagnostics::METHOD =>
            {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(notification.params.clone()).unwrap();
                self.diagnostics.insert(params.uri, params.diagnostics);
            }
            Message::Request(request) => {
                self.requests.push(request.method.clone());
                let response = Response::new_ok(request.id.clone(), Value::Null);
                let _ = self.connection.sender.send(Message::Response(response));
            }
            _ => {}
        }
        Some(message)
    }

    /// Takes messages until `done` holds of the diagnostics, or fails after a while.
    fn until(&mut self, what: &str, done: impl Fn(&Client) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < Duration::from_secs(30), "no {what}");
            self.receive(Duration::from_millis(100));
        }
    }

    fn messages(&self, uri: &Url) -> Vec<String> {
        (self.diagnostics.get(uri).into_iter().flatten())
            .map(|diagnostic| diagnostic.message.clone())
            .collect()
    }

    fn open(&self, uri: &Url, text: &str) {
        self.notify::<DidOpenTextDocument>(json!({
            "textDocument": {"uri": uri, "languageId": "avenger-sql", "version": 1, "text": text}
        }));
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // After a failure, the server may not answer, and the test fails as it is.
        if std::thread::panicking() {
            return;
        }
        self.request::<Shutdown>(Value::Null);
        self.notify::<Exit>(Value::Null);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap().unwrap();
        }
    }
}

fn uri(root: &Path, path: &str) -> Url {
    Url::from_file_path(root.join(path)).unwrap()
}

fn position(line: u32, character: u32) -> Value {
    serde_json::to_value(Position::new(line, character)).unwrap()
}

#[test]
fn the_server_takes_utf_8_positions_when_the_client_offers_them() {
    let client = Client::start(ClientCapabilities::default());
    let capabilities = &client.result.capabilities;
    assert_eq!(
        capabilities.position_encoding,
        Some(PositionEncodingKind::UTF16)
    );
    assert!(capabilities.semantic_tokens_provider.is_some());
    assert!(capabilities.rename_provider.is_some());
    let on_type = capabilities
        .document_on_type_formatting_provider
        .as_ref()
        .unwrap();
    assert_eq!(on_type.first_trigger_character, "\n");
    assert_eq!(
        on_type.more_trigger_character.as_deref(),
        Some(&[")", "]", ">", " ", ";"].map(String::from)[..])
    );
    drop(client);
    let utf8 = ClientCapabilities {
        general: Some(GeneralClientCapabilities {
            position_encodings: Some(vec![
                PositionEncodingKind::UTF8,
                PositionEncodingKind::UTF16,
            ]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let client = Client::start(utf8);
    let encoding = client.result.capabilities.position_encoding.clone();
    assert_eq!(encoding, Some(PositionEncodingKind::UTF8));
}

#[test]
fn an_edit_publishes_the_diagnostics_of_the_files_that_it_reaches() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let (summaries, origins) = (uri(&root, SUMMARIES), uri(&root, ORIGINS));
    let text = std::fs::read_to_string(root.join(SUMMARIES)).unwrap();
    client.open(&summaries, &text);
    // The project opens, and after its first load, publishes every file's diagnostics, which
    // are none: no error of a table that the load has not read yet.
    client.until("the chart's diagnostics", |c| {
        c.diagnostics.contains_key(&origins)
    });
    assert_eq!(client.messages(&origins), Vec::<String>::new());

    // An edit that renames the column that the chart reads publishes the chart's error.
    let line = text
        .lines()
        .position(|line| line.contains("AS cars"))
        .unwrap() as u32;
    let character = text
        .lines()
        .nth(line as usize)
        .unwrap()
        .find("cars")
        .unwrap() as u32;
    client.notify::<DidChangeTextDocument>(json!({
        "textDocument": {"uri": summaries, "version": 2},
        "contentChanges": [{
            "range": {"start": position(line, character), "end": position(line, character + 4)},
            "text": "n"
        }]
    }));
    client.until("the chart's error", |c| {
        c.messages(&origins)
            .iter()
            .any(|m| m.contains("Unrecognized name: cars"))
    });
}

#[test]
fn the_requests_answer_across_the_files_of_a_project() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let origins = uri(&root, ORIGINS);
    let text = std::fs::read_to_string(root.join(ORIGINS)).unwrap();
    client.open(&origins, &text);
    client.until("the load", |c| {
        c.diagnostics.contains_key(&origins) && c.messages(&origins).is_empty()
    });
    let line = text
        .lines()
        .position(|line| line.starts_with("FROM heavy_by_origin"))
        .unwrap() as u32;
    let at = json!({"textDocument": {"uri": origins}, "position": position(line, 7)});

    // The definition of the table is the statement of the data script that defines it.
    let definition = client.request::<GotoDefinition>(at.clone());
    assert_eq!(
        definition["uri"],
        json!(uri(&root, SUMMARIES)),
        "{definition}"
    );
    let hover = client.request::<HoverRequest>(at.clone());
    let shown = hover["contents"]["value"].as_str().unwrap_or_default();
    assert!(shown.contains("heavy_by_origin"), "{hover}");
    let mut references = at.clone();
    references["context"] = json!({"includeDeclaration": true});
    let references = client.request::<References>(references);
    let files: Vec<&str> = (references.as_array().unwrap().iter())
        .filter_map(|location| location["uri"].as_str())
        .collect();
    assert!(files.len() >= 2, "{references}");

    // A rename edits the data script and the chart.
    let mut rename = at.clone();
    rename["newName"] = json!("heavy_origins");
    let edit = client.request::<Rename>(rename);
    let changes = edit["changes"].as_object().unwrap();
    assert!(
        changes.contains_key(uri(&root, SUMMARIES).as_str()),
        "{edit}"
    );
    assert!(changes.contains_key(origins.as_str()), "{edit}");

    // Completion after `FROM ` offers the project's tables.
    let mut completion = at.clone();
    completion["position"] = position(line, 5);
    let completions = client.request::<Completion>(completion);
    let labels: Vec<&str> = (completions["items"].as_array().unwrap().iter())
        .filter_map(|item| item["label"].as_str())
        .collect();
    assert!(
        labels.contains(&"heavy_by_origin") && !labels.contains(&"wet_days"),
        "{labels:?}"
    );

    let document = json!({"textDocument": {"uri": origins}});
    let symbols = client.request::<DocumentSymbolRequest>(document.clone());
    assert!(!symbols.as_array().unwrap().is_empty(), "{symbols}");
    let tokens = client.request::<SemanticTokensFullRequest>(document.clone());
    assert!(
        tokens["data"].as_array().unwrap().len() >= 5 * 5,
        "{tokens}"
    );
    let mut formatting = document;
    formatting["options"] = json!({"tabSize": 2, "insertSpaces": true});
    assert!(client.request::<Formatting>(formatting).is_array());

    let prepared = client.request::<PrepareRenameRequest>(at.clone());
    assert_eq!(prepared["start"], position(line, 5), "{prepared}");
    let mut selection = json!({"textDocument": {"uri": origins}});
    selection["positions"] = json!([position(line, 7)]);
    let ranges = client.request::<SelectionRangeRequest>(selection);
    assert!(ranges[0]["parent"].is_object(), "{ranges}");
    let summaries = json!({"textDocument": {"uri": uri(&root, SUMMARIES)}});
    let folds = client.request::<FoldingRangeRequest>(summaries);
    assert!(folds.as_array().unwrap().len() >= 3, "{folds}");

    // Signature help in the arguments of a mark.
    let (line, call) = (text.lines().enumerate())
        .find_map(|(n, line)| Some((n as u32, line.find("mark_bar(")? as u32)))
        .unwrap();
    let mut signature = json!({"textDocument": {"uri": origins}});
    signature["position"] = position(line, call + "mark_bar(".len() as u32);
    let help = client.request::<SignatureHelpRequest>(signature);
    let label = help["signatures"][0]["label"].as_str().unwrap_or_default();
    assert!(label.starts_with("mark_bar("), "{help}");
}

/// Positions in UTF-16, after a character of two units, and two edits of one change, the second
/// at a position in the text after the first.
#[test]
fn edits_take_positions_in_utf_16_code_units() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("emoji.av.sql");
    let text = "/* \u{1F600} */ FROM sales\n";
    std::fs::write(&path, text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let emoji = Url::from_file_path(&path).unwrap();
    client.open(&emoji, text);
    client.until("diagnostics", |c| c.diagnostics.contains_key(&emoji));
    // `sales` is at unit 14: `/* ` is 3 units, the emoji 2, and ` */ FROM ` 9.
    let range =
        |start: u32, end: u32| json!({"start": position(0, start), "end": position(0, end)});
    client.notify::<DidChangeTextDocument>(json!({
        "textDocument": {"uri": emoji, "version": 2},
        "contentChanges": [
            {"range": range(14, 19), "text": "cars"},
            {"range": range(14, 18), "text": "nada"}
        ]
    }));
    client.until("the error", |c| {
        c.messages(&emoji)
            .iter()
            .any(|m| m.contains("Table not found: nada"))
    });
    let diagnostic = &client.diagnostics[&emoji][0];
    assert_eq!(
        diagnostic.range.start,
        Position::new(0, 14),
        "{diagnostic:?}"
    );
    assert_eq!(diagnostic.range.end, Position::new(0, 18), "{diagnostic:?}");
}

#[test]
fn a_project_with_data_root_dot_reads_its_own_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::write(root.join("avenger.toml"), "[data]\nroot='.'").unwrap();
    std::fs::write(root.join("sales.csv"), "region,total\neast,3\nwest,5\n").unwrap();
    let text = |uri: &str, column: &str| {
        format!(
            "CREATE EXTERNAL TABLE sales OPTIONS (format = 'csv', uris = ['{uri}']);\n\
             FROM sales |> SELECT region, {column}\n"
        )
    };
    let capabilities: ClientCapabilities = serde_json::from_value(json!({
        "workspace": {"didChangeWatchedFiles": {"dynamicRegistration": true}}
    }))
    .unwrap();
    let mut client = Client::start(capabilities);
    // The script is not on disk: the server analyzes the client's text of it, with the columns
    // of the file that its URI names in its directory.
    let sales = Url::from_file_path(root.join("sales.av.sql")).unwrap();
    client.open(&sales, &text("sales.csv", "nope"));
    client.until("the load of the script's files", |c| {
        c.diagnostics.contains_key(&sales)
    });
    assert_eq!(client.messages(&sales), ["Unrecognized name: nope"]);
    let completions = client.request::<Completion>(json!({
        "textDocument": {"uri": sales},
        "position": position(1, 29)
    }));
    let labels: Vec<&str> = (completions["items"].as_array().unwrap().iter())
        .map(|item| item["label"].as_str().unwrap())
        .collect();
    assert!(labels.contains(&"total"), "{labels:?}");
    client.notify::<DidChangeTextDocument>(json!({
        "textDocument": {"uri": sales, "version": 2},
        "contentChanges": [{"text": text("sales.csv", "total")}]
    }));
    client.until("the edit", |c| c.messages(&sales).is_empty());

    // A changed file of the directory reads again.
    let file = root.join("sales.csv");
    std::fs::write(&file, "region,amount\neast,3\n").unwrap();
    client.notify::<DidChangeWatchedFiles>(json!({
        "changes": [{"uri": Url::from_file_path(&file).unwrap(), "type": 2}]
    }));
    client.until("the file's new columns", |c| {
        c.messages(&sales) == ["Unrecognized name: total"]
    });
    // A save reads the files of the saved text.
    std::fs::write(root.join("amounts.csv"), "region,total\neast,3\n").unwrap();
    let saved = text("amounts.csv", "total");
    client.notify::<DidChangeTextDocument>(json!({
        "textDocument": {"uri": sales, "version": 3},
        "contentChanges": [{"text": saved}]
    }));
    std::fs::write(root.join("sales.av.sql"), &saved).unwrap();
    client.notify::<DidSaveTextDocument>(json!({"textDocument": {"uri": sales}}));
    client.until("the saved script's files", |c| {
        c.messages(&sales).is_empty()
    });
    client.notify::<DidChangeTextDocument>(json!({
        "textDocument": {"uri": sales, "version": 4},
        "contentChanges": [{"text": text("amounts.csv", "nope")}]
    }));
    client.until("a column that the saved script's file lacks", |c| {
        c.messages(&sales) == ["Unrecognized name: nope"]
    });

    // The cells of a project document read the files of its directory too.
    let report = Url::from_file_path(root.join("report.av.qmd")).unwrap();
    let cells = format!(
        "# Sales\n\n```{{avenger-sql}}\n{}```\n",
        text("amounts.csv", "nope")
    );
    client.open(&report, &cells);
    client.until("the load of the document's files", |c| {
        c.diagnostics.contains_key(&report)
    });
    assert_eq!(client.messages(&report), ["Unrecognized name: nope"]);
    let diagnostic = &client.diagnostics[&report][0];
    assert_eq!(diagnostic.range.start, Position::new(4, 29));
}

#[test]
fn a_missing_manifest_has_a_create_file_fix_and_reactivates_on_save() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("chart.av.sql");
    std::fs::write(&path, "FROM stored\n").unwrap();
    let chart = Url::from_file_path(&path).unwrap();
    let manifest = root.join("avenger.toml");
    let mut client = Client::start(ClientCapabilities::default());
    client.open(&chart, "FROM unsaved\n");
    client.until("missing project", |c| c.diagnostics.contains_key(&chart));
    assert_eq!(client.messages(&chart).len(), 1);
    assert!(client.messages(&chart)[0].contains("avenger.toml"));
    let actions = client.request::<CodeActionRequest>(json!({
        "textDocument":{"uri": chart},
        "range":{"start":position(0,0),"end":position(0,0)},
        "context":{"diagnostics":[]}
    }));
    let create = &actions[0]["edit"]["documentChanges"][0];
    assert_eq!(create["kind"], "create");
    assert_eq!(
        create["uri"],
        Url::from_file_path(&manifest).unwrap().as_str()
    );
    let hover = client
        .request::<HoverRequest>(json!({"textDocument":{"uri":chart},"position":position(0,6)}));
    assert!(hover.is_null());
    std::fs::write(&manifest, "").unwrap();
    client.notify::<DidSaveTextDocument>(json!({"textDocument":{"uri":chart}}));
    client.until("project activation using unsaved text", |c| {
        c.messages(&chart)
            .iter()
            .any(|m| m.contains("Table not found: unsaved"))
    });
    std::fs::remove_file(manifest).unwrap();
    client.until("project removed", |c| {
        c.messages(&chart)
            .iter()
            .any(|m| m.contains("avenger.toml"))
    });
}

#[test]
fn a_child_manifest_moves_an_open_buffer_out_of_its_parent_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::create_dir(root.join("data")).unwrap();
    std::fs::write(root.join("avenger.toml"), "").unwrap();
    std::fs::write(
        root.join("data/view.av.sql"),
        "CREATE VIEW items AS FROM UNNEST([1]) AS x |> SELECT x;",
    )
    .unwrap();
    let path = child.join("chart.av.sql");
    std::fs::write(&path, "FROM stored").unwrap();
    let chart = Url::from_file_path(&path).unwrap();
    let manifest = child.join("avenger.toml");
    let mut client = Client::start(ClientCapabilities::default());
    client.open(&chart, "FROM items |> SELECT unsaved\n");
    let parent = |c: &Client| c.messages(&chart).iter().any(|m| m.contains("unsaved"));
    client.until("parent schema", parent);
    std::fs::write(&manifest, "").unwrap();
    client.until("child without the parent's view", |c| {
        c.messages(&chart)
            .iter()
            .any(|m| m.contains("Table not found: items"))
    });
    std::fs::remove_file(manifest).unwrap();
    client.until("parent schema again", parent);
}

#[test]
fn a_draft_module_survives_a_relist_and_leaves_on_close() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("modules")).unwrap();
    std::fs::create_dir(root.join("child")).unwrap();
    std::fs::write(root.join("avenger.toml"), "").unwrap();
    let chart = uri(&root, "chart.av.sql");
    let module = uri(&root, "modules/draft.av.sql");
    let capabilities = serde_json::from_value(json!({
        "workspace": {"didChangeWatchedFiles": {"dynamicRegistration": true}}
    }))
    .unwrap();
    let mut client = Client::start(capabilities);
    client.open(&module, "MODULE draft;\nCREATE PUBLIC CONSTANT ten = 10;");
    client.open(&chart, "IMPORT MODULE draft;\nFROM UNNEST([draft.ten])");
    client.until("the draft supplies its constant", |c| {
        c.diagnostics.contains_key(&chart) && c.messages(&chart).is_empty()
    });
    let child = root.join("child/avenger.toml");
    std::fs::write(&child, "").unwrap();
    client.diagnostics.remove(&chart);
    client.notify::<DidChangeWatchedFiles>(
        json!({"changes":[{"uri":Url::from_file_path(child).unwrap(),"type":1}]}),
    );
    client.until("the relisted project", |c| {
        c.diagnostics.contains_key(&chart)
    });
    assert!(
        client.messages(&chart).is_empty(),
        "{:?}",
        client.messages(&chart)
    );
    client.notify::<DidCloseTextDocument>(json!({"textDocument":{"uri": module}}));
    client.until("the discarded module leaves the project", |c| {
        !c.messages(&chart).is_empty()
    });
}

#[test]
fn only_avenger_documents_with_cells_need_a_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let ordinary = Url::from_file_path(root.join("other.qmd")).unwrap();
    let prose = Url::from_file_path(root.join("prose.av.qmd")).unwrap();
    let chart = Url::from_file_path(root.join("chart.av.qmd")).unwrap();
    let cell = "```{avenger-sql}\nFROM sales\n```";
    client.open(&ordinary, cell);
    client.open(&prose, "# Prose");
    client.open(&chart, cell);
    client.until("document needs a project", |c| {
        c.diagnostics.contains_key(&chart)
    });
    assert!(client.messages(&ordinary).is_empty() && client.messages(&prose).is_empty());
    assert!(client.messages(&chart)[0].contains("avenger.toml"));
}

#[test]
fn a_module_that_names_another_path_has_a_fix() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let module = uri(&root, "modules/weather.av.sql");
    client.open(
        &module,
        "MODULE climate;\nCREATE PUBLIC FUNCTION warm(t FLOAT64) AS (t > 20);\n",
    );
    client.until("the module's error", |c| {
        (c.messages(&module).iter()).any(|m| m.contains("its MODULE statement names climate"))
    });
    let actions = client.request::<CodeActionRequest>(json!({
        "textDocument": {"uri": module},
        "range": {"start": position(0, 8), "end": position(0, 8)},
        "context": {"diagnostics": []}
    }));
    assert_eq!(actions[0]["title"], "Name the module weather", "{actions}");
    let edit = &actions[0]["edit"]["changes"][module.as_str()][0];
    assert_eq!(edit["newText"], "weather", "{actions}");
    assert_eq!(
        edit["range"],
        json!({"start": position(0, 7), "end": position(0, 14)}),
        "{actions}"
    );
}

#[test]
fn a_changed_data_file_loads_its_scripts_again() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let origins = uri(&root, ORIGINS);
    let text = std::fs::read_to_string(root.join(ORIGINS)).unwrap();
    client.open(&origins, &text);
    // After the first load, the regions have their column `region`.
    client.until("the load", |c| {
        c.diagnostics.contains_key(&origins) && c.messages(&origins).is_empty()
    });

    // Without the column, the chart that reads it has an error after the load.
    std::fs::write(root.join("data/regions.csv"), "Origin,area\nUSA,Americas\n").unwrap();
    client.until("the chart's error after the load", |c| {
        c.messages(&origins)
            .iter()
            .any(|m| m.contains("Unrecognized name: region"))
    });
}

#[test]
fn a_saved_data_script_loads_again() {
    let (_directory, root) = project();
    std::fs::write(root.join("data/areas.csv"), "Origin,area\nUSA,Americas\n").unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let (regions, origins) = (
        uri(&root, "modules/vega_datasets.av.sql"),
        uri(&root, ORIGINS),
    );
    let text = std::fs::read_to_string(root.join("modules/vega_datasets.av.sql")).unwrap();
    client.open(&regions, &text);
    client.until("the load", |c| c.diagnostics.contains_key(&origins));
    assert_eq!(client.messages(&origins), Vec::<String>::new());

    // The edit reads other files, which the project has not read until the save.
    let edited = text.replace("regions.csv", "areas.csv");
    client.notify::<DidChangeTextDocument>(json!({
        "textDocument": {"uri": regions, "version": 2},
        "contentChanges": [{"text": edited}]
    }));
    client.until("the unread table", |c| {
        c.messages(&origins).iter().any(|m| m.contains("no schema"))
    });
    std::fs::write(root.join("modules/vega_datasets.av.sql"), &edited).unwrap();
    client.notify::<DidSaveTextDocument>(json!({"textDocument": {"uri": regions}}));
    client.until("the chart's error after the load", |c| {
        c.messages(&origins)
            .iter()
            .any(|m| m.contains("Unrecognized name: region"))
    });
}

#[test]
fn the_client_watches_the_files_when_it_offers_to() {
    let (_directory, root) = project();
    let capabilities: ClientCapabilities = serde_json::from_value(json!({
        "workspace": {"didChangeWatchedFiles": {"dynamicRegistration": true}}
    }))
    .unwrap();
    let mut client = Client::start(capabilities);
    let origins = uri(&root, ORIGINS);
    let text = std::fs::read_to_string(root.join(ORIGINS)).unwrap();
    client.open(&origins, &text);
    client.until("the load", |c| c.diagnostics.contains_key(&origins));
    assert_eq!(client.requests, [RegisterCapability::METHOD]);

    let file = root.join("data/regions.csv");
    std::fs::write(&file, "Origin,area\nUSA,Americas\n").unwrap();
    client.notify::<DidChangeWatchedFiles>(json!({
        "changes": [{"uri": Url::from_file_path(&file).unwrap(), "type": 2}]
    }));
    client.until("the chart's error after the load", |c| {
        c.messages(&origins)
            .iter()
            .any(|m| m.contains("Unrecognized name: region"))
    });
}

/// The program `avenger lsp`, over its standard input and standard output.
#[test]
fn the_program_serves_standard_input_and_output() {
    use std::io::{BufReader, Write as _};
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_avenger"))
        .arg("lsp")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let params = serde_json::to_value(InitializeParams::default()).unwrap();
    let messages = [
        Message::Request(Request::new(1.into(), Initialize::METHOD.into(), params)),
        Message::Notification(Notification::new(Initialized::METHOD.into(), json!({}))),
        Message::Request(Request::new(2.into(), Shutdown::METHOD.into(), Value::Null)),
        Message::Notification(Notification::new(Exit::METHOD.into(), Value::Null)),
    ];
    for message in messages {
        message.write(&mut stdin).unwrap();
    }
    stdin.flush().unwrap();
    drop(stdin);
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ids = Vec::new();
    while let Some(message) = Message::read(&mut stdout).unwrap() {
        match message {
            Message::Response(response) => {
                assert!(response.error.is_none(), "{response:?}");
                ids.push(response.id);
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(ids, [RequestId::from(1), RequestId::from(2)]);
    assert!(child.wait().unwrap().success());
}

/// A document of the fixture project: a cell, prose, and a cell in an indented fence with an
/// error.
const REPORT: &str = "# Report\n\n```{avenger-sql}\nIMPORT MODULE summaries.*; FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n\n1. Weather\n\n    ```{avenger-sql}\n    FROM wet_days |>   SELECT nope\n    ```\n";

#[test]
fn a_missing_import_follows_the_options_of_the_indented_cell() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let report = uri(&root, "imports.av.qmd");
    let text = "```{avenger-sql}\nFROM one_row\n```\n\n1. Sales\n\n    ```{avenger-sql}\n    #| label: sales\n    #| echo: false\n    FROM heavy_by_origin\n    ```\n";
    std::fs::write(root.join("imports.av.qmd"), text).unwrap();
    client.open(&report, text);
    client.until("missing import", |c| {
        c.messages(&report)
            .iter()
            .any(|m| m.contains("Table not found: heavy_by_origin"))
    });
    let actions = client.request::<CodeActionRequest>(json!({
        "textDocument": {"uri": report},
        "range": {"start": position(9, 10), "end": position(9, 10)},
        "context": {"diagnostics": []}
    }));
    let edit = &actions[0]["edit"]["changes"][report.as_str()][0];
    assert_eq!(
        edit["range"],
        json!({"start":position(9,4),"end":position(9,4)}),
        "{actions}"
    );
    let mut fixed = text.to_owned();
    fixed.insert_str(
        text.find("FROM heavy").unwrap(),
        edit["newText"].as_str().unwrap(),
    );
    assert!(
        fixed.contains("    IMPORT MODULE summaries.heavy_by_origin;\n    FROM heavy_by_origin"),
        "{fixed}"
    );
    let document = avenger_sql_project::qmd::Qmd::parse(fixed);
    assert_eq!(document.cells[1].options.label.as_deref(), Some("sales"));
    assert!(document.cells[1].option_errors.is_empty());
}

#[test]
fn the_cells_of_a_document_answer_at_their_places_in_it() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("reports/overview.av.qmd"), REPORT).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let report = uri(&root, "reports/overview.av.qmd");
    client.open(&report, REPORT);
    client.until("the document's diagnostics", |c| {
        c.diagnostics.contains_key(&report)
    });
    let diagnostics = &client.diagnostics[&report];
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("Unrecognized name: nope"));
    assert_eq!(diagnostics[0].range.start, Position::new(10, 30));

    // Requests inside a cell answer, and in the prose, nothing.
    let at = |line, character| json!({"textDocument": {"uri": report}, "position": position(line, character)});
    let definition = client.request::<GotoDefinition>(at(3, 34));
    assert_eq!(
        definition["uri"],
        json!(uri(&root, SUMMARIES)),
        "{definition}"
    );
    let hover = client.request::<HoverRequest>(at(3, 34));
    assert_eq!(hover["range"]["start"], position(3, 32), "{hover}");
    assert_eq!(client.request::<HoverRequest>(at(0, 3)), Value::Null);
    assert_eq!(client.request::<HoverRequest>(at(5, 1)), Value::Null);
    let hover = client.request::<HoverRequest>(at(10, 10));
    assert_eq!(hover["range"]["start"], position(10, 9), "{hover}");

    // The tokens are in the cells' lines.
    let document = json!({"textDocument": {"uri": report}});
    let tokens = client.request::<SemanticTokensFullRequest>(document.clone());
    assert_eq!(tokens["data"][0], 3, "{tokens}");
    // Formatting replaces the lines of the indented cell, with its indent.
    let mut formatting = document;
    formatting["options"] = json!({"tabSize": 2, "insertSpaces": true});
    let edits = client.request::<Formatting>(formatting);
    assert_eq!(edits.as_array().unwrap().len(), 2, "{edits:?}");
    assert!(edits[0]["newText"]
        .as_str()
        .unwrap()
        .starts_with("IMPORT MODULE summaries.*;\nFROM "));
    let edits = &edits.as_array().unwrap()[1..];
    assert_eq!(edits[0]["range"]["start"], position(10, 0), "{edits:?}");
    assert_eq!(edits[0]["range"]["end"], position(11, 0), "{edits:?}");
    assert_eq!(
        edits[0]["newText"],
        "    FROM wet_days\n    |> SELECT nope\n"
    );
}

#[test]
fn an_option_of_a_cell_with_the_wrong_type_is_a_diagnostic_at_its_value() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let text = "# Report\n\n```{avenger-sql}\n#| fig-format: pdf\nIMPORT MODULE summaries.*; FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n";
    std::fs::write(root.join("reports/overview.av.qmd"), text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let report = uri(&root, "reports/overview.av.qmd");
    client.open(&report, text);
    client.until("the document's diagnostics", |c| {
        c.diagnostics.contains_key(&report)
    });
    let diagnostics = &client.diagnostics[&report];
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].source.as_deref(),
        Some("avenger cell options")
    );
    assert_eq!(diagnostics[0].range.start, Position::new(3, 15));
    assert_eq!(diagnostics[0].range.end, Position::new(3, 18));
}

#[test]
fn a_cell_reaches_the_definitions_of_earlier_cells() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    // Lines 2 and 6 hold the temporary table and its read, in two indented cells.
    let text = "1. One\n\n   ```{avenger-sql}\n   CREATE TABLE t AS (FROM UNNEST([1]) AS a)\n   ```\n\n   ```{avenger-sql}\n   DECLARE n INT64 DEFAULT 1;\n   FROM t |> LIMIT n\n   ```\n";
    std::fs::write(root.join("reports/overview.av.qmd"), text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let report = uri(&root, "reports/overview.av.qmd");
    client.open(&report, text);
    client.until("the document's diagnostics", |c| {
        c.diagnostics.contains_key(&report)
    });
    // No error: the read of `t` finds the first cell's table, and the `DECLARE` starts its cell.
    assert_eq!(client.messages(&report), Vec::<String>::new());
    let at = json!({"textDocument": {"uri": report}, "position": position(8, 8)});
    let definition = client.request::<GotoDefinition>(at.clone());
    assert_eq!(definition["uri"], json!(report), "{definition}");
    assert_eq!(
        definition["range"]["start"],
        position(3, 16),
        "{definition}"
    );
    // A rename edits both cells, at their places in the document.
    let mut rename = at;
    rename["newName"] = json!("numbers");
    let edit = client.request::<Rename>(rename);
    let mut starts: Vec<Value> = (edit["changes"][report.as_str()].as_array().unwrap().iter())
        .map(|edit| edit["range"]["start"].clone())
        .collect();
    starts.sort_by_key(|start| start["line"].as_u64());
    assert_eq!(starts, [position(3, 16), position(8, 8)], "{edit}");
}

#[test]
fn a_rename_reaches_the_cells_of_a_closed_document() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let text = "```{avenger-sql}\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> SELECT cars\n```\n\n  ```{avenger-sql}\n  FROM heavy_by_origin |> SELECT Origin\n  ```\n";
    std::fs::write(root.join("reports/overview.av.qmd"), text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let (summaries, report) = (uri(&root, SUMMARIES), uri(&root, "reports/overview.av.qmd"));
    let source = std::fs::read_to_string(root.join(SUMMARIES)).unwrap();
    client.open(&summaries, &source);
    client.until("the document's diagnostics", |c| {
        c.diagnostics.contains_key(&report)
    });
    assert_eq!(client.messages(&report), Vec::<String>::new());

    let line = source
        .lines()
        .position(|line| line.contains("TABLE heavy_by_origin"))
        .unwrap();
    let character = source
        .lines()
        .nth(line)
        .unwrap()
        .find("heavy_by_origin")
        .unwrap();
    let edit = client.request::<Rename>(json!({
        "textDocument": {"uri": summaries},
        "position": position(line as u32, character as u32),
        "newName": "heavy_origins"
    }));
    let edits = edit["changes"][report.as_str()].as_array().unwrap();
    let starts: Vec<&Value> = edits.iter().map(|edit| &edit["range"]["start"]).collect();
    assert_eq!(starts, [&position(1, 32), &position(5, 7)], "{edit}");
    assert!(
        edit["changes"][uri(&root, ORIGINS).as_str()].is_array(),
        "{edit}"
    );

    // A change of the document on disk publishes its diagnostics.
    let broken = text.replace("SELECT cars", "SELECT carz");
    std::fs::write(root.join("reports/overview.av.qmd"), broken).unwrap();
    client.until("the document's error", |c| {
        c.messages(&report)
            .iter()
            .any(|m| m.contains("Unrecognized name: carz"))
    });
}

#[test]
fn an_edit_in_an_indented_cell_takes_utf_16_positions() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("alone.av.qmd");
    let text =
        "Prose \u{1F600}.\n\n    ```{avenger-sql}\n    /* \u{1F600} */ FROM sales\n    ```\n";
    std::fs::write(&path, text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let alone = Url::from_file_path(&path).unwrap();
    client.open(&alone, text);
    client.until("diagnostics", |c| c.diagnostics.contains_key(&alone));
    // `sales` is at unit 18 of its line: the indent is 4 units, and the cell's 14 before it.
    let range =
        |start: u32, end: u32| json!({"start": position(3, start), "end": position(3, end)});
    client.notify::<DidChangeTextDocument>(json!({
        "textDocument": {"uri": alone, "version": 2},
        "contentChanges": [{"range": range(18, 23), "text": "nada"}]
    }));
    client.until("the error", |c| {
        c.messages(&alone)
            .iter()
            .any(|m| m.contains("Table not found: nada"))
    });
    let diagnostic = &client.diagnostics[&alone][0];
    assert_eq!(
        diagnostic.range.start,
        Position::new(3, 18),
        "{diagnostic:?}"
    );
    assert_eq!(diagnostic.range.end, Position::new(3, 22), "{diagnostic:?}");
}

/// The time of edits of a data script in a project of many data scripts and charts: from each
/// edit to the publication of the diagnostics of the edited script.
#[test]
#[ignore]
fn lsp_latency() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::write(root.join("avenger.toml"), "[project]\nname = \"bench\"\n").unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("charts")).unwrap();
    let (scripts, charts) = (100, 200);
    for script in 0..scripts {
        let from = match script {
            0 => "(SELECT 1 AS x, 2 AS y)".to_string(),
            n => format!("t{}", n - 1),
        };
        let text = format!("CREATE VIEW t{script} AS (FROM {from} |> SELECT x, y);\n");
        std::fs::write(root.join(format!("data/s{script}.av.sql")), text).unwrap();
    }
    for chart in 0..charts {
        let text = format!(
            "FROM t{} |> AGGREGATE mark_symbol(x => x, y => y) AS chart\n",
            chart % scripts
        );
        std::fs::write(root.join(format!("charts/c{chart}.av.sql")), text).unwrap();
    }
    let mut client = Client::start(ClientCapabilities::default());
    let edited = uri(&root, "data/s50.av.sql");
    let text = std::fs::read_to_string(root.join("data/s50.av.sql")).unwrap();
    let start = Instant::now();
    client.open(&edited, &text);
    client.until("diagnostics", |c| c.diagnostics.contains_key(&edited));
    println!("open: {:?}", start.elapsed());
    let mut times = Vec::new();
    for version in 2..12 {
        client.diagnostics.remove(&edited);
        let start = Instant::now();
        let text = format!("{text}-- edit {version}\n");
        client.notify::<DidChangeTextDocument>(json!({
            "textDocument": {"uri": edited, "version": version},
            "contentChanges": [{"text": text}]
        }));
        client.until("diagnostics", |c| c.diagnostics.contains_key(&edited));
        times.push(start.elapsed());
    }
    times.sort();
    println!(
        "{scripts} data scripts, {charts} charts: edit median {:?}, max {:?}",
        times[times.len() / 2],
        times[times.len() - 1]
    );
}

/// The semantic tokens of the client file `uri`, as absolute lines, columns, lengths, and types,
/// after a check that each starts after the one before ends.
fn tokens(client: &mut Client, uri: &Url) -> Vec<(u32, u32, u32, u32)> {
    let tokens = client.request::<SemanticTokensFullRequest>(json!({"textDocument": {"uri": uri}}));
    let data: Vec<u32> = (tokens["data"].as_array().unwrap().iter())
        .map(|value| value.as_u64().unwrap() as u32)
        .collect();
    let (mut line, mut start, mut end) = (0, 0, 0);
    let mut absolute = Vec::new();
    for token in data.chunks(5) {
        line += token[0];
        start = match token[0] {
            0 => {
                assert!(
                    start + token[1] >= end,
                    "an overlap at {line}:{}",
                    start + token[1]
                );
                start + token[1]
            }
            _ => token[1],
        };
        end = start + token[2];
        absolute.push((line, start, token[2], token[3]));
    }
    absolute
}

/// The index of the token type `kind` in the legend of `client`'s server.
fn token_kind(client: &Client, kind: &str) -> u32 {
    let capabilities = serde_json::to_value(&client.result.capabilities).unwrap();
    let legend = &capabilities["semanticTokensProvider"]["legend"]["tokenTypes"];
    (legend.as_array().unwrap().iter())
        .position(|name| name == kind)
        .unwrap() as u32
}

/// Whether a token of `tokens` on `line` starts or ends inside the columns `start..end`, or
/// covers them.
fn touches(tokens: &[(u32, u32, u32, u32)], line: u32, (start, end): (u32, u32)) -> bool {
    (tokens.iter())
        .filter(|token| token.0 == line)
        .any(|&(_, column, length, _)| column < end && column + length > start)
}

#[test]
fn the_typst_markup_of_a_title_takes_no_tokens_and_keeps_its_errors() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let text = "1. Weights\n\n    ```{avenger-sql}\n    IMPORT MODULE summaries.*; FROM heavy_by_origin\n    |> AGGREGATE mark_bar(x => Origin, y => cars, orient => 'vertical', title => '\u{e9} #emph[Cars] $x')\n    ```\n\n```{avenger-sql}\nFROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars, title => title('*Plain*', syntax => 'plain'))\n```\n";
    std::fs::write(root.join("reports/overview.av.qmd"), text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let report = uri(&root, "reports/overview.av.qmd");
    client.open(&report, text);
    client.until("the document's diagnostics", |c| {
        c.diagnostics.contains_key(&report)
    });
    // The unclosed `$` is an error of Typst, on its line of the document.
    let diagnostics = &client.diagnostics[&report];
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].source.as_deref(), Some("typst"));
    assert_eq!(diagnostics[0].range.start.line, 4);

    // No token starts, ends, or lies inside the title's string, its quotes included, at UTF-16
    // columns, where `é` is one unit.
    let tokens = tokens(&mut client, &report);
    let units = |text: &str| text.encode_utf16().count() as u32;
    let line = text.lines().nth(4).unwrap();
    let title = line.find("'\u{e9}").unwrap();
    let string = (units(&line[..title]), units(line.trim_end_matches(')')));
    assert!(!touches(&tokens, 4, string), "{tokens:?}");
    // A string of the same call that isn't markup keeps its token.
    let vertical = line.find("'vertical'").unwrap();
    let (column, length) = (units(&line[..vertical]), units("'vertical'"));
    let member = token_kind(&client, "enumMember");
    assert!(tokens.contains(&(4, column, length, member)), "{tokens:?}");
    // A title of plain syntax is no markup, and its string takes one `string` token.
    let line = text.lines().nth(9).unwrap();
    let plain = line.find("'*Plain*'").unwrap();
    let (column, length) = (units(&line[..plain]), units("'*Plain*'"));
    let string = token_kind(&client, "string");
    assert!(tokens.contains(&(9, column, length, string)), "{tokens:?}");
}

#[test]
fn the_values_of_typed_literals_take_no_tokens() {
    let (_directory, root) = project();
    let text = "IMPORT MODULE summaries.*; FROM heavy_by_origin\n|> EXTEND DATE '2024-01-03' AS d, TIMESTAMP '2024-01-03 12:30:00+05:30' AS t, NUMERIC '1.25' AS n, JSON '{}' AS j, 'plain' AS p\n";
    std::fs::write(root.join("charts/typed.av.sql"), text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let chart = uri(&root, "charts/typed.av.sql");
    client.open(&chart, text);
    client.until("the chart's diagnostics", |c| {
        c.diagnostics.contains_key(&chart)
    });
    let tokens = tokens(&mut client, &chart);
    let line = text.lines().nth(1).unwrap();
    let span = |literal: &str| {
        let at = line.find(literal).unwrap() as u32;
        (at, at + literal.len() as u32)
    };
    for value in [
        "'2024-01-03'",
        "'2024-01-03 12:30:00+05:30'",
        "'1.25'",
        "'{}'",
    ] {
        assert!(!touches(&tokens, 1, span(value)), "{value}: {tokens:?}");
    }
    // The keywords of the literals keep theirs, and a plain string keeps its `string` token.
    let keyword = token_kind(&client, "keyword");
    let (date, _) = span("DATE");
    assert!(tokens.contains(&(1, date, 4, keyword)), "{tokens:?}");
    let (plain, end) = span("'plain'");
    let string = token_kind(&client, "string");
    assert!(
        tokens.contains(&(1, plain, end - plain, string)),
        "{tokens:?}"
    );
}

#[test]
fn format_patterns_take_no_tokens() {
    let (_directory, root) = project();
    let text = "IMPORT MODULE summaries.*; FROM wet_days\n|> AGGREGATE mark_bar(x => x(date, axis => axis(labels => labels(format => \"%'.2f\"))), y => precipitation) AS chart, ANY_VALUE(FORMAT_DATE('%Y-%m', date)) AS month, ANY_VALUE(CONCAT('plain', weather)) AS w\n";
    std::fs::write(root.join("charts/formats.av.sql"), text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let chart = uri(&root, "charts/formats.av.sql");
    client.open(&chart, text);
    client.until("the chart's diagnostics", |c| {
        c.diagnostics.contains_key(&chart)
    });
    let tokens = tokens(&mut client, &chart);
    let line = text.lines().nth(1).unwrap();
    let span = |literal: &str| {
        let at = line.find(literal).unwrap() as u32;
        (at, at + literal.len() as u32)
    };
    for format in ["\"%'.2f\"", "'%Y-%m'"] {
        assert!(!touches(&tokens, 1, span(format)), "{format}: {tokens:?}");
    }
    let (plain, end) = span("'plain'");
    let string = token_kind(&client, "string");
    assert!(
        tokens.contains(&(1, plain, end - plain, string)),
        "{tokens:?}"
    );
}

#[test]
fn regex_patterns_take_no_tokens() {
    let (_directory, root) = project();
    let text = "IMPORT MODULE summaries.*; FROM wet_days\n|> EXTEND REGEXP_REPLACE(weather, r'(\\w)+', 'x') AS r, REGEXP_CONTAINS(weather, '^s') AS s\n";
    std::fs::write(root.join("charts/regexes.av.sql"), text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let chart = uri(&root, "charts/regexes.av.sql");
    client.open(&chart, text);
    client.until("the chart's diagnostics", |c| {
        c.diagnostics.contains_key(&chart)
    });
    let tokens = tokens(&mut client, &chart);
    let line = text.lines().nth(1).unwrap();
    let span = |literal: &str| {
        let at = line.find(literal).unwrap() as u32;
        (at, at + literal.len() as u32)
    };
    for pattern in ["r'(\\w)+'", "'^s'"] {
        assert!(!touches(&tokens, 1, span(pattern)), "{pattern}: {tokens:?}");
    }
    // The replacement is a string of its own, with its token.
    let (replacement, end) = span("'x'");
    let string = token_kind(&client, "string");
    assert!(
        tokens.contains(&(1, replacement, end - replacement, string)),
        "{tokens:?}"
    );
}

#[test]
fn a_module_s_member_answers_by_its_qualified_name() {
    let (_directory, root) = project();
    let chart = "IMPORT MODULE weather;\nIMPORT MODULE vega_datasets; FROM vega_datasets.seattle_weather\n|> WHERE weather.warm(temp_max)\n";
    std::fs::write(root.join("charts/warm.av.sql"), chart).unwrap();
    let typing = "IMPORT MODULE weather;\nIMPORT MODULE vega_datasets; FROM vega_datasets.seattle_weather\n|> WHERE weather.\n";
    std::fs::write(root.join("charts/typing.av.sql"), typing).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let warm = uri(&root, "charts/warm.av.sql");
    client.open(&warm, chart);
    client.until("the load", |c| {
        c.diagnostics.contains_key(&warm) && c.messages(&warm).is_empty()
    });
    let module = uri(&root, "modules/weather.av.sql");
    let member = "|> WHERE weather.".len() as u32;
    let at = json!({"textDocument": {"uri": warm}, "position": position(2, member + 1)});

    let definition = client.request::<GotoDefinition>(at.clone());
    assert_eq!(definition["uri"], json!(module), "{definition}");
    let hover = client.request::<HoverRequest>(at.clone());
    let shown = hover["contents"]["value"].as_str().unwrap_or_default();
    assert!(
        shown.contains("weather.warm(t: FLOAT64) -> BOOL"),
        "{hover}"
    );
    let mut signature = json!({"textDocument": {"uri": warm}});
    signature["position"] = position(2, member + "warm(".len() as u32);
    let help = client.request::<SignatureHelpRequest>(signature);
    let label = help["signatures"][0]["label"].as_str().unwrap_or_default();
    assert_eq!(label, "weather.warm(t: FLOAT64) -> BOOL", "{help}");

    let mut references = at.clone();
    references["context"] = json!({"includeDeclaration": true});
    let references = client.request::<References>(references);
    let files: Vec<&str> = (references.as_array().unwrap().iter())
        .filter_map(|location| location["uri"].as_str())
        .collect();
    assert!(
        files.contains(&module.as_str()) && files.contains(&warm.as_str()),
        "{references}"
    );
    let mut rename = at.clone();
    rename["newName"] = json!("mild");
    let edit = client.request::<Rename>(rename);
    let changes = edit["changes"].as_object().unwrap();
    assert!(
        changes.contains_key(module.as_str()) && changes.contains_key(warm.as_str()),
        "{edit}"
    );

    let typed = uri(&root, "charts/typing.av.sql");
    client.open(&typed, typing);
    let completion = json!({"textDocument": {"uri": typed}, "position": position(2, member)});
    let completions = client.request::<Completion>(completion);
    let labels: Vec<&str> = (completions["items"].as_array().unwrap().iter())
        .filter_map(|item| item["label"].as_str())
        .collect();
    // The fields of a column of the qualifier's name, if any, and the module's members.
    assert!(labels.contains(&"warm"), "{completions}");
}

#[test]
fn return_and_a_first_token_indent_their_lines() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("alone.av.sql");
    // The editor's own indentation put the cursor at 2.
    let text = "FROM sales\n|> AGGREGATE\n  \n";
    std::fs::write(&path, text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let alone = Url::from_file_path(&path).unwrap();
    client.open(&alone, text);
    client.until("diagnostics", |c| c.diagnostics.contains_key(&alone));
    let edits = client.request::<OnTypeFormatting>(json!({
        "textDocument": {"uri": alone}, "position": position(2, 2), "ch": "\n",
        "options": {"tabSize": 2, "insertSpaces": true}
    }));
    assert_eq!(
        edits,
        json!([{"range": {"start": position(2, 0), "end": position(2, 0)}, "newText": "  "}])
    );
    // A `)` in the middle of a line takes no edit.
    let edits = client.request::<OnTypeFormatting>(json!({
        "textDocument": {"uri": alone}, "position": position(0, 4), "ch": ")",
        "options": {"tabSize": 2, "insertSpaces": true}
    }));
    assert_eq!(edits, Value::Null);
}

#[test]
fn a_new_line_of_an_indented_cell_takes_the_fence_s_indent() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("alone.av.qmd");
    let text = "- An item\n\n  ```{avenger-sql}\n  FROM sales\n  |> AGGREGATE\n    \n  ```\n";
    std::fs::write(&path, text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let alone = Url::from_file_path(&path).unwrap();
    client.open(&alone, text);
    client.until("diagnostics", |c| c.diagnostics.contains_key(&alone));
    let edits = client.request::<OnTypeFormatting>(json!({
        "textDocument": {"uri": alone}, "position": position(5, 4), "ch": "\n",
        "options": {"tabSize": 2, "insertSpaces": true}
    }));
    assert_eq!(
        edits,
        json!([{"range": {"start": position(5, 0), "end": position(5, 0)}, "newText": "  "}])
    );
    // The space after `GROUP` at the items' depth deletes a space at the start of the line, to
    // the depth of the fence's indent and the operator's keyword.
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("group.av.qmd");
    let text = "- An item\n\n  ```{avenger-sql}\n  FROM sales\n  |> AGGREGATE\n      n,\n      GROUP \n  ```\n";
    std::fs::write(&path, text).unwrap();
    let group = Url::from_file_path(&path).unwrap();
    client.open(&group, text);
    client.until("diagnostics", |c| c.diagnostics.contains_key(&group));
    let edits = client.request::<OnTypeFormatting>(json!({
        "textDocument": {"uri": group}, "position": position(6, 12), "ch": " ",
        "options": {"tabSize": 4, "insertSpaces": true}
    }));
    assert_eq!(
        edits,
        json!([{"range": {"start": position(6, 0), "end": position(6, 1)}, "newText": ""}])
    );
}

#[test]
fn a_pipe_operator_completes_with_its_pipe_and_filter_text() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("alone.av.sql");
    let text = "FROM sales\nwh";
    std::fs::write(&path, text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let alone = Url::from_file_path(&path).unwrap();
    client.open(&alone, text);
    client.until("diagnostics", |c| c.diagnostics.contains_key(&alone));
    let completions = client.request::<Completion>(json!({
        "textDocument": {"uri": alone}, "position": position(1, 2)
    }));
    let item = (completions["items"].as_array().unwrap().iter())
        .find(|item| item["label"] == "|> WHERE")
        .unwrap_or_else(|| panic!("{completions}"));
    assert_eq!(item["filterText"], "WHERE");
    assert_eq!(item["textEdit"]["newText"], "|> WHERE ");
}

#[test]
fn an_import_cycle_is_reported_on_the_script() {
    let (_directory, root) = project();
    std::fs::write(root.join("styles/loop.css"), "@import 'loop.css';").unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let chart = uri(&root, ORIGINS);
    client.open(&chart, "IMPORT STYLESHEET 'loop.css'; FROM one_row");
    client.until("the import diagnostic", |c| {
        c.diagnostics.contains_key(&chart)
    });
    let messages = client.messages(&chart);
    assert!(
        messages
            .iter()
            .any(|m| m.contains("loop.css") && !m.contains("not found")),
        "{messages:?}"
    );
}

#[test]
fn selection_set_fix_in_an_indented_quarto_cell() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("selection.av.qmd");
    let text = "Prose é.\n\n    ```{avenger-sql}\n    DECLARE b SELECTION;\n    /* 😀 */ SET b = x = 1 OR x = 2;\n    ```\n";
    std::fs::write(&path, text).unwrap();
    let mut client = Client::start(ClientCapabilities::default());
    let uri = Url::from_file_path(&path).unwrap();
    client.open(&uri, text);
    client.until("selection predicate", |c| !c.messages(&uri).is_empty());
    let diagnostic = &client.diagnostics[&uri][0];
    let start = "    /* 😀 */ SET b = ".encode_utf16().count() as u32;
    assert_eq!(
        diagnostic.range.start,
        Position::new(4, start),
        "{diagnostic:?}"
    );
    let range = diagnostic.range;
    let actions = client.request::<CodeActionRequest>(json!({
        "textDocument": {"uri": uri}, "range": range,
        "context": {"diagnostics": []}
    }));
    let edit = &actions[0]["edit"]["changes"][uri.as_str()][0];
    assert_eq!(edit["newText"], "x IN (1, 2)", "{actions}");
    assert_eq!(edit["range"], json!(range));
}

#[test]
fn interval_families_are_checked_before_execution() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let file = uri(&root, ORIGINS);
    client.open(
        &file,
        "FROM UNNEST([0]) AS n\n|> SELECT INTERVAL n MONTH = INTERVAL 0 DAY AS ok",
    );
    client.until("interval diagnostic", |c| {
        c.messages(&file)
            .iter()
            .any(|m| m.contains("calendar months"))
    });
    let diagnostic = &client.diagnostics[&file][0];
    assert_eq!(diagnostic.range.start.line, 1);
    assert!(diagnostic.range.end > diagnostic.range.start);
}

#[test]
fn signature_help_in_an_unfinished_lambda() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let file = uri(&root, "charts/unfinished.av.sql");
    let sql = "FROM one_row |> SELECT ARRAY_TRANSFORM([2],(x,i) -> ";
    client.open(&file, sql);
    client.until("an incomplete body", |c| c.diagnostics.contains_key(&file));
    let help = client.request::<SignatureHelpRequest>(
        json!({"textDocument":{"uri":file},"position":position(0,sql.len() as u32)}),
    );
    assert_eq!(help["activeSignature"], 1, "{help}");
    assert!(help["signatures"][1]["label"]
        .as_str()
        .unwrap()
        .contains("FUNCTION<(T, INT64)->U>"));
}

#[test]
fn array_search_diagnostic_points_to_the_mode() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let file = uri(&root, "charts/search.av.sql");
    client.open(
        &file,
        "FROM one_row |> SELECT ARRAY_OFFSET([1], v -> v>0,\n'last') AS pos",
    );
    client.until("find mode diagnostic", |c| {
        c.messages(&file).iter().any(|m| m.contains("find mode"))
    });
    let diagnostic = &client.diagnostics[&file][0];
    assert_eq!(diagnostic.range.start, lsp_types::Position::new(1, 0));
    assert_eq!(diagnostic.range.end, lsp_types::Position::new(1, 6));
}

#[test]
fn zip_lambda_diagnostic_points_to_the_parameters() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let file = uri(&root, "charts/zip.av.sql");
    client.open(
        &file,
        "FROM one_row |> SELECT ARRAY_ZIP([1],[2], transformation =>\n(x,y,z) -> x) AS pairs",
    );
    client.until("zip arity diagnostic", |c| {
        c.messages(&file)
            .iter()
            .any(|m| m.contains("one parameter per array"))
    });
    assert_eq!(
        client.diagnostics[&file][0].range.start,
        lsp_types::Position::new(1, 0)
    );
}

#[test]
fn reduce_type_error_points_to_the_state_expression() {
    let (_directory, root) = project();
    let mut client = Client::start(ClientCapabilities::default());
    let file = uri(&root, "charts/fold.av.sql");
    client.open(
        &file,
        "FROM one_row |> SELECT ARRAY_REDUCE([1.5],0,(s,x)->\ns+x) AS result",
    );
    client.until("reducer type diagnostic", |c| {
        c.messages(&file)
            .iter()
            .any(|m| m.contains("initial value sets the state type to INT64"))
    });
    let diagnostic = &client.diagnostics[&file][0];
    assert_eq!(diagnostic.range.start, lsp_types::Position::new(1, 0));
    assert_eq!(diagnostic.range.end, lsp_types::Position::new(1, 3));
}

#[test]
fn signature_label_offsets_are_independent_of_document_encoding() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("calls.av.sql");
    let text = "CREATE FUNCTION f(x STRING DEFAULT '⚽🦀', y INT64 DEFAULT 1 OPTIONS(description='The number.')) AS (y); FROM one_row |> SELECT f(y => 2) AS value";
    std::fs::write(&path, text).unwrap();
    let file = Url::from_file_path(path).unwrap();
    for (encoding, offsets, per_form) in [
        ("utf-8", true, false),
        ("utf-16", false, false),
        ("utf-32", true, true),
    ] {
        let caps = serde_json::from_value(json!({
            "general": {"positionEncodings": [encoding]},
            "textDocument": {"signatureHelp": {"signatureInformation": {
                "activeParameterSupport": per_form,
                "parameterInformation": {"labelOffsetSupport": offsets}
            }}}
        }))
        .unwrap();
        let mut client = Client::start(caps);
        client.open(&file, text);
        client.until("diagnostics", |c| c.diagnostics.contains_key(&file));
        let prefix = &text[..text.find("=> 2").unwrap() + 3];
        let column = match encoding {
            "utf-8" => prefix.len(),
            "utf-32" => prefix.chars().count(),
            _ => prefix.encode_utf16().count(),
        };
        let help = client.request::<SignatureHelpRequest>(json!({
            "textDocument": {"uri":file}, "position": position(0, column as u32)
        }));
        if per_form {
            assert!(help.get("activeParameter").is_none(), "{help}");
        } else {
            assert_eq!(help["activeParameter"], 1, "{help}");
        }
        let form = &help["signatures"][0];
        assert_eq!(form["activeParameter"], 1, "{help}");
        let param = &form["parameters"][1];
        assert_eq!(param["documentation"]["value"], "The number.");
        let expected = "y: INT64 DEFAULT 1";
        if offsets {
            let label = form["label"].as_str().unwrap();
            let start = label[..label.find(expected).unwrap()]
                .encode_utf16()
                .count();
            assert_eq!(param["label"], json!([start, start + expected.len()]));
        } else {
            assert_eq!(param["label"], expected);
        }
    }
}
