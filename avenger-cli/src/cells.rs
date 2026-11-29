//! The cells of a Quarto document as one script: the statements of the script, and each cell's
//! value.
//!
//! A cell's value is its last query. It runs as a part of the document's script: the query with
//! what it reads, in its own cell and in the cells before it, as avenger-sql's analysis of the
//! whole script finds it, so an error of a statement that it does not read does not stop it.

use avenger_sql_project::qmd::Qmd;
use avenger_sql_syntax::{ast, ast::AstNode, SyntaxNode, TextRange};

/// A statement of a document's script: the start of its tokens, the range of its node, by which
/// a run chooses it, its cell, and whether it is a query.
#[derive(Clone, Debug)]
pub(crate) struct CellStatement {
    pub(crate) start: usize,
    /// The end of its last token.
    pub(crate) end: usize,
    pub(crate) range: TextRange,
    pub(crate) cell: Option<usize>,
    pub(crate) query: bool,
}

/// The statements of the script of `document`, in order.
pub(crate) fn statements(document: &Qmd) -> Vec<CellStatement> {
    let script = &document.script;
    let parse = avenger_sql_syntax::parse_cells(&script.text, &script.cell_starts());
    let Some(root) = ast::Script::cast(parse.syntax()) else {
        return Vec::new();
    };
    (root.stmts())
        .filter_map(|stmt| {
            let (start, end) = token_range(stmt.syntax())?;
            Some(CellStatement {
                start,
                end,
                range: stmt.syntax().text_range(),
                cell: script.cell_at(start),
                query: matches!(stmt, ast::Stmt::Query(_)),
            })
        })
        .collect()
}

/// The index among `statements` of the value of the cell at `cell`: its last query, or `None` for
/// a cell without a query.
pub(crate) fn value(statements: &[CellStatement], cell: usize) -> Option<usize> {
    (statements.iter()).rposition(|statement| statement.query && statement.cell == Some(cell))
}

/// The range in the script of `document` of its cell at `cell`, which the part of a statement of
/// the cell takes: the part fails for an error of any statement of the cell.
pub(crate) fn cell_range(document: &Qmd, cell: usize) -> Option<TextRange> {
    let range = document.script.cells.get(cell)?.as_ref()?;
    Some(TextRange::new(
        (range.start as u32).into(),
        (range.end as u32).into(),
    ))
}

/// The range of `node` from its first token to its last, without the comments and the spaces
/// around it.
fn token_range(node: &SyntaxNode) -> Option<(usize, usize)> {
    let mut tokens = (node.descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia());
    let first = tokens.next()?;
    let last = tokens.last().unwrap_or_else(|| first.clone());
    Some((
        usize::from(first.text_range().start()),
        usize::from(last.text_range().end()),
    ))
}
