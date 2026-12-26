//! The styles of a view: the project's stylesheets, which a view loads once, and
//! `avenger_style::chart_cascade` of them, the color scheme's background, and the view's
//! transparency, as the CLI styles its images.

use std::{collections::BTreeMap, sync::Arc};

use avenger_style::{
    chart_cascade, resolve_import, Cascade, ColorScheme, Loaded, ParseOptions, Severity, Sheet,
    SourceId, StylesheetScope,
};
use serde::{Deserialize, Serialize};

/// A module-level or component-level default stylesheet entry carried in [`ProjectStyles`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentStyle {
    pub module: Option<String>,
    pub component: Option<String>,
    #[serde(default)]
    pub is_tool: bool,
    pub entry: String,
}

/// A project's stylesheets, as the page gives them: the path of the entry stylesheet, optional
/// module/component default stylesheets, and the text of each stylesheet by its path relative to
/// the project's root. The entry stylesheet imports the others by paths relative to itself, as a
/// project's stylesheets do.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ProjectStyles {
    pub entry: String,
    #[serde(default)]
    pub components: Vec<ComponentStyle>,
    pub files: BTreeMap<String, String>,
}

/// Parsed module/component default stylesheets alongside the optional author entry stylesheet.
#[derive(Clone, Debug, Default)]
pub struct LoadedStyles {
    pub components: Vec<Sheet>,
    pub author: Option<Sheet>,
}

/// A diagnostic of a project's stylesheet, at a line and a column of its file, both from 1. The
/// column counts characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PageDiagnostic {
    pub severity: &'static str,
    pub message: String,
    pub file: String,
    pub line: u32,
    pub column: u32,
}

/// The cascade of the base stylesheet, module/component default stylesheets, the rule of a
/// `transparent` view, and the project's author stylesheet, for a reader who prefers `scheme`.
pub fn cascade(
    styles: Option<&LoadedStyles>,
    scheme: ColorScheme,
    transparent: bool,
) -> Arc<Cascade> {
    let components = styles
        .map(|s| s.components.as_slice())
        .unwrap_or(&[]);
    let author = styles.and_then(|s| s.author.as_ref());
    chart_cascade(scheme.background(), transparent, components, author)
}

/// The entry stylesheet and component stylesheets of `project` with their imports, and the
/// diagnostics of the project's files.
/// Its rules that parse apply, and its imports read its other files and the `std:` stylesheets,
/// since the library fetches no stylesheets.
pub fn load(project: &ProjectStyles) -> (LoadedStyles, Vec<PageDiagnostic>) {
    let paths: Vec<&String> = project.files.keys().collect();
    let source = |path: &str| (paths.iter()).position(|known| known.as_str() == path);
    let mut found = Vec::new();
    let mut extra_diagnostics = Vec::new();
    let mut components = Vec::new();
    for entry in &project.components {
        let scope = match &entry.component {
            None => {
                let Some(module) = entry.module.clone() else {
                    extra_diagnostics.push(PageDiagnostic {
                        severity: "error",
                        message: "module stylesheet entry is missing `module`".to_string(),
                        file: entry.entry.clone(),
                        line: 1,
                        column: 1,
                    });
                    continue;
                };
                StylesheetScope::Module { module }
            }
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
        let mut loader = |url: &str, base: Option<&str>| -> Result<Loaded, String> {
            let path = resolve_import(url, base.unwrap_or(&entry.entry))?;
            let (index, text) = (source(&path).zip(project.files.get(&path)))
                .ok_or_else(|| format!("the project has no stylesheet '{path}'"))?;
            Ok(Loaded {
                url: path,
                source: SourceId(index as u32),
                text: text.clone(),
            })
        };
        let text = project
            .files
            .get(&entry.entry)
            .cloned()
            .unwrap_or_default();
        let entry_source = SourceId(source(&entry.entry).unwrap_or(paths.len()) as u32);
        let (sheet, diags) =
            Sheet::load(&text, Some(&entry.entry), entry_source, options, &mut loader);
        found.extend(diags);
        components.push(sheet);
    }
    let author = if project.entry.is_empty() {
        None
    } else {
        let options = ParseOptions {
            allow_import: true,
            ..Default::default()
        };
        let mut loader = |url: &str, base: Option<&str>| -> Result<Loaded, String> {
            let path = resolve_import(url, base.unwrap_or(&project.entry))?;
            let (index, text) = (source(&path).zip(project.files.get(&path)))
                .ok_or_else(|| format!("the project has no stylesheet '{path}'"))?;
            Ok(Loaded {
                url: path,
                source: SourceId(index as u32),
                text: text.clone(),
            })
        };
        let entry_text = project
            .files
            .get(&project.entry)
            .cloned()
            .unwrap_or_default();
        let entry_source = SourceId(source(&project.entry).unwrap_or(paths.len()) as u32);
        let (sheet, diags) = Sheet::load(
            &entry_text,
            Some(&project.entry),
            entry_source,
            options,
            &mut loader,
        );
        found.extend(diags);
        Some(sheet)
    };
    let mut diagnostics: Vec<PageDiagnostic> = extra_diagnostics;
    diagnostics.extend((found.into_iter()).filter_map(|diagnostic| {
        let path = paths.get(diagnostic.span.source.0 as usize)?;
        let (line, column) = line_column(&project.files[*path], diagnostic.span.start);
        Some(PageDiagnostic {
            severity: match diagnostic.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            },
            message: diagnostic.message,
            file: (*path).clone(),
            line,
            column,
        })
    }));
    (LoadedStyles { components, author }, diagnostics)
}

/// The line and the column, both from 1, of the byte `offset` of `text`.
fn line_column(text: &str, offset: usize) -> (u32, u32) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let start = before.rfind('\n').map_or(0, |newline| newline + 1);
    let column = before[start..].chars().count() + 1;
    (line as u32, column as u32)
}
