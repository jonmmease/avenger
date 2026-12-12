//! The images of a project's charts: the fetcher that reads the path of a file from the data
//! root of the project, through its file source, and that gives an `http:` or `https:` URL to
//! the fetcher of the program.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use avenger_image::{
    error::AvengerImageError, reqwest_fetcher::ReqwestImageFetcher, DiskCacheOptions,
    FetchResponse, ImageCacheOptions, ImageFetcher, Validators,
};
use avenger_results_egui::Images;
use avenger_sql_project::ProjectFiles;

/// The same diagnostic in the renderer, Quarto stills and native windows.
pub(crate) fn warning(url: &str, reason: &str) -> String {
    format!("the image '{url}' does not draw: {reason}")
}

/// The fetcher of the images of a project's charts. An `http:` or `https:` URL fetches with the
/// User-Agent of the program, as the usage policies of tile servers ask. Every other URL, which
/// is not a `data:` URL, is the path of a file from the data root of the project, as
/// [`ProjectFiles::data_file_url`] resolves it. Clones share the project’s files.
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
            .filter(|url| Self::reads(url))
            .collect();
        for url in urls {
            if all
                || files
                    .data_file_url(&url)
                    .ok()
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

    /// Reads the paths of files from the data root of `files` from now on, as after the
    /// project opens, and after it opens again, when its manifest can name another data root.
    fn set_files(&self, files: &ProjectFiles) {
        let mut held = self.files.write().unwrap_or_else(PoisonError::into_inner);
        *held = Some(Arc::new(files.clone()));
    }

    /// Whether `url` is the path of a file, which the fetcher reads from the project: not a
    /// `data:` URL, which the cache decodes, and not an `http:` or `https:` URL.
    pub(crate) fn reads(url: &str) -> bool {
        let scheme = url.split_once(':').map_or("", |(scheme, _)| scheme);
        !["data", "http", "https"]
            .iter()
            .any(|known| scheme.eq_ignore_ascii_case(known))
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

/// Use the project's file source for the read. On disk only paths owned by
/// the project are eligible. Reject links at any depth, including the data root.
fn check_image(files: &ProjectFiles, file: &Path) -> Result<(), AvengerImageError> {
    let outside = || {
        AvengerImageError::Fetcher(format!(
            "'{}' is not an image file in this project",
            file.display()
        ))
    };
    let root = files
        .source()
        .base()
        .to_file_path()
        .map_err(|_| outside())?;
    let relative = file.strip_prefix(&root).map_err(|_| outside())?;
    if relative
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
        || files.in_nested_project(&relative.to_string_lossy().replace('\\', "/"))
    {
        return Err(outside());
    }
    let mut current = root;
    for name in relative {
        current.push(name);
        match current.symlink_metadata() {
            Ok(metadata) if metadata.is_symlink() => return Err(outside()),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(AvengerImageError::Fetcher(err.to_string())),
        }
    }
    Ok(())
}

impl ImageFetcher for ProjectImages {
    fn fetch(
        &self,
        url: &str,
        validators: &Validators,
    ) -> Result<FetchResponse, AvengerImageError> {
        if !ProjectImages::reads(url) {
            return self.remote.fetch(url, validators);
        }
        let files = (self.files.read().unwrap_or_else(PoisonError::into_inner)).clone();
        let Some(files) = files else {
            return Err(AvengerImageError::Fetcher(format!(
                "no project is open to read the image '{url}' from"
            )));
        };
        // The files of a project of the program are on disk, which reads without a runtime.
        let resource = files
            .data_file_url(url)
            .map_err(|error| AvengerImageError::Fetcher(error.to_string()))?;
        if resource.scheme() == "file" {
            let path = resource
                .to_file_path()
                .map_err(|_| AvengerImageError::Fetcher(format!("Invalid image path '{url}'")))?;
            check_image(&files, &path)?;
        }
        let body = futures::executor::block_on(files.source().read_url(&resource))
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
    fn a_path_reads_from_the_data_root_of_the_project_once_it_opens() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("avenger.toml"), "[project]\nname = \"shop\"\n").unwrap();
        std::fs::write(root.join("data/logo.png"), "bytes").unwrap();
        std::fs::create_dir_all(root.join("data/child")).unwrap();
        std::fs::write(root.join("data/child/avenger.toml"), "").unwrap();
        std::fs::write(root.join("data/child/private.png"), "private").unwrap();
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
            "no file 'data/none.png' in the project"
        );
        std::fs::write(root.join("inside.png"), "ok").unwrap();
        assert_eq!(fetch("../inside.png").unwrap().body.as_slice(), b"ok");
        let other = tempfile::tempdir().unwrap();
        let external = other.path().join("outside.png");
        std::fs::write(&external, "outside").unwrap();
        let url = lsp_types::Url::from_file_path(&external).unwrap();
        for path in [
            external.to_str().unwrap(),
            url.as_str(),
            "../../outside.png",
        ] {
            assert!(fetch(path)
                .unwrap_err()
                .to_string()
                .contains("in this project"));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(other.path(), root.join("data/link")).unwrap();
            assert!(fetch("link/outside.png").is_err());
        }
        for (url, reads) in [
            ("logo.png", true),
            ("C:/logos/logo.png", true),
            ("https://example.com/logo.png", false),
            ("HTTP://example.com/logo.png", false),
            ("data:image/png;base64,AAAA", false),
        ] {
            assert_eq!(ProjectImages::reads(url), reads, "{url}");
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
        let open = |data: &str| {
            std::fs::write(
                root.join("avenger.toml"),
                format!("[data]\nroot = '{data}'"),
            )
            .unwrap();
            let files = futures::executor::block_on(ProjectFiles::find(&root)).unwrap();
            fetcher.refresh(&images, &files, &[root.join("avenger.toml")]);
        };
        let name = "logos/a #100%.png";
        let file = root.join("data").join(name);
        let url = lsp_types::Url::from_file_path(&file).unwrap();
        let save = |path: &std::path::Path, red| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            image::RgbaImage::from_pixel(2, 2, image::Rgba([red, 0u8, 0, 255]))
                .save(path)
                .unwrap();
        };
        open("data");
        let changed = |path: &Path| {
            let files = futures::executor::block_on(ProjectFiles::find(&root)).unwrap();
            fetcher.refresh(&images, &files, &[path.to_owned()]);
        };
        let cache = images.caches().remove(0);
        let _lease = cache
            .wait(&[name, url.as_str()], Duration::from_secs(5))
            .unwrap();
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
                red(name) == Some(20) && red(url.as_str()) == Some(20)
            });
        }
        assert!(images.arrivals() > arrivals && cache.failure(name).is_none());
        let replacement = root.join("replacement.png");
        save(&replacement, 40);
        std::fs::rename(replacement, &file).unwrap();
        changed(&file);
        until(|| red(name) == Some(40) && red(url.as_str()) == Some(40));
        std::fs::write(&file, b"broken image").unwrap();
        changed(&file);
        until(|| cache.failure(name).is_some());
        save(&file, 60);
        changed(&file);
        until(|| red(name) == Some(60) && red(url.as_str()) == Some(60));
        save(&root.join("other").join(name), 80);
        open("other");
        until(|| red(name) == Some(80) && red(url.as_str()) == Some(60));
        assert_eq!(red(url.as_str()), Some(60));
        std::fs::remove_file(&file).unwrap();
        changed(&file);
        until(|| cache.failure(url.as_str()).is_some());
        assert_eq!(red(name), Some(80));
    }
}
