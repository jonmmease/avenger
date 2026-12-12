//! The pipeline of a script: [`sql`] parses it, loads the tables that it names from a session,
//! analyzes it, and plans its last query.

use std::fmt;

use avenger_sql_syntax::{
    ast::{self, AstNode},
    line_column, SyntaxNode,
};

use datafusion::{
    common::{DataFusionError, Result},
    dataframe::DataFrame,
    prelude::SessionContext,
};

use crate::{
    analysis::{analyze, Analysis, Diagnostic, DiagnosticCode, Lifted, Options},
    catalog::{imported_modules, references, Catalog, SessionCatalog},
    library::Library,
};

/// The errors of a script: the errors of its parse, or else of its analysis, each at a range of
/// the text.
#[derive(Clone, Debug)]
pub struct ScriptError {
    pub diagnostics: Vec<Diagnostic>,
    /// The text of the script, for the lines and columns of the messages.
    text: String,
}

impl ScriptError {
    /// The error of the diagnostics `diagnostics` of the script `text`.
    pub fn new(text: &str, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            diagnostics,
            text: text.to_string(),
        }
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, diagnostic) in self.diagnostics.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            let (line, column) = line_column(&self.text, diagnostic.range.start());
            write!(f, "{}", diagnostic.message)?;
            if let Some(help) = &diagnostic.help {
                write!(f, " (help: {help})")?;
            }
            write!(f, " [at {line}:{column}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for ScriptError {}

/// The rows of the last query of the script `text`, as a DataFrame of `ctx`: the tables that the
/// script names come from `ctx`, and each variable that the query reads evaluates first and
/// binds its value. A script with an error returns a [`ScriptError`] of every diagnostic, as
/// [`DataFusionError::External`].
pub async fn sql(ctx: &SessionContext, text: &str) -> Result<DataFrame> {
    sql_with_modules(ctx, text, &|_| None).await
}

/// The rows of the last query of the script `text`, as [`sql`] plans them, with the modules that
/// `modules` gives for its `IMPORT MODULE`s: the text of the module at a path, or `None` for a
/// path without one. A script with its own tables of files, `CREATE EXTERNAL TABLE` and
/// `LOAD DATA ... TEMP TABLE`, is an error at each, since a project runs it, as
/// [`crate::data::ScriptTables`] builds the tables of its files.
pub async fn sql_with_modules(
    ctx: &SessionContext,
    text: &str,
    modules: &dyn Fn(&[String]) -> Option<String>,
) -> Result<DataFrame> {
    sql_with_sources(ctx, text, modules, &[]).await
}

/// Run a script with both SQL module sources and explicit host mounts.
pub async fn sql_with_sources(
    ctx: &SessionContext,
    text: &str,
    modules: &dyn Fn(&[String]) -> Option<String>,
    mounts: &[crate::catalog::ModuleMount],
) -> Result<DataFrame> {
    crate::catalog::ModuleMount::validate(mounts, modules)?;
    let root = script_tree(text)?;
    let catalog = script_catalog(ctx, &root, modules)
        .await?
        .with_mounts(mounts.to_vec());
    session_analysis(text, &root, &catalog)?
        .dataframe(ctx)
        .await
}

/// The tree of the script `text`, or a [`ScriptError`] of the errors of its parse, as
/// [`DataFusionError::External`]. [`sql`] and [`lift`] fail for an error of any statement. A host
/// that runs the statements of a script that have no error, such as a project's loader, takes a
/// [`crate::AnalyzedScript`].
fn script_tree(text: &str) -> Result<SyntaxNode> {
    let parse = avenger_sql_syntax::parse(text);
    // The order of `DECLARE`s is a rule of a script's text, which `check` reports: the script of
    // a Quarto document's cells, whose cells can start with `DECLARE`s, runs as a script.
    let errors: Vec<_> = (parse.diagnostics().iter())
        .filter(|diagnostic| diagnostic.code != avenger_sql_syntax::DiagnosticCode::DeclareOrder)
        .collect();
    if !errors.is_empty() {
        let diagnostics = (errors.into_iter())
            .map(|diagnostic| Diagnostic {
                help: diagnostic.help.clone(),
                fixes: diagnostic.fixes.clone(),
                ..Diagnostic::new(diagnostic.range, diagnostic.message.clone())
            })
            .collect();
        return Err(script_error(text, diagnostics));
    }
    Ok(parse.syntax())
}

/// The script `text` as the script that its lifted calls plan, as [`Analysis::lift`] prints it,
/// with the tables of `ctx`. A script with an error returns a [`ScriptError`] of every diagnostic.
///
/// [`Analysis::lift`]: crate::analysis::Analysis::lift
pub async fn lift(ctx: &SessionContext, text: &str) -> Result<Lifted> {
    lift_with_modules(ctx, text, &|_| None).await
}

/// The script `text` as the script that its lifted calls plan, as [`lift`] prints it, with the
/// modules that `modules` gives for its `IMPORT MODULE`s, as [`sql_with_modules`] takes them.
pub async fn lift_with_modules(
    ctx: &SessionContext,
    text: &str,
    modules: &dyn Fn(&[String]) -> Option<String>,
) -> Result<Lifted> {
    let root = script_tree(text)?;
    let catalog = script_catalog(ctx, &root, modules).await?;
    let analysis = session_analysis(text, &root, &catalog)?;
    Ok(analysis.lift(text).expect("a script without errors lifts"))
}

/// The catalog of the script whose tree is `root`: the tables of `ctx` that it and the modules
/// of its imports name, and those modules, which `modules` gives.
async fn script_catalog(
    ctx: &SessionContext,
    root: &SyntaxNode,
    modules: &dyn Fn(&[String]) -> Option<String>,
) -> Result<SessionCatalog> {
    let references = references(root);
    let imported = imported_modules(&references, modules);
    let mut references = crate::catalog::References::default();
    references.tables.push(crate::catalog::Reference {
        names: vec!["avenger".into(), "events".into()],
        range: root.text_range(),
    });
    Ok((SessionCatalog::load(ctx, &references).await?).with_modules(imported))
}

fn script_error(text: &str, diagnostics: Vec<Diagnostic>) -> DataFusionError {
    DataFusionError::External(Box::new(ScriptError::new(text, diagnostics)))
}

/// The analysis of the script `text`, whose tree is `root`, with the tables of a session that
/// `catalog` holds, or a [`ScriptError`] of its errors, with an error at each of the script's own
/// tables of files, since their URIs are relative to the root of a project, and no URI resolves
/// against the working directory of the process. The error takes the place of the analysis's
/// error that the catalog reads no files, and the other errors of the analysis stay.
fn session_analysis(text: &str, root: &SyntaxNode, catalog: &dyn Catalog) -> Result<Analysis> {
    let mut analysis = analyze(root, catalog, Library::shared(), &Options::default());
    let outside = outside_project(root);
    if !outside.is_empty() {
        analysis.diagnostics.retain(|diagnostic| {
            diagnostic.code != Some(DiagnosticCode::NoFiles)
                || !(outside.iter()).any(|outside| outside.range.contains_range(diagnostic.range))
        });
        analysis.diagnostics.extend(outside);
        analysis
            .diagnostics
            .sort_by_key(|diagnostic| diagnostic.range.start());
    }
    match analysis.diagnostics.is_empty() {
        true => Ok(analysis),
        false => Err(script_error(text, analysis.diagnostics)),
    }
}

/// The errors of the script whose tree is `root` at its own tables of files: one at each `CREATE
/// TEMP EXTERNAL TABLE` and `LOAD DATA ... TEMP TABLE`, since a project runs such a chart. These
/// statements without `TEMP` are errors of the parse.
fn outside_project(root: &SyntaxNode) -> Vec<Diagnostic> {
    (root.children())
        .filter(|node| {
            ast::CreateExternalTableStmt::cast(node.clone()).is_some() || ast::LoadDataStmt::cast(node.clone()).is_some()
        })
        .map(|node| Diagnostic::new(
            node.text_range(),
            "A chart's own table of files reads URIs relative to the root of a project, so a project runs the chart, as avenger-sql-project's loader does",
        ))
        .collect()
}

/// Execute a script with access only to imported host tables and built-ins.
pub async fn sql_with_mounts(
    ctx: &SessionContext,
    text: &str,
    mounts: &[crate::catalog::ModuleMount],
) -> Result<DataFrame> {
    sql_with_sources(ctx, text, &|_| None, mounts).await
}
/// Lift the same script without exposing the session's other registrations.
pub fn lift_with_mounts(text: &str, mounts: &[crate::catalog::ModuleMount]) -> Result<Lifted> {
    Ok(mounted_analysis(text, mounts)?
        .lift(text)
        .expect("a script without errors lifts"))
}
fn mounted_analysis(text: &str, mounts: &[crate::catalog::ModuleMount]) -> Result<Analysis> {
    crate::catalog::ModuleMount::validate(mounts, &|_| None)?;
    let root = script_tree(text)?;
    session_analysis(text, &root, &SessionCatalog::imports_only(mounts.to_vec()))
}
