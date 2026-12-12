//! Exercise statement analysis and file lowering in isolation. The fixtures include
//! GoogleSQL forms rejected by Avenger's file-role checks. End-to-end tests use
//! the public script and module entry points.
mod data;
mod lowering;

use super::{data::DataScript, Diagnostic, Options, Pass};
use crate::{
    catalog::{Catalog, Reference},
    library::Library,
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxNode,
};

struct Analysis {
    file_tables: Vec<Definition>,
    reads: Vec<Reference>,
    diagnostics: Vec<Diagnostic>,
}

fn statements(
    root: &SyntaxNode,
    catalog: &dyn Catalog,
    library: &Library,
    options: &Options,
) -> Analysis {
    let mut pass = Pass::new(root, catalog, library, options);
    let statements: Vec<_> = ast::Script::cast(root.clone()).unwrap().stmts().collect();
    let mut script = DataScript::new(&statements);
    for (index, statement) in statements.iter().enumerate() {
        script.later(&mut pass, index);
        script.statement(&mut pass, statement);
    }
    Analysis {
        file_tables: script.definitions,
        reads: pass.reads,
        diagnostics: pass.diagnostics,
    }
}
use avenger_sql::{
    catalog::same_path,
    data::{Definition, DefinitionKind},
};

fn latest(analysis: &Analysis) -> impl Iterator<Item = &Definition> {
    let definitions = &analysis.file_tables;
    let schema = |d: &Definition| matches!(d.kind, DefinitionKind::Schema);
    definitions
        .iter()
        .enumerate()
        .filter(|(_, d)| !d.temp && d.appends().is_none())
        .filter(move |(i, d)| {
            !definitions[i + 1..].iter().any(|later| {
                later.appends().is_none()
                    && schema(later) == schema(d)
                    && same_path(&later.names, &d.names)
            })
        })
        .map(|(_, d)| d)
}
