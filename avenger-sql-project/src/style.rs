//! The entry stylesheet of a project and the stylesheets that it imports.

use std::collections::{BTreeMap, BTreeSet};

use avenger_sql::analysis::ComponentStylesheet;
use avenger_sql::catalog::same_path;
use avenger_sql_syntax::TextRange;
use avenger_style::{
    resolve_import, Diagnostic, Loaded, ParseOptions, Sheet, SourceId, Stylesheet, StylesheetScope,
    STD_COMPONENT,
};

use crate::{
    manifest::ManifestError,
    project::{ProjectError, ProjectFiles},
};

/// A loaded module-level or component-level default stylesheet and its cascade identity.
#[derive(Clone, Debug)]
pub struct LoadedComponentSheet {
    /// Defining module path in ASCII lowercase, or `None` for script-local definitions.
    pub module: Option<String>,
    /// Lowercase component or tool declaration name, or `None` for module-level sheets.
    pub component: Option<String>,
    /// Whether `component` is a `CREATE TOOL` definition.
    pub is_tool: bool,
    /// Project-relative `.css` path, or an embedded stdlib identifier such as
    /// `"std:avenger.controls/controls/common.css"`.
    pub entry: String,
    /// Embedded CSS text when this sheet belongs to a standard-library module.
    pub embedded: Option<String>,
    /// The parsed stylesheet with its `@import` tree.
    pub sheet: Sheet,
}

/// The entry stylesheet of a project, loaded with its imports.
#[derive(Clone, Debug)]
pub struct ProjectStylesheet {
    /// The generated entry point when a script adds imports. The web reader
    /// loads this same CSS and follows the same relative imports.
    pub script_entry: Option<(String, String)>,
    /// Module-level and component-level default stylesheets, in `Origin::Component` cascade order.
    pub component_sheets: Vec<LoadedComponentSheet>,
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

    /// The parsed module and component sheets in `Origin::Component` cascade order.
    pub fn components(&self) -> impl Iterator<Item = &Sheet> {
        self.component_sheets.iter().map(|entry| &entry.sheet)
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

    /// CSS files outside the union of the default, every script's import tree, and every
    /// module or component stylesheet declared in the project.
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
        let mut components = Vec::new();
        let mut seen_components = BTreeSet::new();
        for path in analysis.project().files() {
            let Some(doc) = analysis.project().document(path) else {
                continue;
            };
            for (decl_path, entry) in self.declared_component_stylesheets(path, &doc.root()) {
                let key = (
                    entry.module.clone(),
                    entry.component.clone(),
                    entry.is_tool,
                    entry.path.clone(),
                );
                if seen_components.insert(key) {
                    components.push((decl_path, entry));
                }
            }
        }
        Ok(self
            .check_styles_with_components(imports, components)
            .await?
            .stylesheet
            .unreached)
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

    /// Collects module-level and component/tool-level stylesheets declared in the syntax tree of
    /// `path`, with their SQL option ranges for diagnostics.
    pub fn declared_component_stylesheets(
        &self,
        path: &str,
        root: &avenger_sql_syntax::SyntaxNode,
    ) -> Vec<(Option<String>, ComponentStylesheet)> {
        let mut components = Vec::new();
        let module_names = self
            .modules()
            .iter()
            .find(|m| m.path == path)
            .map(|m| m.names.join(".").to_ascii_lowercase());
        if let (Some(mod_name), Some((css_path, range))) = (
            module_names.as_ref(),
            avenger_sql::analysis::module_stylesheet(root),
        ) {
            components.push((
                Some(path.to_string()),
                ComponentStylesheet {
                    module: Some(mod_name.clone()),
                    component: None,
                    is_tool: false,
                    path: css_path,
                    range: Some(range),
                },
            ));
        }
        for (name, is_tool, css_path, range) in
            avenger_sql::analysis::declared_component_stylesheets(root)
        {
            components.push((
                Some(path.to_string()),
                ComponentStylesheet {
                    module: module_names.clone(),
                    component: Some(name.to_ascii_lowercase()),
                    is_tool,
                    path: css_path,
                    range: Some(range),
                },
            ));
        }
        components
    }

    /// Loads and checks the module-level and component/tool-level stylesheets declared in `path`.
    pub async fn load_declared_styles(
        &self,
        path: &str,
        analysis: &crate::Analysis,
    ) -> Result<CheckedStyles, ProjectError> {
        let Some(doc) = analysis.project().document(path) else {
            return self.check_styles_with_components(Vec::new(), Vec::new()).await;
        };
        let components = self.declared_component_stylesheets(path, &doc.root());
        self.check_styles_with_components(Vec::new(), components)
            .await
    }

    /// Loads the author imports and used module/component default stylesheets for `path`.
    pub async fn load_document_styles(
        &self,
        path: &str,
        analysis: &crate::Analysis,
    ) -> Result<CheckedStyles, ProjectError> {
        let Some(doc) = analysis.project().document(path) else {
            return self.check_styles(Vec::new()).await;
        };
        let imports = avenger_sql::analysis::stylesheet_imports(&doc.root());
        let components = doc
            .analysis()
            .map(|a| {
                a.component_stylesheets
                    .iter()
                    .cloned()
                    .map(|entry| (Some(path.to_string()), entry))
                    .collect()
            })
            .unwrap_or_default();
        self.check_styles_with_components(imports, components).await
    }

    /// Check all imports in document order, retaining repeats in the cascade.
    /// Invalid imports are reported alongside diagnostics in reachable CSS.
    pub async fn check_styles(
        &self,
        imports: Vec<(String, TextRange)>,
    ) -> Result<CheckedStyles, ProjectError> {
        self.check_styles_with_components(imports, Vec::new()).await
    }

    /// Check author imports together with module-level and component-level default stylesheets.
    /// Each entry pairs an optional declaring project-relative path (used for script-local
    /// component sheets) with its `ComponentStylesheet`.
    pub async fn check_styles_with_components(
        &self,
        imports: Vec<(String, TextRange)>,
        components: Vec<(Option<String>, ComponentStylesheet)>,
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
                let mut reached = BTreeSet::new();
                let mut component_diagnostics = Vec::new();
                let component_sheets = self
                    .load_component_sheets(
                        &sources,
                        components,
                        &mut reached,
                        &mut component_diagnostics,
                        &mut import_errors,
                        &mut origins,
                    )
                    .await;
                let unreached = sources
                    .iter()
                    .filter(|path| !reached.contains(*path))
                    .cloned()
                    .collect();
                return Ok(CheckedStyles {
                    import_errors,
                    origins,
                    stylesheet: ProjectStylesheet {
                        script_entry: None,
                        component_sheets,
                        sheet: None,
                        diagnostics: component_diagnostics,
                        unreached,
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
            let (stylesheet, _) = Stylesheet::parse(&text, SourceId(0), options.clone());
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
        let component_sheets = self
            .load_component_sheets(
                &sources,
                components,
                &mut reached,
                &mut diagnostics,
                &mut import_errors,
                &mut origins,
            )
            .await;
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
                component_sheets,
                sheet: Some(sheet),
                diagnostics,
                sources,
                unreached,
            },
        })
    }

    async fn load_component_sheets(
        &self,
        sources: &[String],
        components: Vec<(Option<String>, ComponentStylesheet)>,
        reached: &mut BTreeSet<String>,
        diagnostics: &mut Vec<Diagnostic>,
        import_errors: &mut Vec<(TextRange, String)>,
        origins: &mut BTreeMap<String, TextRange>,
    ) -> Vec<LoadedComponentSheet> {
        let indices: BTreeMap<&str, usize> = sources
            .iter()
            .enumerate()
            .map(|(index, path)| (path.as_str(), index))
            .collect();
        let mut loaded = Vec::new();
        for (script_path, entry) in components {
            let scope = match &entry.component {
                None => StylesheetScope::Module {
                    module: entry.module.clone().expect("module sheet has a module name"),
                },
                Some(type_name) => StylesheetScope::Component {
                    is_tool: entry.is_tool,
                    module: entry.module.clone(),
                    type_name: type_name.clone(),
                },
            };
            let options = ParseOptions {
                allow_import: true,
                scope: Some(scope),
                ..Default::default()
            };
            // Standard-library module and component stylesheets are embedded in avenger-sql.
            if let Some(mod_name) = &entry.module {
                let names: Vec<String> = mod_name.split('.').map(str::to_string).collect();
                if avenger_sql::library::standard::is_standard(&names) {
                    let Some(text) =
                        avenger_sql::library::standard::stylesheet(&names, &entry.path)
                    else {
                        let range = entry.range.unwrap_or_default();
                        import_errors.push((
                            range,
                            format!(
                                "Standard stylesheet '{}' not found in module '{mod_name}'",
                                entry.path
                            ),
                        ));
                        continue;
                    };
                    let mut no_files =
                        |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
                    let (sheet, diags) =
                        Sheet::load(text, None, STD_COMPONENT, options, &mut no_files);
                    debug_assert!(diags.is_empty(), "{diags:#?}");
                    let std_entry = format!("std:{mod_name}/{}", entry.path);
                    loaded.push(LoadedComponentSheet {
                        module: entry.module,
                        component: entry.component,
                        is_tool: entry.is_tool,
                        entry: std_entry,
                        embedded: Some(text.to_string()),
                        sheet,
                    });
                    continue;
                }
            }
            // Project module or script-local stylesheet: resolve relative to the declaring file.
            let base = match &entry.module {
                Some(mod_name) => {
                    let names: Vec<String> = mod_name.split('.').map(str::to_string).collect();
                    self.modules()
                        .iter()
                        .find(|m| same_path(&m.names, &names))
                        .map(|m| m.path.as_str())
                }
                None => script_path.as_deref(),
            };
            let Some(base) = base else {
                continue;
            };
            let resolved = match resolve_import(&entry.path, base) {
                Ok(path) => path,
                Err(why) => {
                    let range = entry.range.unwrap_or_default();
                    import_errors.push((
                        range,
                        format!("stylesheet '{}': {why}", entry.path),
                    ));
                    continue;
                }
            };
            let Some(&entry_index) = indices.get(resolved.as_str()) else {
                let range = entry.range.unwrap_or_default();
                import_errors.push((
                    range,
                    format!("stylesheet '{resolved}' not found in the project"),
                ));
                continue;
            };
            let entry_text = match self.source().read_text(&resolved).await {
                Ok(text) => text,
                Err(error) => {
                    let range = entry.range.unwrap_or_default();
                    import_errors.push((range, format!("stylesheet '{resolved}': {error}")));
                    continue;
                }
            };
            if let Some(range) = entry.range {
                origins.entry(resolved.clone()).or_insert(range);
            }
            let mut texts = BTreeMap::from([(resolved.clone(), Ok(entry_text.clone()))]);
            let mut pending = vec![(resolved.clone(), entry_text.clone())];
            while let Some((path, text)) = pending.pop() {
                let (stylesheet, _) = Stylesheet::parse(&text, SourceId(0), options.clone());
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
                    let text = self
                        .source()
                        .read_text(&import)
                        .await
                        .map_err(|error| error.to_string());
                    if let Ok(text) = &text {
                        pending.push((import.clone(), text.clone()));
                    }
                    texts.insert(import, text);
                }
            }
            reached.insert(resolved.clone());
            let mut loader = |url: &str, current: Option<&str>| -> Result<Loaded, String> {
                let path = resolve_import(url, current.unwrap_or(&resolved))?;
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
            let (sheet, diags) = Sheet::load(
                &entry_text,
                Some(&resolved),
                SourceId(entry_index as u32),
                options,
                &mut loader,
            );
            diagnostics.extend(diags);
            loaded.push(LoadedComponentSheet {
                module: entry.module,
                component: entry.component,
                is_tool: entry.is_tool,
                entry: resolved,
                embedded: None,
                sheet,
            });
        }
        loaded
    }
}
