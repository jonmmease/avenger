//! Value patterns for `MATCH` and `|> MATCH`: struct destructuring, named-type patterns,
//! bare type patterns, `AS` bindings, tuple patterns, or-patterns, literals, `NULL`, and `_`.

use super::{CompletedMarker, Parser};
use crate::{
    diagnostic::DiagnosticCode,
    NameRole,
    SyntaxKind::*,
};

impl Parser<'_> {
    /// Parse a value pattern: `p1 | p2 | ... [AS <name>]`.
    pub(super) fn pattern(&mut self) -> Option<CompletedMarker> {
        if !self.enter() {
            return None;
        }
        let result = self.or_pattern().map(|base| {
            if !self.at_keyword("AS") {
                return base;
            }
            let marker = base.precede(self);
            self.bump_keyword();
            self.name(NameRole::Alias);
            marker.complete(self, AS_PATTERN)
        });
        self.leave();
        result
    }

    /// Parse `<atomic> (| <atomic>)*`.
    fn or_pattern(&mut self) -> Option<CompletedMarker> {
        let first = self.atomic_pattern()?;
        if !self.at(BIT_OR) {
            return Some(first);
        }
        let marker = first.precede(self);
        while self.eat(BIT_OR) {
            self.atomic_pattern();
        }
        Some(marker.complete(self, OR_PATTERN))
    }

    /// Parse a single non-`|`, non-`AS` pattern.
    fn atomic_pattern(&mut self) -> Option<CompletedMarker> {
        let marker = self.start();
        let kind = match self.current() {
            WORD if self.at_keyword("NULL") => {
                self.bump_keyword();
                NULL_PATTERN
            }
            WORD if self.at_keyword("TRUE") || self.at_keyword("FALSE") => {
                let lit = self.start();
                self.bump_keyword();
                lit.complete(self, LITERAL);
                LITERAL_PATTERN
            }
            STRING | BYTES => {
                let lit = self.start();
                self.string_literal();
                lit.complete(self, LITERAL);
                LITERAL_PATTERN
            }
            INTEGER | FLOAT => {
                let lit = self.start();
                self.bump();
                lit.complete(self, LITERAL);
                LITERAL_PATTERN
            }
            MINUS if matches!(self.nth(1), INTEGER | FLOAT) => {
                self.bump();
                let lit = self.start();
                self.bump();
                lit.complete(self, LITERAL);
                LITERAL_PATTERN
            }
            WORD if ["ARRAY", "STRUCT", "RANGE", "INTERVAL"]
                .iter()
                .any(|w| self.at_keyword(w)) =>
            {
                self.atom_ty();
                TYPE_PATTERN
            }
            L_BRACE => {
                self.struct_pattern_fields();
                STRUCT_PATTERN
            }
            L_PAREN => {
                self.paren_list(
                    |p| {
                        p.pattern();
                    },
                    true,
                );
                TUPLE_PATTERN
            }
            WORD if self.nth_text(0) == "_" => {
                self.bump();
                WILDCARD_PATTERN
            }
            WORD if matches!(self.nth(1), STRING | BYTES)
                && super::expr::is_typed_literal_keyword(&self.nth_text(0)) =>
            {
                let tl = self.start();
                self.bump_keyword();
                self.string_literal();
                tl.complete(self, TYPED_LITERAL);
                LITERAL_PATTERN
            }
            _ if self.at_ident() => {
                if self.named_struct_pattern_ahead() {
                    let ty = self.start();
                    self.named_type_path();
                    ty.complete(self, NAMED_TYPE);
                    self.struct_pattern_fields();
                    STRUCT_PATTERN
                } else {
                    self.atom_ty();
                    TYPE_PATTERN
                }
            }
            _ => {
                marker.abandon(self);
                self.error_recover("a pattern");
                return None;
            }
        };
        Some(marker.complete(self, kind))
    }

    /// Parse `{ field[: pattern], ..., ... }`.
    fn struct_pattern_fields(&mut self) {
        if !self.expect(L_BRACE, "`{`") {
            return;
        }
        if self.current() != R_BRACE {
            self.comma_list_until(
                |p| {
                    if p.current() == DOT
                        && p.nth(1) == DOT
                        && p.nth(2) == DOT
                        && p.adjacent(0)
                        && p.adjacent(1)
                    {
                        let rest = p.start();
                        p.bump();
                        p.bump();
                        p.bump();
                        rest.complete(p, PATTERN_REST);
                        return;
                    }
                    let field = p.start();
                    if p.name(NameRole::Field) {
                        if p.eat(COLON) {
                            p.pattern();
                        } else if p.at_keyword("AS") {
                            let alias = p.start();
                            p.bump_keyword();
                            p.name(NameRole::Alias);
                            alias.complete(p, ALIAS);
                        }
                    }
                    field.complete(p, STRUCT_PATTERN_FIELD);
                },
                |p| p.current() == R_BRACE,
            );
        }
        self.expect(R_BRACE, "`}`");
    }

    /// Look ahead past `NameRef ('.' NameRef)* ('<' ... '>')?` for `{`.
    fn named_struct_pattern_ahead(&self) -> bool {
        let mut i = 1;
        while self.nth(i) == DOT && self.ident_at(i + 1) {
            i += 2;
        }
        if self.nth(i) == LT {
            let mut depth = 1;
            i += 1;
            while depth > 0 {
                match self.nth(i) {
                    LT => depth += 1,
                    GT => depth -= 1,
                    EOF | SEMICOLON => return false,
                    _ => {}
                }
                i += 1;
            }
        }
        self.nth(i) == L_BRACE
    }

    /// Parse optional `WHERE <expr>` guard inside a `MATCH` or `|> MATCH` arm.
    pub(super) fn match_guard(&mut self) {
        if !self.at_keyword("WHERE") {
            return;
        }
        let guard = self.start();
        self.bump_keyword();
        self.expr();
        guard.complete(self, MATCH_GUARD);
    }

    /// Report an error when a `MATCH` arm lacks `WHEN` (used by `expr.rs` and `query.rs`).
    pub(super) fn missing_match_when(&mut self) {
        self.error(
            DiagnosticCode::Expected,
            self.range(),
            "expected `WHEN` in MATCH",
        );
    }
}
