//! Names, expressions, types, calls and windows. Expressions use precedence climbing over the
//! operator precedence of GoogleSQL's grammar.

use rowan::TextRange;

use super::{CompletedMarker, Marker, Parser};
use crate::{
    diagnostic::{DiagnosticCode, TextEdit},
    parser::is_reserved,
    Expected, NameRole,
    SyntaxKind::{self, *},
};

/// The precedence levels of GoogleSQL's grammar, from the loosest binding.
const OR: u8 = 1;
const AND: u8 = 2;
const NOT: u8 = 3;
const COMPARISON: u8 = 4;
pub(super) const BIT_OR_LEVEL: u8 = 5;
const BIT_XOR: u8 = 6;
const BIT_AND: u8 = 7;
const SHIFT: u8 = 8;
const ADDITIVE: u8 = 9;
const CONCAT_LEVEL: u8 = 10;
const MULTIPLICATIVE: u8 = 11;
const UNARY: u8 = 12;

/// The reserved keywords that name functions when `(` follows them. `SELECT` names the selection
/// tool of avenger's charts, beyond GoogleSQL, since no expression starts with `SELECT (`.
const RESERVED_FUNCTIONS: &[&str] = &[
    "IF", "LEFT", "RIGHT", "GROUPING", "COLLATE", "RANGE", "SELECT",
];

/// The functions that GoogleSQL calls without parentheses, as in `CURRENT_DATE`.
const BARE_CALLS: &[&str] = &[
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_DATETIME",
    "CURRENT_TIMESTAMP",
];

/// The words that start an expression, besides a name, a call, and the words of a constant,
/// `LITERAL_WORDS`. `NOT` starts an operand only where it binds as loosely as the operator
/// around it, so `record_expression` records it apart.
const EXPRESSION_WORDS: &[&str] = &[
    "CASE",
    "CAST",
    "SAFE_CAST",
    "EXTRACT",
    "INTERVAL",
    "EXISTS",
    "ARRAY",
    "STRUCT",
    "NEW",
];

/// An infix operator: a keyword, keywords in a sequence, or a token.
#[derive(Clone, Copy)]
enum Infix {
    Keyword(&'static str),
    Phrase(&'static [&'static str]),
    Token(SyntaxKind),
}

/// The infix operators and the levels at which they bind, which both parsing and completion
/// read. `>>` is two adjacent `>` tokens, which `infix_level` reads apart.
const INFIX_OPERATORS: &[(Infix, u8)] = &[
    (Infix::Keyword("OR"), OR),
    (Infix::Keyword("AND"), AND),
    (Infix::Keyword("IS"), COMPARISON),
    (Infix::Keyword("LIKE"), COMPARISON),
    (Infix::Keyword("BETWEEN"), COMPARISON),
    (Infix::Keyword("IN"), COMPARISON),
    (Infix::Phrase(&["NOT", "LIKE"]), COMPARISON),
    (Infix::Phrase(&["NOT", "BETWEEN"]), COMPARISON),
    (Infix::Phrase(&["NOT", "IN"]), COMPARISON),
    (Infix::Token(EQ), COMPARISON),
    (Infix::Token(NEQ), COMPARISON),
    (Infix::Token(LT), COMPARISON),
    (Infix::Token(LT_EQ), COMPARISON),
    (Infix::Token(GT), COMPARISON),
    (Infix::Token(GT_EQ), COMPARISON),
    (Infix::Token(BIT_OR), BIT_OR_LEVEL),
    (Infix::Token(CARET), BIT_XOR),
    (Infix::Token(AMP), BIT_AND),
    (Infix::Token(SHL), SHIFT),
    (Infix::Token(PLUS), ADDITIVE),
    (Infix::Token(MINUS), ADDITIVE),
    (Infix::Token(CONCAT), CONCAT_LEVEL),
    (Infix::Token(STAR), MULTIPLICATIVE),
    (Infix::Token(SLASH), MULTIPLICATIVE),
];

/// The level at which the operator of a binary expression binds, from its tokens, each a kind and
/// its text: `OR`, `AND`, an operator of one token, or `>>` and `<>`, which are two. `None` for
/// tokens that are not the operator of a binary expression, such as `LIKE`, whose comparison is
/// an expression of its own. The formatter breaks a chain of one level before its operators, and
/// the indentation continues a chain on a line that starts with one.
pub(crate) fn binary_level(tokens: &[(SyntaxKind, &str)]) -> Option<u8> {
    match tokens {
        [(GT, _), (GT, _)] => Some(SHIFT),
        [(LT, _), (GT, _)] => Some(COMPARISON),
        [(kind, text)] => INFIX_OPERATORS
            .iter()
            .find_map(|&(operator, level)| match operator {
                Infix::Token(token) => (token == *kind).then_some(level),
                Infix::Keyword(word) if level != COMPARISON => {
                    text.eq_ignore_ascii_case(word).then_some(level)
                }
                _ => None,
            }),
        _ => None,
    }
}

/// The keywords of typed literals, such as `DATE '2024-01-01'`. avenger-sql has no JSON type, so
/// the parser reads `JSON` but does not expect it.
const TYPED_LITERALS: &[&str] = &[
    "DATE",
    "TIME",
    "DATETIME",
    "TIMESTAMP",
    "NUMERIC",
    "DECIMAL",
    "BIGNUMERIC",
    "BIGDECIMAL",
    "JSON",
];

pub(super) fn is_typed_literal_keyword(word: &str) -> bool {
    TYPED_LITERALS.contains(&word.to_ascii_uppercase().as_str())
}

impl Parser<'_> {
    // --- Names ---

    /// Reports that the current token is not a name, with a fix that quotes a reserved word.
    /// A reserved word before the end of a list or an operator becomes the name, so the parse
    /// goes on.
    fn error_name(&mut self, kind: SyntaxKind) -> bool {
        let reserved = self.current() == WORD;
        let word = self.nth_text(0).to_string();
        let range = self.range();
        let ends = reserved
            && matches!(
                self.nth(1),
                COMMA | R_PAREN | PIPE | SEMICOLON | EOF | DOT | EQ
            );
        let diagnostic = self.error_expected("a name");
        if !reserved {
            return false;
        }
        diagnostic.code = DiagnosticCode::ReservedName;
        diagnostic.help(format!(
            "`{word}` is reserved; write it in backticks to use it as a name"
        ));
        diagnostic.fix(
            "Quote the name in backticks",
            vec![TextEdit::new(range, format!("`{word}`"))],
        );
        if ends {
            let marker = self.start();
            self.bump();
            marker.complete(self, kind);
        }
        ends
    }

    /// A name that the node defines, such as an alias.
    pub(super) fn name(&mut self, role: NameRole) -> bool {
        self.name_node(NAME, role)
    }

    /// A name that refers to a definition, such as a column.
    pub(super) fn name_ref(&mut self, role: NameRole) -> bool {
        self.name_node(NAME_REF, role)
    }

    /// A `NAME` or a `NAME_REF` in `role`.
    fn name_node(&mut self, kind: SyntaxKind, role: NameRole) -> bool {
        self.record_name(role);
        if self.unpack().is_some() {
            return false;
        }
        if !self.at_ident() {
            return self.error_name(kind);
        }
        let marker = self.start();
        self.bump();
        marker.complete(self, kind);
        true
    }

    /// A call with a single name, including reserved words such as `IF`.
    fn single_name_call(&mut self, chained: bool) {
        let path = self.start();
        let name = self.start();
        self.bump();
        name.complete(self, NAME_REF);
        path.complete(self, PATH);
        self.call_arguments(chained);
    }

    /// Whether a date part follows the group in parentheses that starts at token `n`, as `DAY`
    /// follows `(x)` in `INTERVAL (x) DAY`.
    fn date_part_after_group(&self, n: usize) -> bool {
        let mut depth = 0usize;
        let mut i = n;
        loop {
            match self.nth(i) {
                L_PAREN => depth += 1,
                R_PAREN => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                EOF => return false,
                _ => {}
            }
            i += 1;
        }
        self.nth(i + 1) == WORD
            && (crate::INTERVAL_PARTS.iter())
                .any(|part| part.eq_ignore_ascii_case(self.nth_text(i + 1)))
    }

    /// A name after a `.`, which can be a reserved keyword, as in `t.group`.
    fn field_name_ref(&mut self) -> bool {
        self.record_name(NameRole::Field);
        if !matches!(self.current(), WORD | QUOTED_IDENT) {
            self.error_expected("a name");
            return false;
        }
        let marker = self.start();
        self.bump();
        marker.complete(self, NAME_REF);
        true
    }

    /// `name (. name)*`, a path whose first name is in `role`, and the number of its names.
    pub(super) fn path(&mut self, role: NameRole) -> Option<(CompletedMarker, usize)> {
        if !self.at_ident() {
            self.record_name(role);
            let marker = self.start();
            if !self.error_name(NAME_REF) {
                marker.abandon(self);
                return None;
            }
            return Some((marker.complete(self, PATH), 1));
        }
        let marker = self.start();
        self.name_ref(role);
        Some(self.path_rest(marker, 1))
    }

    /// The rest of a path after its first `parts` names.
    pub(super) fn path_rest(
        &mut self,
        marker: Marker,
        mut parts: usize,
    ) -> (CompletedMarker, usize) {
        while self.current() == DOT && matches!(self.nth(1), WORD | QUOTED_IDENT) {
            self.bump();
            self.field_name_ref();
            parts += 1;
        }
        (marker.complete(self, PATH), parts)
    }

    /// `(name, ...)` of names in `role`.
    pub(super) fn name_list(&mut self, role: NameRole) {
        let marker = self.start();
        self.paren_list(|p| p.name_ref(role), false);
        marker.complete(self, NAME_LIST);
    }

    pub(super) fn output_alias(&mut self) {
        if self.keyword_at(0, "AS") && self.keyword_at(1, "COLUMN") && self.nth(2) == L_PAREN {
            let marker = self.start();
            self.bump_keyword();
            self.column_alias();
            marker.complete(self, ALIAS);
        } else {
            self.alias(NameRole::Alias);
        }
    }

    pub(super) fn column_list_or_selectors(&mut self) {
        let marker = self.start();
        self.paren_list(
            |p| {
                if p.at_column_selector() {
                    p.column_alias();
                    true
                } else {
                    p.name_ref(NameRole::Column)
                }
            },
            false,
        );
        marker.complete(self, NAME_LIST);
    }

    pub(super) fn column_alias(&mut self) {
        let marker = self.start();
        self.bump_keyword();
        self.bump();
        self.name_ref(NameRole::Parameter);
        self.expect(R_PAREN, "`)`");
        marker.complete(self, COLUMN_ALIAS);
    }

    /// `[AS] alias`, where an alias without `AS` is a name that isn't reserved.
    pub(super) fn alias(&mut self, role: NameRole) -> bool {
        if self.at_keyword("AS") {
            let marker = self.start();
            self.bump_keyword();
            self.name(role);
            marker.complete(self, ALIAS);
            return true;
        }
        self.record_name(role);
        if !self.at_ident() {
            return false;
        }
        let marker = self.start();
        self.name(role);
        marker.complete(self, ALIAS);
        true
    }

    // --- Expressions ---

    pub(crate) fn expr(&mut self) -> Option<CompletedMarker> {
        self.expr_at(0)
    }

    /// An expression whose operators bind at least as tightly as `level`.
    pub(super) fn expr_at(&mut self, level: u8) -> Option<CompletedMarker> {
        if !self.enter() {
            return None;
        }
        let result = self.expr_at_inner(level);
        self.leave();
        result
    }

    fn expr_at_inner(&mut self, level: u8) -> Option<CompletedMarker> {
        let mut left = self.prefix(level)?;
        let mut compared = false;
        loop {
            self.record_infix(level);
            let Some(op_level) = self.infix_level() else {
                break;
            };
            if op_level < level {
                break;
            }
            if op_level == COMPARISON {
                if compared {
                    let range = self.range();
                    self.error(
                        DiagnosticCode::ChainedComparison,
                        range,
                        "comparisons don't chain",
                    )
                    .help("use parentheses or AND, as in `a < b AND b < c`");
                }
                compared = true;
                left = self.comparison(left);
                continue;
            }
            let marker = left.precede(self);
            let shift = self.current() == GT;
            self.bump_keyword();
            if shift {
                self.bump();
            }
            self.expr_at(op_level + 1);
            left = marker.complete(self, BIN_EXPR);
        }
        Some(left)
    }

    /// At the cursor, records that an operand can start here, in an expression whose operators
    /// bind at least as tightly as `level`, with the words that start one.
    pub(super) fn record_expression(&self, level: u8) {
        self.record(Expected::Expression);
        self.record(Expected::Words(EXPRESSION_WORDS));
        if level <= NOT {
            self.record(Expected::Keyword(NOT_KW));
        }
        // The typed literals that avenger-sql reads, which are all but `JSON`.
        debug_assert!(TYPED_LITERALS
            .iter()
            .all(|word| *word == "JSON" || crate::LITERAL_WORDS.contains(word)));
        self.record(Expected::Words(crate::LITERAL_WORDS));
    }

    /// At the cursor, records the infix operators that can follow an operand in an expression
    /// whose operators bind at least as tightly as `level`.
    fn record_infix(&self, level: u8) {
        if !self.at_cursor() {
            return;
        }
        for &(operator, op_level) in INFIX_OPERATORS {
            if op_level < level {
                continue;
            }
            match operator {
                Infix::Keyword(word) => {
                    if let Some(kind) = SyntaxKind::keyword(word) {
                        self.record(Expected::Keyword(kind));
                    }
                }
                Infix::Phrase(words) => self.record(Expected::Phrase(words)),
                Infix::Token(token) => self.record(Expected::Token(token)),
            }
        }
    }

    /// Whether an infix operator starts at the token `n` places ahead.
    pub(crate) fn infix_at(&self, n: usize) -> bool {
        INFIX_OPERATORS.iter().any(|&(operator, _)| match operator {
            Infix::Keyword(word) => self.keyword_at(n, word),
            Infix::Phrase(words) => {
                (words.iter().enumerate()).all(|(offset, word)| self.keyword_at(n + offset, word))
            }
            Infix::Token(token) => self.nth(n) == token,
        })
    }

    /// The level of the infix operator at the current token.
    fn infix_level(&self) -> Option<u8> {
        match self.current() {
            // `>>`, two adjacent `>`, which the lexer leaves apart for the ends of type lists.
            GT if self.adjacent_gt() => Some(SHIFT),
            WORD => INFIX_OPERATORS.iter().find_map(|&(operator, level)| {
                let found = match operator {
                    Infix::Keyword(word) => self.at_keyword(word),
                    Infix::Phrase(words) => self.at_keywords(words),
                    Infix::Token(_) => false,
                };
                found.then_some(level)
            }),
            current => INFIX_OPERATORS.iter().find_map(|&(operator, level)| {
                matches!(operator, Infix::Token(token) if token == current).then_some(level)
            }),
        }
    }

    /// The comparison after `left`: an operator such as `<`, or `IS`, `LIKE`, `BETWEEN` or `IN`.
    fn comparison(&mut self, left: CompletedMarker) -> CompletedMarker {
        let marker = left.precede(self);
        if matches!(self.current(), EQ | NEQ | LT | LT_EQ | GT | GT_EQ) {
            let not_equal = self.adjacent_lt_gt();
            self.bump();
            if not_equal {
                self.bump();
            }
            self.expr_at(BIT_OR_LEVEL);
            return marker.complete(self, BIN_EXPR);
        }
        if self.eat_keyword("IS") {
            self.eat_keyword("NOT");
            if self.eat_keywords(&["DISTINCT", "FROM"]) {
                self.expr_at(BIT_OR_LEVEL);
                return marker.complete(self, IS_DISTINCT_EXPR);
            }
            if self.eat_keyword_of(&["NULL", "TRUE", "FALSE", "UNKNOWN"]) {
                return marker.complete(self, IS_EXPR);
            }
            if self.at_ident()
                || self.current() == STRING
                || ["ARRAY", "STRUCT", "RANGE", "INTERVAL"]
                    .iter()
                    .any(|word| self.keyword_at(0, word))
                || (self.keyword_at(0, "FUNCTION") && self.nth(1) == LT)
            {
                self.ty();
            } else {
                // The editor offers type names only when the left operand is a type parameter.
                self.record(Expected::Type);
                self.error_expected(
                    "`NULL`, `TRUE`, `FALSE`, `UNKNOWN`, `DISTINCT FROM` or a type",
                );
            }
            return marker.complete(self, TYPE_TEST_EXPR);
        }
        self.eat_keyword("NOT");
        if self.eat_keyword("LIKE") {
            if ["ANY", "SOME", "ALL"]
                .iter()
                .any(|word| self.at_keyword(word))
            {
                let patterns = self.start();
                self.bump_keyword();
                self.in_set(true);
                patterns.complete(self, QUANTIFIED_PATTERNS);
            } else {
                self.expr_at(BIT_OR_LEVEL);
            }
            return marker.complete(self, LIKE_EXPR);
        }
        if self.eat_keyword("BETWEEN") {
            self.expr_at(BIT_OR_LEVEL);
            self.expect_keyword("AND");
            self.expr_at(BIT_OR_LEVEL);
            return marker.complete(self, BETWEEN_EXPR);
        }
        self.expect_keyword("IN");
        self.in_set(true);
        marker.complete(self, IN_EXPR)
    }

    /// `UNNEST(array)`, or values in parentheses, or a query in parentheses when `query`.
    fn in_set(&mut self, query: bool) {
        let marker = self.start();
        if self.eat_keyword("UNNEST") {
            let opened = self.open_paren();
            self.expr();
            self.close_paren(opened);
            marker.complete(self, IN_UNNEST);
            return;
        }
        if query && self.at(L_PAREN) && self.query_at(1) {
            self.parenthesized_query();
            marker.complete(self, IN_QUERY);
            return;
        }
        self.paren_list(Self::expr, false);
        marker.complete(self, IN_LIST);
    }

    /// A prefix operator and its operand, or a primary and its field accesses and subscripts,
    /// in an expression at `level`. As in GoogleSQL, a `NOT` in the operand of a tighter
    /// operator needs parentheses.
    fn prefix(&mut self, level: u8) -> Option<CompletedMarker> {
        self.record_expression(level);
        let operand_level = match self.current() {
            PLUS | MINUS | TILDE => Some(UNARY),
            WORD if self.at_keyword("NOT") => Some(NOT),
            _ => None,
        };
        if let Some(operand_level) = operand_level {
            let misplaced = operand_level == NOT && level > NOT;
            let diagnostic = match misplaced {
                true => {
                    let range = self.range();
                    self.error(
                        DiagnosticCode::UnparenthesizedNot,
                        range,
                        "this NOT needs parentheses",
                    )
                    .help("write the NOT in parentheses, as in `a = (NOT b)`");
                    Some(self.diagnostics.len() - 1)
                }
                false => None,
            };
            let marker = self.start();
            self.bump_keyword();
            self.expr_at(operand_level);
            let node = marker.complete(self, PREFIX_EXPR);
            if let Some(index) = diagnostic {
                let range = self.node_range(node);
                self.diagnostics[index].fix(
                    "Put the NOT in parentheses",
                    vec![
                        TextEdit::new(TextRange::empty(range.start()), "("),
                        TextEdit::new(TextRange::empty(range.end()), ")"),
                    ],
                );
            }
            return Some(node);
        }
        let start = self.position;
        let mut expr = self.primary()?;
        let mut links = 0;
        loop {
            // `.*` after the whole expression of an item is a wildcard of its struct, for the item
            // to read. Elsewhere, as in `1 + s.*`, the `*` is an error after the `.`.
            if self.current() == DOT && self.nth(1) == STAR && self.dot_star_at == Some(start) {
                return Some(expr);
            }
            if self.current() == DOT {
                // name_or_call already consumed an ordinary qualified call.
                // A parenthesized callee can follow even a bare path.
                let qualified = self.nth(1) == L_PAREN;
                if qualified
                    || (self.nth(2) == L_PAREN
                        && (self.ident_at(1)
                            || (self.nth(1) == WORD
                                && RESERVED_FUNCTIONS
                                    .iter()
                                    .chain(["INTERVAL"].iter())
                                    .any(|name| self.keyword_at(1, name)))))
                {
                    // Iterative postfix parsing also builds nested calls.
                    links += 1;
                    if links + self.depth > super::MAX_DEPTH {
                        self.error(
                            DiagnosticCode::TooDeep,
                            self.range(),
                            "too many chained calls",
                        );
                        self.skip_until(|p| p.current() == SEMICOLON);
                        return Some(expr);
                    }
                    if expr.kind() == LITERAL
                        && matches!(self.previous_kind(), Some(INTEGER | FLOAT))
                    {
                        self.error(
                            DiagnosticCode::Expected,
                            self.node_range(expr),
                            "put parentheses around a number before a chained call",
                        );
                    }
                    let receiver = expr.precede(self).complete(self, ARG);
                    let call = receiver.precede(self);
                    self.bump();
                    if qualified {
                        self.parens(|p| {
                            // A trailing dot belongs to the unfinished function path.
                            let path = p.start();
                            p.name_ref(NameRole::Function(crate::FunctionRole::Unresolved));
                            while p.eat(DOT) {
                                if !p.field_name_ref() {
                                    break;
                                }
                            }
                            path.complete(p, PATH);
                        });
                        if self.current() == L_PAREN {
                            self.call_arguments(true);
                        } else {
                            self.error_expected("a parenthesized argument list");
                        }
                    } else {
                        self.single_name_call(true);
                    }
                    expr = call.complete(self, CALL_EXPR);
                    continue;
                }
                // A reserved word follows a `.` only after a name, as in `t.select`.
                let after_name = matches!(self.previous_kind(), Some(WORD | QUOTED_IDENT));
                let marker = expr.precede(self);
                self.bump();
                match after_name {
                    true => {
                        self.field_name_ref();
                    }
                    false => self.field_after_expr(),
                }
                expr = marker.complete(self, FIELD_EXPR);
            } else if self.current() == L_BRACK {
                let marker = expr.precede(self);
                self.bump();
                self.expr();
                self.expect(R_BRACK, "`]`");
                expr = marker.complete(self, SUBSCRIPT_EXPR);
            } else {
                return Some(expr);
            }
        }
    }

    /// The name of a field after `.` and a base that isn't a path, which, as in GoogleSQL,
    /// isn't a reserved keyword.
    fn field_after_expr(&mut self) {
        let reserved = self.current() == WORD
            && is_reserved(self.nth_text(0))
            && !self.nth_text(0).as_bytes()[0].is_ascii_digit();
        if reserved {
            self.error_expected("a name");
            return;
        }
        self.field_name_ref();
    }

    /// GoogleSQL's unpack, `**x` of a struct's or a proto's fields, at the current token, which
    /// it reports and skips with the expression after it, in an `ERROR` node; `None` without one.
    pub(super) fn unpack(&mut self) -> Option<CompletedMarker> {
        if !(self.current() == STAR && self.nth(1) == STAR) {
            return None;
        }
        let marker = self.start();
        let range = self.range().cover(self.nth_range(1));
        self.error(
            DiagnosticCode::Unsupported,
            range,
            "avenger-sql has no `**` unpack; a struct's fields are `s.*`",
        );
        self.bump();
        self.bump();
        self.primary();
        Some(marker.complete(self, ERROR))
    }

    /// A literal, a name, a call, or a form in parentheses or brackets.
    pub(super) fn primary(&mut self) -> Option<CompletedMarker> {
        if let Some(unpack) = self.unpack() {
            return Some(unpack);
        }
        match self.current() {
            INTEGER | FLOAT => {
                let marker = self.start();
                self.bump();
                Some(marker.complete(self, LITERAL))
            }
            STRING | BYTES => {
                let marker = self.start();
                self.string_literal();
                Some(marker.complete(self, LITERAL))
            }
            PARAM | POSITIONAL => {
                let marker = self.start();
                self.bump();
                Some(marker.complete(self, PARAM_EXPR))
            }
            L_BRACE => {
                let marker = self.start();
                self.braced_fields();
                Some(marker.complete(self, BRACED_EXPR))
            }
            L_PAREN => Some(self.parenthesized()),
            L_BRACK => {
                let marker = self.start();
                self.array_elements();
                Some(marker.complete(self, ARRAY_EXPR))
            }
            QUOTED_IDENT => self.name_or_call(),
            WORD => self.word_expr(),
            _ => {
                self.error_recover("an expression");
                None
            }
        }
    }

    /// Adjacent string literals, or adjacent bytes literals, as one literal. As in GoogleSQL,
    /// whitespace or a comment separates them.
    pub(super) fn string_literal(&mut self) {
        self.bump();
        while matches!(self.current(), STRING | BYTES) {
            if self.touches_previous() {
                let range = self.range();
                let at = range.start();
                self.error(
                    DiagnosticCode::AdjacentLiterals,
                    range,
                    "concatenated string literals need whitespace or a comment between them",
                )
                .fix(
                    "Add a space between the literals",
                    vec![TextEdit::new(TextRange::empty(at), " ")],
                );
            }
            self.bump();
        }
    }

    /// A form that starts with a word: a keyword form, a typed literal, a name or a call.
    fn word_expr(&mut self) -> Option<CompletedMarker> {
        let word = self.nth_text(0).to_ascii_uppercase();
        let next = self.nth(1);
        let marker = self.start();
        let kind = match word.as_str() {
            "NULL" | "TRUE" | "FALSE" => {
                self.bump_keyword();
                LITERAL
            }
            "CASE" => {
                self.case();
                CASE_EXPR
            }
            "MATCH" if self.match_expr_ahead() => {
                self.match_expr();
                MATCH_EXPR
            }
            "CAST" | "SAFE_CAST" if next == L_PAREN => {
                self.cast();
                CAST_EXPR
            }
            "EXTRACT" => {
                self.extract();
                EXTRACT_EXPR
            }
            // `interval(...)` of avenger's charts, beyond GoogleSQL: a group in parentheses that no
            // date part follows, as `INTERVAL (x) DAY` is an interval literal.
            "INTERVAL" if next == L_PAREN && !self.date_part_after_group(1) => {
                self.single_name_call(false);
                CALL_EXPR
            }
            "INTERVAL" => {
                self.bump_keyword();
                self.expr();
                self.record(Expected::Words(crate::INTERVAL_PARTS));
                self.name_ref(NameRole::Other);
                if self.eat_keyword("TO") {
                    self.record(Expected::Words(crate::INTERVAL_PARTS));
                    self.name_ref(NameRole::Other);
                }
                INTERVAL_EXPR
            }
            "WITH" if next == L_PAREN => {
                self.bump_keyword();
                self.parens(|p| {
                    if !p.keyword_at(1, "AS") {
                        p.error_expected("a name followed by AS");
                    }
                    while p.keyword_at(1, "AS") {
                        let binding = p.start();
                        let named = p.name(NameRole::Alias);
                        if !named {
                            binding.complete(p, WITH_BINDING);
                            break;
                        }
                        p.expect_keyword("AS");
                        p.expr();
                        p.expect(COMMA, "`,`");
                        binding.complete(p, WITH_BINDING);
                    }
                    p.expr();
                });
                WITH_EXPR
            }
            "EXISTS" => {
                self.bump_keyword();
                self.parenthesized_query();
                EXISTS_EXPR
            }
            "ARRAY" if next == L_PAREN => {
                self.bump_keyword();
                self.parenthesized_query();
                ARRAY_SUBQUERY_EXPR
            }
            "ARRAY" => {
                self.bump_keyword();
                if self.eat(LT) {
                    self.ty();
                    self.expect(GT, "`>`");
                }
                self.array_elements();
                ARRAY_EXPR
            }
            "NEW" => {
                self.bump_keyword();
                let ty = self.start();
                self.record(Expected::Type);
                self.named_type_path();
                ty.complete(self, NAMED_TYPE);
                self.braced_fields();
                BRACED_EXPR
            }
            "STRUCT" => {
                self.struct_literal();
                STRUCT_EXPR
            }
            "RANGE" if next == LT => {
                self.bump_keyword();
                self.bump();
                self.ty();
                self.expect(GT, "`>`");
                self.string_literal();
                TYPED_LITERAL
            }
            _ if TYPED_LITERALS.contains(&word.as_str()) && matches!(next, STRING | BYTES) => {
                self.bump_keyword();
                self.string_literal();
                TYPED_LITERAL
            }
            _ if RESERVED_FUNCTIONS.contains(&word.as_str()) && next == L_PAREN => {
                self.single_name_call(false);
                CALL_EXPR
            }
            "SELECT" => {
                marker.abandon(self);
                self.error_expected("an expression").help =
                    Some("a query starts with FROM, as in `(FROM t |> SELECT a)`".to_string());
                self.skip_until(|p| p.at_sync() || p.current() == COMMA);
                return None;
            }
            _ => {
                marker.abandon(self);
                return self.name_or_call();
            }
        };
        Some(marker.complete(self, kind))
    }

    /// A path, or a call when `(` follows it.
    fn name_or_call(&mut self) -> Option<CompletedMarker> {
        let bare = self.current() == WORD
            && BARE_CALLS
                .iter()
                .any(|call| call.eq_ignore_ascii_case(self.nth_text(0)))
            && self.nth(1) != DOT;
        let (path, _) = self.path(NameRole::Column)?;
        let marker = path.precede(self);
        if self.current() == L_PAREN {
            self.call_arguments(false);
            return Some(marker.complete(self, CALL_EXPR));
        }
        Some(marker.complete(self, if bare { CALL_EXPR } else { PATH_EXPR }))
    }

    /// The arguments and clauses of a call, from `(`, and its `OVER`.
    fn call_arguments(&mut self, chained: bool) {
        let list = self.start();
        self.parens(|p| {
            p.eat_keyword("DISTINCT");
            if p.current() == STAR {
                let star = p.start();
                p.bump();
                star.complete(p, STAR_ARG);
                while p.eat(COMMA) && !p.at_list_close() {
                    p.argument();
                }
            } else if p.current() != R_PAREN {
                // A trailing comma can come before the clauses of an aggregate call. A keyword that
                // `=>` follows names an argument, as in `order => k`, and starts no clause.
                let modifier = |p: &Self| {
                    p.nth(1) != FAT_ARROW
                        && (["IGNORE", "RESPECT", "WHERE", "HAVING", "ORDER", "LIMIT"]
                            .iter()
                            .any(|keyword| p.keyword_at(0, keyword))
                            || (p.keyword_at(0, "GROUP")
                                && (p.keyword_at(1, "BY") || p.nth(1) == EOF)))
                };
                if !chained || !modifier(p) {
                    p.comma_list_until(Self::argument, modifier);
                }
            }
            if p.at_keyword("IGNORE") || p.at_keyword("RESPECT") {
                let treatment = p.start();
                p.bump_keyword();
                p.expect_keyword("NULLS");
                treatment.complete(p, NULL_TREATMENT);
            }
            if p.at_keyword("WHERE") {
                let condition = p.start();
                p.bump_keyword();
                p.expr();
                condition.complete(p, CALL_WHERE);
            }
            if p.at_keyword("HAVING") {
                let having = p.start();
                p.bump_keyword();
                p.expect_keyword_of(&["MAX", "MIN"]);
                p.expr();
                having.complete(p, HAVING_CLAUSE);
            }
            if p.at_cursor() {
                p.record(Expected::Keyword(GROUP_KW));
            }
            if p.keyword_at(0, "GROUP") && (p.keyword_at(1, "BY") || p.nth(1) == EOF) {
                p.parse_call_group_by();
            }
            if p.at_keyword("ORDER") {
                p.order_by(|p| p.keyword_at(0, "LIMIT"));
            }
            if p.at_keyword("LIMIT") {
                let limit = p.start();
                p.bump_keyword();
                p.expr();
                limit.complete(p, CALL_LIMIT);
            }
        });
        list.complete(self, ARG_LIST);
        if self.at_keyword("OVER") {
            let over = self.start();
            self.bump_keyword();
            self.window_ref();
            over.complete(self, OVER_CLAUSE);
        }
    }

    /// `GROUP BY ()`, `GROUP BY ALL [EXCEPT (key, ...)]`, or `GROUP BY key, ...` inside a call.
    fn parse_call_group_by(&mut self) {
        let group_by = self.start();
        self.bump_keyword();
        if !self.expect_keyword("BY") {
            group_by.complete(self, CALL_GROUP_BY);
            return;
        }
        if self.at_cursor() {
            self.record(Expected::Keyword(ALL_KW));
            self.record(Expected::Expression);
        }
        if self.current() == L_PAREN && self.nth(1) == R_PAREN {
            self.bump();
            self.bump();
        } else if self.at_keyword("ALL") {
            self.bump_keyword();
            if self.at_keyword("EXCEPT") {
                let except = self.start();
                self.bump_keyword();
                self.parens(|p| {
                    if p.current() == R_PAREN || p.at_eof() {
                        if p.at_cursor() {
                            p.record(Expected::Expression);
                        }
                        p.error(
                            DiagnosticCode::Expected,
                            p.range(),
                            "GROUP BY ALL EXCEPT requires at least one key",
                        );
                    } else {
                        p.comma_list_until(Self::expr, |p| p.current() == R_PAREN);
                    }
                });
                except.complete(self, CALL_GROUP_BY_EXCEPT);
            }
        } else if self.keyword_at(0, "ROLLUP")
            || self.keyword_at(0, "CUBE")
            || (self.keyword_at(0, "GROUPING") && self.keyword_at(1, "SETS"))
        {
            let range = self.range();
            self.error(
                DiagnosticCode::Unsupported,
                range,
                "ROLLUP, CUBE, and GROUPING SETS are not supported in an aggregate call's GROUP BY",
            );
            self.skip_until(|p| {
                p.current() == R_PAREN || p.at_keyword("ORDER") || p.at_keyword("LIMIT")
            });
        } else if self.current() == R_PAREN || self.at_keyword("ORDER") || self.at_keyword("LIMIT")
        {
            self.error_expected("a grouping key, `()`, or `ALL`");
        } else {
            self.comma_list_until(Self::expr, |p| {
                p.at_keyword("ORDER") || p.at_keyword("LIMIT")
            });
        }
        group_by.complete(self, CALL_GROUP_BY);
    }

    // The arrow distinguishes a parameter list from a tuple or grouped expression.
    fn lambda_header(&self) -> bool {
        if self.current() != L_PAREN {
            return self.ident_at(0) && self.nth(1) == THIN_ARROW;
        }
        let mut i = 1;
        if self.nth(i) != R_PAREN {
            loop {
                if !self.ident_at(i) {
                    return false;
                }
                i += 1;
                if self.nth(i) != COMMA {
                    break;
                }
                i += 1;
            }
        }
        self.nth(i) == R_PAREN && self.nth(i + 1) == THIN_ARROW
    }

    /// A lambda `(a, b) -> expr` or `a -> expr`, outside an argument list (such as `WITH STREAM
    /// REDUCE`).
    pub(super) fn lambda_expr(&mut self) {
        if !self.lambda_header() {
            self.error_expected("a lambda such as `(cur, next) -> expr`");
            return;
        }
        let marker = self.start();
        self.parse_lambda_body();
        marker.complete(self, LAMBDA_ARG);
    }

    fn parse_lambda_body(&mut self) {
        if self.eat(L_PAREN) {
            if self.current() != R_PAREN {
                loop {
                    self.name(NameRole::Parameter);
                    if !self.eat(COMMA) {
                        break;
                    }
                }
            }
            self.bump();
        } else {
            self.name(NameRole::Parameter);
        }
        self.bump();
        self.expr();
    }

    /// An argument of a function call: a value, or `name => value`. Beyond GoogleSQL, the name
    /// can be a reserved word, as `range => 1`, since no expression starts with a keyword that
    /// `=>` follows.
    fn argument(&mut self) {
        self.record_name(NameRole::Parameter);
        let marker = self.start();
        let named = matches!(self.current(), WORD | QUOTED_IDENT) && self.nth(1) == FAT_ARROW;
        if named {
            let name = self.start();
            self.bump();
            name.complete(self, NAME_REF);
            self.bump();
        }
        if self.lambda_header() {
            self.parse_lambda_body();
            marker.complete(self, LAMBDA_ARG);
            return;
        }
        if named {
            self.eat(AMP);
            self.expr();
            marker.complete(self, NAMED_ARG);
            return;
        }
        // The marker of a target, which an expression never starts with.
        self.eat(AMP);
        self.expr();
        if self.keyword_at(0, "AS") {
            let path = self.start();
            self.bump_keyword();
            self.path(NameRole::Field);
            path.complete(self, REPLACEMENT_PATH);
        }
        marker.complete(self, ARG);
    }

    /// An argument of a table function call: a value, `TABLE name`, or either after `name =>`.
    fn table_argument(&mut self) {
        // GoogleSQL's arguments of a model, a connection, columns and an input table.
        let other = [
            ("DESCRIPTOR", L_PAREN),
            ("MODEL", WORD),
            ("CONNECTION", WORD),
        ]
        .iter()
        .find(|(word, next)| self.keyword_at(0, word) && self.nth(1) == *next)
        .map(|(word, _)| word.to_string())
        .or_else(|| {
            (self.keyword_at(0, "INPUT") && self.keyword_at(1, "TABLE"))
                .then(|| "INPUT TABLE".to_string())
        });
        if let Some(word) = other {
            let range = self.range();
            self.error(
                DiagnosticCode::Unsupported,
                range,
                format!("avenger-sql's table functions take no {word} argument"),
            );
            self.skip_until(|p| matches!(p.current(), COMMA | R_PAREN | SEMICOLON | EOF));
            return;
        }
        if self.current() == STAR {
            let range = self.range();
            self.error(
                DiagnosticCode::Expected,
                range,
                "a table function takes no `*` argument",
            );
            let marker = self.start();
            self.bump();
            marker.complete(self, ERROR);
            return;
        }
        let marker = self.start();
        if self.at_ident()
            && self.nth(1) == FAT_ARROW
            && self.keyword_at(2, "TABLE")
            && self.ident_at(3)
        {
            self.name_ref(NameRole::Parameter);
            self.bump();
            self.bump_keyword();
            self.path(NameRole::Table);
            marker.complete(self, NAMED_TABLE_ARG);
            return;
        }
        if self.keyword_at(0, "TABLE") && self.nth(1) == L_PAREN {
            // GoogleSQL's `TABLE(t PARTITION BY ...)`, a table argument with its partitions.
            let range = self.range();
            self.error(
                DiagnosticCode::Unsupported,
                range,
                "avenger-sql's table arguments are `TABLE t`, without PARTITION BY or ORDER BY",
            );
            self.skip_until(|p| matches!(p.current(), COMMA | R_PAREN | SEMICOLON | EOF));
            marker.complete(self, ERROR);
            return;
        }
        if self.keyword_at(0, "TABLE") && self.ident_at(1) {
            self.bump_keyword();
            self.path(NameRole::Table);
            marker.complete(self, TABLE_ARG);
            return;
        }
        marker.abandon(self);
        self.argument();
    }

    /// The arguments of a table function call, in parentheses.
    pub(super) fn table_arguments(&mut self) {
        let marker = self.start();
        self.paren_list(Self::table_argument, true);
        marker.complete(self, ARG_LIST);
    }

    /// `(expr)`, a tuple of two values or more, or a query in parentheses.
    fn parenthesized(&mut self) -> CompletedMarker {
        let marker = self.start();
        if self.query_at(1) {
            self.parenthesized_query();
            return marker.complete(self, SUBQUERY_EXPR);
        }
        // `((FROM t) |> WHERE x)` is a query, and `((FROM t) + 1)` an expression.
        if self.nth(1) == L_PAREN
            && self
                .attempt(|p| {
                    p.parenthesized_query();
                })
                .is_ok()
        {
            return marker.complete(self, SUBQUERY_EXPR);
        }
        let opened = self.open_paren();
        self.expr();
        let mut tuple = false;
        while self.current() == COMMA {
            if self.nth(1) == R_PAREN && !tuple {
                // GoogleSQL has no tuple of one value.
                let error = self.start();
                let comma = self.bump();
                error.complete(self, ERROR);
                self.error(
                    DiagnosticCode::Expected,
                    comma,
                    "a value in parentheses takes no trailing comma",
                )
                .help("a tuple has two values or more, as in `(a, b)`")
                .fix("Remove the comma", vec![TextEdit::new(comma, "")]);
                break;
            }
            self.bump();
            if self.current() == R_PAREN {
                break;
            }
            tuple = true;
            self.expr();
        }
        self.close_paren(opened);
        marker.complete(self, if tuple { TUPLE_EXPR } else { PAREN_EXPR })
    }

    /// `[elements]`, after `ARRAY` and its type, when the array has them.
    fn array_elements(&mut self) {
        if !self.expect(L_BRACK, "`[`") {
            return;
        }
        if self.current() != R_BRACK {
            self.comma_list(Self::expr);
        }
        self.expect(R_BRACK, "`]`");
    }

    /// `STRUCT[<fields>](values)`
    fn struct_literal(&mut self) {
        self.bump_keyword();
        if self.eat(LT) {
            self.struct_fields();
        }
        if self.current() == L_BRACE {
            self.braced_fields();
            return;
        }
        self.paren_list(
            |p| {
                let marker = p.start();
                p.expr();
                if p.at_keyword("AS") {
                    let alias = p.start();
                    p.bump_keyword();
                    p.name(NameRole::Field);
                    alias.complete(p, ALIAS);
                }
                marker.complete(p, ALIASED_EXPR);
            },
            true,
        );
    }

    fn braced_fields(&mut self) {
        let fields = self.start();
        if self.expect(L_BRACE, "`{`") {
            if self.current() != R_BRACE {
                self.comma_list_until(
                    |p| {
                        let field = p.start();
                        if p.name(NameRole::Field) && p.expect(COLON, "`:`") {
                            p.expr();
                        }
                        field.complete(p, BRACED_FIELD);
                    },
                    |p| p.current() == R_BRACE,
                );
            }
            self.expect(R_BRACE, "`}`");
        }
        fields.complete(self, BRACED_FIELDS);
    }

    fn case(&mut self) {
        self.bump_keyword();
        if !self.at_keyword("WHEN") {
            self.expr();
        }
        let mut whens = 0;
        while self.at_keyword("WHEN") {
            let marker = self.start();
            self.bump_keyword();
            self.expr();
            self.expect_keyword("THEN");
            self.expr();
            marker.complete(self, WHEN_CLAUSE);
            whens += 1;
        }
        if whens == 0 {
            self.error_expected("`WHEN`");
        }
        if self.at_keyword("ELSE") {
            let marker = self.start();
            self.bump_keyword();
            self.expr();
            marker.complete(self, ELSE_CLAUSE);
        }
        self.expect_keyword("END");
    }

    pub(super) fn match_expr_ahead_at(&self, start: usize) -> bool {
        // Scan forward at nesting depth 0 for `WHEN` before expression/clause terminators so
        // unary operators (`MATCH -1`, `MATCH NOT x`) and postfix expressions (`MATCH (a).f`)
        // parse as `MATCH_EXPR`, while `SELECT match m FROM t` remains a column alias.
        let mut i = start + 1;
        let mut delim_depth: usize = 0;
        let mut block_depth: usize = 0;
        loop {
            match self.nth(i) {
                EOF | SEMICOLON => return false,
                L_PAREN | L_BRACK | L_BRACE => delim_depth += 1,
                R_PAREN | R_BRACK | R_BRACE => {
                    if delim_depth == 0 {
                        return false;
                    }
                    delim_depth -= 1;
                }
                COMMA if delim_depth == 0 && block_depth == 0 => return false,
                PIPE if delim_depth == 0 && block_depth == 0 && self.nth(i + 1) == GT => {
                    return false;
                }
                WORD if delim_depth == 0 => {
                    let kw = self.nth_text(i).to_ascii_uppercase();
                    match kw.as_str() {
                        "WHEN" if block_depth == 0 => return i > start + 1,
                        "CASE" | "MATCH" => block_depth += 1,
                        "END" if block_depth > 0 => block_depth -= 1,
                        "END" | "THEN" | "ELSE" | "FROM" | "WHERE" | "GROUP" | "ORDER"
                        | "LIMIT" | "HAVING" | "WINDOW" | "UNION" | "INTERSECT" | "EXCEPT"
                            if block_depth == 0 =>
                        {
                            return false;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn match_expr_ahead(&self) -> bool {
        self.match_expr_ahead_at(0)
    }

    fn match_expr(&mut self) {
        self.bump_keyword();
        self.expr();
        let mut whens = 0;
        while self.at_keyword("WHEN") {
            let marker = self.start();
            self.bump_keyword();
            self.pattern();
            self.match_guard();
            self.expect_keyword("THEN");
            self.expr();
            marker.complete(self, MATCH_ARM);
            whens += 1;
        }
        if whens == 0 {
            self.missing_match_when();
        }
        if self.at_keyword("ELSE") {
            let marker = self.start();
            self.bump_keyword();
            self.expr();
            marker.complete(self, ELSE_CLAUSE);
        }
        self.expect_keyword("END");
    }

    /// `CAST(expr AS type [FORMAT format [AT TIME ZONE zone]])`, or `SAFE_CAST`.
    fn cast(&mut self) {
        self.bump_keyword();
        self.parens(|p| {
            p.expr();
            p.expect_keyword("AS");
            p.ty();
            if p.at_keyword("FORMAT") {
                let format = p.start();
                p.bump_keyword();
                p.expr();
                p.time_zone();
                format.complete(p, FORMAT_CLAUSE);
            }
        });
    }

    /// `[AT TIME ZONE zone]`
    fn time_zone(&mut self) {
        if !self.at_keywords(&["AT", "TIME", "ZONE"]) {
            return;
        }
        let marker = self.start();
        self.eat_keywords(&["AT", "TIME", "ZONE"]);
        self.expr();
        marker.complete(self, TIME_ZONE);
    }

    /// `EXTRACT(part FROM expr [AT TIME ZONE zone])`
    fn extract(&mut self) {
        self.bump_keyword();
        self.parens(|p| {
            p.record_name(NameRole::DatePart);
            p.name_or_call();
            p.expect_keyword("FROM");
            p.expr();
            p.time_zone();
        });
    }

    /// `ORDER BY` keys, up to a token that `ends` accepts after a trailing comma.
    pub(super) fn order_by(&mut self, ends: impl Fn(&Self) -> bool) {
        let marker = self.start();
        self.bump_keyword();
        self.expect_keyword("BY");
        self.comma_list_until(
            |p| {
                let key = p.start();
                p.expr();
                p.eat_keyword_of(&["ASC", "DESC"]);
                p.nulls();
                key.complete(p, ORDER_KEY);
            },
            ends,
        );
        marker.complete(self, ORDER_BY);
    }

    /// `[NULLS {FIRST | LAST}]`
    pub(super) fn nulls(&mut self) {
        if !self.eat_keyword("NULLS") {
            return;
        }
        self.expect_keyword_of(&["FIRST", "LAST"]);
    }

    /// The window of `OVER` or of `WINDOW name AS`.
    pub(super) fn window_ref(&mut self) {
        if self.current() != L_PAREN {
            self.name_ref(NameRole::Window);
            return;
        }
        let marker = self.start();
        self.parens(|p| {
            p.record_name(NameRole::Window);
            if p.at_ident() {
                p.name_ref(NameRole::Window);
            }
            if p.at_keyword("PARTITION") {
                let partition = p.start();
                p.bump_keyword();
                p.expect_keyword("BY");
                p.comma_list_until(Self::expr, |p| {
                    ["ORDER", "ROWS", "RANGE"]
                        .iter()
                        .any(|keyword| p.keyword_at(0, keyword))
                });
                partition.complete(p, PARTITION_BY);
            }
            if p.at_keyword("ORDER") {
                p.order_by(|p| p.keyword_at(0, "ROWS") || p.keyword_at(0, "RANGE"));
            }
            if p.at_keyword("ROWS") || p.at_keyword("RANGE") {
                p.frame();
            }
        });
        marker.complete(self, WINDOW_SPEC);
    }

    fn frame(&mut self) {
        let marker = self.start();
        self.bump_keyword();
        if self.eat_keyword("BETWEEN") {
            self.frame_bound();
            self.expect_keyword("AND");
            self.frame_bound();
        } else {
            self.frame_bound();
        }
        marker.complete(self, FRAME);
    }

    fn frame_bound(&mut self) {
        let marker = self.start();
        if self.eat_keyword("UNBOUNDED") {
            self.expect_keyword_of(&["PRECEDING", "FOLLOWING"]);
        } else if !self.eat_keywords(&["CURRENT", "ROW"]) {
            self.expr();
            self.expect_keyword_of(&["PRECEDING", "FOLLOWING"]);
        }
        marker.complete(self, FRAME_BOUND);
    }

    // --- Types ---

    /// A type, such as `INT64`, `NUMERIC(10, 2)`, `ARRAY<STRING>`, `'circle'`, or `Circle | Rect`.
    pub(super) fn ty(&mut self) {
        let Some(first) = self.atom_ty() else {
            return;
        };
        if !self.at(BIT_OR) {
            return;
        }
        let union = first.precede(self);
        while self.eat(BIT_OR) {
            self.atom_ty();
        }
        union.complete(self, UNION_TYPE);
    }

    /// A single non-union type: named, array, struct, range, or string literal.
    pub(super) fn atom_ty(&mut self) -> Option<CompletedMarker> {
        if !self.enter() {
            return None;
        }
        self.record(Expected::Type);
        let marker = self.start();
        let kind = if self.nth(1) != DOT && self.eat_keyword("ARRAY") {
            self.expect(LT, "`<`");
            self.ty();
            self.expect(GT, "`>`");
            ARRAY_TYPE
        } else if self.nth(1) != DOT && self.eat_keyword("STRUCT") {
            if self.expect(LT, "`<`") {
                self.struct_fields();
            }
            STRUCT_TYPE
        } else if self.nth(1) != DOT && self.keyword_at(0, "RANGE") {
            // avenger-sql has no RANGE type, which the analysis reports, so it isn't expected.
            self.bump_keyword();
            self.expect(LT, "`<`");
            self.ty();
            self.expect(GT, "`>`");
            RANGE_TYPE
        } else if self.nth(1) != DOT && self.eat_keyword("INTERVAL") {
            NAMED_TYPE
        } else if self.current() == STRING {
            self.bump();
            LITERAL_TYPE
        } else if self.nth(1) != DOT && self.keyword_at(0, "NULL") {
            let range = self.range();
            self.error(
                DiagnosticCode::Unsupported,
                range,
                "All avenger-sql types are already nullable; omit NULL from the type",
            );
            let error = self.start();
            self.bump_keyword();
            error.complete(self, ERROR);
            NAMED_TYPE
        } else if self.keyword_at(0, "FUNCTION") && self.nth(1) == LT {
            // GoogleSQL's types of functions, as `FUNCTION<INT64 -> INT64>`.
            let range = self.range();
            self.error(
                DiagnosticCode::Unsupported,
                range,
                "avenger-sql has no function types",
            );
            let error = self.start();
            self.bump_keyword();
            self.bump();
            let mut depth = 1;
            while depth > 0 && !matches!(self.current(), EOF | SEMICOLON) {
                match self.current() {
                    MINUS if self.nth(1) == GT => {
                        self.bump();
                    }
                    LT => depth += 1,
                    GT => depth -= 1,
                    _ => {}
                }
                self.skip_balanced();
            }
            error.complete(self, ERROR);
            NAMED_TYPE
        } else {
            if self.named_type_path() && self.current() == L_PAREN {
                let params = self.start();
                self.paren_list(Self::type_parameter, false);
                params.complete(self, TYPE_PARAMS);
            }
            NAMED_TYPE
        };
        let completed = marker.complete(self, kind);
        self.leave();
        Some(completed)
    }

    // Return whether a valid path can still take numeric parameters.
    pub(super) fn named_type_path(&mut self) -> bool {
        if !self.name_ref(NameRole::Type) {
            return false;
        }
        while self.current() == DOT && self.nth(1) != STAR {
            self.bump();
            if !self.name_ref(NameRole::Type) {
                return false;
            }
        }
        if !self.at(LT) {
            return true;
        }
        let list = self.start();
        self.bump();
        loop {
            self.alias_argument("a type (omit angle brackets to use defaults)");
            if !self.alias_boundary() {
                self.error_expected("`,` or `>` after a type argument");
                self.skip_until(|p| p.alias_boundary());
            }
            if !self.eat(COMMA) {
                break;
            }
        }
        self.expect(GT, "`>`");
        list.complete(self, TYPE_ARGS);
        if self.current() == DOT && self.nth(1) != STAR {
            let path = self.start();
            while self.current() == DOT && self.nth(1) != STAR {
                self.bump();
                self.name_ref(NameRole::Field);
            }
            path.complete(self, FIELD_PATH);
        }
        false
    }

    fn alias_boundary(&self) -> bool {
        matches!(
            self.current(),
            GT | COMMA | SEMICOLON | EOF | L_BRACE | R_BRACE | L_PAREN | R_PAREN | PIPE | R_BRACK
        ) || self.keyword_at(0, "AS")
    }

    pub(super) fn alias_argument(&mut self, expected: &'static str) {
        if self.alias_boundary() {
            self.record(Expected::Type);
            self.error_expected(expected);
        } else {
            self.ty();
        }
    }

    /// A parameter of a type, such as `10` in `STRING(10)`: a literal or `MAX`.
    fn type_parameter(&mut self) {
        if self.eat_keyword("MAX") {
            return;
        }
        let literal = matches!(self.current(), INTEGER | FLOAT | STRING | BYTES)
            || self.at_keyword("TRUE")
            || self.at_keyword("FALSE");
        if !literal {
            self.error_recover("a literal or `MAX`");
            return;
        }
        self.primary();
    }

    /// The fields of `STRUCT<...>`, after `<` and through `>`. A field is a type, or a name
    /// and a type. A trailing `...` marks an open struct bound.
    pub(super) fn struct_fields(&mut self) {
        if self.eat(GT) {
            return;
        }
        loop {
            if self.current() == DOT
                && self.nth(1) == DOT
                && self.nth(2) == DOT
                && self.adjacent(0)
                && self.adjacent(1)
            {
                let rest = self.start();
                self.bump();
                self.bump();
                self.bump();
                rest.complete(self, STRUCT_REST);
                let _ = self.eat(COMMA);
                break;
            }
            let named = self.at_ident()
                && !matches!(self.nth(1), DOT | COMMA | GT | L_PAREN | LT | BIT_OR)
                && !self.keyword_at(1, "DEFAULT")
                && !self.keyword_at(1, "OPTIONS");
            let marker = self.start();
            if named {
                self.name(NameRole::Field);
            }
            self.ty();
            if !named && self.current() == DOT && self.nth(1) == STAR {
                self.bump();
                self.bump();
                if self.eat_keyword("EXCEPT") {
                    self.name_list(NameRole::Field);
                }
                marker.complete(self, STRUCT_SPREAD);
            } else {
                if self.eat_keyword("DEFAULT") {
                    self.expr_at(ADDITIVE);
                }
                if self.at_keyword("OPTIONS") {
                    self.options();
                }
                marker.complete(self, STRUCT_FIELD);
            }
            if !self.eat(COMMA) || self.at_list_close() {
                break;
            }
        }
        self.expect(GT, "`>`");
    }

    /// Whether the current `>` and the next one are adjacent, which makes `>>`.
    fn adjacent_gt(&self) -> bool {
        self.current() == GT && self.nth(1) == GT && self.adjacent(0)
    }

    /// Whether the current `<` and a `>` after it are adjacent, which makes `<>`.
    fn adjacent_lt_gt(&self) -> bool {
        self.current() == LT && self.nth(1) == GT && self.adjacent(0)
    }
}
