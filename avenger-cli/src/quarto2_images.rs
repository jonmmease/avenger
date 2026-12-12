//! Publish the image root for interactive documents. A later query can
//! select a file that the initial charts did not use.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{quarto2_runtime::FOLDER, render::Project};

/// The engine owns one directory per Avenger project, even if several projects
/// render into the same Quarto site. Changing the image root replaces its old files.
pub(super) fn publish(
    site: &Path,
    project: &Project,
    warnings: &mut Vec<String>,
) -> Result<PathBuf, String> {
    let images = site.join(FOLDER).join("images");
    publish_at(&images, site, project, warnings)
        .map_err(|e| format!("cannot publish images to {}: {e}", images.display()))
}

fn publish_at(
    images: &Path,
    site: &Path,
    project: &Project,
    warnings: &mut Vec<String>,
) -> io::Result<PathBuf> {
    let root = format!("{}/", project.files.manifest().images.root);
    let mut files = BTreeMap::new();
    for path in project.files.files() {
        let Some(relative) = path.strip_prefix(&root) else {
            continue;
        };
        // Only publish files that resolve to themselves under the native rules.
        let resolved = crate::images::image_file(&project.files, relative);
        if resolved.as_ref().ok() != Some(path) || crate::images::has_link(&project.root, path)? {
            continue;
        }
        files.insert(Path::new(relative), project.root.join(path));
    }
    // Even an empty project needs a scoped base for later browser requests.
    let identity = project.root.strip_prefix(site).unwrap_or(&project.root);
    let hash = Sha256::digest(identity.as_os_str().as_encoded_bytes());
    let target = images.join(format!("{hash:x}"));
    if files.is_empty() && !images.try_exists()? {
        return Ok(target);
    }
    if images.is_symlink() {
        return Err(io::Error::other("the image folder is a symbolic link"));
    }
    fs::create_dir_all(images)?;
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
            fs::remove_dir_all(&target)?;
        }
        return Ok(target);
    }
    // An unchanged preview must not trigger another render.
    if target.try_exists()? && current(&target, &files)? {
        return Ok(target);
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
    Ok(target)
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
            let base = publish(root, &project, &mut warnings).unwrap();
            assert!(warnings.is_empty());
            base
        }
        for file in [
            "_avenger/other/keep.png",
            "private.png",
            "images/_site/hidden.png",
            "images/.hidden.png",
            "images/child/avenger.toml",
            "images/child/private.png",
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
            std::fs::metadata(base.join("logos/a.png"))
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
            "_site",
            ".hidden.png",
            "child",
            "_output",
            "reports",
            "logos/note.txt",
            "alias.png",
            "escape",
        ] {
            assert!(!base.join(file).exists(), "{file}");
        }
        for name in ["a #100%.JpG", "other.JPEG", "more.SVG", "red.PNG"] {
            let path = format!("logos/{name}");
            assert_eq!(
                std::fs::read_to_string(base.join(&path)).unwrap(),
                format!("images/{path}")
            );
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
        assert!(!base.join("logos/b.svg").exists());
        assert_eq!(
            std::fs::read(base.join("logos/other.JPEG")).unwrap(),
            b"images/logos/OTHER.JPEG"
        );
        assert!(root.join("_avenger/other/keep.png").exists());
    }
}
