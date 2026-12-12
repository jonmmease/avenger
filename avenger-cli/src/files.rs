//! Select files by their roles in the nearest project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use avenger_sql_project::{find_root, ProjectError, ProjectFiles, Role};

/// The files of one project that a command reads.
pub struct ProjectSelection {
    /// The root of the project on disk.
    pub root: PathBuf,
    pub files: ProjectFiles,
    /// The selected files, by their paths relative to the root, with their roles, in the order
    /// of their paths.
    pub paths: Vec<(String, Role)>,
}

/// What a path selects in its project: every file under a directory, by the directory's path
/// relative to the root, or one file.
enum Target {
    Directory(String),
    File(String),
}

/// Group explicit targets by project. Never search descendants for a manifest.
pub async fn select(paths: &[PathBuf]) -> Result<Vec<ProjectSelection>, String> {
    let paths = match paths.is_empty() {
        true => vec![std::env::current_dir().map_err(|error| error.to_string())?],
        false => paths.to_vec(),
    };
    let mut targets: BTreeMap<PathBuf, Vec<Target>> = BTreeMap::new();
    for path in &paths {
        let canonical =
            std::fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let directory = canonical.is_dir();
        let root = find_root(&canonical)
            .ok_or_else(|| ProjectError::NotInProject(canonical.clone()).to_string())?;
        let relative = relative(&root, &canonical).unwrap_or_default();
        let target = if directory {
            Target::Directory(relative)
        } else {
            Target::File(relative)
        };
        targets.entry(root).or_default().push(target);
    }
    let mut projects = Vec::new();
    for (root, targets) in targets {
        let files = (ProjectFiles::find(&root).await)
            .map_err(|error| format!("{}: {error}", root.display()))?;
        let mut selected: BTreeMap<String, Role> = BTreeMap::new();
        for target in targets {
            match target {
                Target::Directory(directory) => {
                    for path in files.files() {
                        let under = directory.is_empty()
                            || path
                                .strip_prefix(&directory)
                                .is_some_and(|rest| rest.starts_with('/'));
                        if let (true, Ok(Some(role))) = (under, files.manifest().role(path)) {
                            selected.insert(path.clone(), role);
                        }
                    }
                }
                Target::File(path) => match files.manifest().role(&path) {
                    Ok(Some(role)) => {
                        selected.insert(path, role);
                    }
                    _ => {
                        return Err(format!(
                            "{}: not a script, a module, a document, or a stylesheet of the \
                             project at {}",
                            root.join(&path).display(),
                            root.display()
                        ))
                    }
                },
            }
        }
        projects.push(ProjectSelection {
            root,
            files,
            paths: selected.into_iter().collect(),
        });
    }
    Ok(projects)
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let names: Option<Vec<&str>> = (path.strip_prefix(root).ok()?.components())
        .map(|component| component.as_os_str().to_str())
        .collect();
    Some(names?.join("/"))
}
