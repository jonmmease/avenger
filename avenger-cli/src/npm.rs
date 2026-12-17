//! Package work is outside the render loop and the JS execution budget.
//! Keep preparation off the caller's runtime, including single-threaded hosts.
use avenger_sql_js_functions::Definitions;
use avenger_sql_js_functions_npm::{Action, Project};
use avenger_sql_project::JavaScriptPreparer;
use datafusion::common::DataFusionError;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

static MODES: OnceLock<(bool, bool)> = OnceLock::new();
pub(crate) fn configure(locked: bool, offline: bool, quarto: bool) {
    let enabled =
        |key: &str| quarto && std::env::var_os(key).as_deref() == Some(std::ffi::OsStr::new("1"));
    let _ = MODES.set((
        locked || enabled("AVENGER_LOCKED"),
        offline || enabled("AVENGER_OFFLINE"),
    ));
}

fn vendored(root: &std::path::Path) -> Result<bool, String> {
    let text = std::fs::read_to_string(root.join(avenger_sql_project::MANIFEST))
        .map_err(|e| e.to_string())?;
    avenger_sql_project::Manifest::parse(&text)
        .map(|m| m.npm.vendor)
        .map_err(|e| e.to_string())
}
pub(crate) fn project(root: PathBuf, maintenance: bool) -> Result<Project, String> {
    if !root.join(avenger_sql_project::MANIFEST).is_file() {
        return Err("Inline npm libraries require a project with avenger.toml".into());
    }
    let (locked, offline) = MODES.get().copied().unwrap_or_default();
    let vendor = vendored(&root)?;
    Ok(Project {
        vendor,
        root,
        cache: if vendor && !maintenance {
            None
        } else {
            crate::cache::root()?.map(|p| p.join("npm"))
        },
        locked,
        offline,
    })
}

fn error(message: impl Into<String>) -> DataFusionError {
    DataFusionError::Execution(message.into())
}

#[derive(Default)]
pub(crate) struct Cache {
    pins: Option<avenger_sql_js_functions_npm::Npm>,
    vendor: bool,
    files: BTreeSet<PathBuf>,
    awaiting_repair: bool,
    key: Vec<u8>,
    modules: Definitions,
}

pub(crate) type SessionCache = tokio::sync::Mutex<Cache>;
impl Cache {
    pub(crate) fn uses(&self, relative: &str) -> bool {
        // A failed preparation may need a file outside the last successful graph.
        self.awaiting_repair
            || self.vendor && self.files.iter().any(|file| file.starts_with(relative))
    }
    pub(crate) fn current(&self, root: &std::path::Path) -> bool {
        !self.awaiting_repair
            && vendored(root) == Ok(self.vendor)
            && self.pins.as_ref().is_some_and(|pins| {
                avenger_sql_js_functions_npm::Snapshot::open(root).is_ok_and(|s| s.npm() == pins)
            })
    }
}
pub(crate) fn service(cache: Arc<SessionCache>) -> JavaScriptPreparer {
    JavaScriptPreparer(Arc::new(move |root, functions| {
        let cache = cache.clone();
        Box::pin(async move {
            let root = root.ok_or_else(|| error("Inline npm libraries require a disk project"))?;
            let mut cache = cache.lock_owned().await;
            let (mut tx, rx) = tokio::sync::oneshot::channel();
            std::thread::Builder::new()
                .name("avenger-npm".into())
                .spawn(move || {
                    let result = run(root, functions, &mut cache, &mut tx);
                    let _ = tx.send(result);
                })?;
            rx.await
                .map_err(|_| error("npm preparation stopped unexpectedly"))?
        })
    }))
}

fn run(
    root: PathBuf,
    functions: Definitions,
    cache: &mut Cache,
    tx: &mut tokio::sync::oneshot::Sender<Result<Definitions, DataFusionError>>,
) -> Result<Definitions, DataFusionError> {
    let project = project(root, false).map_err(error)?;
    let roots = functions
        .values()
        .flat_map(|def| match &def.origin {
            avenger_sql_js_functions::Source::Pending(r) => r.as_slice(),
            _ => &[],
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let run = project.prepare(&roots, Action::Prepare, async |graph| {
            let key = cache_key(&graph, &functions, &roots, project.vendor);
            let modules = if cache.key == key {
                cache.modules.clone()
            } else {
                avenger_sql_js_functions_npm::build(graph.clone(), &functions).await?
            };
            let mut files = BTreeSet::new();
            if project.vendor {
                for id in graph.modules.keys() {
                    let file =
                        avenger_sql_js_functions_npm::filename(&graph.pins.modules[id].integrity)?;
                    files.insert(PathBuf::from(avenger_sql_js_functions_npm::VENDOR).join(file));
                }
            }
            Ok((key, modules, graph.pins.clone(), files))
        });
        let outcome = tokio::select! {
            biased;
            _ = tx.closed() => return Err(error("JavaScript preparation cancelled")),
            outcome = run => outcome,
        };
        // A session can prepare several charts. A later success must not
        // hide the file needed to repair an earlier failure.
        cache.awaiting_repair |= project.vendor && outcome.is_err();
        let (key, modules, pins, files) =
            outcome.map_err(|e| error(format!("Preparing JavaScript libraries: {e:#}")))?;
        if cache.vendor != project.vendor {
            cache.files.clear();
        }
        cache.pins = Some(pins);
        cache.vendor = project.vendor;
        cache.files.extend(files);
        cache.key = key;
        cache.modules = modules.clone();
        Ok(modules)
    })
}

// A single entry per session bounds memory and serializes concurrent
// requests. Verify module bodies even on a hit. Changing unrelated pins
// leaves the generated bytes and function IDs unchanged.
fn cache_key(
    graph: &avenger_sql_js_functions_npm::Resolved,
    functions: &Definitions,
    roots: &BTreeSet<String>,
    vendor: bool,
) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update([vendor as u8]);
    for id in functions.keys() {
        h.update(id);
        h.update([0]);
    }
    h.update([0]);
    for root in roots {
        h.update(root.as_bytes());
        h.update([0]);
        h.update(graph.pins.specifiers[root].as_bytes());
        h.update([0]);
    }
    h.update([0]);
    for id in graph.modules.keys() {
        let pin = &graph.pins.modules[id];
        h.update(id.as_bytes());
        h.update([0]);
        h.update(pin.integrity.as_bytes());
        h.update([0]);
        h.update(serde_json::to_vec(&pin.imports).expect("module imports"));
        h.update([0]);
    }
    h.finalize().to_vec()
}
