//! The files of a project by their roles.

use avenger_sql::{
    catalog::same_path,
    data::{resolve_uri, uri_kind, UriKind},
};
use bytes::Bytes;
use url::Url;

use crate::{
    manifest::{Manifest, ManifestError, Role, RoleConflict, MANIFEST},
    source::{FileSource, Listing, Skipped, SourceError},
};

/// The files of a project: its manifest, its file source, and the paths of its files by role,
/// each in the order of the paths.
#[derive(Clone, Debug)]
pub struct ProjectFiles {
    manifest: Manifest,
    source: FileSource,
    files: Vec<String>,
    nested: Vec<String>,
    data_scripts: Vec<String>,
    chart_scripts: Vec<String>,
    modules: Vec<ModuleFile>,
    stylesheets: Vec<String>,
    documents: Vec<String>,
    skipped: Vec<Skipped>,
}

/// A module of a project: a `.av.sql` file under the modules root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleFile {
    pub path: String,
    /// The module path that `IMPORT MODULE` names: `a/b.av.sql` under the root is `["a", "b"]`.
    pub names: Vec<String>,
}

/// A module whose module path is not its own.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModuleConflict {
    /// Two modules of one module path: a module path ignores case, as `IMPORT MODULE` does, so
    /// `Geo.av.sql` and `geo.av.sql` are the same module.
    #[error("the modules '{path}' and '{other}' have the same module path, which ignores case")]
    SamePath {
        path: String,
        /// The module whose path comes first.
        other: String,
    },
    /// A module under `avenger`, whose module paths are those of the standard library.
    #[error(
        "the module '{path}' has a module path that starts with avenger, which names the modules \
         of the standard library"
    )]
    Standard { path: String },
}

/// Why a project does not open or load.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("the project has no {MANIFEST} at its root")]
    NoManifest,
    /// A path on disk with no manifest in its directory or the directories above it.
    #[cfg(not(target_arch = "wasm32"))]
    #[error("no {MANIFEST} in '{}' or the directories above it", .0.display())]
    NotInProject(std::path::PathBuf),
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    Source(#[from] SourceError),
    /// The files that have two roles, in the order of their paths.
    #[error("{}", (.0.iter()).map(ToString::to_string).collect::<Vec<_>>().join("\n"))]
    Roles(Vec<RoleConflict>),
    /// The modules whose module paths are those of earlier modules or of the standard library,
    /// in the order of their paths.
    #[error("{}", (.0.iter()).map(ToString::to_string).collect::<Vec<_>>().join("\n"))]
    Modules(Vec<ModuleConflict>),
    /// A session that the project can't load into, such as one whose query planner avenger-sql
    /// can't replace.
    #[error(transparent)]
    Session(datafusion::common::DataFusionError),
    /// A path to reload that is neither a data script nor a module of the project.
    #[error("'{0}' is neither a data script nor a module of the project")]
    NotScript(String),
}

impl ProjectFiles {
    /// The files of `listing` of the project of `manifest` and `source`, paths relative to its
    /// root, by the roles that the manifest gives them. The error is [`ProjectError::Roles`],
    /// the files that have two roles, or [`ProjectError::Modules`], the modules of one module
    /// path or of the standard library's paths.
    pub fn new(
        manifest: Manifest,
        source: FileSource,
        listing: Listing,
    ) -> Result<ProjectFiles, ProjectError> {
        let Listing {
            paths: mut files,
            skipped,
            nested,
        } = listing;
        files.sort();
        files.dedup();
        let mut project = ProjectFiles {
            manifest,
            source,
            files: Vec::new(),
            data_scripts: Vec::new(),
            chart_scripts: Vec::new(),
            modules: Vec::new(),
            stylesheets: Vec::new(),
            documents: Vec::new(),
            skipped,
            nested,
        };
        let mut conflicts = Vec::new();
        for path in &files {
            match project.manifest.role(path) {
                Ok(Some(Role::DataScript)) => project.data_scripts.push(path.clone()),
                Ok(Some(Role::ChartScript)) => project.chart_scripts.push(path.clone()),
                Ok(Some(Role::Module(names))) => project.modules.push(ModuleFile {
                    path: path.clone(),
                    names,
                }),
                Ok(Some(Role::Stylesheet)) => project.stylesheets.push(path.clone()),
                Ok(Some(Role::Document)) => project.documents.push(path.clone()),
                Ok(None) => {}
                Err(conflict) => conflicts.push(conflict),
            }
        }
        project.files = files;
        if !conflicts.is_empty() {
            return Err(ProjectError::Roles(conflicts));
        }
        let mut conflicts = Vec::new();
        for (index, module) in project.modules.iter().enumerate() {
            let earlier = &project.modules[..index];
            if avenger_sql::library::standard::is_standard(&module.names) {
                conflicts.push(ModuleConflict::Standard {
                    path: module.path.clone(),
                });
            } else if let Some(other) = earlier.iter().find(|m| same_path(&m.names, &module.names))
            {
                conflicts.push(ModuleConflict::SamePath {
                    path: module.path.clone(),
                    other: other.path.clone(),
                });
            }
        }
        match conflicts.is_empty() {
            true => Ok(project),
            false => Err(ProjectError::Modules(conflicts)),
        }
    }

    /// Opens the project of `source`: reads its manifest at the root and lists its files. A
    /// directory of the project that does not list is in [`skipped`](ProjectFiles::skipped).
    pub async fn open(source: FileSource) -> Result<ProjectFiles, ProjectError> {
        let text = match source.read_text(MANIFEST).await {
            Err(SourceError::NotFound(_)) => return Err(ProjectError::NoManifest),
            text => text?,
        };
        let manifest = Manifest::parse_with_name(&text, source.default_name())?;
        let files = source.list("").await?;
        ProjectFiles::new(manifest, source, files)
    }

    /// Opens the project on disk that holds `path`, a file or a directory: the project of the
    /// nearest directory, from `path` up, whose manifest is in it.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn find(path: impl AsRef<std::path::Path>) -> Result<ProjectFiles, ProjectError> {
        let path = path.as_ref();
        let root = find_root(path).ok_or_else(|| ProjectError::NotInProject(path.into()))?;
        ProjectFiles::open(FileSource::directory(root)?).await
    }

    /// Whether the project-relative path belongs to a child project, including
    /// the directory itself. A manifest change refreshes this listing.
    pub fn in_nested_project(&self, path: &str) -> bool {
        self.nested
            .iter()
            .any(|root| path == root || crate::path::strip_root(root, path).is_some())
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn source(&self) -> &FileSource {
        &self.source
    }

    /// The URL of the data root, which ends with `/`, against which
    /// `avenger_sql::data::file_table` resolves the URIs of the project's files, in a data
    /// script, a chart script, a cell of a document, and a module.
    pub fn data_url(&self) -> Url {
        let mut url = self.source.base().clone();
        if let Ok(mut segments) = url.path_segments_mut() {
            let root = self.manifest.data.root.split('/');
            segments
                .pop_if_empty()
                .extend(root.filter(|name| !name.is_empty()))
                .push("");
        }
        url
    }

    /// Resolve a single local resource in this project's store. This also
    /// lets a watcher track a file before it exists.
    pub fn data_file_url(&self, path: &str) -> Result<Url, SourceError> {
        if matches!(uri_kind(path), UriKind::Url) {
            return Err(SourceError::Uri(format!(
                "'{path}' is a URL, where the path of a file from the data root is due"
            )));
        }
        let url = resolve_uri(&self.data_url(), path).map_err(SourceError::Uri)?;
        self.source.check_store(&url)?;
        Ok(url)
    }

    /// The bytes of the file that `path` names from the data root, as a mark names its image:
    /// a path relative to the data root, in which `..` names the parent directory, or an
    /// absolute path of this machine, as `avenger_sql::data::resolve_uri` reads them. A path
    /// that leaves the data root is the file source's to read, as a URI of a table of files is:
    /// a project on disk reads the file, and a project of embedded files reads a file of its
    /// store. A file URL follows the same rules. Other URL schemes are errors.
    pub async fn read_data(&self, path: &str) -> Result<Bytes, SourceError> {
        let url = self.data_file_url(path)?;
        self.source.read_url(&url).await
    }

    /// The paths of the files under the data root, relative to it, which an editor offers in a
    /// URI.
    pub fn data_paths(&self) -> Vec<String> {
        (self.files.iter())
            .filter_map(|path| self.manifest.data.under_root(path))
            .map(str::to_string)
            .collect()
    }

    /// Every file of the project, with a role or without one, such as the manifest and the
    /// data files.
    pub fn files(&self) -> &[String] {
        &self.files
    }

    pub fn data_scripts(&self) -> &[String] {
        &self.data_scripts
    }

    pub fn chart_scripts(&self) -> &[String] {
        &self.chart_scripts
    }

    pub fn modules(&self) -> &[ModuleFile] {
        &self.modules
    }

    /// The module at the module path `names`, which ignores case, as `IMPORT MODULE` does.
    pub fn module(&self, names: &[String]) -> Option<&ModuleFile> {
        (self.modules.iter()).find(|module| same_path(&module.names, names))
    }

    /// The `.css` files that are not data, and the entry stylesheet when the project has it.
    pub fn stylesheets(&self) -> &[String] {
        &self.stylesheets
    }

    /// The Quarto documents, `.av.qmd` files that are not data, whose cells are chart scripts.
    pub fn documents(&self) -> &[String] {
        &self.documents
    }

    /// The directories of the project that the listing of its files skipped, because the file
    /// source fails to list them, in the order of their paths. The files under them are not in
    /// [`files`](ProjectFiles::files).
    pub fn skipped(&self) -> &[Skipped] {
        &self.skipped
    }
}

/// The root of the project on disk that holds `path`, a file or a directory: the nearest
/// directory, from `path` up, that holds the manifest. A path that does not exist, such as that
/// of a file to make, starts from the nearest directory above it that exists.
#[cfg(not(target_arch = "wasm32"))]
pub fn find_root(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let path = (path.ancestors()).find_map(|path| match path.as_os_str().is_empty() {
        true => std::fs::canonicalize(".").ok(),
        false => std::fs::canonicalize(path).ok(),
    })?;
    (path.ancestors())
        .find(|directory| directory.join(MANIFEST).is_file())
        .map(std::path::Path::to_path_buf)
}
