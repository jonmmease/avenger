//! Publish the data root's images/ directory for interactive documents. A later query may
//! request a file that none of the initial charts used.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{quarto2_runtime::FOLDER, render::Project};

/// Quarto's generated resources are never input, even with the project as data root.
fn image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    ["png", "jpg", "jpeg", "svg"]
        .iter()
        .any(|suffix| ext.eq_ignore_ascii_case(suffix))
        && path.components().all(|part| {
            let Component::Normal(name) = part else {
                return false;
            };
            let name = name.to_string_lossy();
            !matches!(
                name.as_ref(),
                FOLDER | "_output" | "_site" | "_book" | "_extensions" | "_quarto"
            ) && !name.ends_with("_files")
        })
}

/// The engine owns one directory per Avenger project, even if several projects
/// render into the same Quarto site. Changing the data root replaces its old files.
pub(super) fn publish(
    site: &Path,
    project: &Project,
    warnings: &mut Vec<String>,
) -> Result<Option<PathBuf>, String> {
    let images = site.join(FOLDER).join("images");
    publish_at(&images, site, project, warnings)
        .map_err(|e| format!("cannot publish images to {}: {e}", images.display()))
}

/// Check the same relative path that the page will request. A native image
/// can be readable even when the page has no public copy.
pub(super) fn published(base: Option<&Path>, url: &str) -> bool {
    let path = Path::new(url.strip_prefix("./").unwrap_or(url));
    path.starts_with("images") && image(path) && base.is_some_and(|dir| dir.join(path).is_file())
}

fn publish_at(
    images: &Path,
    site: &Path,
    project: &Project,
    warnings: &mut Vec<String>,
) -> io::Result<Option<PathBuf>> {
    let data = &project.files.manifest().data;
    let mut files = BTreeMap::new();
    for path in project.files.files() {
        let Some(relative) = data.under_root(path) else {
            continue;
        };
        if !relative.starts_with("images/") || !image(Path::new(path)) {
            continue;
        }
        let source = project.root.join(path);
        // Listings can follow links outside the project. Never publish through
        // a link, including a linked data root or a linked parent directory.
        match source.canonicalize() {
            Ok(real) if real == source && real.is_file() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                warnings.push(format!(
                    "Skipped '{relative}' because it disappeared before publication."
                ));
                continue;
            }
            Err(e) => return Err(e),
        }
        files.insert(Path::new(relative), source);
    }
    if files.is_empty() && !images.try_exists()? {
        return Ok(None);
    }
    if images.is_symlink() {
        return Err(io::Error::other("the image folder is a symbolic link"));
    }
    fs::create_dir_all(images)?;
    let identity = project.root.strip_prefix(site).unwrap_or(&project.root);
    let hash = Sha256::digest(identity.as_os_str().as_encoded_bytes());
    let target = images.join(format!("{hash:x}"));
    // A project can render multiple documents in separate engine processes.
    // Keep the lock outside the directory being exchanged.
    let lock = images.join(".lock");
    if lock.is_symlink() || target.is_symlink() {
        return Err(io::Error::other("symbolic link in the image destination"));
    }
    let guard = fs::File::options().create(true).append(true).open(lock)?;
    guard.lock()?;
    if files.is_empty() {
        if target.try_exists()? {
            fs::remove_dir_all(target)?;
        }
        return Ok(None);
    }
    // An unchanged preview must not trigger another render.
    if target.try_exists()? && current(&target, &files)? {
        return Ok(Some(target));
    }

    // Stage outside the resources glob. Never expose a partially copied set.
    let stage = tempfile::Builder::new()
        .prefix(".avenger-images-")
        .tempdir_in(site)?;
    let next = stage.path().join("next");
    for (relative, source) in files {
        let copy = next.join(relative);
        fs::create_dir_all(copy.parent().unwrap())?;
        if let Err(e) = fs::copy(source, copy) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(e);
            }
            warnings.push(format!(
                "Skipped '{}' because it disappeared before publication.",
                relative.display()
            ));
        }
    }
    let old = stage.path().join("previous");
    let replace = target.try_exists()?;
    if replace {
        fs::rename(&target, &old)?;
    }
    if let Err(error) = fs::rename(next, &target) {
        if replace {
            fs::rename(old, &target)?;
        }
        return Err(error);
    }
    Ok(Some(target))
}

/// Compare the full tree, including files removed from the source since the last render.
fn current(folder: &Path, files: &BTreeMap<&Path, PathBuf>) -> io::Result<bool> {
    let mut count = 0;
    let mut dirs = vec![folder.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            let Some(source) = files.get(path.strip_prefix(folder).unwrap()) else {
                return Ok(false);
            };
            count += 1;
            if !kind.is_file()
                || !match same_file(&path, source) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                    result => result?,
                }
            {
                return Ok(false);
            }
        }
    }
    Ok(count == files.len())
}

/// Compare without holding two entire images in memory. A replacement can
/// have the same size and modification time as its predecessor.
fn same_file(copy: &Path, source: &Path) -> io::Result<bool> {
    fn digest(mut file: fs::File) -> io::Result<[u8; 32]> {
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash)?;
        Ok(hash.finalize().into())
    }
    let copy = fs::File::open(copy)?;
    let source = fs::File::open(source)?;
    Ok(copy.metadata()?.len() == source.metadata()?.len() && digest(copy)? == digest(source)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_page_replaces_its_images_without_publishing_generated_files_or_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("avenger.toml"), "[data]\nroot = '.'").unwrap();
        std::fs::create_dir_all(root.join("images/logos")).unwrap();
        for file in ["a.png", "b.svg"] {
            std::fs::write(root.join("images/logos").join(file), file).unwrap();
        }
        async fn refresh(root: &Path) -> PathBuf {
            let project = Project::open_root(root).await.unwrap();
            let mut warnings = vec![];
            let base = publish(root, &project, &mut warnings).unwrap().unwrap();
            assert!(warnings.is_empty());
            base
        }
        for file in [
            "_avenger/other/keep.png",
            "private.png",
            "images/_site/hidden.png",
            "_output/x.svg",
            "reports/page.av_files/y.png",
            "images/logos/note.txt",
            "images/logos/a #100%.JpG",
            "images/logos/other.JPEG",
            "images/logos/more.SVG",
            "images/logos/red.PNG",
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, file).unwrap();
        }
        #[cfg(unix)]
        let outside = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            std::fs::write(outside.path().join("private.png"), "private").unwrap();
            symlink(
                outside.path().join("private.png"),
                root.join("images/alias.png"),
            )
            .unwrap();
            symlink(outside.path(), root.join("images/escape")).unwrap();
        }
        let base = refresh(&root).await;
        let modified = || {
            std::fs::metadata(base.join("images/logos/a.png"))
                .unwrap()
                .modified()
                .unwrap()
        };
        let first = modified();
        assert_eq!(refresh(&root).await, base);
        assert_eq!(first, modified());
        for file in [
            "_avenger",
            "private.png",
            "images/_site",
            "_output",
            "reports",
            "images/logos/note.txt",
            "images/alias.png",
            "images/escape",
        ] {
            assert!(!base.join(file).exists(), "{file}");
        }
        for name in ["a #100%.JpG", "other.JPEG", "more.SVG", "red.PNG"] {
            let path = format!("images/logos/{name}");
            assert_eq!(std::fs::read_to_string(base.join(&path)).unwrap(), path);
        }
        let listed = Project::open_root(&root).await.unwrap();
        std::fs::remove_file(root.join("images/logos/b.svg")).unwrap();
        let mut warnings = vec![];
        publish(&root, &listed, &mut warnings).unwrap();
        assert!(warnings.iter().any(|w| w.contains("b.svg")), "{warnings:?}");
        std::fs::write(
            root.join("images/logos/other.JPEG"),
            "images/logos/OTHER.JPEG",
        )
        .unwrap();
        assert_eq!(refresh(&root).await, base);
        assert!(!base.join("images/logos/b.svg").exists());
        assert_eq!(
            std::fs::read(base.join("images/logos/other.JPEG")).unwrap(),
            b"images/logos/OTHER.JPEG"
        );
        assert!(root.join("_avenger/other/keep.png").exists());
    }
}
