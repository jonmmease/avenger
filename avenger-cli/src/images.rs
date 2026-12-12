//! The images of a project's charts: the fetcher that reads the path of a file from the data
//! root of the project, through its file source, and that gives an `http:` or `https:` URL to
//! the fetcher of the program.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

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
/// [`ProjectFiles::read_data`] reads it. Clones share the project's files.
#[derive(Clone)]
pub(crate) struct ProjectImages {
    /// The files of the project, or `None` in a window whose project did not open yet.
    files: Arc<RwLock<Option<Arc<ProjectFiles>>>>,
    remote: Arc<dyn ImageFetcher>,
    watch: Option<Sender<(String, LocalImage)>>,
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
            watch: None,
        })
    }

    /// Watch files independently of the SQL project watcher. A mark can name a file
    /// outside the project or in a directory that does not exist yet. Check metadata
    /// off the UI thread, sleeping until the first local request.
    pub(crate) fn window(ctx: &eframe::egui::Context) -> Result<(Self, Arc<Images>), String> {
        let mut fetcher = Self::new()?;
        let (send, requests) = channel();
        fetcher.watch = Some(send);
        let images = Arc::new(Images::new(ctx, fetcher.options()));
        let window = Arc::downgrade(&images);
        let files = fetcher.files.clone();
        std::thread::Builder::new()
            .name("avenger-image-watch".into())
            .spawn(move || {
                let mut watched = HashMap::new();
                loop {
                    if watched.is_empty() {
                        let Ok((url, before)) = requests.recv() else {
                            return;
                        };
                        watched.insert(url, before);
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    let Some(images) = window.upgrade() else {
                        return;
                    };
                    // A second chart can read the new file before we notice its change.
                    // Compare against the first read so the first chart refreshes too.
                    for (url, before) in requests.try_iter() {
                        watched.entry(url).or_insert(before);
                    }
                    let project = files.read().unwrap_or_else(PoisonError::into_inner).clone();
                    let caches = images.caches();
                    watched.retain(|url, previous| {
                        if !caches.iter().any(|cache| cache.contains(url)) {
                            return false;
                        }
                        let current = LocalImage::at(project.as_deref(), url);
                        if *previous != current {
                            *previous = current;
                            images.invalidate(url);
                        }
                        true
                    });
                }
            })
            .map_err(|error| error.to_string())?;
        Ok((fetcher, images))
    }

    /// The fetcher of the project of `files`.
    pub(crate) fn of(files: &ProjectFiles) -> Result<ProjectImages, String> {
        let images = ProjectImages::new()?;
        images.set_files(files);
        Ok(images)
    }

    /// Reads the paths of files from the data root of `files` from now on, as after the
    /// project opens, and after it opens again, when its manifest can name another data root.
    pub(crate) fn set_files(&self, files: &ProjectFiles) {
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

/// Keep the path even for a missing file. Changing the manifest's data root
/// replaces the dependency even if both files have the same size and timestamp.
#[derive(PartialEq, Eq)]
struct LocalImage {
    path: Option<PathBuf>,
    stamp: Option<FileStamp>,
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    size: u64,
    // An atomic replacement can preserve both length and modification time.
    #[cfg(unix)]
    identity: (u64, i64, i64),
}

impl LocalImage {
    fn at(files: Option<&ProjectFiles>, url: &str) -> Self {
        let path = files
            .and_then(|files| files.data_file_url(url).ok())
            .and_then(|url| url.to_file_path().ok());
        let stamp = path.as_ref().and_then(|path| {
            let metadata = path.metadata().ok()?;
            #[cfg(unix)]
            use std::os::unix::fs::MetadataExt;
            Some(FileStamp {
                modified: metadata.modified().ok()?,
                size: metadata.len(),
                #[cfg(unix)]
                identity: (metadata.ino(), metadata.ctime(), metadata.ctime_nsec()),
            })
        });
        Self { path, stamp }
    }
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
        if let Some(watch) = &self.watch {
            let _ = watch.send((url.to_owned(), LocalImage::at(files.as_deref(), url)));
        }
        let Some(files) = files else {
            return Err(AvengerImageError::Fetcher(format!(
                "no project is open to read the image '{url}' from"
            )));
        };
        // The files of a project of the program are on disk, which reads without a runtime.
        let body = futures::executor::block_on(files.read_data(url))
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
        let images = ProjectImages::new().unwrap();
        let fetch = |url: &str| images.fetch(url, &Validators::default());
        let closed = fetch("logo.png").unwrap_err().to_string();
        assert_eq!(
            closed,
            "no project is open to read the image 'logo.png' from"
        );

        let files = futures::executor::block_on(ProjectFiles::find(root)).unwrap();
        images.set_files(&files);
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
        let (fetcher, images) = ProjectImages::window(&Default::default()).unwrap();
        let open = |data: &str| {
            std::fs::write(
                root.join("avenger.toml"),
                format!("[data]\nroot = '{data}'"),
            )
            .unwrap();
            fetcher.set_files(&futures::executor::block_on(ProjectFiles::find(&root)).unwrap());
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
        let cache = images.caches().remove(0);
        let _lease = cache
            .wait(&[name, url.as_str()], Duration::from_secs(5))
            .unwrap();
        assert!(cache.failure(name).is_some());
        let red = |path| cache.ready(path).map(|image| image.data[0]);
        let arrivals = images.arrivals();
        save(&file, 20);
        until(|| red(name) == Some(20) && red(url.as_str()) == Some(20));
        assert!(images.arrivals() > arrivals && cache.failure(name).is_none());
        save(&file, 40);
        until(|| red(name) == Some(40) && red(url.as_str()) == Some(40));
        std::fs::write(&file, b"broken image").unwrap();
        until(|| cache.failure(name).is_some());
        save(&file, 60);
        until(|| red(name) == Some(60) && red(url.as_str()) == Some(60));
        save(&root.join("other").join(name), 80);
        open("other");
        until(|| red(name) == Some(80));
        assert_eq!(red(url.as_str()), Some(60));
        std::fs::remove_file(&file).unwrap();
        until(|| cache.failure(url.as_str()).is_some());
        assert_eq!(red(name), Some(80));
    }
}
