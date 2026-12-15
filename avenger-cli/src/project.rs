use std::path::{Path, PathBuf};

use avenger_sql_project::{find_root, Analysis, LoadState, Loader, ProjectFiles};
use datafusion::prelude::SessionContext;

/// A project, loaded.
pub(crate) struct Opened {
    /// The root of the project on disk.
    pub root: PathBuf,
    pub files: ProjectFiles,
    pub analysis: Analysis,
    pub loader: Loader,
    pub state: LoadState,
}

/// The analysis of `files` and their loader, with the modules loaded and the analysis in
/// step with the load.
pub(crate) async fn load_files(
    files: &ProjectFiles,
    session: SessionContext,
) -> Result<(Analysis, Loader, LoadState), String> {
    let mut analysis = Analysis::new(files).await.map_err(|e| e.to_string())?;
    let (loader, state) =
        (Loader::load(files.clone(), session).await).map_err(|e| e.to_string())?;
    analysis.apply(&state);
    Ok((analysis, loader, state))
}

/// Supply the file schemas and read errors for a script or the joined cells of a document.
/// This does not execute the chart queries.
pub(crate) async fn read_chart_files(
    analysis: &mut Analysis,
    loader: &Loader,
    path: &str,
) -> Result<(), String> {
    if let Some(text) = analysis.chart_input(path) {
        let state = loader
            .read_chart_files(path, text)
            .await
            .map_err(|e| format!("{path}: {e}"))?;
        analysis.apply(&state);
    }
    Ok(())
}

/// Opens the project of `path`, a file or a directory in it, or of the current directory
/// without one, and loads it.
pub(crate) async fn open(path: Option<&Path>) -> Result<Opened, String> {
    let path = match path {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().map_err(|error| error.to_string())?,
    };
    let canonical =
        std::fs::canonicalize(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let root = find_root(&canonical).ok_or_else(|| {
        avenger_sql_project::ProjectError::NotInProject(canonical.clone()).to_string()
    })?;
    let files =
        (ProjectFiles::find(&root).await).map_err(|e| format!("{}: {e}", root.display()))?;
    let (analysis, loader, state) =
        load_files(&files, crate::execution_session(Default::default()))
            .await
            .map_err(|e| format!("{}: {e}", root.display()))?;
    Ok(Opened {
        root,
        files,
        analysis,
        loader,
        state,
    })
}

/// The chart scripts of `files` and the cells with values of the documents of `analysis`, as
/// `doc.av.qmd#NUMBER`.
pub(crate) fn targets(files: &ProjectFiles, analysis: &Analysis) -> Vec<String> {
    let mut targets: Vec<String> = files.chart_scripts().to_vec();
    for (document, qmd) in analysis.documents() {
        let statements = crate::cells::statements(qmd);
        targets.extend(
            (0..qmd.cells.len())
                .filter(|index| crate::cells::value(&statements, *index).is_some())
                .map(|index| format!("{document}#{}", index + 1)),
        );
    }
    targets
}
