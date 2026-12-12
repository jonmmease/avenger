//! Scope-aware relation reads for navigation and rename.
use crate::catalog::{references, same_path, Reference};
use avenger_sql_syntax::{ast, ast::AstNode, SyntaxNode, TextRange};
pub fn table_reads(root: &SyntaxNode) -> Vec<Reference> {
    let scopes = with_scopes(root);
    // The paths of the tables in `FROM` and `JOIN`, which the names of a pipe `WITH` can name.
    let sources: Vec<TextRange> = (root.descendants())
        .filter_map(ast::TableSource::cast)
        .filter_map(|source| Some(source.path()?.range()))
        .collect();
    let mut reads = references(root).tables;
    reads.retain(|reference| {
        !sources.contains(&reference.range)
            || !(scopes.iter()).any(|(with, scope)| {
                scope.contains_range(reference.range) && same_path(with, &reference.names)
            })
    });
    reads
}

/// The paths of the tables that `root` reads in `FROM`, joins, and `TABLE` arguments, in the
/// order of the text, as a reader of the text finds them: with the reads of a table that an
/// earlier statement of a script defines, which [`references`] leaves out, and without the reads
/// of a name of a pipe `WITH`, after the `WITH` in the query that holds it. An `IMPORT MODULE`
/// and a call of a function are not reads of tables.
pub fn table_paths(root: &SyntaxNode) -> Vec<Reference> {
    let scopes = with_scopes(root);
    let mut paths = Vec::new();
    for node in root.descendants() {
        let (path, source) = if let Some(source) = ast::TableSource::cast(node.clone()) {
            (source.path(), true)
        } else if let Some(arg) = ast::TableArg::cast(node.clone()) {
            (arg.path(), false)
        } else if let Some(arg) = ast::NamedTableArg::cast(node.clone()) {
            (arg.path(), false)
        } else {
            continue;
        };
        let Some((path, names)) = path.and_then(|path| Some((path.range(), path.names()?))) else {
            continue;
        };
        let with = source
            && (scopes.iter())
                .any(|(with, scope)| scope.contains_range(path) && same_path(with, &names));
        if !with {
            paths.push(Reference { names, range: path });
        }
    }
    paths
}

/// The names in `root` that read a query and not a table, with the range of each scope: the
/// names of the pipe `WITH`s, as [`pipe_with_scopes`] gives them, the alias of a recursive union,
/// which reads the last run in its term, and the path of a recursive view, which reads the view
/// in its query.
fn with_scopes(root: &SyntaxNode) -> Vec<(Vec<String>, TextRange)> {
    let mut scopes = pipe_with_scopes(root);
    for node in root.descendants() {
        if let Some(union) = ast::PipeRecursiveUnion::cast(node.clone()) {
            let alias = union.alias().and_then(|alias| alias.name()?.text());
            if let (Some(alias), Some(term)) = (alias, union.paren_query()) {
                scopes.push((vec![alias], term.syntax().text_range()));
            }
        } else if let Some(create) = ast::CreateViewStmt::cast(node) {
            let path = create.path().and_then(|path| path.names());
            if let (Some(_), Some(path), Some(query)) =
                (create.recursive_kw(), path, create.query())
            {
                scopes.push((path, query.syntax().text_range()));
            }
        }
    }
    scopes
}

/// The names of the pipe `WITH`s in `root`, with the range of each scope. The name of each query
/// of a pipe `WITH` reads it from the end of its query to the end of the query or the subpipeline
/// that holds the `WITH`, such as a branch of an `IF` or the term of a recursive union, which
/// holds the later queries of the `WITH` and the pipe operators after it, and from the start of
/// the `WITH` with `RECURSIVE`.
pub(crate) fn pipe_with_scopes(root: &SyntaxNode) -> Vec<(Vec<String>, TextRange)> {
    let mut scopes = Vec::new();
    for with in root.descendants().filter_map(ast::PipeWith::cast) {
        let holder = with.syntax().ancestors().find(|node| {
            ast::Query::can_cast(node.kind()) || ast::Subpipeline::can_cast(node.kind())
        });
        let Some(holder) = holder else {
            continue;
        };
        let end = holder.text_range().end();
        for named in with.named_queries() {
            let Some(name) = named.name().and_then(|name| name.text()) else {
                continue;
            };
            let start = match with.recursive_kw() {
                Some(_) => with.syntax().text_range().start(),
                None => named.syntax().text_range().end(),
            };
            scopes.push((vec![name], TextRange::new(start, end)));
        }
    }
    scopes
}
