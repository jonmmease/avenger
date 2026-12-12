//! Image marks read local files from the project's image root. HTTP(S)
//! requests use the shared network cache.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use avenger_image::{
    error::AvengerImageError, is_image_url, project_image_path,
    reqwest_fetcher::ReqwestImageFetcher, DiskCacheOptions, FetchResponse, ImageCacheOptions,
    ImageFetcher, Validators,
};
use avenger_results_egui::Images;
use avenger_sql_project::ProjectFiles;

/// The same diagnostic in the renderer, Quarto stills and native windows.
pub(crate) fn warning(url: &str, reason: &str) -> String {
    format!("the image '{url}' does not draw: {reason}")
}

/// The renderer and windows use the same file source and image paths.
#[derive(Clone)]
pub(crate) struct ProjectImages {
    /// The files of the project, or `None` in a window whose project did not open yet.
    files: Arc<RwLock<Option<Arc<ProjectFiles>>>>,
    remote: Arc<dyn ImageFetcher>,
}

impl ProjectImages {
    /// The fetcher of a window, whose project opens later and can open again.
    pub(crate) fn new() -> Result<ProjectImages, String> {
        const USER_AGENT: &str = concat!(
            "avenger-cli/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/jonmmease/avenger)"
        );
        let remote = ReqwestImageFetcher::new(USER_AGENT, Duration::from_secs(30))
            .map_err(|error| error.to_string())?;
        Ok(ProjectImages {
            files: Arc::default(),
            remote: Arc::new(remote),
        })
    }

    /// A project watch reports directory moves as well as file changes.
    /// Match every spelling of a local URL, including failed requests. Opening
    /// another project or editing a manifest may change what any path means.
    pub(crate) fn refresh(&self, images: &Images, files: &ProjectFiles, paths: &[PathBuf]) {
        self.set_files(files);
        let all = paths.is_empty()
            || paths
                .iter()
                .any(|p| p.ends_with(avenger_sql_project::MANIFEST));
        let urls: HashSet<_> = images
            .caches()
            .iter()
            .flat_map(|cache| cache.urls())
            .filter(|url| !is_image_url(url))
            .collect();
        for url in urls {
            if all
                || image_file(files, &url)
                    .ok()
                    .and_then(|path| files.source().url(&path).ok())
                    .and_then(|u| u.to_file_path().ok())
                    .is_some_and(|file| paths.iter().any(|path| file.starts_with(path)))
            {
                images.invalidate(&url);
            }
        }
    }

    /// The fetcher of the project of `files`.
    pub(crate) fn of(files: &ProjectFiles) -> Result<ProjectImages, String> {
        let images = ProjectImages::new()?;
        images.set_files(files);
        Ok(images)
    }

    /// Reload the image root when the project or its manifest changes.
    fn set_files(&self, files: &ProjectFiles) {
        let mut held = self.files.write().unwrap_or_else(PoisonError::into_inner);
        *held = Some(Arc::new(files.clone()));
    }

    /// How the charts' images load: through this fetcher, with a disk cache of the responses of
    /// servers in the platform's cache directory, when it has one. The cache keeps no file of
    /// the project.
    pub(crate) fn options(&self) -> ImageCacheOptions {
        ImageCacheOptions {
            fetcher: Arc::new(self.clone()),
            disk: cache_dir().map(|dir| DiskCacheOptions::new(dir.join("images"))),
            ..Default::default()
        }
    }
}

/// Project-relative filename for both the fetcher and publication. This
/// also resolves files that the watcher has not seen yet.
pub(crate) fn image_file(files: &ProjectFiles, value: &str) -> Result<String, AvengerImageError> {
    let relative = project_image_path(value)?;
    let path = format!("{}/{relative}", files.manifest().images.root);
    if files.in_nested_project(&path) {
        return Err(AvengerImageError::Fetcher(format!(
            "'{path}' belongs to a nested project"
        )));
    }
    // The configured directory can itself be inside generated output.
    project_image_path(&path)
}

/// Reject links anywhere along the path, including the image root.
pub(crate) fn has_link(root: &Path, path: &str) -> std::io::Result<bool> {
    let mut current = root.to_owned();
    for name in path.split('/') {
        current.push(name);
        match current.symlink_metadata() {
            Ok(metadata) if metadata.is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}

impl ImageFetcher for ProjectImages {
    fn fetch(
        &self,
        url: &str,
        validators: &Validators,
    ) -> Result<FetchResponse, AvengerImageError> {
        if is_image_url(url) {
            return self.remote.fetch(url, validators);
        }
        let files = (self.files.read().unwrap_or_else(PoisonError::into_inner)).clone();
        let Some(files) = files else {
            return Err(AvengerImageError::Fetcher(format!(
                "no project is open to read the image '{url}' from"
            )));
        };
        let path = image_file(&files, url)?;
        let source = files.source();
        if let Ok(root) = source.base().to_file_path() {
            if has_link(&root, &path).map_err(|e| AvengerImageError::Fetcher(e.to_string()))? {
                return Err(AvengerImageError::Fetcher(format!(
                    "'{path}' crosses a symbolic link"
                )));
            }
        }
        let body = futures::executor::block_on(source.read(&path))
            .map_err(|error| AvengerImageError::Fetcher(error.to_string()))?;
        Ok(FetchResponse {
            status: 200,
            cache_control: Some("no-store".to_string()),
            body: body.to_vec(),
            ..Default::default()
        })
    }
}

/// The directory of the program's caches: `~/Library/Caches/avenger` on macOS,
/// `%LOCALAPPDATA%\avenger` on Windows, and `$XDG_CACHE_HOME/avenger` or `~/.cache/avenger`
/// elsewhere.
fn cache_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home()?.join("Library/Caches")
    } else if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
    } else {
        match std::env::var_os("XDG_CACHE_HOME") {
            Some(dir) => PathBuf::from(dir),
            None => home()?.join(".cache"),
        }
    };
    Some(base.join("avenger"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_reads_from_the_image_root_of_the_project_once_it_opens() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("images")).unwrap();
        std::fs::write(root.join("avenger.toml"), "[project]\nname = \"shop\"\n").unwrap();
        std::fs::write(root.join("images/logo.png"), "bytes").unwrap();
        std::fs::create_dir_all(root.join("images/child")).unwrap();
        std::fs::write(root.join("images/child/avenger.toml"), "").unwrap();
        std::fs::write(root.join("images/child/private.png"), "private").unwrap();
        let images = ProjectImages::new().unwrap();
        let fetch = |url: &str| images.fetch(url, &Validators::default());
        let closed = fetch("logo.png").unwrap_err().to_string();
        assert_eq!(
            closed,
            "no project is open to read the image 'logo.png' from"
        );

        let files = futures::executor::block_on(ProjectFiles::find(root)).unwrap();
        images.set_files(&files);
        assert!(fetch("child/private.png").is_err());
        let response = fetch("logo.png").unwrap();
        assert_eq!(
            (response.status, response.body.as_slice()),
            (200, &b"bytes"[..])
        );
        // The disk cache of the responses of servers keeps no file of a project.
        assert_eq!(response.cache_control.as_deref(), Some("no-store"));
        assert_eq!(
            fetch("none.png").unwrap_err().to_string(),
            "no file 'images/none.png' in the project"
        );
        std::fs::write(root.join("inside.png"), "ok").unwrap();
        assert!(fetch("../inside.png").is_err());
        assert!(fetch("folder/../logo.png").is_ok());
        assert!(fetch(".hidden.png").is_err());
        let other = tempfile::tempdir().unwrap();
        let external = other.path().join("outside.png");
        std::fs::write(&external, "outside").unwrap();
        let url = lsp_types::Url::from_file_path(&external).unwrap();
        for path in [
            external.to_str().unwrap(),
            url.as_str(),
            "../../outside.png",
        ] {
            assert!(fetch(path).unwrap_err().to_string().contains("image root"));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(other.path(), root.join("images/link")).unwrap();
            assert!(fetch("link/outside.png").is_err());
        }
        for (url, reads) in [
            ("logo.png", true),
            ("C:/logos/logo.png", true),
            ("https://example.com/logo.png", false),
            ("HTTP://example.com/logo.png", false),
            ("data:image/png;base64,AAAA", false),
        ] {
            assert_eq!(!is_image_url(url), reads, "{url}");
        }
    }

    #[test]
    fn a_window_refreshes_missing_changed_and_replaced_images() {
        use avenger_image::ImageResolver;
        use std::time::Instant;
        fn until(mut check: impl FnMut() -> bool) {
            let start = Instant::now();
            while !check() {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "image did not refresh"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let fetcher = ProjectImages::new().unwrap();
        let images = Images::new(&Default::default(), fetcher.options());
        let open = |directory: &str| {
            std::fs::write(
                root.join("avenger.toml"),
                format!("[images]\nroot = '{directory}'"),
            )
            .unwrap();
            let files = futures::executor::block_on(ProjectFiles::find(&root)).unwrap();
            fetcher.refresh(&images, &files, &[root.join("avenger.toml")]);
        };
        let name = "logos/a #100%.png";
        let file = root.join("images").join(name);
        let alias = "./logos/a #100%.png";
        let save = |path: &std::path::Path, red| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            image::RgbaImage::from_pixel(2, 2, image::Rgba([red, 0u8, 0, 255]))
                .save(path)
                .unwrap();
        };
        open("images");
        let changed = |path: &Path| {
            let files = futures::executor::block_on(ProjectFiles::find(&root)).unwrap();
            fetcher.refresh(&images, &files, &[path.to_owned()]);
        };
        let cache = images.caches().remove(0);
        let _lease = cache.wait(&[name, alias], Duration::from_secs(5)).unwrap();
        assert!(cache.failure(name).is_some());
        let red = |path| cache.ready(path).map(|image| image.data[0]);
        let arrivals = images.arrivals();
        // Exercise the project watch on creation, then drive individual bursts
        // explicitly so the remaining cases do not depend on event coalescing.
        {
            use avenger_sql_project::watch::{Burst, Watch};
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let files = futures::executor::block_on(ProjectFiles::find(&root)).unwrap();
            let mut watch = Watch::new(&root, || {}).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            save(&file, 20);
            until(|| {
                if let Burst::Ended(paths) = watch.changed() {
                    fetcher.refresh(&images, &files, &paths);
                }
                red(name) == Some(20) && red(alias) == Some(20)
            });
        }
        assert!(images.arrivals() > arrivals && cache.failure(name).is_none());
        let replacement = root.join("replacement.png");
        save(&replacement, 40);
        std::fs::rename(replacement, &file).unwrap();
        changed(&file);
        until(|| red(name) == Some(40) && red(alias) == Some(40));
        std::fs::write(&file, b"broken image").unwrap();
        changed(&file);
        until(|| cache.failure(name).is_some());
        save(&file, 60);
        changed(&file);
        until(|| red(name) == Some(60) && red(alias) == Some(60));
        save(&root.join("other").join(name), 80);
        open("other");
        until(|| red(name) == Some(80) && red(alias) == Some(80));
        let moved = root.join("other").join(name);
        std::fs::remove_file(&moved).unwrap();
        changed(&moved);
        until(|| cache.failure(name).is_some() && cache.failure(alias).is_some());
    }
}
