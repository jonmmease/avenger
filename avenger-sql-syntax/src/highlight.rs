//! Syntax highlighting from the tree.
//!
//! [`highlight`] classifies the tokens of a tree. Its classes follow the tree, not the token
//! stream: a word is a [`Highlight::Keyword`] only where the parser read it as a keyword, so a
//! column named `name` is a name in `|> SELECT name` and `NAME` is a keyword in `BY NAME`. A
//! name's class is its role, which the node around it gives: the path of a `FROM` item is a
//! table, the path of a call is a function, and the first name of a path in an expression is a
//! column. Only scope tells a column from a variable or a range variable, and a scalar function
//! from an aggregate, so a semantic model refines these roles, as avenger-sql's does, and gives
//! [`Highlight::EnumValue`] and [`NameRole::RangeVariable`], which the syntax never gives.
//!
//! The classes map onto the semantic tokens of the Language Server Protocol: `Keyword` to
//! `keyword`, `Comment` to `comment`, `String` to `string`, `EnumValue` to `enumMember`, `Number`
//! to `number`, `Operator` to `operator`, and the roles of names to `class` (tables), `function`
//! (every role of a function), `type`, `parameter`, `variable` (variables and range variables),
//! `property` (fields) and `namespace` (modules and schemas). The value of the option `format` of
//! files, [`Highlight::Format`], maps to `enumMember`, as a constant, and a URI of the option
//! `uris`, [`Highlight::Uri`], to `string`, which a host can show as a path. The classes of
//! Typst markup, [`Highlight::Typst`], map to the tokens of their kinds where the protocol has
//! one, such as `function`, `variable`, `keyword`, `number`, and `operator`, and the others, such
//! as strong text, to `string`, as the rest of their string.

use rowan::TextRange;

use crate::{
    ast::{self, AstNode},
    FunctionRole, NameRole,
    SyntaxKind::*,
    SyntaxNode, SyntaxToken,
};

/// The class of a range of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Highlight {
    Keyword,
    Comment,
    /// A string or a bytes literal.
    String,
    /// A string literal that a parameter takes as one value of a set, as `'normalize'` in
    /// `stack(n, offset => 'normalize')`. Only a semantic model gives this class.
    EnumValue,
    /// The string of the option `format` of the files that a statement reads, as `'CSV'` in
    /// `FROM FILES (format = 'CSV', ...)`, which a theme can show as a constant.
    Format,
    /// A string of the option `uris` of the files that a statement reads, as
    /// `'sales.csv'`, which a theme can show as a path.
    Uri,
    /// An integer or a float literal.
    Number,
    /// A query parameter: `@name` or `?`.
    QueryParameter,
    /// An operator, such as `+`, `=`, `||`, `=>` or `|>`.
    Operator,
    /// `(`, `)`, `[`, `]`, `,`, `.` or `;`.
    Punctuation,
    /// A name in a role.
    Name(NameRole),
    /// A range of Typst markup in a string whose parameter takes markup, such as the `#emph`
    /// of `title => '#emph[Mass]'`, by the class that Typst's highlighter gives it. Only
    /// avenger-sql-language gives this class, from the analysis and Typst's parser.
    Typst(TypstTag),
}

/// The class of a range of Typst markup, as Typst's highlighter (`typst_syntax::Tag`) names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypstTag {
    Comment,
    Punctuation,
    /// An escape sequence, a shorthand such as `--`, or a line break.
    Escape,
    Strong,
    Emph,
    Link,
    Raw,
    Label,
    Ref,
    Heading,
    ListMarker,
    ListTerm,
    MathDelimiter,
    MathOperator,
    MathGroupingParens,
    Keyword,
    Operator,
    Number,
    String,
    /// The name of a function or a method, such as `emph` in `#emph[...]`.
    Function,
    /// A variable in markup or math, such as `value` in `#value m/s`.
    Interpolated,
    Error,
}

/// A range of text and its class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HighlightRange {
    pub range: TextRange,
    pub highlight: Highlight,
    /// Whether the range is a name that its node defines, such as an alias, a parameter, or the
    /// name of a `CREATE`, rather than one that refers to a definition.
    pub definition: bool,
    /// Whether the range is the name of a target that its call marks with `&`, the variable or
    /// the selection that the call writes, as in `slider(&least, ...)`.
    pub written: bool,
}

/// The classes of the tokens of the tree `root`, in the order of the text, without overlaps.
/// Whitespace has no class, nor do the words that the parser skipped into `ERROR` nodes. A name
/// is one range, though a dashed table name, such as `my-project`, holds several tokens.
pub fn highlight(root: &SyntaxNode) -> Vec<HighlightRange> {
    let mut ranges = Vec::new();
    for token in root
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
    {
        let parent = token.parent();
        if let Some(name) = parent.filter(|node| matches!(node.kind(), NAME | NAME_REF)) {
            // A name is one range, at its first token.
            if name.first_token().as_ref() == Some(&token) {
                let (role, definition) = name_role(&name);
                ranges.push(HighlightRange {
                    range: name.text_range(),
                    highlight: Highlight::Name(role),
                    definition,
                    written: written(&name),
                });
            }
            continue;
        }
        // The operators of a pattern of `MATCH_RECOGNIZE`, where `?` is a quantifier, not a
        // query parameter.
        let in_pattern = (token.parent()).is_some_and(|node| {
            matches!(
                node.kind(),
                QUANTIFIER | PATTERN_ANCHOR | PATTERN_ALTERNATION
            )
        });
        let pattern_operator = in_pattern
            && matches!(
                token.kind(),
                POSITIONAL | STAR | PLUS | BIT_OR | CONCAT | CARET | DOLLAR
            );
        let class = match pattern_operator {
            true => Some(Highlight::Operator),
            false => file_string(&token).or_else(|| token_class(&token)),
        };
        if let Some(highlight) = class {
            ranges.push(HighlightRange {
                range: token.text_range(),
                highlight,
                definition: false,
                written: false,
            });
        }
    }
    ranges
}

/// Whether the name `name` is the whole value of an argument that `&` marks as a target.
fn written(name: &SyntaxNode) -> bool {
    let Some(argument) = (name.ancestors()).find(|node| matches!(node.kind(), ARG | NAMED_ARG))
    else {
        return false;
    };
    let value = argument
        .children_with_tokens()
        .skip_while(|child| child.kind() != AMP)
        .skip(1)
        .find_map(|child| child.into_node());
    value.is_some_and(|value| value.text_range() == name.text_range())
}

/// The class of a token that isn't part of a name.
fn token_class(token: &SyntaxToken) -> Option<Highlight> {
    let kind = token.kind();
    let class = match kind {
        COMMENT | HINT => Highlight::Comment,
        STRING | BYTES => Highlight::String,
        INTEGER | FLOAT => Highlight::Number,
        PARAM | POSITIONAL => Highlight::QueryParameter,
        EQ | NEQ | LT | LT_EQ | GT | GT_EQ | PLUS | MINUS | STAR | SLASH | CONCAT | BIT_OR
        | AMP | CARET | TILDE | SHL | THIN_ARROW | FAT_ARROW | PIPE => Highlight::Operator,
        L_PAREN | R_PAREN | L_BRACK | R_BRACK | L_BRACE | R_BRACE | COLON | COMMA | DOT
        | SEMICOLON => Highlight::Punctuation,
        _ if kind.is_keyword() => Highlight::Keyword,
        _ => return None,
    };
    Some(class)
}

/// The class of the string literal `token` when it is the value of `format`, or a URI of
/// `uris`, in the options of files: an external table's `OPTIONS (...)`, or `FROM FILES (...)`.
fn file_string(token: &SyntaxToken) -> Option<Highlight> {
    if token.kind() != STRING {
        return None;
    }
    let literal = token.parent().filter(|node| node.kind() == LITERAL)?;
    let parent = literal.parent()?;
    if parent.kind() == IMPORT_STYLESHEET_STMT {
        return Some(Highlight::Uri);
    }
    let (entry, class, option) = match parent.kind() {
        OPTION_ENTRY => (parent, Highlight::Format, "format"),
        ARRAY_EXPR => (
            parent.parent().filter(|node| node.kind() == OPTION_ENTRY)?,
            Highlight::Uri,
            "uris",
        ),
        _ => return None,
    };
    let list = entry.parent()?;
    let files = match list.kind() {
        FROM_FILES => true,
        OPTIONS => (list.parent()).is_some_and(|node| node.kind() == CREATE_EXTERNAL_TABLE_STMT),
        _ => false,
    };
    let name = ast::OptionEntry::cast(entry)?.name()?.text()?;
    (files && name.eq_ignore_ascii_case(option)).then_some(class)
}

/// The role of the `NAME` or `NAME_REF` node `name`, and whether the name is a definition.
fn name_role(name: &SyntaxNode) -> (NameRole, bool) {
    let Some(parent) = name.parent() else {
        return (NameRole::Other, false);
    };
    if name.kind() == NAME {
        let role = match parent.kind() {
            ALIAS | PIPE_AS | RENAME_ITEM | WITH_BINDING | AS_PATTERN => NameRole::Alias,
            STRUCT_PATTERN_FIELD => {
                let defines = parent
                    .children()
                    .all(|c| !ast::Pattern::can_cast(c.kind()) && !ast::Alias::can_cast(c.kind()));
                return (NameRole::Field, defines);
            }
            REPLACE_ITEM | COLUMN_DEF => NameRole::Column,
            STRUCT_FIELD => match parent.parent().map(|node| node.kind()) {
                Some(TABLE_TYPE) => NameRole::Column,
                _ => NameRole::Field,
            },
            NAMED_QUERY => NameRole::Query,
            NAMED_WINDOW => NameRole::Window,
            GENERIC_PARAM | ALIAS_PARAM => NameRole::Type,
            LAMBDA_ARG | PARAMETER => NameRole::Parameter,
            DECLARE_STMT => NameRole::Variable,
            BRACED_FIELD => NameRole::Field,
            OPTION_ENTRY => NameRole::Option,
            MEASURE => NameRole::Alias,
            PATTERN_DEFINITION => NameRole::PatternVariable,
            _ => NameRole::Other,
        };
        return (role, true);
    }
    let role = match parent.kind() {
        PATH => return path_role(name, &parent),
        NAMED_TYPE | GENERIC_PARAM | ALIAS_PARAM => NameRole::Type,
        FIELD_EXPR | FIELD_PATH => NameRole::Field,
        NAME_LIST => match parent.parent().map(|node| node.kind()) {
            Some(SET_STMT) => NameRole::Variable,
            Some(RETURN_STAR) => NameRole::Parameter,
            Some(STRUCT_SPREAD) => NameRole::Field,
            _ => NameRole::Column,
        },
        SET_STMT => NameRole::Variable,
        PIPE_DROP | ASSIGNMENT | RENAME_ITEM | ALTER_COLUMN => NameRole::Column,
        SELECTOR_TYPE | RETURN_STAR | COLUMN_ALIAS | NAMED_ARG | NAMED_TABLE_ARG | LAMBDA_ARG => {
            NameRole::Parameter
        }
        OVER_CLAUSE | WINDOW_SPEC | NAMED_WINDOW => NameRole::Window,
        INTERVAL_EXPR => NameRole::DatePart,
        PATTERN_VARIABLE => NameRole::PatternVariable,
        _ => NameRole::Other,
    };
    (role, false)
}

/// The role of a name of the path `path`, by the node that holds the path.
fn path_role(name: &SyntaxNode, path: &SyntaxNode) -> (NameRole, bool) {
    let first = path.children().next().as_ref() == Some(name);
    let Some(holder) = path.parent() else {
        return (NameRole::Other, false);
    };
    let role = match holder.kind() {
        TABLE_SOURCE | TABLE_ARG | NAMED_TABLE_ARG | WILDCARD | ALTER_TABLE_STMT
        | ALTER_VIEW_STMT | INSERT_STMT => NameRole::Table,
        TVF_SOURCE | PIPE_CALL => NameRole::Function(FunctionRole::Table),
        CALL_EXPR => NameRole::Function(FunctionRole::Unresolved),
        IMPORT_STMT | MODULE_STMT => NameRole::Module,
        // The value columns and the label column of an `UNPIVOT` are new names, and the columns
        // of its items are the input's.
        PATH_LIST if holder.parent().is_some_and(|p| p.kind() == UNPIVOT_CLAUSE) => {
            return (NameRole::Column, true)
        }
        UNPIVOT_CLAUSE => return (NameRole::Column, true),
        PATH_LIST => NameRole::Column,
        CREATE_TABLE_STMT
        | CREATE_STREAM_STMT
        | CREATE_EXTERNAL_TABLE_STMT
        | CREATE_VIEW_STMT
        | LOAD_DATA_STMT => return (NameRole::Table, true),
        CREATE_SCHEMA_STMT => return (NameRole::Schema, true),
        CREATE_FUNCTION_STMT => {
            let role = ast::CreateFunctionStmt::cast(holder)
                .map_or(FunctionRole::Scalar, |stmt| stmt.function_kind().into());
            return (NameRole::Function(role), true);
        }
        CREATE_COMPONENT_STMT => return (NameRole::Function(FunctionRole::Component), true),
        CREATE_TYPE_STMT => return (NameRole::Type, true),
        CREATE_CONSTANT_STMT => return (NameRole::Variable, true),
        REPLACEMENT_PATH => NameRole::Field,
        PATH_EXPR if !first => NameRole::Field,
        PATH_EXPR if is_date_part(&holder) => NameRole::DatePart,
        PATH_EXPR => NameRole::Column,
        _ => NameRole::Other,
    };
    (role, false)
}

/// Whether the path expression `expr` is the date part of an `EXTRACT`, as `MONTH` is in
/// `EXTRACT(MONTH FROM d)`.
fn is_date_part(expr: &SyntaxNode) -> bool {
    (expr.parent().and_then(crate::ast::ExtractExpr::cast))
        .and_then(|extract| extract.part())
        .is_some_and(|part| part.syntax() == expr)
}
