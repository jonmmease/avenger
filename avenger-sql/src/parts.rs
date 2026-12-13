//! The parts of a script: a host runs one statement of a script with what the statement reads,
//! from one analysis of the whole script, and the part fails only for the errors that belong
//! to it.

use std::collections::{BTreeMap, BTreeSet};

use avenger_sql_syntax::{
    ast::{self, AstNode},
    Offset as TextSize, Parse, SyntaxElement, SyntaxKind, SyntaxNode, TextRange,
};

use crate::{
    analysis::{analyze, Analysis, Diagnostic, Options},
    catalog::Catalog,
    library::Library,
};

/// The analysis of a script whose text can have errors, with the errors of its parse and the
/// statements of its text, so a host runs the parts of the script that have no error.
///
/// A part is one statement with what it reads, as [`Analysis::planned_statement`] plans it. A
/// whole script is the part of its last query, and the value of a cell of a document is the
/// part of the last query of the cell. [`AnalyzedScript::errors`] gives the errors that belong
/// to a part, and a part without one runs, whatever the errors of the other statements are.
#[derive(Clone, Debug)]
pub struct AnalyzedScript {
    /// The analysis of the script, which skips each statement with an error and plans the
    /// statements after it.
    pub analysis: Analysis,
    /// The pieces of the text between its `;`s, which tile it, in order.
    pieces: Vec<Piece>,
}

/// The text of a script from the end of one `;` to the end of the next: one statement, or text
/// that the parser reads as no statement.
#[derive(Clone, Debug)]
struct Piece {
    range: TextRange,
    /// The start of the first token of the piece that is not a space, a comment, or its `;`.
    start: Option<TextSize>,
    /// The range of the node of its statement.
    node: Option<TextRange>,
    /// Whether the node is a query, the kind of statement that has rows.
    query: bool,
    /// Whether the piece is a statement and no more: a node of a statement, which, for a query,
    /// starts as a query does, and no other text before its `;`. Other text, such as
    /// `SE x = 3`, which the parser reads as a query, or a statement after a query that lacks
    /// its `;`, could define or set any name.
    statement: bool,
    /// The names that the statement defines, in lowercase.
    defines: Vec<(Kind, String)>,
    /// The names in the text of the statement, in lowercase, without the name that it defines.
    names: BTreeSet<String>,
    /// Whether the analysis planned the statement.
    planned: bool,
    /// The errors of the parse and of the analysis that start in the piece.
    errors: Vec<Diagnostic>,
}

impl Piece {
    /// Whether the piece is a statement that failed: one with an error and without a plan, so
    /// the analysis does not tell what reads it.
    fn failed(&self) -> bool {
        self.statement && !self.planned && !self.errors.is_empty()
    }

    /// Whether the piece is text with an error that could define or set any name: text that
    /// is no statement, or a statement other than a query whose text gives no name that it
    /// defines, such as `SET = 3` or `CREATE TABLE AS (...)`, with a plan or without.
    fn stray(&self) -> bool {
        let unnamed = !self.query && self.defines.is_empty();
        !self.errors.is_empty() && (!self.statement || unnamed)
    }
}

/// What a statement defines a name as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// A temporary table, a table of files, a temporary function, or a module's alias, which a
    /// later definition replaces.
    Defined,
    /// A variable, whose `DECLARE` and each `SET` give it its value.
    Variable,
}

impl AnalyzedScript {
    /// Exercise the static path without enabling selection SET in any host.
    #[cfg(feature = "selection-set-tests")]
    pub fn enable_static_writers_for_test(&mut self) {
        let keep = |d: &Diagnostic| d.message != crate::analysis::WRITER_UNAVAILABLE;
        self.analysis.diagnostics.retain(keep);
        for piece in &mut self.pieces {
            piece.errors.retain(keep);
        }
        self.analysis.static_writers = true;
    }

    /// Analyzes the script of `parse` with the tables and the modules of `catalog`, and keeps
    /// the errors of the parse and of the analysis. The order of `DECLARE`s is a rule of a
    /// script's text that a check of the text reports, and no error of a part: the script of a
    /// Quarto document's cells, whose cells can start with `DECLARE`s, runs as a script.
    pub fn new(parse: &Parse, catalog: &dyn Catalog, options: &Options) -> Self {
        let root = parse.syntax();
        let analysis = analyze(&root, catalog, Library::shared(), options);
        let syntax = (parse.diagnostics().iter())
            .filter(|diagnostic| {
                diagnostic.code != avenger_sql_syntax::DiagnosticCode::DeclareOrder
            })
            .map(|diagnostic| Diagnostic {
                help: diagnostic.help.clone(),
                fixes: diagnostic.fixes.clone(),
                ..Diagnostic::new(diagnostic.range, diagnostic.message.clone())
            });
        let mut pieces = pieces(&root);
        for piece in &mut pieces {
            piece.planned =
                (analysis.statements.iter()).any(|statement| Some(statement.range) == piece.node);
        }
        for diagnostic in syntax.chain(analysis.diagnostics.iter().cloned()) {
            let start = diagnostic.range.start();
            let holds = (pieces.iter()).position(|piece| start < piece.range.end());
            if let Some(piece) = holds.or(pieces.len().checked_sub(1)) {
                pieces[piece].errors.push(diagnostic);
            }
        }
        Self { analysis, pieces }
    }

    /// Every error of the script, of its parse and of its analysis, in the order of the text.
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let errors = (self.pieces.iter()).flat_map(|piece| piece.errors.iter().cloned());
        sorted(errors.collect())
    }

    /// The range of the last query of the script, whose part a whole script runs, or `None`
    /// for a script without a query.
    pub fn last_query(&self) -> Option<TextRange> {
        let last = (self.pieces.iter()).rfind(|piece| piece.query)?;
        last.node
    }

    /// The errors that belong to the part of the statement whose range is `statement`, in the
    /// order of the text. A part without one runs.
    ///
    /// An error belongs to the statement that holds its start, with the `;` after it. The
    /// errors of a part are:
    ///
    /// - The errors of its statement.
    /// - The errors of the statements with plans that it reads, in turn, as
    ///   [`Analysis::planned_statement`] describes a part, such as the error of a check over
    ///   the whole script in a `SET` of a variable that it reads.
    /// - The errors of the failed statements that its statements read. A failed statement has
    ///   no plan, so the rule is by name: a statement reads the last statement before it that
    ///   defines a temporary table, a temporary function, or a module's alias that its text
    ///   names, and every `DECLARE` and `SET` before it of a variable that its text names. A
    ///   failed `SET` leaves its variable at its earlier value, and a failed second definition
    ///   of a table leaves the first, so the part would run and show a wrong result. A failed
    ///   statement brings the failed statements that it reads in turn, so the part reports the
    ///   first cause. A name that only matches, such as a column named as a variable, fails a
    ///   part too, and the rule never runs a part that reads a failed statement.
    /// - The errors of the text before it that could define or set any name: text that is no
    ///   statement, such as a misspelled keyword or a statement after a query that lacks its
    ///   `;`, and a statement with an error whose text gives no name that it defines.
    /// - The errors of every statement that starts in `cell`, the range of the cell of a
    ///   document that holds the statement: a reader of a document sees the errors of a cell
    ///   beside its value.
    ///
    /// A range of no statement of the script gives every error of the script.
    pub fn errors(&self, statement: TextRange, cell: Option<TextRange>) -> Vec<Diagnostic> {
        let Some(members) = self.members(statement, cell) else {
            return self.diagnostics();
        };
        let errors = (members.into_iter()).flat_map(|member| self.pieces[member].errors.clone());
        sorted(errors.collect())
    }

    /// The ranges of the text of the part of the statement at `statement`, in order: of each
    /// statement whose errors belong to the part, as [`AnalyzedScript::errors`] lists them,
    /// with the `;` after it. A range of no statement of the script gives the whole text.
    pub fn part_text(&self, statement: TextRange, cell: Option<TextRange>) -> Vec<TextRange> {
        match self.members(statement, cell) {
            Some(members) => (members.into_iter())
                .map(|member| self.pieces[member].range)
                .collect(),
            None => self.pieces.iter().map(|piece| piece.range).collect(),
        }
    }

    /// The pieces of the part of the statement at `statement`, whose cell is `cell`.
    fn members(&self, statement: TextRange, cell: Option<TextRange>) -> Option<BTreeSet<usize>> {
        let at = (self.pieces.iter()).position(|piece| piece.node == Some(statement))?;
        let mut members = BTreeSet::from([at]);
        for range in self.analysis.part_statements(statement) {
            members.extend((self.pieces.iter()).position(|piece| piece.node == Some(range)));
        }
        let mut queue: Vec<usize> = members.iter().copied().collect();
        while let Some(member) = queue.pop() {
            for failed in self.failed_reads(member) {
                if members.insert(failed) {
                    queue.push(failed);
                }
            }
        }
        for (index, piece) in self.pieces.iter().enumerate() {
            let in_cell = (cell.zip(piece.start)).is_some_and(|(cell, start)| cell.contains(start));
            if in_cell || (index < at && piece.stray()) {
                members.insert(index);
            }
        }
        Some(members)
    }

    /// The failed statements before the piece at `at` that it reads, by the names of its text.
    fn failed_reads(&self, at: usize) -> Vec<usize> {
        let names = &self.pieces[at].names;
        let mut latest: BTreeMap<&str, usize> = BTreeMap::new();
        let mut failed: Vec<usize> = Vec::new();
        for (index, piece) in self.pieces[..at].iter().enumerate() {
            for (kind, name) in &piece.defines {
                if !names.contains(name) {
                    continue;
                }
                match kind {
                    Kind::Defined => {
                        latest.insert(name, index);
                    }
                    Kind::Variable if piece.failed() => failed.push(index),
                    Kind::Variable => {}
                }
            }
        }
        failed.extend((latest.into_values()).filter(|index| self.pieces[*index].failed()));
        failed
    }
}

/// `errors` in the order of the text, each once.
fn sorted(mut errors: Vec<Diagnostic>) -> Vec<Diagnostic> {
    errors.sort_by_key(|error| (error.range.start(), error.range.end()));
    errors.dedup();
    errors
}

/// The pieces of the script `root`, without their plans and their errors.
fn pieces(root: &SyntaxNode) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut start = root.text_range().start();
    let mut elements: Vec<SyntaxElement> = Vec::new();
    for element in root.children_with_tokens() {
        let end = element.text_range().end();
        let semicolon = element.kind() == SyntaxKind::SEMICOLON;
        if !semicolon {
            elements.push(element);
        }
        if semicolon {
            pieces.push(piece(TextRange::new(start, end), &elements));
            elements.clear();
            start = end;
        }
    }
    let end = root.text_range().end();
    if !elements.is_empty() || pieces.is_empty() {
        pieces.push(piece(TextRange::new(start, end), &elements));
    } else if let Some(last) = pieces.last_mut() {
        // The text after the last `;` holds no token, and an error at its end belongs to the
        // last piece.
        last.range = TextRange::new(last.range.start(), end);
    }
    pieces
}

/// The piece of `range`, whose nodes and tokens without its `;` are `elements`.
fn piece(range: TextRange, elements: &[SyntaxElement]) -> Piece {
    let start = (elements.iter())
        .flat_map(|element| match element {
            SyntaxElement::Node(node) => first_token(node),
            SyntaxElement::Token(token) if token.kind().is_trivia() => None,
            SyntaxElement::Token(token) => Some(token.text_range().start()),
        })
        .next();
    let stmt = (elements.iter())
        .filter_map(|element| element.as_node())
        .find_map(|node| ast::Stmt::cast(node.clone()));
    let query = matches!(stmt, Some(ast::Stmt::Query(_)));
    // The nodes and the tokens of the piece beside its statement, which the parser skipped.
    let node = stmt.as_ref().map(|stmt| stmt.syntax().text_range());
    let more = (elements.iter()).any(|element| match element {
        SyntaxElement::Node(other) => Some(other.text_range()) != node,
        SyntaxElement::Token(token) => !token.kind().is_trivia(),
    });
    let statement = !more
        && match &stmt {
            Some(ast::Stmt::Query(query)) => starts_query(query.syntax()),
            Some(_) => true,
            None => false,
        };
    Piece {
        range,
        start,
        node,
        query,
        statement,
        defines: stmt.as_ref().map(defines).unwrap_or_default(),
        names: stmt.as_ref().map(names).unwrap_or_default(),
        planned: false,
        errors: Vec::new(),
    }
}

/// The start of the first token of `node` that is not a space or a comment.
fn first_token(node: &SyntaxNode) -> Option<TextSize> {
    (node.descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia())
        .map(|token| token.text_range().start())
}

/// Whether the query `node` starts as a query does: with `FROM` or `(`, or with a form of a
/// query that the parser reports, `SELECT`, `WITH`, `TABLE`, or `|>`.
fn starts_query(node: &SyntaxNode) -> bool {
    let first = (node.descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia());
    first.is_some_and(|token| {
        matches!(token.kind(), SyntaxKind::L_PAREN | SyntaxKind::PIPE)
            || (["FROM", "SELECT", "WITH", "TABLE"].iter())
                .any(|word| token.text().eq_ignore_ascii_case(word))
    })
}

/// The path of the name that the statement `stmt` defines.
fn defined_path(stmt: &ast::Stmt) -> Option<ast::Path> {
    match stmt {
        ast::Stmt::CreateTableStmt(create) => create.path(),
        ast::Stmt::CreateExternalTableStmt(create) => create.path(),
        ast::Stmt::CreateViewStmt(create) => create.path(),
        ast::Stmt::LoadDataStmt(load) => load.path(),
        ast::Stmt::CreateFunctionStmt(create) => create.path(),
        _ => None,
    }
}

/// The names that the statement `stmt` defines, in lowercase.
fn defines(stmt: &ast::Stmt) -> Vec<(Kind, String)> {
    let last = |path: Option<ast::Path>| {
        let names = path?.names()?;
        Some(names.last()?.to_lowercase())
    };
    let defined = |name: Option<String>| (name.into_iter()).map(|name| (Kind::Defined, name));
    match stmt {
        // An import of all of a module's items binds the names that the module gives, which the
        // script's text doesn't tell, so the parts take it to define none.
        ast::Stmt::ImportStmt(import) if import.star().is_some() => Vec::new(),
        ast::Stmt::ImportStmt(import) => {
            let alias = (import.alias().and_then(|alias| alias.name()))
                .and_then(|name| name.text())
                .map(|name| name.to_lowercase());
            defined(alias.or_else(|| last(import.path()))).collect()
        }
        ast::Stmt::DeclareStmt(declare) => (declare.syntax().children())
            .filter_map(ast::Name::cast)
            .filter_map(|name| name.text())
            .map(|name| (Kind::Variable, name.to_lowercase()))
            .collect(),
        ast::Stmt::SetStmt(set) => {
            let targets = (set.syntax().children()).flat_map(|child| {
                match ast::NameRef::cast(child.clone()) {
                    Some(name) => vec![name],
                    None => child.children().filter_map(ast::NameRef::cast).collect(),
                }
            });
            // The value after `=` is an expression, whose names are inside it, so the names that
            // are children of the `SET`, or of its list, are the names that it sets.
            targets
                .filter_map(|name| name.text())
                .map(|name| (Kind::Variable, name.to_lowercase()))
                .collect()
        }
        _ => defined(last(defined_path(stmt))).collect(),
    }
}

/// The names in the text of the statement `stmt`, in lowercase: each part of a path, each
/// variable, and each called function, without the path of the name that it defines.
fn names(stmt: &ast::Stmt) -> BTreeSet<String> {
    let defined = defined_path(stmt).map(|path| path.syntax().text_range());
    (stmt.syntax().descendants())
        .filter_map(ast::NameRef::cast)
        .filter(|name| {
            let range = name.syntax().text_range();
            !defined.is_some_and(|defined| defined.contains_range(range))
        })
        .filter_map(|name| name.text())
        .map(|name| name.to_lowercase())
        .collect()
}
