//! Strings with their own language include inline JavaScript, Typst markup, format patterns,
//! regular expressions and typed values such as `DATE '2024-01-01'`.
//! The language server leaves these to the editor's Tree-sitter injections.
//! [`Document::highlights`] keeps their classes for tools without injections.

use avenger_sql_syntax::{SyntaxKind, TextRange};

use crate::Document;

/// The language of a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Embedded {
    /// Typst markup, in a string whose parameter takes markup.
    Typst,
    /// A format pattern, of a chart's labels, text, or tooltip, or of a function such as
    /// `FORMAT_DATE`.
    Format,
    /// A regular expression, in RE2's syntax: the pattern of a function such as
    /// `REGEXP_CONTAINS`.
    Regex,
    /// The value of a typed literal: a date, a time, a datetime, a timestamp, a range, a number of
    /// a decimal type, or JSON.
    TypedValue,
    /// The inline body of a LANGUAGE js function.
    JavaScript,
}

/// A string literal in a language of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmbeddedString {
    /// The range of the literal, its quotes included. A literal of several adjacent strings, as
    /// `'a' 'b'`, is one range of Typst markup and a range for each string of a typed literal.
    pub range: TextRange,
    pub language: Embedded,
}

impl Document {
    /// The strings in a language of their own, in the order of the text.
    pub fn embedded_strings(&self) -> Vec<EmbeddedString> {
        let model = self.model();
        let markup = (model.markup.iter()).map(|&range| EmbeddedString {
            range,
            language: Embedded::Typst,
        });
        let formats = (model.formats.iter()).map(|&range| EmbeddedString {
            range,
            language: Embedded::Format,
        });
        let regexes = (model.regexes.iter()).map(|&range| EmbeddedString {
            range,
            language: Embedded::Regex,
        });
        let mut strings: Vec<_> = markup.chain(formats).chain(regexes).collect();
        for node in self.root().descendants() {
            match node.kind() {
                SyntaxKind::JS_INLINE => strings.push(EmbeddedString {
                    range: node.text_range(),
                    language: Embedded::JavaScript,
                }),
                SyntaxKind::TYPED_LITERAL => strings.extend(
                    node.children_with_tokens()
                        .filter_map(|element| element.into_token())
                        .filter(|token| token.kind() == SyntaxKind::STRING)
                        .map(|token| EmbeddedString {
                            range: token.text_range(),
                            language: Embedded::TypedValue,
                        }),
                ),
                _ => {}
            }
        }
        strings.sort_by_key(|string| string.range.start());
        strings
    }
}
