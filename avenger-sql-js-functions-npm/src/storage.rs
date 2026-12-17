//! All project file operations stay below the open project directory.
use avenger_lock::MAX_BODY;
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(unix)]
use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, openat, renameat, unlinkat};
use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    path::Path,
};

pub const VENDOR: &str = "vendor/avenger/jsdelivr";
pub fn filename(integrity: &str) -> io::Result<String> {
    let hash = integrity
        .strip_prefix("sha512-")
        .and_then(|s| STANDARD.decode(s).ok())
        .filter(|v| v.len() == 64)
        .ok_or_else(|| io::Error::other("Invalid module digest"))?;
    let mut name = String::with_capacity(132);
    for b in hash {
        use std::fmt::Write;
        write!(name, "{b:02x}").unwrap();
    }
    Ok(name + ".esm")
}
pub(crate) struct Dir {
    #[cfg(unix)]
    dir: File,
    #[cfg(windows)]
    _ancestors: Vec<File>,
    #[cfg(windows)]
    pub path: std::path::PathBuf,
}

#[cfg(windows)]
fn open_windows(path: &Path, is_dir: bool) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    // Hold each directory without delete sharing. Open the link itself.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(if is_dir { 3 } else { 7 })
        .custom_flags(0x00200000 | 0x02000000)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & 0x400 != 0 || meta.is_dir() != is_dir {
        return Err(io::Error::other("Unexpected reparse point or file type"));
    }
    Ok(file)
}

impl Dir {
    pub fn open(base: &Path, relative: &str, create: bool) -> io::Result<Self> {
        #[cfg(windows)]
        let mut path = base.canonicalize()?;
        #[cfg(unix)]
        let mut path = base.to_owned();
        #[cfg(unix)]
        let mut dir = File::open(base)?;
        #[cfg(windows)]
        let mut guards = vec![open_windows(&path, true)?];
        for part in relative.split('/') {
            path.push(part);
            #[cfg(unix)]
            {
                if create {
                    match mkdirat(&dir, part, Mode::from_raw_mode(0o755)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                        Err(e) => return Err(e.into()),
                    }
                }
                dir = openat(
                    &dir,
                    part,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )?
                .into();
            }
            #[cfg(windows)]
            {
                if create
                    && let Err(e) = std::fs::create_dir(&path)
                    && e.kind() != ErrorKind::AlreadyExists
                {
                    return Err(e);
                }
                guards.push(open_windows(&path, true)?);
            }
        }
        Ok(Self {
            #[cfg(windows)]
            path,
            #[cfg(unix)]
            dir,
            #[cfg(windows)]
            _ancestors: guards,
        })
    }
    fn file(&self, name: &str) -> io::Result<File> {
        #[cfg(unix)]
        let f: File = openat(
            &self.dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?
        .into();
        #[cfg(windows)]
        let f = open_windows(&self.path.join(name), false)?;
        if !f.metadata()?.is_file() {
            return Err(io::Error::other("Expected a regular module file"));
        }
        Ok(f)
    }
    pub fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let mut data = vec![];
        self.file(name)?.take(MAX_BODY + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_BODY {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "Module exceeds 8 MiB",
            ));
        }
        Ok(data)
    }
    pub fn put(&self, name: &str, data: &[u8]) -> io::Result<()> {
        match self.read(name) {
            Ok(bytes) if bytes == data => return Ok(()),
            Err(e) if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => {
                return Err(e);
            }
            _ => (),
        }
        #[cfg(unix)]
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let (tmp, mut f) = loop {
                let tmp = format!(
                    ".avenger-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                );
                match openat(
                    &self.dir,
                    tmp.as_str(),
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o644),
                ) {
                    Err(rustix::io::Errno::EXIST) => continue,
                    other => break (tmp, File::from(other?)),
                }
            };
            let result = (|| -> io::Result<()> {
                f.write_all(data)?;
                f.sync_all()?;
                renameat(&self.dir, tmp.as_str(), &self.dir, name)?;
                self.dir.sync_all()
            })();
            if result.is_err() {
                let _ = unlinkat(&self.dir, tmp.as_str(), AtFlags::empty());
            }
            result
        }
        #[cfg(windows)]
        {
            let mut tmp = tempfile::NamedTempFile::new_in(&self.path)?;
            tmp.write_all(data)?;
            tmp.as_file().sync_all()?;
            tmp.persist(self.path.join(name)).map_err(|e| e.error)?;
            Ok(())
        }
    }
    pub fn attributes(&self) -> io::Result<()> {
        let name = ".gitattributes";
        let raw = match self.read(name) {
            Err(e) if e.kind() == ErrorKind::NotFound => vec![],
            result => result?,
        };
        let mut text = String::from_utf8(raw).map_err(io::Error::other)?;
        let mut present = false;
        for line in text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let mut fields = line.split_whitespace();
            let pattern = fields.next().unwrap();
            for attr in fields {
                if attr == "-text" {
                    present |= pattern == "*.esm";
                } else if (pattern.ends_with(".esm")
                    || !pattern
                        .rsplit_once('.')
                        .is_some_and(|(_, ext)| ext.bytes().all(|b| b.is_ascii_alphanumeric())))
                    && matches!(
                        attr.trim_start_matches(['-', '!']).split('=').next(),
                        Some(
                            "text" | "eol" | "filter" | "working-tree-encoding" | "ident" | "crlf"
                        )
                    )
                {
                    return Err(io::Error::other(
                        "Conflicting .gitattributes rule for vendored modules",
                    ));
                }
            }
        }
        if !present {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n')
            }
            text.push_str("*.esm -text\n");
            self.put(name, text.as_bytes())?;
        }
        Ok(())
    }
}
