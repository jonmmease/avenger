//! Resolve public npm requests through jsDelivr without running guest code.
#![cfg(not(target_arch = "wasm32"))]
mod bundle;
pub use bundle::build;
mod client;
mod module;
mod storage;

use anyhow::{Context, Result, bail, ensure};
use avenger_lock::{MAX_BYTES, MAX_MODULES, Module, specifier};
pub use avenger_lock::{Npm, Snapshot};
use base64::{Engine, engine::general_purpose::STANDARD};
use client::Client;
use futures::{StreamExt, TryStreamExt, stream};
use sha2::{Digest, Sha512};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use storage::Dir;
pub use storage::{VENDOR, filename};

#[derive(Clone, Debug)]
pub struct Project {
    pub root: PathBuf,
    pub cache: Option<PathBuf>,
    pub vendor: bool,
    pub locked: bool,
    pub offline: bool,
}

#[derive(Debug)]
pub enum Action {
    Prepare,
    Vendor,
    Update {
        name: Option<String>,
        accept: BTreeMap<String, String>,
    },
}

#[derive(Debug)]
pub struct Resolved {
    pub pins: Npm,
    pub modules: BTreeMap<String, Arc<str>>,
    pub original: Npm,
}

fn digest(data: &[u8]) -> String {
    format!("sha512-{}", STANDARD.encode(Sha512::digest(data)))
}

fn local(root: &Path, dir: &str, pin: &Module) -> Result<Vec<u8>> {
    let file = filename(&pin.integrity)?;
    let data = Dir::open(root, dir, false)?.read(&file)?;
    ensure!(
        data.len() as u64 == pin.size && digest(&data) == pin.integrity,
        "Corrupt module {}",
        root.join(dir).join(file).display()
    );
    Ok(data)
}

impl Project {
    /// Validate the selected bundles before committing their pins. The
    /// finalizer can run again if another writer changed the snapshot.
    pub async fn prepare<T>(
        &self,
        roots: &BTreeSet<String>,
        action: Action,
        finish: impl AsyncFn(Arc<Resolved>) -> Result<T>,
    ) -> Result<T> {
        tokio::time::timeout(
            Duration::from_secs(60),
            self.transaction(roots, action, finish, &Client::default()),
        )
        .await
        .context("jsDelivr preparation timed out")?
    }

    async fn transaction<T>(
        &self,
        roots: &BTreeSet<String>,
        action: Action,
        finish: impl AsyncFn(Arc<Resolved>) -> Result<T>,
        client: &Client,
    ) -> Result<T> {
        for _ in 0..3 {
            let snapshot = Snapshot::open(&self.root).map_err(anyhow::Error::msg)?;
            let graph = Arc::new(self.resolve(client, snapshot.npm(), roots, &action).await?);
            let result = finish(graph.clone()).await?;
            tokio::task::yield_now().await;
            let publish = matches!(action, Action::Vendor)
                || self.vendor
                    && matches!(action, Action::Update { .. })
                    && !graph.modules.is_empty();
            let current = if publish {
                snapshot.install(self.cache()?, &graph.pins, || self.install(&graph))
            } else if &graph.pins == snapshot.npm() {
                snapshot.is_current()
            } else {
                snapshot.commit(self.cache()?, &graph.pins)
            }
            .map_err(anyhow::Error::msg)?;
            if current {
                return Ok(result);
            }
        }
        bail!("avenger.lock changed during preparation. Retry the command.")
    }

    fn cache(&self) -> Result<&Path> {
        self.cache.as_deref().context(
            "Set AVENGER_CACHE_DIR to an absolute directory for managed JavaScript dependencies",
        )
    }
    fn install(&self, graph: &Resolved) -> io::Result<()> {
        let dir = Dir::open(&self.root, VENDOR, true)?;
        dir.attributes()?;
        for (id, src) in &graph.modules {
            dir.put(
                &filename(&graph.pins.modules[id].integrity)?,
                src.as_bytes(),
            )?;
        }
        Ok(())
    }

    async fn load(
        &self,
        client: &Client,
        id: &str,
        old: Option<&Module>,
        action: &Action,
    ) -> Result<(Module, Arc<str>)> {
        let refresh = matches!(action, Action::Update { .. });
        let repair = matches!(action, Action::Vendor);
        let mut local_bytes = None;
        if let Some(pin) = old.filter(|_| !refresh) {
            if repair || self.vendor {
                match local(&self.root, VENDOR, pin) {
                    Ok(bytes) => local_bytes = Some(bytes),
                    Err(e) if !repair => {
                        return Err(e).with_context(|| {
                            format!(
                                "Missing or invalid vendor file for {id} ({}). Run avenger vendor.",
                                pin.integrity
                            )
                        });
                    }
                    _ => (),
                }
            }
            if local_bytes.is_none() {
                let cached = local(self.cache()?, "jsdelivr", pin);
                if self.offline {
                    local_bytes = Some(cached.with_context(|| {
                        format!("Missing or corrupt offline module {id} ({})", pin.integrity)
                    })?);
                } else {
                    local_bytes = cached.ok()
                }
            }
        }
        let download = local_bytes.is_none();
        let bytes = match local_bytes {
            Some(b) => b,
            None => {
                ensure!(
                    !self.offline && (!self.vendor || repair || refresh),
                    "Cannot download {id} in this mode"
                );
                client.module(id).await?
            }
        };
        let integrity = digest(&bytes);
        let same = old.filter(|p| p.integrity == integrity);
        if !refresh && let Some(pin) = old {
            ensure!(
                same.is_some(),
                "Integrity changed for {id}: expected {}, received {integrity}. Restore the original bytes or review avenger update.",
                pin.integrity
            )
        }
        let src = String::from_utf8(bytes).context("Expected UTF-8 JavaScript")?;
        let imports = module::imports(&src)?;
        let record = Module {
            integrity,
            size: src.len() as u64,
            imports,
        };
        if let Some(pin) = same {
            ensure!(pin == &record, "Locked size or imports disagree with {id}")
        }
        if download {
            let cache = self.cache()?;
            fs::create_dir_all(cache)?;
            Dir::open(cache, "jsdelivr", true)?
                .put(&filename(&record.integrity)?, src.as_bytes())?;
        }
        Ok((record, Arc::from(src)))
    }

    async fn resolve(
        &self,
        client: &Client,
        old: &Npm,
        roots: &BTreeSet<String>,
        action: &Action,
    ) -> Result<Resolved> {
        let mut pins = old.clone();
        let mut wanted = roots.clone();
        match action {
            Action::Prepare => (),
            Action::Vendor => {
                ensure!(
                    !old.specifiers.is_empty(),
                    "No npm pins in avenger.lock. Run avenger update."
                );
                wanted = old.specifiers.keys().cloned().collect();
            }
            Action::Update { name, .. } => {
                ensure!(
                    !self.offline && !self.locked,
                    "Cannot update in locked or offline mode"
                );
                if let Some(name) = name {
                    ensure!(
                        specifier(name).map_err(anyhow::Error::msg)?.0 == name,
                        "Expected a direct package name"
                    );
                    let selected = |key: &String| specifier(key).is_ok_and(|(n, _)| n == name);
                    wanted.retain(selected);
                    ensure!(
                        !wanted.is_empty(),
                        "{name} is not a direct project dependency"
                    );
                    pins.specifiers.retain(|k, _| !selected(k));
                    pins.prune().map_err(anyhow::Error::msg)?;
                } else {
                    pins = Npm::default()
                }
            }
        }
        let retained = pins.clone();
        let missing: Vec<_> = wanted
            .iter()
            .filter(|r| !pins.specifiers.contains_key(*r))
            .collect();
        ensure!(
            missing.len() + pins.specifiers.len() <= MAX_MODULES,
            "More than 128 direct requests"
        );
        if let Some(request) = missing.first() {
            ensure!(
                !self.locked
                    && !self.offline
                    && (!self.vendor || matches!(action, Action::Update { .. })),
                "Missing pin for {request} in avenger.lock. Run avenger update."
            );
        }
        ensure!(
            !missing.iter().any(|r| r.ends_with("@*")),
            "Use a bare package name for the latest version"
        );
        let new = stream::iter(missing.into_iter().map(|r| async move {
            let id = client
                .resolve(r)
                .await
                .with_context(|| format!("Resolving {r}"))?;
            Ok::<_, anyhow::Error>((r.clone(), id))
        }))
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?;
        pins.specifiers.extend(new);
        let mut queue = VecDeque::new();
        let mut seen = BTreeSet::new();
        // Retained modules count toward the complete lock even when only one
        // request is prepared. Shared modules count once.
        let mut ids = retained.modules.keys().cloned().collect::<BTreeSet<_>>();
        for r in wanted {
            let id = pins.specifiers[&r].clone();
            if seen.insert(id.clone()) {
                ids.insert(id.clone());
                ensure!(ids.len() <= MAX_MODULES, "More than 128 modules at {r}");
                queue.push_back((id.clone(), format!("{r} -> {id}")))
            }
        }
        let mut modules = BTreeMap::new();
        let mut total = retained.modules.values().map(|m| m.size).sum::<u64>();
        let mut changes = BTreeMap::new();
        let mut drift = Vec::new();
        while !queue.is_empty() {
            let batch: Vec<_> = queue.drain(..queue.len().min(4)).collect();
            let loaded = stream::iter(batch.into_iter().map(|(id, path)| async move {
                let result = self
                    .load(client, &id, old.modules.get(&id), action)
                    .await
                    .with_context(|| format!("Loading {path}"))?;
                Ok::<_, anyhow::Error>((id, path, result))
            }))
            .buffered(4)
            .try_collect::<Vec<_>>()
            .await?;
            for (id, path, (record, body)) in loaded {
                if let Some(prior) = retained.modules.get(&id) {
                    total -= prior.size;
                }
                total = total
                    .checked_add(record.size)
                    .context("Module size overflow")?;
                ensure!(total <= MAX_BYTES, "More than 64 MiB of modules at {path}");
                if let Some(prev) = old.modules.get(&id)
                    && prev != &record
                {
                    if retained.modules.contains_key(&id) {
                        let owners: Vec<_> = retained
                            .specifiers
                            .iter()
                            .filter(|(_, root)| {
                                retained
                                    .closure([root.as_str()])
                                    .is_ok_and(|ids| ids.contains(&id))
                            })
                            .map(|(k, _)| k.as_str())
                            .collect();
                        bail!(
                            "Changed shared module {id} is also used by {}. Run a full avenger update.",
                            owners.join(", ")
                        )
                    }
                    let (base, dir) = if self.vendor {
                        (self.root.as_path(), VENDOR)
                    } else {
                        (self.cache()?, "jsdelivr")
                    };
                    let previous = if local(base, dir, prev).is_ok() {
                        base.join(dir)
                            .join(filename(&prev.integrity)?)
                            .display()
                            .to_string()
                    } else {
                        "original bytes unavailable".into()
                    };
                    let candidate = self
                        .cache()?
                        .join("jsdelivr")
                        .join(filename(&record.integrity)?);
                    drift.push(format!("{path}: expected {} ({previous}), received {} ({}). Restore from Git or a verified copy. To accept after review use --accept-rebuild {id}={}",prev.integrity,record.integrity,candidate.display(),record.integrity));
                    changes.insert(id.clone(), record.integrity.clone());
                }
                for edge in &record.imports {
                    if seen.insert(edge.clone()) {
                        ids.insert(edge.clone());
                        ensure!(ids.len() <= MAX_MODULES, "More than 128 modules at {path}");
                        queue.push_back((edge.clone(), format!("{path} -> {edge}")));
                    }
                }
                pins.modules.insert(id.clone(), record);
                modules.insert(id, body);
            }
        }
        pins.validate().map_err(anyhow::Error::msg)?;
        if let Action::Update { accept, .. } = action {
            ensure!(
                &changes == accept,
                "Rebuild approvals must match exactly the changed modules. {}",
                drift.join("\n")
            );
            if self.vendor {
                for (id, pin) in &pins.modules {
                    if !modules.contains_key(id) || retained.modules.contains_key(id) {
                        let data = local(&self.root, VENDOR, pin).with_context(|| {
                            format!("Invalid retained module {id}. Run avenger vendor.")
                        })?;
                        let src = String::from_utf8(data)?;
                        ensure!(
                            module::imports(&src)? == pin.imports,
                            "Locked imports disagree with {id}"
                        );
                        modules.insert(id.clone(), Arc::from(src));
                    }
                }
            }
        }
        Ok(Resolved {
            pins,
            modules,
            original: old.clone(),
        })
    }
}

#[cfg(test)]
mod tests;
