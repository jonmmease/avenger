use super::specifier;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use toml_edit::{value, Array, DocumentMut, Item, Table};

const LIMIT: u64 = 4 << 20;
pub const LOCK: &str = "avenger.lock";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Npm {
    #[serde(default)]
    pub specifiers: BTreeMap<String, String>,
    #[serde(default)]
    pub modules: BTreeMap<String, Module>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub integrity: String,
    pub size: u64,
    #[serde(default)]
    pub imports: Vec<String>,
}

pub fn identity(id: &str) -> Result<(&str, &str), String> {
    let (name, ver) = specifier(id)?;
    semver::Version::parse(ver).map_err(|_| format!("Expected an exact release in {id}"))?;
    Ok((name, ver))
}

/// A transformed module can add a subpath to an exact package ID.
pub fn module_id(id: &str) -> Result<(&str, &str), String> {
    if id.len() > 1024 || !id.is_ascii() {
        return Err("Invalid jsDelivr module ID".into());
    }
    let offset = usize::from(id.starts_with('@'));
    let at = id[offset..]
        .find('@')
        .ok_or_else(|| format!("Missing version in {id}"))?
        + offset;
    let end = id[at..].find('/').map_or(id.len(), |i| i + at);
    let root = &id[..end];
    identity(root)?;
    let path = &id[end..];
    if path.split('/').skip(1).any(|part| {
        matches!(part, "" | "." | ".." | "+esm")
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    }) {
        return Err(format!("Invalid jsDelivr module path {id}"));
    }
    Ok((root, path))
}

pub fn satisfies(request: &str, id: &str) -> Result<(), String> {
    let (name, range) = specifier(request)?;
    let (actual, v) = identity(id)?;
    let requirement = if range.is_empty() {
        "*".to_owned()
    } else if range.starts_with(['^', '~']) {
        range.to_owned()
    } else {
        format!("={range}")
    };
    if request.ends_with("@*")
        || actual != name
        || !semver::VersionReq::parse(&requirement)
            .map_err(|e| e.to_string())?
            .matches(&semver::Version::parse(v).map_err(|e| e.to_string())?)
    {
        return Err(format!("{id} does not satisfy {request}"));
    }

    Ok(())
}

pub const MAX_MODULES: usize = 128;
pub const MAX_BODY: u64 = 8 << 20;
pub const MAX_BYTES: u64 = 64 << 20;

impl Npm {
    pub fn closure<'a>(
        &self,
        roots: impl IntoIterator<Item = &'a str>,
    ) -> Result<BTreeSet<String>, String> {
        let mut todo: Vec<_> = roots.into_iter().collect();
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            if seen.contains(id) {
                continue;
            }
            let pkg = self
                .modules
                .get(id)
                .ok_or_else(|| format!("Missing npm module {id} in {LOCK}"))?;
            seen.insert(id.to_owned());
            todo.extend(pkg.imports.iter().map(String::as_str));
        }
        Ok(seen)
    }

    pub fn prune(&mut self) -> Result<(), String> {
        let ids = self.closure(self.specifiers.values().map(String::as_str))?;
        self.modules.retain(|k, _| ids.contains(k));
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.specifiers.len() > MAX_MODULES || self.modules.len() > MAX_MODULES {
            return Err(format!(
                "More than {MAX_MODULES} requests or modules in {LOCK}"
            ));
        }
        for (request, id) in &self.specifiers {
            satisfies(request, id)?;
        }
        let mut total = 0u64;
        for (id, pkg) in &self.modules {
            module_id(id)?;
            total = total.checked_add(pkg.size).ok_or("Invalid module size")?;
            if pkg.size > MAX_BODY || total > MAX_BYTES {
                return Err(format!(
                    "Module {id} exceeds the 8 MiB module or 64 MiB graph limit"
                ));
            }
            if !pkg
                .integrity
                .strip_prefix("sha512-")
                .and_then(|s| STANDARD.decode(s).ok())
                .is_some_and(|bytes| bytes.len() == 64)
            {
                return Err(format!("Invalid SHA-512 integrity for {id}"));
            }
            if pkg.imports.windows(2).any(|w| w[0] >= w[1]) {
                return Err(format!("Expected sorted, unique imports for {id}"));
            }
        }
        if self
            .closure(self.specifiers.values().map(String::as_str))?
            .len()
            != self.modules.len()
        {
            return Err(format!("Unreachable npm modules in {LOCK}"));
        }
        Ok(())
    }

    fn table(&self) -> Table {
        let mut npm = Table::new();
        npm.set_implicit(true);
        let mut requests = Table::new();
        for (name, id) in &self.specifiers {
            requests[name] = value(id);
        }
        npm["specifiers"] = Item::Table(requests);
        let mut modules = Table::new();
        modules.set_implicit(true);
        for (id, pkg) in &self.modules {
            let mut record = Table::new();
            record["integrity"] = value(&pkg.integrity);
            record["size"] = value(pkg.size as i64);
            if !pkg.imports.is_empty() {
                let imports: Array = pkg.imports.iter().map(String::as_str).collect();
                record["imports"] = value(imports);
            }
            modules[id] = Item::Table(record);
        }
        npm["modules"] = Item::Table(modules);
        npm
    }
}

#[derive(Deserialize)]
struct Envelope {
    version: u32,
    #[serde(default)]
    npm: Npm,
}

#[derive(Debug)]
pub struct Snapshot {
    path: PathBuf,
    original: Option<String>,
    npm: Npm,
}

fn read(path: &Path) -> io::Result<Option<String>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(io::Error::other("Expected a regular avenger.lock file"));
    }
    let file = match opts.open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Expected a regular avenger.lock file"));
    }
    let mut raw = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(io::Error::other("avenger.lock exceeds 4 MiB"));
    }
    String::from_utf8(raw).map(Some).map_err(io::Error::other)
}

// Never wait indefinitely for a stalled writer.
fn acquire(file: &fs::File) -> io::Result<()> {
    for _ in 0..100 {
        match file.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            other => return other.map_err(io::Error::from),
        }
    }
    Err(io::Error::other("Another process is updating avenger.lock"))
}

impl Snapshot {
    /// Pins as read from disk. Edit a clone to prepare the next snapshot.
    pub fn npm(&self) -> &Npm {
        &self.npm
    }

    pub fn open(root: &Path) -> Result<Self, String> {
        let path = root.canonicalize().map_err(|e| e.to_string())?.join(LOCK);
        let original = read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let npm = if let Some(raw) = &original {
            let parsed: Envelope = toml::from_str(raw).map_err(|e| {
                if let Ok(doc) = toml::from_str::<toml::Value>(raw) {
                    match doc.get("version").and_then(|v| v.as_integer()) {
                        Some(0) if doc.get("npm").and_then(|v| v.get("packages")).is_some() => {
                            return format!("{LOCK} contains obsolete npm.packages archive pins. Save a copy, remove only the npm section and run avenger update to review new jsDelivr pins.");
                        }
                        Some(v) if v != 0 => return format!("Unsupported {LOCK} version {v}"),
                        _ => (),
                    }
                }
                format!("{LOCK}: {e}")
            })?;
            if parsed.version != 0 {
                return Err(format!("Unsupported {LOCK} version {}", parsed.version));
            }
            parsed.npm.validate()?;
            parsed.npm
        } else {
            Npm::default()
        };
        Ok(Self {
            path,
            original,
            npm,
        })
    }

    pub fn is_current(&self) -> Result<bool, String> {
        read(&self.path)
            .map(|raw| raw == self.original)
            .map_err(|e| format!("{}: {e}", self.path.display()))
    }

    pub fn commit(&self, cache: &Path, next: &Npm) -> Result<bool, String> {
        if self.npm == *next {
            return self.is_current();
        }
        self.install(cache, next, || Ok(()))
    }

    /// Install project files under the same guard as the lock, even for repairs.
    /// Returns false if a concurrent writer won. Reopen the snapshot and
    /// prepare against its pins before attempting another write.
    pub fn install(
        &self,
        cache: &Path,
        next: &Npm,
        publish: impl FnOnce() -> io::Result<()>,
    ) -> Result<bool, String> {
        if self.npm == *next {
            return self
                .write(cache, None, publish)
                .map_err(|e| format!("Installing files for {}: {e}", self.path.display()));
        }
        next.validate()?;

        let raw = self
            .original
            .as_deref()
            .unwrap_or("# Generated by Avenger. Do not edit manually.\nversion = 0\n");
        let mut doc = raw.parse::<DocumentMut>().map_err(|e| e.to_string())?;
        if next.specifiers.is_empty() {
            doc.remove("npm");
        } else {
            doc["npm"] = Item::Table(next.table());
        }
        let bytes = doc.to_string();
        if bytes.len() as u64 > LIMIT {
            return Err(format!("{LOCK} exceeds 4 MiB"));
        }
        self.write(cache, Some(bytes.as_str()), publish)
            .map_err(|e| format!("Writing {}: {e}", self.path.display()))
    }
    fn write(
        &self,
        cache: &Path,
        contents: Option<&str>,
        publish: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<bool> {
        let key = Sha256::digest(self.path.as_os_str().as_encoded_bytes());
        let dir = cache.join("locks");
        fs::create_dir_all(&dir)?;
        let mut opts = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        let guard = opts
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{key:x}")))?;
        acquire(&guard)?;
        let parent = self.path.parent().unwrap();
        // Also serialize independent cache roots on the same project.
        #[cfg(unix)]
        let directory = fs::File::open(parent)?;
        #[cfg(unix)]
        acquire(&directory)?;
        if read(&self.path)? != self.original {
            return Ok(false);
        }
        let Some(contents) = contents else {
            publish()?;
            return Ok(true);
        };
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        if self.original.is_some() {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::symlink_metadata(&self.path)?.permissions().mode();
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
        }
        tmp.write_all(contents.as_bytes())?;
        tmp.as_file().sync_all()?;
        publish()?;
        tmp.persist(&self.path).map_err(|e| e.error)?;
        #[cfg(unix)]
        directory.sync_all()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extension_preserves_other_sections_and_detects_a_stale_writer() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let path = dir.join(LOCK);
        fs::write(
            &path,
            "version = 0\n\n[avenger]\n# preserve this\nkey = 'value'\n",
        )
        .unwrap();
        let snap = Snapshot::open(dir).unwrap();
        let mut pins = Npm::default();
        pins.specifiers.insert("pkg@0.2".into(), "pkg@0.2.7".into());
        pins.modules.insert(
            "pkg@0.2.7".into(),
            Module {
                integrity: format!("sha512-{}", STANDARD.encode([0; 64])),
                size: 8,
                imports: vec![],
            },
        );
        assert!(snap.commit(dir, &pins).unwrap());
        assert!(!snap.is_current().unwrap());
        assert!(!snap
            .install(dir, &snap.npm, || panic!("stale repair"))
            .unwrap());
        assert!(!snap.commit(dir, &pins).unwrap());
        assert_eq!(Snapshot::open(dir).unwrap().npm, pins);
        assert!(fs::read_to_string(path)
            .unwrap()
            .contains("# preserve this\nkey = 'value'"));
        pins.specifiers.insert("pkg@0".into(), "pkg@0.2.7".into());
        assert!(pins.validate().is_ok());
        pins.modules
            .get_mut("pkg@0.2.7")
            .unwrap()
            .imports
            .push("other@1.0.0".into());
        assert!(pins.validate().is_err());
    }

    #[test]
    fn ids_and_ranges() {
        let root = "@scope/name@1.2.3";
        let path = format!("/dist/{}.mjs", "a".repeat(300));
        assert_eq!(
            module_id(&format!("{root}{path}")).unwrap(),
            (root, path.as_str())
        );
        for invalid in [
            "a@1",
            "a@1.0.0/",
            "a@1.0.0//x",
            "a@1.0.0/+esm",
            "a@1.0.0/..",
            "a@1.0.0/x%20",
            "a@1.0.0/x@2",
            "a@1.0.0/x#x",
            "a@1.0.0/?",
        ] {
            assert!(module_id(invalid).is_err(), "{invalid}");
        }
        assert!(satisfies("a@^0.2.0", "a@0.3.0").is_err());
        assert!(satisfies("a@0.2", "a@0.2.7").is_ok());
        assert!(satisfies("a@0", "a@0.2.7/sub").is_err());
    }

    #[test]
    fn graph_round_trip_and_pruning() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let snap = Snapshot::open(dir).unwrap();
        let mut pins = Npm::default();
        pins.specifiers.insert("a".into(), "a@1.0.0".into());
        for (id, edges) in [
            ("a@1.0.0", vec!["b@1.0.0", "b@2.0.0"]),
            ("b@1.0.0", vec!["c@1.0.0/sub"]),
            ("b@2.0.0", vec!["c@1.0.0/sub"]),
            ("c@1.0.0/sub", vec!["a@1.0.0"]),
        ] {
            pins.modules.insert(
                id.into(),
                Module {
                    integrity: format!("sha512-{}", STANDARD.encode([1; 64])),
                    size: 1,
                    imports: edges.into_iter().map(String::from).collect(),
                },
            );
        }
        assert!(snap.commit(dir, &pins).unwrap());
        assert_eq!(Snapshot::open(dir).unwrap().npm, pins);
        let good = pins.clone();
        pins.modules.get_mut("a@1.0.0").unwrap().integrity.clear();
        assert!(pins.validate().is_err());
        pins = good;
        pins.specifiers.clear();
        assert!(pins.validate().is_err());
        pins.prune().unwrap();
        assert_eq!(pins, Npm::default());
        fs::write(dir.join(LOCK), "version=0\n[npm.packages]").unwrap();
        assert!(Snapshot::open(dir).unwrap_err().contains("avenger update"));
    }
}
