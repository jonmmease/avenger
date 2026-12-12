//! The entry stylesheet of a project and the stylesheets that it imports.

use std::collections::{BTreeMap, BTreeSet};

use avenger_sql_syntax::TextRange;
use avenger_style::{
    resolve_import, Diagnostic, Loaded, ParseOptions, Sheet, SourceId, Stylesheet,
};

use crate::{
    manifest::ManifestError,
    project::{ProjectError, ProjectFiles},
};

/// The entry stylesheet of a project, loaded with its imports.
#[derive(Clone, Debug)]
pub struct ProjectStylesheet {
    /// The generated entry point when a script adds imports. The web reader
    /// loads this same CSS and follows the same relative imports.
    pub script_entry: Option<(String, String)>,
    /// The entry stylesheet and the stylesheets that it imports, or `None` when the manifest
    /// names no entry stylesheet and the project has no file at its default path, and so no
    /// stylesheet of its own.
    pub sheet: Option<Sheet>,
    /// The diagnostics of the entry stylesheet and of the stylesheets that it imports, each at
    /// the spans of its own source, whose id is the position of its file in `sources`.
    pub diagnostics: Vec<Diagnostic>,
    /// The paths of the sources: the project's stylesheets, in the order of
    /// [`ProjectFiles::stylesheets`].
    pub sources: Vec<String>,
    /// The stylesheets of the project that the entry stylesheet does not reach through its
    /// imports, which apply to no chart and which the load does not read, in the order of their
    /// paths. Without an entry stylesheet, this is every stylesheet.
    pub unreached: Vec<String>,
}

/// A cascade with its SQL source locations, retained only while checking it.
pub struct CheckedStyles {
    pub stylesheet: ProjectStylesheet,
    /// Errors on the SQL string literal, distinct from errors in a CSS file.
    pub import_errors: Vec<(TextRange, String)>,
    /// One SQL import that reaches each stylesheet, for SQL-only editors.
    pub origins: BTreeMap<String, TextRange>,
}

impl CheckedStyles {
    /// Rendering a script with a partial cascade would silently change its appearance.
    pub fn for_render(self) -> Result<ProjectStylesheet, ProjectError> {
        if let Some((_, error)) = self.import_errors.first() {
            return Err(ProjectError::Style(error.clone()));
        }
        if self.stylesheet.script_entry.is_some() {
            if let Some(d) = self.stylesheet.diagnostics.iter().find(|d| d.is_error()) {
                let file = self.stylesheet.path(d.span.source).unwrap_or("stylesheet");
                return Err(ProjectError::Style(format!("{file}: {}", d.message)));
            }
        }
        Ok(self.stylesheet)
    }
}

impl ProjectStylesheet {
    /// The path of the file of the source `source`.
    pub fn path(&self, source: SourceId) -> Option<&str> {
        self.sources.get(source.0 as usize).map(String::as_str)
    }
}

impl ProjectFiles {
    /// Loads the entry stylesheet, the file that the manifest names under the styles root, with
    /// `Sheet::load` and its imports through the file source.
    /// An import is a path relative to the stylesheet that holds it, of a `.css` file of the
    /// project, or a standard stylesheet such as `std:base.css`. An import that does not load,
    /// that leaves the project, or that imports itself through other stylesheets is an error
    /// at the span of its URL. The load reads the stylesheets that the entry stylesheet reaches
    /// through its imports, and no other. A failure to read the entry stylesheet is the error,
    /// and so is an entry stylesheet that the manifest names and the project lacks, an error of
    /// the manifest at its value.
    pub async fn load_stylesheet(&self) -> Result<ProjectStylesheet, ProjectError> {
        Ok(self.check_styles(vec![]).await?.stylesheet)
    }

    /// CSS files outside the union of the default and every script's import tree.
    /// Callers that publish one page use that script's `unreached` list instead.
    pub async fn unreached_stylesheets(
        &self,
        analysis: &crate::Analysis,
    ) -> Result<Vec<String>, ProjectError> {
        let mut seen = BTreeSet::new();
        let imports = analysis
            .project()
            .files()
            .filter_map(|path| analysis.project().document(path))
            .flat_map(|doc| avenger_sql::analysis::stylesheet_imports(&doc.root()))
            .filter(|(url, _)| seen.insert(url.clone()))
            .collect();
        Ok(self.check_styles(imports).await?.stylesheet.unreached)
    }

    /// Loads only the sheets of this document. The default comes first.
    pub async fn load_script_styles(
        &self,
        script: &str,
    ) -> Result<ProjectStylesheet, ProjectError> {
        let imports =
            avenger_sql::analysis::stylesheet_imports(&avenger_sql_syntax::parse(script).syntax());
        self.check_styles(imports).await?.for_render()
    }

    /// Check all imports in document order, retaining repeats in the cascade.
    /// Invalid imports are reported alongside diagnostics in reachable CSS.
    pub async fn check_styles(
        &self,
        imports: Vec<(String, TextRange)>,
    ) -> Result<CheckedStyles, ProjectError> {
        let mut import_errors = vec![];
        let mut origins = BTreeMap::new();
        let mut entry_ranges = vec![];
        let sources = self.stylesheets().to_vec();
        let style = &self.manifest().style;
        let default = style.entry();
        let index = sources.iter().position(|path| path == &default);
        if index.is_none() && style.range.is_some() {
            return Err(ProjectError::Manifest(ManifestError {
                message: format!("the project has no entry stylesheet '{default}'"),
                range: style.range.clone(),
                line: style.line,
            }));
        }
        let (entry_path, entry_index, entry_text, script_entry) = if imports.is_empty() {
            let Some(i) = index else {
                return Ok(CheckedStyles {
                    import_errors,
                    origins,
                    stylesheet: ProjectStylesheet {
                        script_entry: None,
                        sheet: None,
                        diagnostics: vec![],
                        unreached: sources.clone(),
                        sources,
                    },
                });
            };
            let text = self.source().read_text(&default).await?;
            (default, i, text, None)
        } else {
            // Use one entry point so that repeated imports keep their positions
            // and native and page loads use the same cascade.
            let mut paths = Vec::new();
            if index.is_some() {
                paths.push((default, None))
            }
            for (url, range) in imports {
                let path = avenger_style::stylesheet_path(&url).and_then(|relative| {
                    if relative.starts_with("std:") {
                        return Ok(relative);
                    }
                    let path = crate::path::join_root(&style.root, &relative);
                    if path.chars().any(char::is_control) || !sources.contains(&path) {
                        return Err("file missing under the styles root".into());
                    }
                    Ok(path)
                });
                match path {
                    Ok(path) => {
                        origins.entry(path.clone()).or_insert(range);
                        paths.push((path, Some(range)));
                    }
                    Err(why) => import_errors.push((
                        range,
                        format!("IMPORT STYLESHEET '{url}' at {range:?}: {why}"),
                    )),
                }
            }
            let mut css = String::new();
            for (path, range) in paths {
                if path.chars().any(char::is_control) {
                    return Err(ProjectError::Style(
                        "Invalid character in stylesheet path".into(),
                    ));
                }
                css.push_str(&format!(
                    "@import \"{}\";\n",
                    path.replace('\\', "\\\\").replace('"', "\\\"")
                ));
                entry_ranges.push((css.len(), range));
            }
            let mut path = "__avenger_imports.css".to_string();
            while sources.contains(&path) {
                path.insert(0, '_');
            }
            (path.clone(), sources.len(), css.clone(), Some((path, css)))
        };
        let entry = &entry_path;
        let options = ParseOptions {
            allow_import: true,
            ..Default::default()
        };
        let indices: BTreeMap<&str, usize> = (sources.iter().enumerate())
            .map(|(index, path)| (path.as_str(), index))
            .collect();
        // The text of each stylesheet that the entry stylesheet reaches through its imports, or
        // why it does not read, by path, read before the load, whose loader does not await.
        let mut texts = BTreeMap::from([(entry.clone(), Ok(entry_text.clone()))]);
        let mut pending = vec![(entry.clone(), entry_text.clone())];
        while let Some((path, text)) = pending.pop() {
            let (stylesheet, _) = Stylesheet::parse(&text, SourceId(0), options);
            for import in &stylesheet.imports {
                let Ok(import) = resolve_import(&import.url, &path) else {
                    continue;
                };
                if let Some(&range) = origins.get(&path) {
                    origins.entry(import.clone()).or_insert(range);
                }
                if texts.contains_key(&import) || !indices.contains_key(import.as_str()) {
                    continue;
                }
                let text = self.source().read_text(&import).await;
                let text = text.map_err(|error| error.to_string());
                if let Ok(text) = &text {
                    pending.push((import.clone(), text.clone()));
                }
                texts.insert(import, text);
            }
        }
        let mut reached = BTreeSet::new();
        let mut loader = |url: &str, base: Option<&str>| -> Result<Loaded, String> {
            let path = resolve_import(url, base.unwrap_or(entry))?;
            let index = (indices.get(path.as_str()))
                .ok_or_else(|| format!("the project has no stylesheet '{path}'"))?;
            let text = (texts.get(&path))
                .ok_or_else(|| format!("the stylesheet '{path}' was not read"))?
                .clone()?;
            reached.insert(path.clone());
            Ok(Loaded {
                url: path,
                source: SourceId(*index as u32),
                text,
            })
        };
        let (sheet, mut diagnostics) = Sheet::load(
            &entry_text,
            Some(entry),
            SourceId(entry_index as u32),
            options,
            &mut loader,
        );
        let unreached = (sources.iter())
            .filter(|path| *path != entry && !reached.contains(*path))
            .cloned()
            .collect();
        if script_entry.is_some() {
            // A file may disappear between discovery and reading. Never
            // expose a span in the synthetic entry point to the caller.
            for d in diagnostics
                .iter()
                .filter(|d| d.span.source.0 as usize == entry_index)
            {
                let Some((_, Some(range))) =
                    entry_ranges.iter().find(|(end, _)| d.span.start < *end)
                else {
                    return Err(ProjectError::Style(d.message.clone()));
                };
                import_errors.push((*range, d.message.clone()));
            }
            diagnostics.retain(|d| d.span.source.0 as usize != entry_index);
        }
        Ok(CheckedStyles {
            import_errors,
            origins,
            stylesheet: ProjectStylesheet {
                script_entry,
                sheet: Some(sheet),
                diagnostics,
                sources,
                unreached,
            },
        })
    }
}
