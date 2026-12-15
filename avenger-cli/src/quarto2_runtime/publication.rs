//! Write immutable assets without overwriting files used by other pages.
use super::FOLDER;
use avenger_query_graph::javascript::digest;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub(crate) fn store(
    project: &Path,
    folder: &str,
    suffix: &str,
    bytes: &[u8],
) -> io::Result<String> {
    let root = project.join(FOLDER);
    let published = root.join("published");
    let dir = published.join(folder);
    let name = format!("{}.{suffix}", digest(bytes));
    let target = dir.join(&name);
    if root.is_symlink() || published.is_symlink() || dir.is_symlink() {
        return Err(io::Error::other("Invalid publication directory"));
    }
    fs::create_dir_all(&dir)?;
    if !target.try_exists()? {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o644));
        }
        let mut temp = builder.tempfile_in(&dir)?;
        temp.write_all(bytes)?;
        if let Err(e) = temp.persist_noclobber(&target) {
            if e.error.kind() != io::ErrorKind::AlreadyExists {
                return Err(e.error);
            }
        }
    }
    let meta = fs::symlink_metadata(&target)?;
    if !meta.is_file() || meta.len() != bytes.len() as u64 || fs::read(&target)? != bytes {
        return Err(io::Error::other("Publication verification failed"));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::store;
    use std::fs;

    #[test]
    fn reuse_requires_matching_contents() {
        let dir = tempfile::tempdir().unwrap();
        let write = || store(dir.path(), "functions", "js", b"one");
        let path = dir
            .path()
            .join("_avenger/published/functions")
            .join(write().unwrap());
        fs::write(&path, b"two").unwrap();
        assert!(write().is_err());
        assert_eq!(fs::read(path).unwrap(), b"two");
    }
}
