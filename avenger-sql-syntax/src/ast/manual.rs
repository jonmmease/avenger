//! The accessors that decode text or read tokens together: names, literal values, operators,
//! and the modifiers of `CREATE` statements.

use super::*;
use rowan::{TextRange, TextSize};

use crate::{escape, SyntaxKind::*};

/// The text of a name, without its backticks and with its escapes decoded. A table's dashed
/// first name, such as `my-project-2.` in `my-project-2.dataset`, is its text without the dot
/// that its last number holds.
fn name_text(node: &SyntaxNode) -> Option<String> {
    let parts: Vec<SyntaxToken> = tokens(node).collect();
    match parts.as_slice() {
        [] => None,
        [token] if token.kind() == QUOTED_IDENT => {
            String::from_utf8(escape::value(token.text())?).ok()
        }
        [token] => Some(token.text().to_string()),
        parts => {
            let mut text: String = parts.iter().map(|token| token.text()).collect();
            if parts.last().is_some_and(|token| token.kind() == FLOAT) {
                text = text.trim_end_matches('.').to_string();
            }
            Some(text)
        }
    }
}

impl ArgList {
    /// The first positional argument of a chained call lies before the dot,
    /// outside this list's parentheses.
    pub fn receiver(&self) -> Option<Arg> {
        CallExpr::cast(self.syntax.parent()?)?.receiver()
    }

    /// Arguments in binding order. For punctuation and cursor positions
    /// within the parentheses use written_arguments instead.
    pub fn arguments(&self) -> impl Iterator<Item = Argument> + use<> {
        self.receiver()
            .map(Argument::Arg)
            .into_iter()
            .chain(self.written_arguments())
    }
}

impl Name {
    /// The name, without its backticks and with its escapes decoded.
    pub fn text(&self) -> Option<String> {
        name_text(&self.syntax)
    }
}

impl NameRef {
    /// The name, without its backticks and with its escapes decoded.
    pub fn text(&self) -> Option<String> {
        name_text(&self.syntax)
    }
}

impl Path {
    /// The names of the path, in order. A name that the tree lacks, or whose escapes are wrong,
    /// makes the result `None`.
    pub fn names(&self) -> Option<Vec<String>> {
        self.name_refs().map(|name| name.text()).collect()
    }
}

/// The kind of a [`Literal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiteralKind {
    Int,
    Float,
    String,
    Bytes,
    Null,
    True,
    False,
}

impl Literal {
    pub fn kind(&self) -> Option<LiteralKind> {
        let kind = match tokens(&self.syntax).next()?.kind() {
            INTEGER => LiteralKind::Int,
            FLOAT => LiteralKind::Float,
            STRING => LiteralKind::String,
            BYTES => LiteralKind::Bytes,
            NULL_KW => LiteralKind::Null,
            TRUE_KW => LiteralKind::True,
            FALSE_KW => LiteralKind::False,
            _ => return None,
        };
        Some(kind)
    }

    /// The value of an integer literal, decimal or hex after `0x`, or `None` when it is larger
    /// than `u64::MAX`. A literal has no sign: `-1` is a `PrefixExpr`.
    pub fn int_value(&self) -> Option<u64> {
        let token = self.int()?;
        let text = token.text();
        match text.get(..2) {
            Some("0x" | "0X") => u64::from_str_radix(&text[2..], 16).ok(),
            _ => text.parse().ok(),
        }
    }

    /// The value of a float literal, such as `1.5`, `1.` or `1e-3`.
    pub fn float_value(&self) -> Option<f64> {
        self.float()?.text().parse().ok()
    }

    /// The value of a string literal: its adjacent strings concatenated, with their escapes
    /// decoded, or `None` when an escape is wrong or the value isn't UTF-8.
    pub fn string_value(&self) -> Option<String> {
        string_of(&self.syntax)
    }

    /// The value of a bytes literal: its adjacent bytes literals concatenated, with their
    /// escapes decoded.
    pub fn bytes_value(&self) -> Option<Vec<u8>> {
        concatenated(&self.syntax, BYTES)
    }

    /// The value of a string literal, as [`Literal::string_value`] gives it, with the range in
    /// the text of each of its bytes, or `None` when the literal is no string, a string is
    /// unclosed, an escape is wrong, or the value isn't UTF-8.
    pub fn decoded_string(&self) -> Option<DecodedString> {
        let mut parts = tokens(&self.syntax)
            .filter(|token| token.kind() == STRING)
            .peekable();
        parts.peek()?;
        let mut value = Vec::new();
        let mut decoded = DecodedString::default();
        for part in parts {
            let quoted = escape::split(part.text())?;
            let start = usize::from(part.text_range().start()) + quoted.body_offset;
            let (bytes, spans) = escape::unescape_spans(quoted.body, quoted.raw, false).ok()?;
            value.extend(bytes);
            let at = |offset: usize| TextSize::from((start + offset) as u32);
            (decoded.spans).extend(
                spans
                    .into_iter()
                    .map(|span| TextRange::new(at(span.start), at(span.end))),
            );
            (decoded.bodies).push(TextRange::new(at(0), at(quoted.body.len())));
        }
        decoded.text = String::from_utf8(value).ok()?;
        Some(decoded)
    }
}

impl LiteralType {
    /// The decoded value of a singleton string literal type, such as `'circle'`.
    pub fn string_value(&self) -> Option<String> {
        string_of(&self.syntax)
    }
}

/// The value of a string literal with the place of each of its bytes in the text, which
/// [`Literal::decoded_string`] gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecodedString {
    /// The value: the literal's adjacent strings concatenated, with their escapes decoded.
    pub text: String,
    /// The range in the text of each byte of `text`: the byte itself, or the escape that gives
    /// it, so the bytes of one escape share its range.
    pub spans: Vec<TextRange>,
    /// The ranges in the text of the bodies of the literal's strings, between their quotes, in
    /// order.
    pub bodies: Vec<TextRange>,
}

impl DecodedString {
    /// The ranges in the text of the bytes `range` of the value, one in each body that they
    /// meet, so none holds the quotes between two strings, or none for an empty range.
    pub fn text_ranges(&self, range: std::ops::Range<usize>) -> Vec<TextRange> {
        let (Some(first), Some(last)) = (self.spans.get(range.start), range.end.checked_sub(1))
        else {
            return Vec::new();
        };
        let Some(last) = self.spans.get(last).filter(|_| range.end > range.start) else {
            return Vec::new();
        };
        let whole = TextRange::new(first.start(), last.end());
        (self.bodies.iter())
            .filter_map(|body| body.intersect(whole).filter(|range| !range.is_empty()))
            .collect()
    }
}

impl TypedLiteral {
    /// The value of the string of the literal, as [`Literal::string_value`] decodes it, such as
    /// `2024-01-01` in `DATE '2024-01-01'`.
    pub fn value(&self) -> Option<String> {
        string_of(&self.syntax)
    }
}

/// The string of the string literals of `node`, concatenated, with their escapes decoded.
fn string_of(node: &SyntaxNode) -> Option<String> {
    concatenated(node, STRING).and_then(|value| String::from_utf8(value).ok())
}

/// The concatenated values of the tokens of `node` of `kind`, or `None` when there are none or
/// one doesn't decode.
fn concatenated(node: &SyntaxNode, kind: SyntaxKind) -> Option<Vec<u8>> {
    let mut parts = tokens(node).filter(|token| token.kind() == kind).peekable();
    parts.peek()?;
    let mut value = Vec::new();
    for part in parts {
        value.extend(escape::value(part.text())?);
    }
    Some(value)
}

/// The operator of a [`BinExpr`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    /// `!=` or `<>`
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    BitOr,
    BitXor,
    BitAnd,
    ShiftLeft,
    ShiftRight,
    Add,
    Sub,
    Mul,
    Div,
    Concat,
}

impl BinExpr {
    /// The operator, which reads `<>` and `>>` from their two tokens.
    pub fn operator(&self) -> Option<BinaryOp> {
        let mut parts = tokens(&self.syntax);
        let first = parts.next()?;
        let second = parts.next().map(|token| token.kind());
        let op = match first.kind() {
            OR_KW => BinaryOp::Or,
            AND_KW => BinaryOp::And,
            EQ => BinaryOp::Eq,
            NEQ => BinaryOp::NotEq,
            LT if second == Some(GT) => BinaryOp::NotEq,
            LT => BinaryOp::Lt,
            LT_EQ => BinaryOp::LtEq,
            GT if second == Some(GT) => BinaryOp::ShiftRight,
            GT => BinaryOp::Gt,
            GT_EQ => BinaryOp::GtEq,
            BIT_OR => BinaryOp::BitOr,
            CARET => BinaryOp::BitXor,
            AMP => BinaryOp::BitAnd,
            SHL => BinaryOp::ShiftLeft,
            PLUS => BinaryOp::Add,
            MINUS => BinaryOp::Sub,
            STAR => BinaryOp::Mul,
            SLASH => BinaryOp::Div,
            CONCAT => BinaryOp::Concat,
            _ => return None,
        };
        Some(op)
    }
}

/// The operator of a [`PrefixExpr`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrefixOp {
    Neg,
    Plus,
    BitNot,
    Not,
}

impl PrefixExpr {
    pub fn operator(&self) -> Option<PrefixOp> {
        let op = match self.op()?.kind() {
            MINUS => PrefixOp::Neg,
            PLUS => PrefixOp::Plus,
            TILDE => PrefixOp::BitNot,
            NOT_KW => PrefixOp::Not,
            _ => return None,
        };
        Some(op)
    }
}

/// The scope of an object that a `CREATE` statement creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// `TEMP` or `TEMPORARY`, in a script or a data script.
    Temp,
    /// `PUBLIC`, in a module.
    Public,
    /// `PRIVATE`, in a module.
    Private,
}

/// The modifiers that the `CREATE` statements share.
pub trait CreateStmt: AstNode {
    /// Whether the statement has `OR REPLACE`.
    fn or_replace(&self) -> bool {
        tokens(self.syntax()).any(|token| token.kind() == REPLACE_KW)
    }

    /// Whether the statement has `IF NOT EXISTS`.
    fn if_not_exists(&self) -> bool {
        tokens(self.syntax()).any(|token| token.kind() == EXISTS_KW)
    }

    /// The keyword of the statement's scope: `TEMP`, `TEMPORARY`, `PUBLIC` or `PRIVATE`.
    fn scope_token(&self) -> Option<SyntaxToken> {
        tokens(self.syntax()).find(|token| {
            matches!(
                token.kind(),
                TEMP_KW | TEMPORARY_KW | PUBLIC_KW | PRIVATE_KW
            )
        })
    }

    fn scope_kind(&self) -> Option<Scope> {
        match self.scope_token()?.kind() {
            TEMP_KW | TEMPORARY_KW => Some(Scope::Temp),
            PUBLIC_KW => Some(Scope::Public),
            _ => Some(Scope::Private),
        }
    }

    /// The path that the statement names its object by.
    fn name_path(&self) -> Option<Path> {
        support::child(self.syntax(), 0)
    }
}

impl CreateStmt for CreateTableStmt {}
impl CreateStmt for CreateStreamStmt {}
impl CreateStmt for CreateFunctionStmt {}
impl CreateStmt for CreateComponentStmt {}
impl CreateStmt for CreateTypeStmt {}
impl CreateStmt for CreateConstantStmt {}

impl NamedType {
    /// Only a simple name can refer to a built-in or a type parameter.
    pub fn name_ref(&self) -> Option<NameRef> {
        let mut parts = self.name_refs();
        let first = parts.next()?;
        parts.next().is_none().then_some(first)
    }
}
impl CreateStmt for CreateExternalTableStmt {}
impl CreateStmt for CreateViewStmt {}
impl CreateStmt for CreateSchemaStmt {}

/// The kind of stateful view that a [`CreateComponentStmt`] creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ComponentKind {
    Component,
    Tool,
    Mark,
}

impl ComponentKind {
    pub fn noun(self) -> &'static str {
        match self {
            ComponentKind::Component => "component",
            ComponentKind::Tool => "tool",
            ComponentKind::Mark => "mark",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ComponentKind::Component => "Component",
            ComponentKind::Tool => "Tool",
            ComponentKind::Mark => "Mark",
        }
    }
}

impl CreateComponentStmt {
    /// Whether this statement defines a component, tool, or mark.
    pub fn kind(&self) -> ComponentKind {
        if self.tool_kw().is_some() {
            ComponentKind::Tool
        } else if self.mark_kw().is_some() {
            ComponentKind::Mark
        } else {
            ComponentKind::Component
        }
    }

    /// Whether this statement defines a tool (`CREATE ... TOOL`).
    pub fn is_tool(&self) -> bool {
        self.kind() == ComponentKind::Tool
    }

    /// Whether this statement defines a mark (`CREATE ... MARK`).
    pub fn is_mark(&self) -> bool {
        self.kind() == ComponentKind::Mark
    }

    /// The `COMPONENT`, `TOOL`, or `MARK` keyword token of the statement.
    pub fn kind_kw(&self) -> Option<SyntaxToken> {
        self.component_kw()
            .or_else(|| self.tool_kw())
            .or_else(|| self.mark_kw())
    }
}

/// The kind of a function that a [`CreateFunctionStmt`] creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FunctionKind {
    Scalar,
    Aggregate,
    /// A `CREATE FUNCTION` with the caller's window, `OVER name`.
    Window,
    Table,
}

impl ParamType {
    /// Whether the type is `SELECTION`, the type of a selection target of a component.
    pub fn is_selection(&self) -> bool {
        matches!(self, ParamType::Type(ty) if ty.syntax().text().to_string().eq_ignore_ascii_case("SELECTION"))
    }

    /// Whether the type is `STREAM (...)`.
    pub fn is_stream(&self) -> bool {
        matches!(self, ParamType::StreamType(_))
    }

    /// Whether the type is `MEASURE<...>`.
    pub fn is_measure(&self) -> bool {
        matches!(self, ParamType::MeasureType(_))
    }

    /// Whether the type is a `COLUMN` or `COLUMNS` selector.
    pub fn is_selector(&self) -> bool {
        matches!(self, ParamType::SelectorType(_))
    }

    /// Whether the type is a `COLUMNS` / `COLUMNS<T>` selector.
    pub fn is_columns(&self) -> bool {
        matches!(self, ParamType::SelectorType(s) if s.columns_kw().is_some())
    }

    /// Whether the type is `TOOLS` (case-insensitive, with no type args or params).
    pub fn is_tools(&self) -> bool {
        matches!(self, ParamType::Type(ty) if is_named_kw(ty, "TOOLS"))
    }

    /// Whether the type is the deprecated/unsupported `TOOL` or `ARRAY<TOOL>` spelling.
    pub fn is_legacy_tool_type(&self) -> bool {
        match self {
            ParamType::Type(Type::ArrayType(arr)) => {
                arr.ty().is_some_and(|ty| is_named_kw(&ty, "TOOL"))
            }
            ParamType::Type(ty) => is_named_kw(ty, "TOOL"),
            _ => false,
        }
    }
}

fn is_named_kw(ty: &Type, word: &str) -> bool {
    let Type::NamedType(named) = ty else {
        return false;
    };
    named.type_args().is_none()
        && named.type_params().is_none()
        && named
            .name_ref()
            .and_then(|n| n.text())
            .is_some_and(|t| t.eq_ignore_ascii_case(word))
}

impl Parameter {
    /// Whether this parameter of a component or tool is a `MEASURE<...>` parameter.
    pub fn is_measure_param(&self) -> bool {
        self.param_type().is_some_and(|ty| ty.is_measure())
    }

    /// Whether this parameter is a `COLUMNS` / `COLUMNS<T>` selector parameter.
    pub fn is_columns_param(&self) -> bool {
        self.param_type().is_some_and(|ty| ty.is_columns())
    }

    /// Whether this parameter is a `TOOLS` forwarding parameter.
    pub fn is_tools_param(&self) -> bool {
        self.param_type().is_some_and(|ty| ty.is_tools())
    }

    /// Whether this parameter of a component or tool reads values from the caller's rows: an `IN`
    /// parameter (with or without explicit `IN`), without `NOT AGGREGATE`, and not a `SELECTION`,
    /// `STREAM`, `MEASURE<...>`, `TOOLS`, or selector (`COLUMN`/`COLUMNS`).
    pub fn reads_rows(&self) -> bool {
        let is_in = self.mode().is_none_or(|token| token.kind() == IN_KW);
        is_in
            && self.not_kw().is_none()
            && !self.param_type().is_some_and(|ty| {
                ty.is_selection()
                    || ty.is_stream()
                    || ty.is_measure()
                    || ty.is_selector()
                    || ty.is_tools()
            })
    }
}

impl CreateFunctionStmt {
    pub fn function_kind(&self) -> FunctionKind {
        if self.aggregate_kw().is_some() {
            FunctionKind::Aggregate
        } else if self.table_kw().is_some() {
            FunctionKind::Table
        } else if self.caller_window().is_some() {
            FunctionKind::Window
        } else {
            FunctionKind::Scalar
        }
    }
}

impl crate::Parse {
    /// The root as a [`Script`], when the text was parsed as a script or a data script.
    pub fn script(&self) -> Option<Script> {
        Script::cast(self.syntax())
    }

    /// The root as a [`Module`], when the text was parsed as a module.
    pub fn module(&self) -> Option<Module> {
        Module::cast(self.syntax())
    }
}

impl Argument {
    /// The label before `=>`, separate from a lambda's parameter declarations.
    pub fn label(&self) -> Option<NameRef> {
        match self {
            Self::LambdaArg(a) => a.name_ref(),
            Self::NamedArg(a) => a.name_ref(),
            Self::NamedTableArg(a) => a.name_ref(),
            _ => None,
        }
    }

    pub fn positional_value(&self) -> bool {
        matches!(self, Self::Arg(_) | Self::LambdaArg(_)) && self.label().is_none()
    }
}

/// The source column of a [`RenameItem`]: a column name or a selector.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RenameSource {
    Name(NameRef),
    Selector(ColumnAlias),
}

/// The new name of a [`RenameItem`]: a plain name or a `COLUMN(...)` alias.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RenameTarget {
    Name(Name),
    Alias(ColumnAlias),
}

impl RenameItem {
    /// The column being renamed, before optional `AS`.
    pub fn source(&self) -> Option<RenameSource> {
        if let Some(name) = self.name_ref() {
            return Some(RenameSource::Name(name));
        }
        let mut aliases = support::children::<ColumnAlias>(&self.syntax);
        let first = aliases.next()?;
        if aliases.next().is_some() || self.name().is_some() {
            return Some(RenameSource::Selector(first));
        }
        let after_as = self
            .as_kw()
            .is_some_and(|kw| kw.text_range().end() <= first.range().start());
        (!after_as).then_some(RenameSource::Selector(first))
    }

    /// The new name of the renamed column, after optional `AS`.
    pub fn target(&self) -> Option<RenameTarget> {
        if let Some(name) = self.name() {
            return Some(RenameTarget::Name(name));
        }
        let mut aliases = support::children::<ColumnAlias>(&self.syntax);
        let first = aliases.next()?;
        if let Some(second) = aliases.next() {
            return Some(RenameTarget::Alias(second));
        }
        if self.name_ref().is_some() {
            return Some(RenameTarget::Alias(first));
        }
        let after_as = self
            .as_kw()
            .is_some_and(|kw| kw.text_range().end() <= first.range().start());
        after_as.then_some(RenameTarget::Alias(first))
    }
}
