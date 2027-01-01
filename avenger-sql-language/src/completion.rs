//! Completion: what the grammar takes at a cursor, filled with the names that the analysis and
//! the catalog know there.

use std::collections::HashSet;

use avenger_sql::library::Ty;
use avenger_sql::{
    analysis::{
        match_recognize_part, BracedDefaults, BracedFieldDoc, Column, Definition, OperatorScope,
        Place, PlaceKind, RangeVariable,
    },
    data::{options_description, Compression, DefinitionKind, FileOption, Format, OptionType},
    library::{entry, Arity, Family, FormArg, Function, FunctionKind, Need, Over},
    types::{field_name, googlesql_name},
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    expected_at, Expected, FunctionRole, NameRole, Role, SyntaxKind, SyntaxNode, SyntaxToken,
    TextRange,
};
use datafusion::arrow::datatypes::{DataType, Field};

use crate::{
    collapse,
    data::{self, FileString, OptionList},
    escape,
    hover::callee,
    quote,
    signature::temporary_header,
    statements, token_before, Document, Offset,
};

/// The items of a completion, and the ranges of the text that an item replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completions {
    /// The text that an item replaces when an editor inserts it at the cursor: the part of the
    /// name before the cursor, without the opening backtick of a quoted name, or the string
    /// literal that holds the cursor, or in a file URI, the text inside its quotes
    /// before the cursor.
    pub range: TextRange,
    /// The text that an item replaces when an editor replaces the whole name at the cursor: the
    /// name through its end, a quoted name up to its closing backtick, or a URI up to its
    /// closing quote. It starts where `range` starts.
    pub replace: TextRange,
    /// The items, in the order of their sort keys.
    pub items: Vec<CompletionItem>,
}

/// An item of a completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub kind: CompletionKind,
    /// A type, or the summary of a function.
    pub detail: Option<String>,
    /// Markdown on a function: the text of its hover.
    pub documentation: Option<String>,
    /// The text that replaces the completion's range.
    pub insert: String,
    /// The text that an editor matches what the user typed against, when it isn't the label, as
    /// `WHERE` for the item `|> WHERE`.
    pub filter: Option<String>,
    /// The key that orders the items: the items of a kind together, the kinds in the order of
    /// their most relevant items, where arguments come before columns, then variables, then
    /// functions, then keywords.
    pub sort: String,
}

/// What an item of a completion is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompletionKind {
    Keyword,
    Column,
    RangeVariable,
    Variable,
    /// A field of a struct.
    Field,
    /// A table of the catalog, or a table parameter of a table function in its body.
    Table,
    /// A pipe `WITH` name or a temporary table.
    Query,
    /// A function, by what a call of it computes.
    Function(FunctionRole),
    /// A constant of a module.
    Constant,
    /// The name of a parameter, as `name => ` of a named argument.
    Parameter,
    /// A value of a set that a parameter takes, as a string literal.
    EnumValue,
    Type,
    /// A named window of a `WINDOW` clause.
    Window,
    /// A statement option, such as `format = ` in `OPTIONS (...)`.
    Option,
    /// A file of the project, in a URI.
    File,
    /// A directory of the project, in a URI, which ends with `/`.
    Folder,
    /// A module or module path segment in an `IMPORT MODULE` statement.
    Module,
}

/// The rank of each kind of item, the first part of its sort key.
mod rank {
    pub const ARGUMENT: u8 = 0;
    pub const COLUMN: u8 = 1;
    pub const OUTER_COLUMN: u8 = 2;
    pub const VARIABLE: u8 = 3;
    pub const FUNCTION: u8 = 4;
    pub const KEYWORD: u8 = 5;
}

/// The keywords that start a statement of a chart script.
const STATEMENTS: &[&str] = &[
    "FROM",
    "SELECT",
    "DECLARE",
    "SET",
    "INSERT INTO",
    "CREATE VIEW",
    "CREATE STREAM",
    "CREATE TABLE",
    "CREATE FUNCTION",
    "CREATE COMPONENT",
    "CREATE TOOL",
    "CREATE EXTERNAL TABLE",
    "IMPORT MODULE",
    "IMPORT STYLESHEET",
];

/// The keywords that start a statement of a module after its `MODULE` statement.
const MODULE_STATEMENTS: &[&str] = &[
    "CREATE PUBLIC EXTERNAL TABLE",
    "CREATE PUBLIC TABLE",
    "CREATE PUBLIC VIEW",
    "CREATE PUBLIC SCHEMA",
    "CREATE PRIVATE EXTERNAL TABLE",
    "CREATE PRIVATE TABLE",
    "CREATE PRIVATE VIEW",
    "CREATE PRIVATE SCHEMA",
    "CREATE PUBLIC FUNCTION",
    "CREATE PRIVATE FUNCTION",
    "CREATE PUBLIC COMPONENT",
    "CREATE PRIVATE COMPONENT",
    "CREATE PUBLIC TOOL",
    "CREATE PRIVATE TOOL",
    "CREATE PUBLIC CONSTANT",
    "CREATE PRIVATE CONSTANT",
    "IMPORT MODULE",
];

/// The types of avenger-sql.
const TYPES: &[&str] = &[
    "INT64",
    "FLOAT64",
    "NUMERIC",
    "BIGNUMERIC",
    "BOOL",
    "STRING",
    "BYTES",
    "DATE",
    "TIME",
    "DATETIME",
    "TIMESTAMP",
    "INTERVAL",
    "ARRAY",
    "STRUCT",
];

/// The items of a completion, without repeats of a label and a kind.
#[derive(Default)]
struct Items {
    entries: Vec<CompletionItem>,
    seen: HashSet<(String, CompletionKind)>,
    locals: HashSet<String>,
}

impl Items {
    fn push(&mut self, item: CompletionItem) {
        if !self.locals.is_empty()
            && matches!(
                item.kind,
                CompletionKind::RangeVariable | CompletionKind::Column | CompletionKind::Variable
            )
            && self.locals.contains(&item.label.to_ascii_lowercase())
        {
            return;
        }
        if self.seen.insert((item.label.clone(), item.kind)) {
            self.entries.push(item);
        }
    }

    fn guard_name(&mut self, label: String, kind: CompletionKind) {
        self.push(CompletionItem {
            filter: None,
            sort: sort(rank::VARIABLE, &label),
            insert: quote(&label),
            label,
            kind,
            detail: None,
            documentation: None,
        });
    }

    fn simple(&mut self, label: String, kind: CompletionKind, detail: Option<String>, rank: u8) {
        self.described(label, kind, detail, None, rank);
    }

    /// An item that inserts its label, with `documentation`, such as the description of a table.
    fn described(
        &mut self,
        label: String,
        kind: CompletionKind,
        detail: Option<String>,
        documentation: Option<String>,
        rank: u8,
    ) {
        self.push(CompletionItem {
            filter: None,
            sort: sort(rank, &label),
            insert: label.clone(),
            label,
            kind,
            detail,
            documentation,
        });
    }
}

fn sort(rank: u8, label: &str) -> String {
    format!("{rank}{}", label.to_ascii_lowercase())
}

impl Document {
    /// The items that the text takes at `offset`, and the range of the text that they replace.
    pub fn completions(&self, offset: Offset) -> Completions {
        let offset = self.clamp(offset);
        let root = self.root();
        let mut items = Items::default();

        // In a string literal, the values of the set that its parameter takes, if any, and in
        // the options of a statement of files or of a module's statement, the values of the
        // option or the paths of a URI.
        if let Some(string) = (root.token_at_offset(offset).left_biased()).filter(|token| {
            token.kind() == SyntaxKind::STRING && token.text_range().start() < offset
        }) {
            match data::file_string(&string, self.role) {
                // A chart's option of a column takes the values of the option of a channel
                // function.
                Some(FileString::Value(option)) if option.ty == OptionType::ChannelOption => {
                    push_values(self.library.column_options(), option.name, &mut items)
                }
                Some(FileString::Value(option)) => push_option_values(option, true, &mut items),
                Some(FileString::Uri(format, compression)) => {
                    return self.uris(&string, offset, format, compression)
                }
                None => {
                    if !self.pattern_enum_values(&string, &mut items) {
                        self.enum_values(&string, &mut items);
                    }
                }
            }
            return finish(string.text_range(), string.text_range(), items, None);
        }

        // In a quoted name, the name after its opening backtick. An unclosed quoted name runs to
        // the end of its line, so the name ends where its word ends.
        let quoted = (root.token_at_offset(offset).left_biased()).and_then(|token| {
            let range = token.text_range();
            let closed = token.text().len() > 1 && token.text().ends_with('`');
            let inside = token.kind() == SyntaxKind::QUOTED_IDENT
                && range.start() < offset
                && (offset < range.end() || !closed);
            inside.then_some((range, closed))
        });
        let (start, range, replace) = match quoted {
            Some((token, closed)) => {
                let open = token.start() + Offset::from(1);
                let end = match closed {
                    true => token.end() - Offset::from(1),
                    false => word_end(&self.text, offset),
                };
                (
                    token.start(),
                    TextRange::new(open, offset),
                    TextRange::new(open, end),
                )
            }
            None => {
                let start = word_start(&self.text, offset);
                let end = word_end(&self.text, offset);
                (
                    start,
                    TextRange::new(start, offset),
                    TextRange::new(start, end),
                )
            }
        };
        let quote = quoted.map(|(_, closed)| closed);
        let before = token_before(&root, start);
        // This argument names a formal even in a query that has columns of its own.
        if let Some((list, _)) = before
            .as_ref()
            .and_then(|token| self.argument_list(token))
            .filter(|(_, f)| f.name == "ARGUMENT_TITLE")
        {
            if let Some(params) = list
                .syntax()
                .ancestors()
                .find_map(ast::CreateComponentStmt::cast)
                .and_then(|create| create.param_list())
            {
                for param in params.parameters() {
                    if let Some(name) = param.name().and_then(|n| n.text()) {
                        items.guard_name(name, CompletionKind::Variable);
                    }
                }
            }
            return finish(range, replace, items, quote);
        }
        // COLUMN[S] OF names an input table in this signature, including
        // parameters that follow the selector.
        if let Some(list) = before
            .as_ref()
            .filter(|token| token.kind() == SyntaxKind::OF_KW)
            .and_then(|token| token.parent_ancestors().find_map(ast::SelectorType::cast))
            .and_then(|selector| selector.syntax().ancestors().find_map(ast::ParamList::cast))
        {
            table_parameters(list, &mut items);
            return finish(range, replace, items, quote);
        }
        let scope = before.as_ref().and_then(|token| self.scope_at(token));

        let mut model = self.model();
        if let Some(token) = before.as_ref() {
            if matches!(token.kind(), SyntaxKind::L_BRACE | SyntaxKind::COMMA) {
                if let Some(fields) = token.parent().and_then(ast::BracedFields::cast) {
                    if let Some(shape) = constructor_shape(&fields, model, Some(start)) {
                        let used: HashSet<_> = fields
                            .braced_fields()
                            .filter_map(|f| f.name())
                            .filter(|key| !key.range().contains_inclusive(start))
                            .filter_map(|key| key.text().map(|n| n.to_ascii_lowercase()))
                            .collect();
                        push_constructor_fields(
                            shape
                                .into_iter()
                                .filter(|f| !used.contains(&f.name.to_ascii_lowercase()))
                                .collect(),
                            &mut items,
                        );
                        return finish(range, replace, items, quote);
                    }
                }
                if let Some(sp) = token.parent().and_then(ast::StructPattern::cast) {
                    if self.pattern_fields(&sp, start, &mut items) {
                        return finish(range, replace, items, quote);
                    }
                }
            } else if token.kind() == SyntaxKind::COLON {
                if let Some(field) = token.parent().and_then(ast::StructPatternField::cast) {
                    if self.pattern_field_enum_values(&field, &mut items) {
                        return finish(range, replace, items, quote);
                    }
                }
            }
        }
        let repaired;
        // A missing argument has no syntax node. Supply one only inside a table
        // call, so normal binding can find the relation even if it comes later.
        if replace.is_empty()
            && before
                .as_ref()
                .is_some_and(|t| matches!(t.text(), "(" | "," | "[" | "=>"))
            && crate::signature::call_at(&root, start).is_some_and(|(_, call)| {
                matches!(call.kind(), SyntaxKind::PIPE_CALL | SyntaxKind::TVF_SOURCE)
            })
        {
            let mut text = self.text.clone();
            text.insert(usize::from(start), '_');
            let cells = self
                .cells
                .iter()
                .map(|&at| if at > start { at + Offset::from(1) } else { at })
                .collect();
            repaired = Document::build(
                text,
                self.role,
                cells,
                self.catalog.clone(),
                self.library.clone(),
                self.options.clone(),
            );
            model = repaired.model();
        }
        if let Some((_, columns)) = model
            .selector_scopes
            .iter()
            .find(|(r, _)| r.contains_inclusive(start))
        {
            if let Some(before) = before.as_ref() {
                self.parameters(before, &mut items);
            }
            for (column, selected) in columns {
                if selected.is_some_and(|r| !r.contains_inclusive(start)) {
                    continue;
                }
                items.push(column_item(column, rank::COLUMN, None));
            }
            return finish(range, replace, items, quote);
        }

        if let Some(token) = before.as_ref().filter(|token| static_guard(token)) {
            let mut values = false;
            for expected in expected_at(&self.text, start, self.role) {
                match expected {
                    Expected::Expression => values = true,
                    Expected::Type if accepts_type(self, token) => {
                        let context = AliasContext::at(Some(token));
                        self.aliases_at(start, context, &mut items);
                        generic_items(token, &mut items, self);
                        if context != AliasContext::GuardCast {
                            for t in TYPES {
                                items.simple(
                                    t.to_string(),
                                    CompletionKind::Type,
                                    None,
                                    rank::KEYWORD,
                                );
                            }
                            continue;
                        }
                        for ty in ["BOOL", "STRING", "INT64", "FLOAT64"] {
                            items.simple(ty.into(), CompletionKind::Type, None, rank::KEYWORD);
                        }
                    }
                    Expected::Keyword(kind) => {
                        let word = keyword(kind);
                        if matches!(
                            word.as_str(),
                            "THEN" | "OR" | "AND" | "NOT" | "IS" | "NULL" | "AS"
                        ) {
                            items.simple(word, CompletionKind::Keyword, None, rank::KEYWORD);
                        }
                    }
                    _ => {}
                }
            }
            if values {
                type_test_items(self, token, &mut items);
                for word in ["TRUE", "FALSE", "NULL", "CAST", "SAFE_CAST"] {
                    items.simple(word.into(), CompletionKind::Keyword, None, rank::KEYWORD);
                }
                if let Some(f) = token
                    .parent_ancestors()
                    .find_map(ast::CreateFunctionStmt::cast)
                    .filter(|f| {
                        matches!(
                            f.function_kind(),
                            ast::FunctionKind::Scalar | ast::FunctionKind::Table
                        )
                    })
                {
                    for param in f.param_list().into_iter().flat_map(|p| p.parameters()) {
                        if matches!(
                            param.param_type(),
                            Some(ast::ParamType::AnyTable(_) | ast::ParamType::SelectorType(_))
                        ) {
                            continue;
                        }
                        if let Some(name) = param.name().and_then(|name| name.text()) {
                            items.guard_name(name, CompletionKind::Variable);
                        }
                    }
                }
                if self.role == Role::Module {
                    for create in root.descendants().filter_map(ast::CreateConstantStmt::cast) {
                        if let Some(name) = create
                            .name_path()
                            .and_then(|path| path.names())
                            .and_then(|names| names.into_iter().next())
                        {
                            items.guard_name(name, CompletionKind::Constant);
                        }
                    }
                }
            }
            return finish(range, replace, items, quote);
        }

        // The first target of a replacement belongs to the input struct.
        if let Some(token) = before.as_ref().filter(|t| t.kind() == SyntaxKind::AS_KW) {
            if let Some(fields) = self
                .model()
                .field_base_at(token.text_range().end())
                .and_then(struct_fields)
            {
                push_fields(fields, &mut items);
                return finish(range, replace, items, quote);
            }
        }

        if let Some(dot) = before
            .as_ref()
            .filter(|token| token.kind() == SyntaxKind::DOT)
        {
            if self.import_module_segments(&root, dot, &mut items) {
                return finish(range, replace, items, quote);
            }
            self.fields(dot, scope, &mut items);
            self.chained_functions(&root, dot, replace, &mut items);
            return finish(range, replace, items, quote);
        }

        if let Some(before) = before
            .as_ref()
            .filter(|token| token.kind() == SyntaxKind::MODULE_KW)
        {
            if self.import_module_segments(&root, before, &mut items) {
                return finish(range, replace, items, quote);
            }
        }

        // After a named argument, or past the positional arguments of every form, an argument
        // takes only a name.
        if let Some(before) = &before {
            if self.only_named(before) {
                self.parameters(before, &mut items);
                return finish(range, replace, items, quote);
            }
        }

        // In the options of a statement of files or of a module's statement, the names of
        // the options that it takes, and in the value of an option, the values that the option
        // takes, if any.
        if let Some(before) = before.as_ref() {
            if let Some(list) = OptionList::of_separator(before, self.role) {
                // A name of an entry that has its value replaces the name alone.
                let value = list.has_value_at(offset);
                for option in list.options_at(offset) {
                    items.push(CompletionItem {
                        filter: None,
                        sort: sort(rank::ARGUMENT, option.name),
                        insert: match value {
                            true => option.name.to_string(),
                            false => format!("{} = ", option.name),
                        },
                        label: option.name.to_string(),
                        kind: CompletionKind::Option,
                        detail: Some(option.ty.to_string()),
                        documentation: Some(option.meaning.to_string()),
                    });
                }
                return finish(range, replace, items, quote);
            }
            match data::value_after(before, self.role) {
                // A chart's option of a column completes as the option of a channel function.
                Some(Some(option)) if option.ty == OptionType::ChannelOption => {}
                Some(option) => {
                    if let Some(option) = option {
                        push_option_values(option, false, &mut items);
                    }
                    return finish(range, replace, items, quote);
                }
                None => {}
            }
        }

        let place = before
            .as_ref()
            .and_then(|token| self.model().place_at(token.text_range().start()));
        if let Some(before) = &before {
            if self.call_group_by_completions(before, start, &mut items) {
                return finish(range, replace, items, quote);
            }
        }
        let binding: Option<&str> = None;
        let mut expression = false;
        let mut names = false;
        let mut tables = false;
        let mut table_functions = false;
        for expected in expected_at(&self.text, start, self.role) {
            match expected {
                Expected::Keyword(kind) => {
                    if before
                        .as_ref()
                        .is_none_or(|before| self.keyword_fits(kind, before))
                    {
                        // After `FROM`, `GROUP` starts the source `GROUP ROWS`, not `GROUP BY`.
                        let text = match before.as_ref().map(SyntaxToken::kind) {
                            Some(SyntaxKind::FROM_KW) if kind == SyntaxKind::GROUP_KW => {
                                "GROUP ROWS".to_string()
                            }
                            _ => keyword(kind),
                        };
                        items.simple(text, CompletionKind::Keyword, None, rank::KEYWORD)
                    }
                }
                // A `PIVOT` takes the call of an aggregate, which no word of an expression starts,
                // and an item of `|> AGGREGATE` computes from an aggregate, which no constant does.
                Expected::Words(_) if place.is_some_and(|p| p.kind == PlaceKind::Pivot) => {}
                Expected::Words(words)
                    if words == avenger_sql_syntax::LITERAL_WORDS
                        && place.is_some_and(|p| p.kind == PlaceKind::AggregateItem) => {}
                Expected::Words(words) => {
                    for word in words {
                        items.simple(
                            word.to_string(),
                            CompletionKind::Keyword,
                            None,
                            rank::KEYWORD,
                        );
                    }
                }
                Expected::Phrase(phrase) => {
                    items.simple(
                        phrase.join(" "),
                        CompletionKind::Keyword,
                        None,
                        rank::KEYWORD,
                    );
                }
                Expected::Name(NameRole::Window) => {
                    if let Some(before) = &before {
                        windows(before, &mut items);
                        if self.in_mark_channel(before) {
                            for (name, detail) in [
                                ("panel", "PARTITION BY the groups of the AGGREGATE"),
                                ("position", "PARTITION BY the groups and the position keys"),
                                ("series", "PARTITION BY the groups and the series keys"),
                            ] {
                                items.simple(
                                    name.to_string(),
                                    CompletionKind::Window,
                                    Some(detail.to_string()),
                                    rank::VARIABLE,
                                );
                            }
                        }
                    }
                }
                Expected::Expression => expression = true,
                // A name of a column, which no expression can take the place of, as in a list of
                // the columns of `UNPIVOT`.
                Expected::Name(NameRole::Column) => names = true,
                // CREATE defines a name. Existing tables and table functions
                // are useful at a read, not at the declaration.
                Expected::Name(NameRole::Table) => {
                    tables = !before
                        .as_ref()
                        .and_then(SyntaxToken::parent)
                        .is_some_and(|n| {
                            matches!(
                                n.kind(),
                                SyntaxKind::CREATE_TABLE_STMT
                                    | SyntaxKind::CREATE_STREAM_STMT
                                    | SyntaxKind::CREATE_EXTERNAL_TABLE_STMT
                                    | SyntaxKind::CREATE_VIEW_STMT
                                    | SyntaxKind::CREATE_FUNCTION_STMT
                            )
                        });
                }
                Expected::Name(NameRole::Function(FunctionRole::Table)) => table_functions = true,
                Expected::Name(NameRole::Variable) => {
                    self.variables(&root, start, binding, false, &mut items);
                    if before.as_ref().is_some_and(|t| t.text() == "&") {
                        for stream in root
                            .descendants()
                            .filter_map(ast::CreateStreamStmt::cast)
                            .filter(|s| s.column_list().is_some())
                        {
                            if let Some(names) = stream.path().and_then(|p| p.names()) {
                                items.simple(
                                    crate::quote(&names.join(".")),
                                    CompletionKind::Query,
                                    Some("writable stream".into()),
                                    rank::VARIABLE,
                                );
                            }
                        }
                    }
                }
                Expected::Name(NameRole::Parameter) => {
                    if let Some(before) = &before {
                        self.parameters(before, &mut items);
                    }
                }
                Expected::Type => {
                    if before
                        .as_ref()
                        .is_some_and(|token| !accepts_type(self, token))
                    {
                        continue;
                    }
                    let context = AliasContext::at(before.as_ref());
                    self.aliases_at(start, context, &mut items);
                    if context == AliasContext::Constructor {
                        continue;
                    }
                    for ty in TYPES {
                        items.simple(ty.to_string(), CompletionKind::Type, None, rank::KEYWORD);
                    }
                    if let Some(token) = before.as_ref() {
                        generic_items(token, &mut items, self);
                    }
                }
                Expected::Statement => {
                    // A `DECLARE` comes before the other statements of a script, or of its cell.
                    let cell = (self.cells.iter()).rfind(|cell| **cell <= start).copied();
                    let declares = statements(&root)
                        .filter(|stmt| stmt.syntax().text_range().end() <= start)
                        .filter(|stmt| {
                            cell.is_none_or(|cell| stmt.syntax().text_range().start() >= cell)
                        })
                        .all(|stmt| matches!(stmt, ast::Stmt::DeclareStmt(_)));
                    let keywords = match self.role {
                        Role::Script => STATEMENTS,
                        Role::Module => MODULE_STATEMENTS,
                    };
                    for keyword in keywords {
                        if *keyword != "DECLARE" || declares {
                            items.simple(
                                keyword.to_string(),
                                CompletionKind::Keyword,
                                None,
                                rank::KEYWORD,
                            );
                        }
                    }
                }
                // Where a `|>` can come, each pipe operator with its `|>`, which leaves the cursor
                // after its space, and found by its words.
                Expected::Token(SyntaxKind::PIPE) if self.starts_pipe_line(start, &before) => {
                    for operator in avenger_sql_syntax::PIPE_OPERATORS {
                        let label = format!("|> {operator}");
                        items.push(CompletionItem {
                            sort: sort(rank::KEYWORD, &label),
                            insert: format!("{label} "),
                            filter: Some(operator.to_string()),
                            label,
                            kind: CompletionKind::Keyword,
                            detail: None,
                            documentation: None,
                        });
                    }
                }
                // The parser records the words of each pipe operator.
                Expected::PipeOperator | Expected::Token(_) | Expected::Name(_) => {}
            }
        }
        if tables {
            self.tables(&root, start, scope, &mut items);
            if let Some(token) = &before {
                event_sources(&root, token, start, &mut items);
            }
        }
        if tables || table_functions {
            // A pipe `CALL` passes its input to a table parameter.
            let pipe = before.as_ref().is_some_and(|token| {
                token.kind() == SyntaxKind::CALL_KW
                    && token
                        .parent()
                        .is_some_and(|parent| parent.kind() == SyntaxKind::PIPE_CALL)
            });
            self.table_functions(&root, start, pipe, &mut items);
        }
        if names && !expression {
            if let Some(scope) = scope.filter(|_| place.is_none_or(Place::takes_columns)) {
                self.columns(scope, None, false, &mut items);
            }
        }
        if expression {
            let calls = place.is_none_or(Place::takes_calls);
            let host_array = before
                .as_ref()
                .and_then(|before| before.parent())
                .and_then(|node| host_array_of(&node, &self.library));
            // The values and the constructors of the argument's parameter come first, and the
            // items of the place after them.
            if let Some(before) = &before {
                if !tables || names {
                    for column in self.lexical_columns(before, start) {
                        items.push(column_item(
                            column,
                            rank::COLUMN,
                            place.and_then(|p| p.expected.as_ref()),
                        ));
                        items.locals.insert(column.name.to_ascii_lowercase());
                    }
                }
                if let Some(function) = before
                    .parent()
                    .and_then(|node| node.ancestors().find_map(ast::CreateFunctionStmt::cast))
                {
                    for param in function
                        .param_list()
                        .into_iter()
                        .flat_map(|list| list.parameters())
                    {
                        if matches!(param.param_type(), Some(ast::ParamType::SelectorType(_))) {
                            if let Some(name) = param.name().and_then(|n| n.text()) {
                                items.simple(name, CompletionKind::Column, None, rank::COLUMN);
                            }
                        }
                    }
                }
                if calls {
                    type_test_items(self, before, &mut items);
                }
                self.argument_values(&root, start, place, before, calls, &mut items);
                self.comparison_enum_values_after(before, &mut items);
            }
            if let Some(scope) = scope.filter(|_| place.is_none_or(Place::takes_columns)) {
                let expected = place.and_then(|place| place.expected.as_ref());
                self.columns(scope, expected, calls, &mut items);
            }
            if calls {
                let in_declare_default = before.as_ref().is_some_and(|t| {
                    t.parent_ancestors()
                        .any(|n| n.kind() == SyntaxKind::DECLARE_STMT)
                });
                let after_amp = before.as_ref().is_some_and(|t| t.text() == "&");
                let offer_avenger_prev = binding.is_none() && !in_declare_default && !after_amp;
                self.variables(&root, start, binding, offer_avenger_prev, &mut items);
                if after_amp {
                    for stream in root
                        .descendants()
                        .filter_map(ast::CreateStreamStmt::cast)
                        .filter(|s| s.column_list().is_some())
                    {
                        if let Some(names) = stream.path().and_then(|p| p.names()) {
                            items.simple(
                                crate::quote(&names.join(".")),
                                CompletionKind::Query,
                                Some("writable stream".into()),
                                rank::VARIABLE,
                            );
                        }
                    }
                }
                let chart = before
                    .as_ref()
                    .is_some_and(|before| self.in_chart_call(before));
                self.functions(&root, start, place, chart, host_array, &mut items);
            }
        }
        finish(range, replace, items, quote)
    }

    /// The paths of the project's files and directories that extend the value of the URI
    /// `string` before `offset`, those of the files of `format` and `compression` first, when
    /// the statement sets a format. An item replaces the text inside the string's quotes, up to
    /// the cursor, or to the closing quote of a closed string, with the path escaped for the
    /// string.
    fn uris(
        &self,
        string: &SyntaxToken,
        offset: Offset,
        format: Option<Format>,
        compression: Option<Compression>,
    ) -> Completions {
        let text = string.text();
        // A raw or a bytes string's prefix, then one quote, or three.
        let prefix = text.len() - text.trim_start_matches(['r', 'R', 'b', 'B']).len();
        let raw = text[..prefix].contains(['r', 'R']);
        let quote = text.as_bytes()[prefix];
        let quotes = text.as_bytes()[prefix..]
            .iter()
            .take(3)
            .take_while(|byte| **byte == quote)
            .count();
        let delimiter = match quotes {
            3 => 3,
            _ => 1,
        };
        let open = string.text_range().start() + Offset::from((prefix + delimiter) as u32);
        // A string is closed by its quotes at its end, unless a backslash escapes the first, as
        // in a raw string too.
        let body = &text.as_bytes()[prefix + delimiter..];
        let closed = body.len() >= delimiter && {
            let end = body.len() - delimiter;
            let backslashes = (body[..end].iter().rev())
                .take_while(|byte| **byte == b'\\')
                .count();
            body[end..].iter().all(|byte| *byte == quote) && backslashes % 2 == 0
        };
        let offset = offset.max(open);
        let end = match closed {
            true => string.text_range().end() - Offset::from(delimiter as u32),
            false => offset,
        };
        let mut items = Items::default();
        // After the closing quote, the cursor is outside the URI.
        if offset > end {
            return finish(
                TextRange::empty(offset),
                TextRange::empty(offset),
                items,
                None,
            );
        }
        let typed = unescape(&self.text[usize::from(open)..usize::from(offset)], raw);
        for found in data::paths(&self.paths, &typed, format, compression) {
            let rank = match found.matches {
                true => rank::ARGUMENT,
                false => rank::COLUMN,
            };
            items.push(CompletionItem {
                filter: None,
                sort: sort(rank, &found.path),
                insert: match raw {
                    true => found.path.clone(),
                    false => escape_string(&found.path, quote as char),
                },
                label: found.path,
                kind: match found.directory {
                    true => CompletionKind::Folder,
                    false => CompletionKind::File,
                },
                detail: None,
                documentation: None,
            });
        }
        finish(
            TextRange::new(open, offset),
            TextRange::new(open, end),
            items,
            None,
        )
    }

    /// The scope of the innermost operator that holds `token`, by its start: a token that ends
    /// where an operator starts, as `(` before a subquery, is outside it.
    fn scope_at(&self, token: &SyntaxToken) -> Option<&OperatorScope> {
        self.model().operator_at(token.text_range().start())
    }

    /// The columns of `scope`'s input, its range variables, and the columns and the range
    /// variables of the enclosing queries, after those of the scope.
    fn columns(
        &self,
        scope: &OperatorScope,
        expected: Option<&Field>,
        range_variables: bool,
        items: &mut Items,
    ) {
        // The scope of a `FROM` clause has no input: its expressions, as the conditions of its
        // joins, read its output.
        let own = match scope.input.is_empty() {
            true => &scope.output,
            false => &scope.input,
        };
        let mut names = HashSet::new();
        let mut variables = HashSet::new();
        let named: Vec<&Column> = own
            .iter()
            .filter(|column| !column.name.is_empty())
            .collect();
        for column in &named {
            // A name that several columns have is ambiguous by itself, so each column goes with
            // its range variable, as `u.s` and `w.s`.
            let same = (named.iter())
                .filter(|other| other.name.eq_ignore_ascii_case(&column.name))
                .count();
            match (same > 1, column.qualifiers.first()) {
                (true, Some(qualifier)) => {
                    let mut item = column_item(column, rank::COLUMN, expected);
                    item.label = format!("{}.{}", qualifier, column.name);
                    item.insert = format!("{}.{}", quote(qualifier), quote(&column.name));
                    items.push(item);
                }
                (true, None) => {}
                (false, _) => {
                    if names.insert(column.name.to_ascii_lowercase()) {
                        items.push(column_item(column, rank::COLUMN, expected));
                    }
                }
            }
        }
        for range_variable in &scope.range_variables {
            // The rows of a value table, whose range variable has no name, hold the fields of
            // its struct as columns.
            if range_variable.name.is_empty() {
                for column in range_variable.columns.iter().filter(|c| !c.name.is_empty()) {
                    if names.insert(column.name.to_ascii_lowercase()) {
                        items.push(column_item(column, rank::COLUMN, expected));
                    }
                }
                continue;
            }
            if range_variables && variables.insert(range_variable.name.to_ascii_lowercase()) {
                items.push(range_variable_item(range_variable));
            }
        }
        // The columns and the range variables of the enclosing queries, which a correlated
        // subquery reads.
        for column in scope.outer.iter().filter(|column| !column.name.is_empty()) {
            if names.insert(column.name.to_ascii_lowercase()) {
                items.push(column_item(column, rank::OUTER_COLUMN, expected));
            }
        }
        for range_variable in scope
            .outer_range_variables
            .iter()
            .filter(|r| !r.name.is_empty())
        {
            if range_variables && variables.insert(range_variable.name.to_ascii_lowercase()) {
                items.push(range_variable_item(range_variable));
            }
        }
    }

    // Declarations in scope at the cursor, nearest first. A parameter can
    // hide a column, a range variable, or an earlier lexical binding.
    fn lexical_columns(&self, token: &SyntaxToken, start: Offset) -> Vec<&Column> {
        let mut locals = Vec::new();
        let mut seen = HashSet::new();
        for node in token.parent_ancestors() {
            match node.kind() {
                SyntaxKind::PIPE_WHERE | SyntaxKind::TABLE_SOURCE | SyntaxKind::WINDOW_SPEC => {
                    break
                }
                SyntaxKind::CALL_EXPR
                    if self.called(&node).is_some_and(|c| {
                        matches!(
                            c.function.kind,
                            FunctionKind::Aggregate | FunctionKind::Window
                        )
                    }) =>
                {
                    break
                }
                _ => {}
            }
            if ast::OrderBy::can_cast(node.kind()) {
                if let Some((_, columns)) = self
                    .model()
                    .sort_scopes
                    .iter()
                    .find(|(at, _)| *at == node.text_range())
                {
                    for column in columns {
                        if seen.insert(column.name.to_ascii_lowercase()) {
                            locals.push(column);
                        }
                    }
                }
            }
            let names: Vec<_> = if let Some(lambda) = ast::LambdaArg::cast(node.clone()) {
                if lambda
                    .thin_arrow()
                    .is_none_or(|t| t.text_range().end() > start)
                {
                    continue;
                }
                lambda.names().collect()
            } else if let Some(local) = ast::WithExpr::cast(node.clone()) {
                local
                    .with_bindings()
                    .take_while(|b| b.syntax().text_range().end() <= start)
                    .filter_map(|b| b.name())
                    .collect()
            } else if let Some(arm) = ast::MatchArm::cast(node.clone()) {
                let Some(pat) = arm.pattern() else { continue };
                if pat.syntax().text_range().end() > start {
                    continue;
                }
                let mut out = Vec::new();
                collect_pattern_binding_names(&pat, &mut out);
                out
            } else if let Some(arm) = ast::PipeMatchArm::cast(node) {
                let Some(pat) = arm.pattern() else { continue };
                if pat.syntax().text_range().end() > start {
                    continue;
                }
                let mut out = Vec::new();
                collect_pattern_binding_names(&pat, &mut out);
                out
            } else {
                continue;
            };
            for name in names {
                if let Some(Definition::Column(column)) = self
                    .model()
                    .name_at(name.syntax().text_range().start())
                    .map(|usage| &usage.definition)
                {
                    if seen.insert(column.name.to_ascii_lowercase()) {
                        locals.push(column);
                    }
                }
            }
        }
        locals
    }

    fn chained_functions(
        &self,
        root: &SyntaxNode,
        dot: &SyntaxToken,
        replace: TextRange,
        items: &mut Items,
    ) {
        let Some(parent) = dot.parent() else { return };
        // A trailing dot on an unfinished path, such as t., is temporarily
        // a field expression too. Keep its namespace and column suggestions.
        let safe = match parent.kind() {
            SyntaxKind::FIELD_EXPR => {
                let base = ast::FieldExpr::cast(parent).and_then(|f| f.expr());
                if matches!(base, None | Some(ast::Expr::PathExpr(_))) {
                    return;
                }
                false
            }
            SyntaxKind::CALL_EXPR => false,
            SyntaxKind::PATH
                if parent
                    .parent()
                    .and_then(ast::CallExpr::cast)
                    .is_some_and(|c| c.receiver().is_some())
                    && ast::Path::cast(parent)
                        .and_then(|path| path.name_refs().next()?.text())
                        .is_some_and(|n| n.eq_ignore_ascii_case("safe")) =>
            {
                true
            }
            _ => return,
        };
        let place = self.model().place_at(dot.text_range().start());
        let receiver = self.model().field_base_at(dot.text_range().start());
        let insert_parens = !safe
            && !self.text[usize::from(replace.end())..]
                .trim_start()
                .starts_with('(');
        let first = items.entries.len();
        if !safe {
            self.local_functions(
                root,
                replace.start(),
                place,
                Some(dot.text_range().start()),
                items,
            );
        }
        for f in self.library.functions() {
            if f.chainable(receiver)
                && (!safe || f.safe)
                && place.map_or(f.kind == FunctionKind::Scalar, |p| p.takes(f))
            {
                items.push(self.function_item(f));
            }
        }
        if insert_parens {
            for item in &mut items.entries[first..] {
                item.insert.push_str("()");
            }
        }
    }

    fn aliases_at(&self, start: Offset, context: AliasContext, items: &mut Items) {
        let before = token_before(&self.root(), start);
        let defining = self
            .root()
            .token_at_offset(start)
            .left_biased()
            .and_then(|token| token.parent_ancestors().find_map(ast::CreateTypeStmt::cast))
            .and_then(|decl| decl.path())
            .map(|path| path.range());
        for usage in &self.model().names {
            if let Definition::TypeAlias {
                name,
                definition: Some(at),
                template,
                ty,
                ..
            } = &usage.definition
            {
                if usage.range == *at
                    && defining != Some(*at)
                    && !shadows_type(before.as_ref(), name)
                    && (self.role == Role::Module || at.end() < start)
                    && context.alias(ty.as_ref(), template.as_deref())
                {
                    items.simple(
                        quote(name),
                        CompletionKind::Type,
                        template
                            .as_ref()
                            .map(|t| format!("{}{} AS {}", name, t.parameters, t.body))
                            .or_else(|| ty.as_ref().map(field_name)),
                        rank::KEYWORD,
                    );
                }
            }
        }
        for ty_ref in self.library.prelude_types() {
            if shadows_type(before.as_ref(), &ty_ref.short_name) {
                continue;
            }
            let fits = if ty_ref.parameters.is_empty() {
                context.alias(ty_ref.field.as_ref(), None)
            } else {
                matches!(context, AliasContext::Any | AliasContext::Constructor)
                    && (context != AliasContext::Constructor
                        || ty_ref.expansion.contains("STRUCT<"))
            };
            if !fits {
                continue;
            }
            items.push(CompletionItem {
                filter: None,
                sort: sort(rank::KEYWORD, &ty_ref.short_name),
                insert: quote(&ty_ref.short_name),
                label: quote(&ty_ref.short_name),
                kind: CompletionKind::Type,
                detail: Some(format!(
                    "{}{} AS {}",
                    ty_ref.short_name, ty_ref.parameters, ty_ref.expansion
                )),
                documentation: (!ty_ref.description.is_empty()).then(|| ty_ref.description.clone()),
            });
        }
    }

    /// After `name.`, the columns of the range variable `name`, or the fields of the struct
    /// column `name`.
    fn fields(&self, dot: &SyntaxToken, scope: Option<&OperatorScope>, items: &mut Items) {
        let name = dot.prev_token().filter(|t| !t.kind().is_trivia());
        // In p.p. the second p is a field, never a new lexical lookup.
        let nested = name
            .as_ref()
            .and_then(SyntaxToken::prev_token)
            .is_some_and(|t| t.kind() == SyntaxKind::DOT);
        let qualifier = name.as_ref().map(|token| unquote(token.text()));
        let field_base = self.model().field_base_at(dot.text_range().start());
        if let Some(name) = qualifier.as_deref().filter(|_| !nested) {
            if let Some(column) = self
                .lexical_columns(dot, dot.text_range().start())
                .into_iter()
                .find(|col| col.name.eq_ignore_ascii_case(name))
            {
                let base_ty = field_base.or(column.ty.as_ref());
                if let Some(fields) = base_ty.and_then(struct_fields) {
                    push_fields(fields, items);
                }
                return;
            }
        }
        if let Some(marks) = self.event_marks(dot) {
            push_fields(marks, items);
            return;
        }
        if !nested
            && qualifier
                .as_deref()
                .is_some_and(|q| q.eq_ignore_ascii_case("avenger"))
        {
            let mut probe = Items::default();
            self.variables(
                &self.root(),
                dot.text_range().start(),
                None,
                false,
                &mut probe,
            );
            if !probe.entries.is_empty() {
                items.simple(
                    "previous".to_string(),
                    CompletionKind::Module,
                    Some("previous-tick variable values".to_string()),
                    rank::COLUMN,
                );
                return;
            }
        }
        if nested
            && qualifier
                .as_deref()
                .is_some_and(|q| q.eq_ignore_ascii_case("previous"))
        {
            let prev_dot = name.as_ref().and_then(SyntaxToken::prev_token);
            let prev_name = prev_dot
                .as_ref()
                .and_then(SyntaxToken::prev_token)
                .filter(|t| !t.kind().is_trivia());
            let prev_nested = prev_name
                .as_ref()
                .and_then(SyntaxToken::prev_token)
                .is_some_and(|t| t.kind() == SyntaxKind::DOT);
            if !prev_nested
                && prev_name
                    .as_ref()
                    .is_some_and(|t| unquote(t.text()).eq_ignore_ascii_case("avenger"))
            {
                self.variables(&self.root(), dot.text_range().start(), None, false, items);
                return;
            }
        }
        let Some(scope) = scope.filter(|_| !nested) else {
            if let Some(fields) = field_base.and_then(struct_fields) {
                push_fields(fields, items);
            }
            return;
        };
        let Some(qualifier) = qualifier else {
            return;
        };
        // The range variable of the operator, or else of an enclosing query.
        if let Some(range_variable) = (scope.range_variables.iter())
            .chain(&scope.outer_range_variables)
            .find(|range_variable| range_variable.name.eq_ignore_ascii_case(&qualifier))
        {
            let value_table_self = matches!(
                range_variable.columns.as_slice(),
                [only] if only.name.eq_ignore_ascii_case(&range_variable.name)
            );
            if value_table_self {
                if let Some(fields) = field_base.and_then(struct_fields) {
                    push_fields(fields, items);
                    return;
                }
            }
            for column in range_variable
                .columns
                .iter()
                .filter(|column| !column.name.is_empty())
            {
                items.push(column_item(column, rank::COLUMN, None));
            }
            return;
        }
        let own = match scope.input.is_empty() {
            true => &scope.output,
            false => &scope.input,
        };
        // Prefer the narrowed/expression field base at `.`, falling back to the column's declared type.
        let ty = field_base.or_else(|| {
            (own.iter())
                .find(|column| column.name.eq_ignore_ascii_case(&qualifier))
                .and_then(|column| column.ty.as_ref())
        });
        if let Some(fields) = ty.and_then(struct_fields) {
            push_fields(fields, items);
        }
    }

    /// After a struct column of `avenger.events`, `keys.` or `inverted.`, in a script that reads
    /// the events: the marks of the script that have a field there, or its facets after `facet`,
    /// each with the type of its field. The column of a statement holds only the parts that the
    /// statement names, so they are those of the script and not the fields of the column.
    fn event_marks(&self, dot: &SyntaxToken) -> Option<Vec<(String, String)>> {
        let analysis = self
            .analysis()
            .filter(|analysis| !analysis.event_reads.is_empty())?;
        let column = dot.prev_token().filter(|token| !token.kind().is_trivia())?;
        let column = unquote(column.text());
        let mut marks: Vec<(String, String)> = Vec::new();
        let mut field = |id: &str, ty: Option<DataType>| {
            let known = marks
                .iter()
                .any(|(known, _)| known.eq_ignore_ascii_case(id));
            if let (false, Some(ty)) = (known, ty) {
                marks.push((id.to_string(), googlesql_name(&ty)));
            }
        };
        for mark in &analysis.event_marks {
            field(&mark.id, mark.field_type(&column));
        }
        // The facets of the script that have an `id`, after `facet`.
        if column.eq_ignore_ascii_case("facet") {
            for facet in &analysis.event_facets {
                field(&facet.id, Some(facet.field_type()));
            }
        }
        (!marks.is_empty()).then_some(marks)
    }

    /// The variables of the `DECLARE`s before `start`.
    fn variables(
        &self,
        root: &SyntaxNode,
        start: Offset,
        binding: Option<&str>,
        offer_avenger_prev: bool,
        items: &mut Items,
    ) {
        let mut any_var = false;
        for stmt in statements(root).filter(|stmt| before_statement(&self.text, stmt, start)) {
            let ast::Stmt::DeclareStmt(declare) = stmt else {
                continue;
            };
            if binding.is_some()
                && declare.ty().is_some_and(|ty| {
                    ty.syntax()
                        .text()
                        .to_string()
                        .eq_ignore_ascii_case("SELECTION")
                })
            {
                continue;
            }
            for name in declare.names() {
                let Some(text) = name.text() else {
                    continue;
                };
                let ty = (declare.ty().map(|ty| ty.syntax().to_string())).or_else(|| {
                    (self.model().names.iter()).find_map(|use_| match &use_.definition {
                        Definition::Variable {
                            definition: Some(definition),
                            ty: Some(ty),
                            ..
                        } if *definition == name.syntax().text_range() => Some(field_name(ty)),
                        _ => None,
                    })
                });
                // A type alias is a valid editor binding. Keep its spelling in the menu.
                if binding.is_some_and(|want| {
                    want != "ANY"
                        && ty.as_ref().is_some_and(|ty| !ty.eq_ignore_ascii_case(want))
                        && declare
                            .ty()
                            .and_then(|t| pattern(self, &t))
                            .is_none_or(|t| t.to_string() != want)
                }) {
                    continue;
                }
                any_var = true;
                items.push(CompletionItem {
                    filter: None,
                    sort: sort(rank::VARIABLE, &text),
                    insert: quote(&text),
                    label: text,
                    kind: CompletionKind::Variable,
                    detail: ty,
                    documentation: declare.options().as_ref().and_then(options_description),
                });
            }
        }
        if offer_avenger_prev && any_var {
            items.simple(
                "avenger".to_string(),
                CompletionKind::Module,
                Some("avenger.previous.<variable>".to_string()),
                rank::VARIABLE,
            );
        }
    }

    /// Whether a pipe operator with its `|>` completes at `start`, where the parser takes a `|>`:
    /// at the start of a line, after a token that can end a query, a name, a literal, or a closing
    /// bracket, and not after a keyword, a comma, or an opening bracket, where the parser's
    /// recovery takes a `|>` that the text can't.
    fn starts_pipe_line(&self, start: Offset, before: &Option<SyntaxToken>) -> bool {
        let start = usize::from(start);
        let line = self.text[..start].rfind('\n').map_or(0, |end| end + 1);
        if !self.text[line..start].trim().is_empty() {
            return false;
        }
        before.as_ref().is_some_and(|token| {
            !token.kind().is_keyword()
                && !matches!(
                    token.kind(),
                    SyntaxKind::COMMA
                        | SyntaxKind::L_PAREN
                        | SyntaxKind::L_BRACK
                        | SyntaxKind::PIPE
                        | SyntaxKind::DOT
                )
        })
    }

    /// The tables of the catalog, the pipe `WITH` names and temporary tables of `scope`, and in
    /// the body of a table function, its table parameters.
    fn tables(
        &self,
        root: &SyntaxNode,
        start: Offset,
        scope: Option<&OperatorScope>,
        items: &mut Items,
    ) {
        for table in self.catalog.tables() {
            let label = (table.names.iter())
                .map(|name| quote(name))
                .collect::<Vec<_>>()
                .join(".");
            let description = (self.catalog.definition(&table.names))
                .and_then(|definition| definition.description);
            let detail = Some(format!("{} columns", table.schema().fields().len()));
            items.described(
                label,
                CompletionKind::Table,
                detail,
                description,
                rank::COLUMN,
            );
        }
        // The tables and views that the statements of the script before `start` define: a data
        // script's, and a chart script's own tables of files.
        let defined = (self.definitions().iter())
            .filter(|definition| definition.range.end() <= start && definition.appends().is_none())
            .filter(|definition| !matches!(definition.kind, DefinitionKind::Schema));
        for definition in defined {
            let label = (definition.names.iter())
                .map(|name| quote(name))
                .collect::<Vec<_>>()
                .join(".");
            let detail = (definition.schema.as_ref())
                .map(|schema| format!("{} columns", schema.fields().len()));
            let description = definition.description.clone();
            items.described(
                label,
                CompletionKind::Table,
                detail,
                description,
                rank::COLUMN,
            );
        }
        // The pipe `WITH` names and the temporary tables in scope, as the analysis knows them.
        for name in scope.iter().flat_map(|scope| &scope.queries) {
            items.simple(quote(name), CompletionKind::Query, None, rank::COLUMN);
        }
        // The built-in table of one row, unless a table of its name takes its place.
        let named = |name: &str| name.eq_ignore_ascii_case(crate::data::ONE_ROW);
        let taken = (self.catalog.tables().iter())
            .any(|table| matches!(table.names.as_slice(), [single] if named(single)))
            || (self.definitions().iter())
                .any(|definition| matches!(definition.names.as_slice(), [single] if named(single)))
            || (scope.iter().flat_map(|scope| &scope.queries)).any(|name| named(name));
        if !taken {
            items.simple(
                crate::data::ONE_ROW.to_string(),
                CompletionKind::Table,
                Some("one row, no columns".to_string()),
                rank::COLUMN,
            );
        }
        // In the body of a table function, its table parameters.
        let body = (root.token_at_offset(start).left_biased()).and_then(|token| {
            token
                .parent_ancestors()
                .find_map(ast::CreateFunctionStmt::cast)
        });
        if let Some(list) = body.and_then(|create| create.param_list()) {
            table_parameters(list, items);
        }
    }

    /// The table functions of the library and the temporary table functions before `start`, and
    /// after a pipe `CALL`, only the temporary ones with a table parameter, which takes its input.
    /// Each table function of the library takes a table.
    fn table_functions(&self, root: &SyntaxNode, start: Offset, pipe: bool, items: &mut Items) {
        for function in (self.library.functions()).filter(|f| {
            f.kind == FunctionKind::Table
                && !matches!(f.name.as_str(), "STREAM_CHANGES" | "STREAM_DEBOUNCE")
        }) {
            items.push(self.function_item(function));
        }
        for create in temporary_functions(&self.text, root, start) {
            let takes_input = (create.param_list().iter())
                .flat_map(|list| list.parameters())
                .any(|parameter| {
                    matches!(parameter.param_type(), Some(ast::ParamType::AnyTable(_)))
                });
            if create.function_kind() == ast::FunctionKind::Table && (takes_input || !pipe) {
                items.extend_temporary(&create, FunctionRole::Table);
            }
        }
    }

    /// The functions that `place` takes, by the model's rules, of the library and the temporary
    /// functions before `start`. Without a place, an expression takes scalar functions. In the
    /// arguments of a mark or a composition, `chart`, the constructors come first.
    fn functions(
        &self,
        root: &SyntaxNode,
        start: Offset,
        place: Option<&Place>,
        chart: bool,
        host_array: Option<HostArray>,
        items: &mut Items,
    ) {
        // array_elements offers only eligible roots at a control entry.
        // Nested arguments, such as layout children, regain ordinary calls.
        if host_array == Some(HostArray::Controls) {
            return;
        }
        for function in self.library.functions() {
            if function.name == "ARGUMENT_TITLE"
                && !token_before(root, start).is_some_and(|t| {
                    t.parent_ancestors()
                        .any(|n| ast::ComponentBody::can_cast(n.kind()))
                })
            {
                continue;
            }
            if matches!(function.name.as_str(), "plot_tools" | "layer_tools")
                && !token_before(root, start).is_some_and(|t| {
                    t.parent_ancestors().any(|n| {
                        ast::NamedArg::cast(n.clone()).is_some_and(|arg| {
                            arg.name_ref()
                                .and_then(|name| name.text())
                                .is_some_and(|name| name.eq_ignore_ascii_case("tools"))
                        })
                    }) && t.parent_ancestors().any(|n| {
                        ast::CreateComponentStmt::cast(n).is_some_and(|create| {
                            create
                                .param_list()
                                .into_iter()
                                .flat_map(|list| list.parameters())
                                .any(|p| p.is_tools_param())
                        })
                    })
                })
            {
                continue;
            }
            if function.name == "STREAM_REDUCE"
                && !token_before(root, start).is_some_and(|t| {
                    t.parent_ancestors().any(|n| {
                        matches!(
                            n.kind(),
                            SyntaxKind::SET_STMT
                                | SyntaxKind::CREATE_TABLE_STMT
                                | SyntaxKind::INSERT_STMT
                        )
                    })
                })
            {
                continue;
            }
            let takes = match place {
                Some(place) => place.takes(function),
                None => {
                    function.kind == FunctionKind::Scalar
                        && match_recognize_part(&function.name).is_none()
                }
            };
            if takes {
                let mut item = self.function_item(function);
                if chart && function.family == Family::Constructor {
                    item.sort = sort(rank::VARIABLE, &function.name);
                }
                items.push(item);
            }
        }
        self.local_functions(root, start, place, None, items);
        // A component of the script where an expression stands, and one that reads the rows of
        // its call where an aggregate stands, since its call takes no window. Inside `tools =>
        // [...]`, only tools (offered by `array_elements`) belong, not components.
        if host_array != Some(HostArray::Tools) {
            let rows = place.is_some_and(|place| place.aggregates);
            for (name, builtin, function) in self.imported_builtins() {
                if builtin.is_widget() && (rows || function.family == Family::Component) {
                    let mut renamed = function.clone();
                    renamed.name = name;
                    items.push(self.function_item(&renamed));
                }
            }
            for create in temporary_components(&self.text, root, start) {
                if !create.is_tool() && (rows || !requires_rows(&create)) {
                    items.extend_component(&create);
                }
            }
        }
    }

    fn local_functions(
        &self,
        root: &SyntaxNode,
        start: Offset,
        place: Option<&Place>,
        dot: Option<Offset>,
        items: &mut Items,
    ) {
        let aggregates = place.is_some_and(|place| place.aggregates || place.windows);
        let windows = place.is_some_and(|place| place.windows);
        for create in temporary_functions(&self.text, root, start) {
            let kind = create.function_kind();
            let takes = match kind {
                ast::FunctionKind::Scalar => true,
                ast::FunctionKind::Aggregate => aggregates,
                ast::FunctionKind::Window => windows,
                ast::FunctionKind::Table => false,
            };
            let role = FunctionRole::from(kind);
            if takes
                && dot.is_none_or(|at| accepts_chain(self, &create, self.model().field_base_at(at)))
            {
                items.extend_temporary(&create, role);
            }
        }
    }

    fn function_item(&self, function: &Function) -> CompletionItem {
        CompletionItem {
            filter: None,
            sort: sort(rank::FUNCTION, &function.name),
            insert: function.name.clone(),
            label: function.name.clone(),
            kind: CompletionKind::Function(function.role()),
            detail: Some(function.summary.clone()),
            documentation: Some(entry(function)),
        }
    }

    /// Offers standard-library module path segments when `before` is `MODULE` or a `.` inside an
    /// `IMPORT MODULE` statement (e.g. `IMPORT MODULE ‸` -> `avenger`, `IMPORT MODULE avenger.‸`
    /// -> `tools`, `controls`, ...). Works even on incomplete/cut syntax trees by walking tokens
    /// backwards from `before`. Returns `true` when `before` is in an `IMPORT MODULE` path and at
    /// least one segment matched.
    fn import_module_segments(
        &self,
        root: &SyntaxNode,
        before: &SyntaxToken,
        items: &mut Items,
    ) -> bool {
        let is_import_module = |module_kw: &SyntaxToken| -> bool {
            let Some(prev) = token_before(root, module_kw.text_range().start()) else {
                return false;
            };
            match prev.kind() {
                SyntaxKind::IMPORT_KW => true,
                SyntaxKind::PUBLIC_KW => token_before(root, prev.text_range().start())
                    .is_some_and(|tok| tok.kind() == SyntaxKind::IMPORT_KW),
                _ => false,
            }
        };
        let prefix: Vec<String> = if before.kind() == SyntaxKind::MODULE_KW {
            if !is_import_module(before) {
                return false;
            }
            Vec::new()
        } else {
            let mut rev = Vec::new();
            let mut cur = token_before(root, before.text_range().start());
            loop {
                let Some(tok) = cur else {
                    return false;
                };
                if !matches!(tok.kind(), SyntaxKind::WORD | SyntaxKind::QUOTED_IDENT)
                    && !tok.kind().is_keyword()
                {
                    return false;
                }
                rev.push(tok.text().trim_matches('`').to_string());
                let Some(prev) = token_before(root, tok.text_range().start()) else {
                    return false;
                };
                match prev.kind() {
                    SyntaxKind::DOT => {
                        cur = token_before(root, prev.text_range().start());
                    }
                    SyntaxKind::MODULE_KW if is_import_module(&prev) => break,
                    _ => return false,
                }
            }
            rev.reverse();
            rev
        };
        let mut seen = Vec::new();
        for module in avenger_sql::library::standard::MODULES {
            if module.path == avenger_sql::library::standard::PRELUDE || module.internal {
                continue;
            }
            if module.path.len() <= prefix.len() {
                continue;
            }
            if prefix
                .iter()
                .zip(module.path.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
            {
                let next = module.path[prefix.len()];
                if !seen.iter().any(|s: &&str| s.eq_ignore_ascii_case(next)) {
                    seen.push(next);
                    items.simple(next.to_string(), CompletionKind::Module, None, rank::COLUMN);
                }
            }
        }
        !seen.is_empty()
    }

    /// Whether the keyword `kind`, which the grammar takes after `before`, fits the function
    /// that it would apply to: `OVER` after a call of a function that takes one, in an item of
    /// `|> SELECT`, `|> EXTEND`, or `|> SET`, and in a window's specification, `ORDER BY` and a
    /// frame when the window function takes them.
    fn keyword_fits(&self, kind: SyntaxKind, before: &SyntaxToken) -> bool {
        // A clause of a call's arguments, which the call's function takes.
        if let Some((list, function)) = self.argument_list(before) {
            let clauses = &function.clauses;
            match kind {
                SyntaxKind::IGNORE_KW | SyntaxKind::RESPECT_KW => return clauses.null_treatment,
                SyntaxKind::WHERE_KW => return clauses.where_modifier,
                SyntaxKind::HAVING_KW => return clauses.having,
                SyntaxKind::LIMIT_KW => return clauses.limit,
                SyntaxKind::ORDER_KW => return clauses.order_by,
                SyntaxKind::GROUP_KW => {
                    let Some(call) = list.syntax().parent() else {
                        return false;
                    };
                    let has_over = ast::CallExpr::cast(call.clone())
                        .is_some_and(|c| c.over_clause().is_some());
                    let pipe_agg = call
                        .ancestors()
                        .take_while(|n| n.kind() != SyntaxKind::QUERY)
                        .find_map(ast::PipeAggregate::cast);
                    let in_pipe_agg = pipe_agg.as_ref().is_some_and(|agg| {
                        agg.group_by().is_none_or(|gb| {
                            gb.grouping_items()
                                .all(|item| matches!(item, ast::GroupingItem::GroupItem(_)))
                        })
                    });
                    let in_measure_arg = {
                        let root = self.root();
                        let call_start = call.text_range().start();
                        call.ancestors()
                            .skip(1)
                            .take_while(|n| n.kind() != SyntaxKind::QUERY)
                            .any(|anc| {
                                if anc.kind() != SyntaxKind::CALL_EXPR {
                                    return false;
                                }
                                let Some(name) = callee(&anc) else {
                                    return false;
                                };
                                let Some(header) = temporary_header(&root, &name, call_start)
                                else {
                                    return false;
                                };
                                let Some(params) = header.params.as_ref() else {
                                    return false;
                                };
                                let Some(arg_list) = anc.children().find_map(ast::ArgList::cast)
                                else {
                                    return false;
                                };
                                let mut positional = 0usize;
                                for arg in arg_list.arguments() {
                                    let contains_call =
                                        arg.syntax().text_range().contains_range(call.text_range());
                                    match arg {
                                        ast::Argument::Arg(_) => {
                                            if contains_call {
                                                return params
                                                    .parameters()
                                                    .nth(positional)
                                                    .is_some_and(|p| p.is_measure_param());
                                            }
                                            positional += 1;
                                        }
                                        ast::Argument::NamedArg(named) if contains_call => {
                                            let Some(param_name) =
                                                named.name_ref().and_then(|n| n.text())
                                            else {
                                                return false;
                                            };
                                            return params.parameters().any(|p| {
                                                p.is_measure_param()
                                                    && p.name().and_then(|n| n.text()).is_some_and(
                                                        |n| n.eq_ignore_ascii_case(&param_name),
                                                    )
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                                false
                            })
                    };
                    let in_disallowed = call
                        .ancestors()
                        .skip(1)
                        .take_while(|n| n.kind() != SyntaxKind::QUERY)
                        .filter(|n| n.kind() == SyntaxKind::CALL_EXPR)
                        .filter_map(|n| callee(&n))
                        .any(|name| {
                            matches!(name.to_ascii_lowercase().as_str(), "rasterize" | "lump")
                        });
                    let place_ok =
                        self.model()
                            .place_at(call.text_range().start())
                            .is_none_or(|p| {
                                p.aggregates
                                    && p.match_recognize.is_none()
                                    && p.kind != PlaceKind::Pivot
                            });
                    return clauses.group_by
                        && list.call_group_by().is_none()
                        && !has_over
                        && in_pipe_agg
                        && !in_measure_arg
                        && !in_disallowed
                        && place_ok;
                }
                _ => {}
            }
        } else if matches!(kind, SyntaxKind::ORDER_KW | SyntaxKind::LIMIT_KW) {
            if let Some((list, function)) = self.trailing_call_argument_list(before) {
                let clauses = &function.clauses;
                return match kind {
                    SyntaxKind::ORDER_KW => clauses.order_by && list.order_by().is_none(),
                    SyntaxKind::LIMIT_KW => clauses.limit && list.call_limit().is_none(),
                    _ => false,
                };
            }
        }
        match kind {
            // `WITH STREAM` requires a single variable declaration.
            SyntaxKind::WITH_KW => before
                .parent_ancestors()
                .take_while(|n| {
                    !matches!(
                        n.kind(),
                        SyntaxKind::QUERY | SyntaxKind::PAREN_EXPR | SyntaxKind::CALL_EXPR
                    )
                })
                .find_map(ast::DeclareStmt::cast)
                .is_none_or(|declare| declare.names().count() <= 1),
            // A script view takes no options. A scheduled table needs
            // declared columns for reads of its previous rows.
            SyntaxKind::OPTIONS_KW if self.role == Role::Script => {
                match before.parent_ancestors().find_map(ast::Stmt::cast) {
                    Some(ast::Stmt::CreateViewStmt(_)) => false,
                    Some(ast::Stmt::CreateTableStmt(table)) => table.column_list().is_some(),
                    _ => true,
                }
            }
            // `GROUP` after `FROM` starts `GROUP ROWS`. A source after a comma or a join can't
            // be `GROUP ROWS`, so a `GROUP` there fits no source and no `GROUP BY`.
            SyntaxKind::GROUP_KW if before.kind() == SyntaxKind::FROM_KW => group_rows_fit(before),
            SyntaxKind::GROUP_KW => !(before.parent_ancestors())
                .take_while(|node| node.kind() != SyntaxKind::QUERY)
                .any(|node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::FROM_CLAUSE
                            | SyntaxKind::JOIN
                            | SyntaxKind::PAREN_JOIN
                            | SyntaxKind::PIPE_JOIN
                    )
                }),
            // A `PIVOT` takes the call of an aggregate, which `NOT` doesn't start.
            SyntaxKind::NOT_KW => (self.model().place_at(before.text_range().end()))
                .is_none_or(|place| place.kind != PlaceKind::Pivot),
            SyntaxKind::OVER_KW => {
                let Some(call) = (before.kind() == SyntaxKind::R_PAREN)
                    .then(|| before.parent()?.parent())
                    .flatten()
                    .filter(|call| call.kind() == SyntaxKind::CALL_EXPR)
                else {
                    return false;
                };
                if call
                    .children()
                    .find_map(ast::ArgList::cast)
                    .is_some_and(|list| list.call_group_by().is_some())
                {
                    return false;
                }
                let windowed = (self.called(&call))
                    .is_some_and(|called| called.function.clauses.over != Over::Forbidden);
                let place = self.model().place_at(call.text_range().start());
                windowed && place.is_some_and(|place| place.windows)
            }
            SyntaxKind::ORDER_KW | SyntaxKind::ROWS_KW | SyntaxKind::RANGE_KW => {
                let function = (before.parent_ancestors())
                    .find(|node| node.kind() == SyntaxKind::WINDOW_SPEC)
                    .and_then(|spec| spec.parent())
                    .filter(|over| over.kind() == SyntaxKind::OVER_CLAUSE)
                    .and_then(|over| over.parent())
                    .and_then(|call| self.called(&call));
                match function.map(|called| called.function.clauses.over) {
                    Some(Over::Required { order_by, .. } | Over::Optional { order_by, .. })
                        if kind == SyntaxKind::ORDER_KW =>
                    {
                        order_by != Need::Forbidden
                    }
                    Some(Over::Required { frame, .. } | Over::Optional { frame, .. })
                        if kind != SyntaxKind::ORDER_KW =>
                    {
                        frame
                    }
                    _ => true,
                }
            }
            _ => true,
        }
    }

    /// At the start of an argument of a call, `name => ` for each parameter that a call can name
    /// and that the call has not named: of a function of the library, or of a temporary function
    /// that the script creates before the call.
    fn parameters(&self, before: &SyntaxToken, items: &mut Items) {
        if !matches!(before.kind(), SyntaxKind::L_PAREN | SyntaxKind::COMMA) {
            return;
        }
        let Some(list) = argument_list(before) else {
            return;
        };
        let end = before.text_range().end();
        let Some(call) = list.syntax().parent() else {
            return;
        };
        // As in signature help, a constructor of a chart's option comes before a temporary
        // function of its name.
        let called = self.called(&call);
        let contextual = called.as_ref().is_some_and(|called| called.fills.is_some());
        let temporary = (!contextual)
            .then(|| temporary_header(&self.root(), &callee(&call)?, end))
            .flatten();
        if let Some(header) = temporary {
            let in_aggregate = self
                .model()
                .place_at(before.text_range().start())
                .is_some_and(|p| p.aggregates);
            for item in sql_parameters(&header, &list, end, in_aggregate) {
                items.push(item);
            }
            return;
        }
        let Some(function) = called.map(|called| called.function) else {
            return;
        };

        if matches!(function.name.as_str(), "BIT_AND" | "BIT_OR" | "BIT_XOR")
            && !self.byte_mask(&list, &call, end)
        {
            return;
        }

        if function.name == "ARRAY_REDUCE"
            && !list
                .arguments()
                .any(|a| matches!(a, ast::Argument::LambdaArg(_)) && a.range().end() <= end)
        {
            return;
        }
        if function.name == "ARRAY_ZIP"
            && list
                .arguments()
                .filter(|a| matches!(a, ast::Argument::Arg(_)) && a.range().end() <= end)
                .count()
                < 2
        {
            return;
        }
        let hosted_item = hosted_item_list(list.syntax(), &self.library);
        let mut available = HashSet::new();
        for form in &function.forms {
            let slots = form.signature.slots(&function.name);
            available.extend(available_names(&slots, &list, end));
        }
        if function.name == "ARRAY_ZIP"
            && list
                .arguments()
                .any(|a| matches!(a, ast::Argument::LambdaArg(_)) && a.range().end() <= end)
        {
            available.remove("transformation");
        }
        if function.name == "ARRAY_REDUCE"
            && list
                .arguments()
                .filter(|a| matches!(a, ast::Argument::LambdaArg(_)) && a.range().end() <= end)
                .count()
                >= 2
        {
            available.remove("finisher");
        }
        for param in &function.params {
            if hosted_item && avenger_sql::library::layout_only_option(&param.name) {
                continue;
            }
            if !available.contains(&param.name.to_ascii_lowercase()) {
                continue;
            }
            let marker = if function
                .forms
                .iter()
                .flat_map(|form| &form.signature.args)
                .any(|arg| arg.writes && arg.named_only && arg.param == param.name)
            {
                "&"
            } else {
                ""
            };
            items.push(CompletionItem {
                filter: None,
                sort: sort(rank::ARGUMENT, &param.name),
                insert: format!("{} => {marker}", param.name),
                label: param.name.clone(),
                kind: CompletionKind::Parameter,
                detail: param.doc.lines().next().map(str::to_string),
                documentation: Some(param.doc.clone()),
            });
        }
    }

    /// Whether the argument after `before`, at the start of an argument of a call of the
    /// library, takes only a name: after a named argument, or past the positional arguments of
    /// every form of the function.
    fn only_named(&self, before: &SyntaxToken) -> bool {
        if !matches!(before.kind(), SyntaxKind::COMMA) {
            return false;
        }
        let Some((list, function)) = self.argument_list(before) else {
            return false;
        };
        let end = before.text_range().end();
        let earlier: Vec<ast::Argument> = (list.arguments())
            .filter(|argument| argument.syntax().text_range().end() <= end)
            .collect();
        if earlier.iter().any(|arg| {
            arg.label().is_some()
                || (function.name == "ARRAY_ZIP" && matches!(arg, ast::Argument::LambdaArg(_)))
        }) {
            return true;
        }
        if function.name == "ARRAY_REDUCE"
            && earlier
                .iter()
                .filter(|a| matches!(a, ast::Argument::LambdaArg(_)))
                .count()
                == 2
        {
            return true;
        }
        let positional = earlier.len();
        (function.forms.iter()).all(|form| {
            let args: Vec<&FormArg> = (form.signature.args.iter())
                .filter(|arg| !arg.named_only)
                .collect();
            args.len() <= positional && args.last().is_none_or(|arg| arg.arity != Arity::Repeated)
        })
    }

    /// Whether `before` is in the channels of a mark in an item of a pipe `AGGREGATE`, where a
    /// window can name `panel`, `position`, or `series`.
    fn in_mark_channel(&self, before: &SyntaxToken) -> bool {
        let ancestors: Vec<_> = before.parent_ancestors().collect();
        let mark = ancestors.iter().position(|node| {
            (node.kind() == SyntaxKind::CALL_EXPR)
                .then(|| callee(node))
                .flatten()
                .and_then(|name| self.library.get(&name))
                .is_some_and(|function| function.family == Family::Mark)
        });
        let aggregate =
            (ancestors.iter()).position(|node| node.kind() == SyntaxKind::PIPE_AGGREGATE);
        let query = ancestors
            .iter()
            .position(|node| node.kind() == SyntaxKind::QUERY);
        match (mark, aggregate) {
            (Some(mark), Some(aggregate)) => {
                mark < aggregate && query.is_none_or(|query| aggregate < query)
            }
            _ => false,
        }
    }

    /// Whether `before` is in the arguments of a chart function: a mark, a widget, a
    /// composition, or a constructor, whose options the constructors build.
    fn in_chart_call(&self, before: &SyntaxToken) -> bool {
        (self.argument_list(before)).is_some_and(|(_, function)| function.family.is_chart())
    }

    /// At the start of an argument whose parameter takes a value of a set, its values, and when
    /// the place takes `calls`, the constructors of a parameter that takes them, after the values.
    /// At the start of an element of an array that an argument holds, the constructors of its
    /// elements.
    fn argument_values(
        &self,
        root: &SyntaxNode,
        start: Offset,
        place: Option<&Place>,
        before: &SyntaxToken,
        calls: bool,
        items: &mut Items,
    ) {
        if calls && self.array_elements(root, start, place, before, items) {
            return;
        }
        // After the `=` of a chart's option of a column, the values and the constructors of the
        // option of a channel function.
        if let Some(name) = column_option(before) {
            let function = self.library.column_options();
            push_values(function, &name, items);
            if calls {
                self.push_constructors(function, &name, false, items);
            }
            return;
        }
        if !matches!(
            before.kind(),
            SyntaxKind::L_PAREN | SyntaxKind::COMMA | SyntaxKind::FAT_ARROW
        ) {
            return;
        }
        if let Some(parameter) = self.temporary_parameter(before) {
            self.push_parameter_values(&parameter, items);
            return;
        }
        let Some((list, function)) = self.argument_list(before) else {
            return;
        };
        let param = match before.kind() {
            SyntaxKind::FAT_ARROW => (before.parent())
                .and_then(ast::Argument::cast)
                .and_then(|named| named.label()?.text()),
            _ => {
                let end = before.text_range().end();
                let position = (list.arguments())
                    .filter(|argument| argument.positional_value())
                    .filter(|argument| argument.syntax().text_range().end() <= end)
                    .count();
                if function.name == "ARRAY_SORT" && position == 1 {
                    push_values(function, "null_order", items);
                }
                positional_param(function, position)
            }
        };
        if let Some(param) = param {
            push_values(function, &param, items);
            if calls {
                self.push_constructors(function, &param, false, items);
            }
        }
    }

    /// At the start of an element of an array that is the value of a named argument, the
    /// constructors of the array's elements that the argument's parameter takes, as `navigate`
    /// and `tooltip` in `tools => [‸`, together with SQL `CREATE TOOL`s in `tools => [‸` and
    /// widgets and SQL `CREATE COMPONENT`s in `controls => [‸`. Returns whether `before` starts
    /// such an element.
    fn control_entries(&self, root: &SyntaxNode, start: Offset, rows: bool, items: &mut Items) {
        for name in ["layout", "text_box"] {
            if let Some(function) = self.library.get(name) {
                items.push(CompletionItem {
                    sort: format!("{}!{name}", rank::ARGUMENT),
                    ..self.function_item(function)
                });
            }
        }
        for (index, (name, builtin, builtin_fn)) in self.imported_builtins().into_iter().enumerate()
        {
            if builtin.is_widget() {
                let mut renamed = builtin_fn.clone();
                renamed.name = name;
                items.push(CompletionItem {
                    filter: None,
                    sort: format!("{}!{index:03}", rank::ARGUMENT),
                    ..self.function_item(&renamed)
                });
            }
        }
        for create in temporary_components(&self.text, root, start) {
            if !create.is_tool() && (rows || !requires_rows(&create)) {
                items.extend_component_ranked(&create, rank::ARGUMENT);
            }
        }
    }

    fn array_elements(
        &self,
        root: &SyntaxNode,
        start: Offset,
        place: Option<&Place>,
        before: &SyntaxToken,
        items: &mut Items,
    ) -> bool {
        if before.kind() == SyntaxKind::L_PAREN
            && before
                .parent()
                .is_some_and(|node| hosted_item_list(&node, &self.library))
        {
            self.control_entries(root, start, place.is_some_and(|p| p.aggregates), items);
            return true;
        }
        if !matches!(before.kind(), SyntaxKind::L_BRACK | SyntaxKind::COMMA) {
            return false;
        }
        let Some(array) = before
            .parent()
            .filter(|node| node.kind() == SyntaxKind::ARRAY_EXPR)
        else {
            return false;
        };
        let Some(named) = array.parent().and_then(ast::NamedArg::cast) else {
            return false;
        };
        let Some(param) = named.name_ref().and_then(|name| name.text()) else {
            return false;
        };
        let rows = place.is_some_and(|place| place.aggregates);
        let push_tools = |items: &mut Items| {
            for (index, (name, builtin, builtin_fn)) in
                self.imported_builtins().into_iter().enumerate()
            {
                if builtin.is_tool() {
                    let mut renamed = builtin_fn.clone();
                    renamed.name = name;
                    items.push(CompletionItem {
                        filter: None,
                        sort: format!("{}!{index:03}", rank::ARGUMENT),
                        detail: Some(format!("builds `{param}`")),
                        ..self.function_item(&renamed)
                    });
                }
            }
            for create in temporary_components(&self.text, root, start) {
                if create.is_tool() && (rows || !requires_rows(&create)) {
                    items.extend_component_ranked(&create, rank::ARGUMENT);
                }
            }
        };
        let Some(call_node) = named
            .syntax()
            .parent()
            .and_then(ast::ArgList::cast)
            .and_then(|list| list.syntax().parent())
        else {
            return false;
        };
        let Some(function) = self.called(&call_node).map(|called| called.function) else {
            if self.is_tools_target(&call_node, &param, root, start) {
                self.push_bound_tools_completions(root, start, items);
                push_tools(items);
                return true;
            }
            return false;
        };
        let host_array = host_array_of(&array, &self.library)
            .or_else(|| function_has_tools_param(function, &param).then_some(HostArray::Tools));
        match host_array {
            Some(HostArray::Tools) => {
                self.push_bound_tools_completions(root, start, items);
                self.push_constructors(function, &param, true, items);
                push_tools(items);
                true
            }
            Some(HostArray::Controls) => {
                self.push_constructors(function, &param, true, items);
                self.control_entries(root, start, rows, items);
                true
            }
            None => {
                self.push_constructors(function, &param, true, items);
                true
            }
        }
    }

    /// Offers enclosing `TOOLS` parameter names and `plot_tools`/`layer_tools` inside
    /// `tools => [...]` so splat forwarding completes cleanly.
    fn push_bound_tools_completions(&self, root: &SyntaxNode, start: Offset, items: &mut Items) {
        let Some(token) = token_before(root, start) else {
            return;
        };
        let params: Vec<String> = token
            .parent_ancestors()
            .find_map(ast::CreateComponentStmt::cast)
            .into_iter()
            .flat_map(|create| create.param_list())
            .flat_map(|list| list.parameters())
            .filter(|p| p.is_tools_param())
            .filter_map(|p| p.name()?.text())
            .collect();
        if params.is_empty() {
            return;
        }
        for name in params {
            items.simple(
                name,
                CompletionKind::Variable,
                Some("TOOLS".to_string()),
                rank::ARGUMENT,
            );
        }
        for helper in ["plot_tools", "layer_tools"] {
            if let Some(function) = self.library.get(helper) {
                items.push(self.function_item(function));
            }
        }
    }

    /// Whether `call` invokes a standard-module function or script-local `CREATE MARK` /
    /// `CREATE COMPONENT` whose parameter named `param` has type `TOOLS`.
    fn is_tools_target(
        &self,
        call: &SyntaxNode,
        param: &str,
        root: &SyntaxNode,
        start: Offset,
    ) -> bool {
        let Some(callee) = ast::CallExpr::cast(call.clone())
            .and_then(|c| c.path())
            .and_then(|p| p.names())
            .and_then(|names| names.last().cloned())
        else {
            return false;
        };
        if temporary_components(&self.text, root, start)
            .into_iter()
            .any(|create| {
                !create.is_tool()
                    && create
                        .name_path()
                        .and_then(|p| p.names())
                        .and_then(|ns| ns.last().cloned())
                        .is_some_and(|n| n.eq_ignore_ascii_case(&callee))
                    && create
                        .param_list()
                        .into_iter()
                        .flat_map(|list| list.parameters())
                        .any(|p| {
                            p.is_tools_param()
                                && p.name()
                                    .and_then(|n| n.text())
                                    .is_some_and(|n| n.eq_ignore_ascii_case(param))
                        })
            })
        {
            return true;
        }
        self.library.modules().iter().any(|module| {
            module.functions.iter().any(|func| {
                func.name
                    .rsplit('.')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&callee))
                    && function_has_tools_param(func, param)
            })
        })
    }

    /// The constructors that `param` of `function` takes under the names that the parameter gives
    /// them, before the values of the parameter: the constructor named after the parameter, then
    /// those one level down, each with a detail that names what it builds. `elements` picks the
    /// constructors of the elements of an array that the parameter takes, and otherwise those of
    /// the parameter's own value.
    fn push_constructors(
        &self,
        function: &Function,
        param: &str,
        elements: bool,
        items: &mut Items,
    ) {
        let Some(named) = function.param_named(param) else {
            return;
        };
        let constructors = (named.takes.constructors.iter()).filter(|builds| {
            builds.array == elements
                && avenger_sql::library::standard::builtin_module(&builds.constructor).is_none()
        });
        for (index, builds) in constructors.enumerate() {
            let Some(constructor) = self.library.constructor(&builds.constructor) else {
                continue;
            };
            let detail = match &builds.part {
                None => format!("builds `{}`", named.name),
                Some(part) => format!("builds the `{part}` of `{}`", named.name),
            };
            let mut renamed = constructor.clone();
            renamed.name = builds.name.clone();
            items.push(CompletionItem {
                filter: None,
                // Before the values of the parameter, whose labels are letters.
                sort: format!("{}!{index:03}", rank::ARGUMENT),
                detail: Some(detail),
                ..self.function_item(&renamed)
            });
        }
    }

    /// In the string literal `string`, an argument of a call of a temporary function or of the
    /// library, or a comparison operand against a string-enum or tagged-union discriminant, the
    /// values of the set that its parameter or peer expression takes.
    fn enum_values(&self, string: &SyntaxToken, items: &mut Items) {
        if let Some(peer) =
            comparison_peer_for_node(&string.parent().unwrap_or_else(|| self.root()))
        {
            if self.push_expr_enum_values(&peer, items) {
                return;
            }
        }
        let Some(argument) = string
            .parent_ancestors()
            .find(|node| matches!(node.kind(), SyntaxKind::ARG | SyntaxKind::NAMED_ARG))
        else {
            return;
        };
        let Some(list) = argument.parent().and_then(ast::ArgList::cast) else {
            return;
        };
        let Some(call) = list.syntax().parent() else {
            return;
        };
        if let Some(parameter) = self.temporary_parameter_for_argument(&call, &list, &argument) {
            self.push_parameter_values(&parameter, items);
            return;
        }
        let Some(function) = self.called(&call).map(|called| called.function) else {
            return;
        };
        let param = match ast::NamedArg::cast(argument.clone()) {
            Some(named) => named.name_ref().and_then(|name| name.text()),
            None => {
                let position = (list.arguments())
                    .filter(|argument| argument.positional_value())
                    .take_while(|other| other.syntax() != &argument)
                    .count();
                if function.name == "ARRAY_SORT" && position == 1 {
                    push_values(function, "null_order", items);
                }
                positional_param(function, position)
            }
        };
        if let Some(param) = param {
            push_values(function, &param, items);
        }
    }

    /// Push string-literal enum completions when `before` starts a comparison RHS, `IN` element,
    /// or simple `CASE ... WHEN` branch over a string-enum or discriminant expression.
    fn comparison_enum_values_after(&self, before: &SyntaxToken, items: &mut Items) {
        let peer = match before.kind() {
            SyntaxKind::EQ | SyntaxKind::NEQ | SyntaxKind::GT => before
                .parent()
                .and_then(ast::BinExpr::cast)
                .filter(|bin| {
                    matches!(
                        bin.operator(),
                        Some(ast::BinaryOp::Eq | ast::BinaryOp::NotEq)
                    )
                })
                .and_then(|bin| bin.lhs()),
            SyntaxKind::FROM_KW => before
                .parent()
                .and_then(ast::IsDistinctExpr::cast)
                .and_then(|is| is.lhs()),
            SyntaxKind::L_PAREN | SyntaxKind::COMMA => before
                .parent()
                .and_then(ast::InList::cast)
                .and_then(|list| list.syntax().parent())
                .and_then(ast::InExpr::cast)
                .and_then(|in_expr| in_expr.expr()),
            SyntaxKind::WHEN_KW => before
                .parent()
                .and_then(ast::WhenClause::cast)
                .and_then(|when| when.syntax().parent())
                .and_then(ast::CaseExpr::cast)
                .and_then(|case| case.operand()),
            _ => None,
        };
        if let Some(peer) = peer {
            self.push_expr_enum_values(&peer, items);
        }
    }

    fn expr_string_enum(&self, expr: &ast::Expr) -> Option<Vec<String>> {
        let mut current = expr.clone();
        while let ast::Expr::ParenExpr(p) = current {
            current = p.expr()?;
        }
        let model = self.model();
        let name_ref = match &current {
            ast::Expr::PathExpr(p) => p.path()?.name_refs().last(),
            ast::Expr::FieldExpr(f) => f.name_ref(),
            _ => return None,
        }?;
        let field =
            model
                .name_at(name_ref.range().start())
                .and_then(|usage| match &usage.definition {
                    Definition::Column(col) => col.ty.as_ref(),
                    Definition::Variable { ty, .. }
                    | Definition::Field { ty, .. }
                    | Definition::Constant { ty, .. } => ty.as_ref(),
                    _ => None,
                });
        if let Some(ty) = field.and_then(Ty::of_field) {
            if let Some(values) = string_enum_values(&ty) {
                return Some(values);
            }
        }
        if let ast::Expr::FieldExpr(f) = &current {
            let base = f.expr()?;
            let field_name = name_ref.text()?;
            let base_field = model.field_base_at(base.syntax().text_range().end())?;
            let base_ty = Ty::of_field(base_field)?;
            let fields = match &base_ty {
                Ty::Struct(fs) => Some(fs.clone()),
                Ty::Union(_) => base_ty.shared_fields(),
                _ => None,
            }?;
            let (_, f_ty) = fields
                .into_iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(&field_name))?;
            return string_enum_values(&f_ty);
        }
        None
    }

    fn struct_pattern_variants(
        &self,
        sp: &ast::StructPattern,
        skip_field: Option<TextRange>,
    ) -> Option<Vec<Vec<(String, Ty)>>> {
        let model = self.model();
        let ty = if let Some(named) = sp.named_type() {
            let at = named.name_refs().last()?.range();
            model.names.iter().find_map(|u| match &u.definition {
                Definition::TypeAlias { ty, expansion, .. } if u.range == at => expansion
                    .as_deref()
                    .cloned()
                    .or_else(|| ty.as_ref().and_then(Ty::of_field)),
                _ => None,
            })?
        } else {
            self.pattern_expected_ty(sp.syntax())?
        };
        let mut variants: Vec<Vec<(String, Ty)>> = match ty {
            Ty::Struct(fs) => vec![fs],
            Ty::Union(vs) => vs
                .into_iter()
                .filter_map(|v| match v {
                    Ty::Struct(fs) => Some(fs),
                    _ => None,
                })
                .collect(),
            _ => return None,
        };
        // Narrow by literal field constraints already written inside the same StructPattern.
        for entry in sp.struct_pattern_entries() {
            let ast::StructPatternEntry::StructPatternField(fe) = entry else {
                continue;
            };
            if skip_field == Some(fe.syntax().text_range()) {
                continue;
            }
            let Some(fname) = fe.name().and_then(|n| n.text()) else {
                continue;
            };
            let Some(ast::Pattern::LiteralPattern(lp)) = fe.pattern() else {
                continue;
            };
            let Some(val) = lp.literal().and_then(|l| l.string_value()) else {
                continue;
            };
            variants.retain(|fs| {
                fs.iter().any(|(n, t)| {
                    n.eq_ignore_ascii_case(&fname)
                        && match t {
                            Ty::StringLiteral(s) => s == &val,
                            Ty::Union(vs) if t.is_string_enum() => vs
                                .iter()
                                .any(|v| matches!(v, Ty::StringLiteral(s) if s == &val)),
                            _ => true,
                        }
                })
            });
        }
        (!variants.is_empty()).then_some(variants)
    }

    fn pattern_expected_ty(&self, node: &SyntaxNode) -> Option<Ty> {
        let mut cur = node.clone();
        let mut tuple_idx: Option<usize> = None;
        let mut field_chain: Vec<String> = Vec::new();
        while let Some(parent) = cur.parent() {
            match parent.kind() {
                SyntaxKind::STRUCT_PATTERN_FIELD => {
                    let fe = ast::StructPatternField::cast(parent.clone())?;
                    if let Some(name) = fe.name().and_then(|n| n.text()) {
                        field_chain.push(name);
                    }
                    cur = parent;
                    continue;
                }
                SyntaxKind::STRUCT_PATTERN => {
                    let sp = ast::StructPattern::cast(parent.clone())?;
                    if sp.named_type().is_some() {
                        let mut base_variants = self.struct_pattern_variants(&sp, None)?;
                        for fname in field_chain.iter().rev() {
                            let next = base_variants.into_iter().find_map(|fs| {
                                fs.into_iter()
                                    .find(|(n, _)| n.eq_ignore_ascii_case(fname))
                                    .map(|(_, t)| t)
                            })?;
                            base_variants = match next {
                                Ty::Struct(fs) => vec![fs],
                                Ty::Union(vs) => vs
                                    .into_iter()
                                    .filter_map(|v| match v {
                                        Ty::Struct(fs) => Some(fs),
                                        _ => None,
                                    })
                                    .collect(),
                                _ => return None,
                            };
                        }
                        return if base_variants.len() == 1 {
                            Some(Ty::Struct(base_variants.pop().unwrap()))
                        } else {
                            Some(Ty::Union(
                                base_variants.into_iter().map(Ty::Struct).collect(),
                            ))
                        };
                    }
                    cur = parent;
                    continue;
                }
                SyntaxKind::TUPLE_PATTERN => {
                    let tp = ast::TuplePattern::cast(parent.clone())?;
                    let idx = tp
                        .patterns()
                        .position(|p| p.syntax().text_range() == cur.text_range());
                    tuple_idx = idx;
                    cur = parent;
                    continue;
                }
                SyntaxKind::MATCH_ARM | SyntaxKind::PIPE_MATCH_ARM => {
                    let scrutinee = parent.parent().and_then(|m| {
                        ast::MatchExpr::cast(m.clone())
                            .and_then(|e| e.scrutinee())
                            .or_else(|| ast::PipeMatch::cast(m).and_then(|e| e.scrutinee()))
                    })?;
                    let target_expr = if let (Some(idx), ast::Expr::TupleExpr(t)) =
                        (tuple_idx, scrutinee.clone())
                    {
                        t.exprs().nth(idx)?
                    } else {
                        scrutinee
                    };
                    let mut ty = self.expr_ty_for_completion(&target_expr)?;
                    for fname in field_chain.iter().rev() {
                        ty = match ty {
                            Ty::Struct(fs) => {
                                fs.into_iter()
                                    .find(|(n, _)| n.eq_ignore_ascii_case(fname))?
                                    .1
                            }
                            Ty::Union(vs) => vs.into_iter().find_map(|v| match v {
                                Ty::Struct(fs) => fs
                                    .into_iter()
                                    .find(|(n, _)| n.eq_ignore_ascii_case(fname))
                                    .map(|(_, t)| t),
                                _ => None,
                            })?,
                            _ => return None,
                        };
                    }
                    return Some(ty);
                }
                _ => {
                    cur = parent;
                }
            }
        }
        None
    }

    fn expr_ty_for_completion(&self, expr: &ast::Expr) -> Option<Ty> {
        let model = self.model();
        let range = expr.range();
        if let Some(usage) = model.names.iter().find(|u| u.range == range) {
            if let Some(f) = match &usage.definition {
                Definition::Column(c) => c.ty.as_ref(),
                Definition::Variable { ty, .. } => ty.as_ref(),
                _ => None,
            } {
                return Ty::of_field(f);
            }
        }
        if let Some(f) = model.field_base_at(range.end()) {
            return Ty::of_field(f);
        }
        if let ast::Expr::PathExpr(p) = expr {
            let name = p.path()?.names()?.pop()?;
            if let Some(col) = model.names.iter().find_map(|u| match &u.definition {
                Definition::Column(c) if c.name.eq_ignore_ascii_case(&name) && c.ty.is_some() => {
                    Some(c)
                }
                _ => None,
            }) {
                return Ty::of_field(col.ty.as_ref()?);
            }
        }
        None
    }

    fn pattern_fields(&self, sp: &ast::StructPattern, start: Offset, items: &mut Items) -> bool {
        let Some(variants) = self.struct_pattern_variants(sp, None) else {
            return false;
        };
        let used: HashSet<String> = sp
            .struct_pattern_entries()
            .filter_map(|e| match e {
                ast::StructPatternEntry::StructPatternField(f) => f.name(),
                ast::StructPatternEntry::PatternRest(_) => None,
            })
            .filter(|key| !key.range().contains_inclusive(start))
            .filter_map(|key| key.text().map(|n| n.to_ascii_lowercase()))
            .collect();
        let mut order: Vec<String> = Vec::new();
        let mut types_by_field: Vec<Vec<String>> = Vec::new();
        for fs in variants {
            for (name, ty) in fs {
                if used.contains(&name.to_ascii_lowercase()) {
                    continue;
                }
                let ty_str = ty.to_string();
                if let Some(pos) = order.iter().position(|n| n.eq_ignore_ascii_case(&name)) {
                    if !types_by_field[pos].contains(&ty_str) {
                        types_by_field[pos].push(ty_str);
                    }
                } else {
                    order.push(name);
                    types_by_field.push(vec![ty_str]);
                }
            }
        }
        if order.is_empty() {
            return false;
        }
        let shape: Vec<ConstructorField> = order
            .into_iter()
            .zip(types_by_field)
            .map(|(name, tys)| ConstructorField {
                name,
                ty: tys.join(" | "),
                default: None,
                description: None,
                auto_filled: false,
            })
            .collect();
        push_constructor_fields(shape, items);
        true
    }

    fn pattern_field_enum_values(&self, fe: &ast::StructPatternField, items: &mut Items) -> bool {
        let Some(sp) = fe.syntax().parent().and_then(ast::StructPattern::cast) else {
            return false;
        };
        let Some(fname) = fe.name().and_then(|n| n.text()) else {
            return false;
        };
        let Some(variants) = self.struct_pattern_variants(&sp, Some(fe.syntax().text_range()))
        else {
            return false;
        };
        let mut values: Vec<String> = Vec::new();
        for fs in variants {
            for (n, t) in fs {
                if !n.eq_ignore_ascii_case(&fname) {
                    continue;
                }
                match t {
                    Ty::StringLiteral(s) => {
                        if !values.contains(&s) {
                            values.push(s);
                        }
                    }
                    Ty::Union(vs) if t.is_string_enum() => {
                        for v in vs {
                            if let Ty::StringLiteral(s) = v {
                                if !values.contains(&s) {
                                    values.push(s);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if values.is_empty() {
            return false;
        }
        for value in values {
            let literal = format!("'{}'", value.replace('\'', "\\'"));
            items.push(CompletionItem {
                filter: None,
                sort: sort(rank::ARGUMENT, &value),
                insert: literal.clone(),
                label: literal,
                kind: CompletionKind::EnumValue,
                detail: Some("a valid value".into()),
                documentation: None,
            });
        }
        true
    }

    fn pattern_enum_values(&self, string: &SyntaxToken, items: &mut Items) -> bool {
        if let Some(fe) = string
            .parent_ancestors()
            .find_map(ast::StructPatternField::cast)
        {
            return self.pattern_field_enum_values(&fe, items);
        }
        // Top-level `MATCH align WHEN '$0'`.
        let Some(match_expr) = string.parent_ancestors().find_map(ast::MatchExpr::cast) else {
            return false;
        };
        let Some(scrutinee) = match_expr.scrutinee() else {
            return false;
        };
        self.push_expr_enum_values(&scrutinee, items)
    }

    fn push_expr_enum_values(&self, expr: &ast::Expr, items: &mut Items) -> bool {
        let Some(values) = self.expr_string_enum(expr) else {
            return false;
        };
        push_enum_items(values, "a valid value".into(), None, items);
        true
    }

    /// The parameters of a temporary function called by `call` at `at`, skipping the table
    /// parameter bound by a pipe `CALL`.
    fn temporary_parameters(&self, call: &SyntaxNode, at: Offset) -> Option<Vec<ast::Parameter>> {
        if (self.called(call)).is_some_and(|called| called.fills.is_some()) {
            return None;
        }
        let name = callee(call)?;
        let header = temporary_header(&self.root(), &name, at)?;
        let mut parameters: Vec<ast::Parameter> = header.params?.parameters().collect();
        // A pipe `CALL`'s input binds the first table parameter, which no argument then does.
        let table = (parameters.iter()).position(|parameter| {
            matches!(parameter.param_type(), Some(ast::ParamType::AnyTable(_)))
        });
        if let Some(table) = table.filter(|_| call.kind() == SyntaxKind::PIPE_CALL) {
            parameters.remove(table);
        }
        Some(parameters)
    }

    /// The parameter of a temporary function whose argument is `argument` in `list` of `call`.
    fn temporary_parameter_for_argument(
        &self,
        call: &SyntaxNode,
        list: &ast::ArgList,
        argument: &SyntaxNode,
    ) -> Option<ast::Parameter> {
        let mut parameters = self
            .temporary_parameters(call, argument.text_range().start())?
            .into_iter();
        let find_named = |mut parameters: std::vec::IntoIter<ast::Parameter>, named: &str| {
            parameters.find(|parameter| {
                (parameter.name().and_then(|name| name.text()))
                    .is_some_and(|name| name.eq_ignore_ascii_case(named))
            })
        };
        match ast::NamedArg::cast(argument.clone()) {
            Some(named) => find_named(parameters, &named.name_ref()?.text()?),
            None => {
                let position = (list.arguments())
                    .filter(|argument| argument.positional_value())
                    .take_while(|other| other.syntax() != argument)
                    .count();
                parameters.nth(position)
            }
        }
    }

    /// The parameter of a temporary function whose argument starts after `before`: by its name
    /// after `=>`, or by its place. A constructor of a chart's option comes before a temporary
    /// function of its name, as in signature help.
    fn temporary_parameter(&self, before: &SyntaxToken) -> Option<ast::Parameter> {
        let list = argument_list(before)?;
        let call = list.syntax().parent()?;
        let mut parameters = self
            .temporary_parameters(&call, before.text_range().start())?
            .into_iter();
        match before.kind() {
            SyntaxKind::FAT_ARROW => {
                let named = (before.parent())
                    .and_then(ast::NamedArg::cast)
                    .and_then(|named| named.name_ref()?.text())?;
                parameters.find(|parameter| {
                    (parameter.name().and_then(|name| name.text()))
                        .is_some_and(|name| name.eq_ignore_ascii_case(&named))
                })
            }
            _ => {
                let end = before.text_range().end();
                let position = (list.arguments())
                    .filter(|argument| argument.positional_value())
                    .filter(|argument| argument.syntax().text_range().end() <= end)
                    .count();
                parameters.nth(position)
            }
        }
    }

    /// The string-literal values of a temporary function's string-enum `parameter`.
    fn push_parameter_values(&self, parameter: &ast::Parameter, items: &mut Items) {
        let Some(ast::ParamType::Type(ty)) = parameter.param_type() else {
            return;
        };
        let Some(values) = pattern(self, &ty).and_then(|ty| string_enum_values(&ty)) else {
            return;
        };
        let name = (parameter.name().and_then(|name| name.text())).unwrap_or_default();
        let documentation = parameter.options().as_ref().and_then(options_description);
        push_enum_items(values, format!("a value of `{name}`"), documentation, items);
    }

    /// The argument list that holds `before` directly, not in a subquery, a window, or an array of
    /// an argument, of a call of a function of the library, and the function.
    fn argument_list(&self, before: &SyntaxToken) -> Option<(ast::ArgList, &Function)> {
        let list = argument_list(before)?;
        let function = self.called(&list.syntax().parent()?)?.function;
        Some((list, function))
    }

    /// The owning argument list and function when `before` ends a call's inline `GROUP BY`.
    fn trailing_call_argument_list(
        &self,
        before: &SyntaxToken,
    ) -> Option<(ast::ArgList, &Function)> {
        let node = before.parent_ancestors().find(|node| {
            matches!(
                node.kind(),
                SyntaxKind::ARG_LIST
                    | SyntaxKind::QUERY
                    | SyntaxKind::ORDER_BY
                    | SyntaxKind::WINDOW_SPEC
                    | SyntaxKind::ARRAY_EXPR
                    | SyntaxKind::CALL_GROUP_BY_EXCEPT
                    | SyntaxKind::CALL_GROUP_BY
            )
        })?;
        if node.kind() != SyntaxKind::CALL_GROUP_BY {
            return None;
        }
        let list = ast::ArgList::cast(node.parent()?)?;
        let function = self.called(&list.syntax().parent()?)?.function;
        Some((list, function))
    }

    /// Offers curated keys, scopes, and `()`/`ALL` inside an inline `GROUP BY` modifier.
    fn call_group_by_completions(
        &self,
        before: &SyntaxToken,
        start: Offset,
        items: &mut Items,
    ) -> bool {
        let Some(parent) = before.parent() else {
            return false;
        };
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Mode {
            Start,
            KeyList,
            ExceptList,
        }
        let (call_group_by, mode, used_keys) = match (parent.kind(), before.kind()) {
            (SyntaxKind::CALL_GROUP_BY, SyntaxKind::BY_KW) => {
                (ast::CallGroupBy::cast(parent), Mode::Start, Vec::new())
            }
            (SyntaxKind::CALL_GROUP_BY, SyntaxKind::COMMA) => {
                let gb = ast::CallGroupBy::cast(parent);
                let used = gb
                    .iter()
                    .flat_map(|g| g.keys())
                    .filter(|k| k.syntax().text_range().end() <= start)
                    .map(|k| {
                        collapse(&k.syntax().text().to_string())
                            .trim_matches('`')
                            .to_string()
                    })
                    .collect();
                (gb, Mode::KeyList, used)
            }
            (SyntaxKind::CALL_GROUP_BY_EXCEPT, SyntaxKind::L_PAREN | SyntaxKind::COMMA) => {
                let except = ast::CallGroupByExcept::cast(parent.clone());
                let gb = parent.parent().and_then(ast::CallGroupBy::cast);
                let used = except
                    .iter()
                    .flat_map(|e| e.keys())
                    .filter(|k| k.syntax().text_range().end() <= start)
                    .map(|k| {
                        collapse(&k.syntax().text().to_string())
                            .trim_matches('`')
                            .to_string()
                    })
                    .collect();
                (gb, Mode::ExceptList, used)
            }
            _ => return false,
        };
        let Some(call_group_by) = call_group_by else {
            return false;
        };
        if mode == Mode::Start {
            items.simple(
                "()".to_string(),
                CompletionKind::Keyword,
                Some("grand total".to_string()),
                rank::KEYWORD,
            );
            items.simple(
                "ALL".to_string(),
                CompletionKind::Keyword,
                Some("all enclosing grouping keys".to_string()),
                rank::KEYWORD,
            );
        }
        let Some(ctx) = crate::lod::context_for(self, &call_group_by) else {
            return true;
        };
        let is_used = |name: &str| used_keys.iter().any(|u| u.eq_ignore_ascii_case(name));
        for key in &ctx.keys {
            if is_used(&key.label) || is_used(&key.insert) {
                continue;
            }
            items.push(CompletionItem {
                filter: Some(key.label.clone()),
                sort: sort(rank::COLUMN, &key.label),
                insert: key.insert.clone(),
                label: key.label.clone(),
                kind: CompletionKind::Column,
                detail: key.detail.clone(),
                documentation: None,
            });
        }
        if ctx.in_mark_channel {
            let except = mode == Mode::ExceptList;
            for scope in ["panel", "position", "series"] {
                if is_used(scope) || ctx.colliding_scopes.contains(scope) {
                    continue;
                }
                items.simple(
                    scope.to_string(),
                    CompletionKind::Window,
                    Some(ctx.scope_detail(scope, except)),
                    rank::VARIABLE,
                );
            }
        }
        true
    }
}

/// The argument list nearest `before` among its ancestors, when no query, window, or array between
/// them holds `before`.
pub(crate) fn argument_list(before: &SyntaxToken) -> Option<ast::ArgList> {
    (before.parent_ancestors())
        .find(|node| {
            matches!(
                node.kind(),
                SyntaxKind::ARG_LIST
                    | SyntaxKind::QUERY
                    | SyntaxKind::ORDER_BY
                    | SyntaxKind::WINDOW_SPEC
                    | SyntaxKind::ARRAY_EXPR
                    | SyntaxKind::CALL_GROUP_BY
                    | SyntaxKind::CALL_GROUP_BY_EXCEPT
            )
        })
        .and_then(ast::ArgList::cast)
}

/// Omit the current argument while replacing it, but keep labels after
/// the cursor so a completion cannot introduce a duplicate.
fn available_names(
    slots: &[avenger_sql::library::binding::Slot],
    list: &ast::ArgList,
    end: Offset,
) -> HashSet<String> {
    use avenger_sql::library::binding::{prefix, Role};
    let mut labels = Vec::new();
    // A missing argument has no node. Use its surrounding commas, so a
    // later argument is never mistaken for the label being edited.
    let next = list
        .syntax()
        .children_with_tokens()
        .find(|t| t.kind() == SyntaxKind::COMMA && t.text_range().start() >= end);
    if list.receiver().is_some() {
        labels.push(None);
    }
    for arg in list.written_arguments() {
        let name = arg.label().and_then(|n| n.text());
        // The parser may synthesize an empty argument at the cursor.
        if arg.range().is_empty() {
            continue;
        }
        if arg.range().end() < end {
            labels.push(name);
        } else if next
            .as_ref()
            .is_some_and(|t| arg.range().start() >= t.text_range().end())
        {
            let Some(name) = name else {
                return HashSet::new();
            };
            labels.push(Some(name));
        }
    }
    let pipe = list
        .syntax()
        .parent()
        .is_some_and(|c| c.kind() == SyntaxKind::PIPE_CALL);
    let slots = slots
        .iter()
        .copied()
        .enumerate()
        .filter(|(i, _)| !pipe || slots.iter().position(|s| s.role == Role::Table) != Some(*i))
        .map(|(_, s)| s)
        .collect::<Vec<_>>();
    let labels = labels.iter().map(Option::as_deref).collect::<Vec<_>>();
    let Ok(bound) = prefix(&slots, &labels) else {
        return HashSet::new();
    };
    slots
        .iter()
        .zip(bound.arguments)
        .filter(|(s, args)| s.named && args.is_empty())
        .map(|(s, _)| s.name.to_ascii_lowercase())
        .collect()
}

/// `name => ` for each parameter of `header`, the header of a function, component, or tool,
/// which a call can name, and that the arguments of `list` before `end` have not named.
pub(crate) fn sql_parameters(
    header: &crate::signature::Header,
    list: &ast::ArgList,
    end: Offset,
    in_aggregate: bool,
) -> Vec<CompletionItem> {
    use avenger_sql::library::binding::{Role, Slot};
    let names = header
        .params
        .iter()
        .flat_map(|list| list.parameters())
        .map(|p| {
            (
                p.name().and_then(|n| n.text()).unwrap_or_default(),
                if matches!(p.param_type(), Some(ast::ParamType::AnyTable(_))) {
                    Role::Table
                } else {
                    Role::Value
                },
            )
        })
        .collect::<Vec<_>>();
    let slots = names
        .iter()
        .map(|(name, role)| Slot::declared(name, *role, false))
        .chain(header.call_options.iter().map(|option| Slot {
            positional: false,
            ..Slot::declared(option.name, Role::Value, true)
        }))
        .collect::<Vec<_>>();
    let available = available_names(&slots, list, end);
    (header.params.iter())
        .flat_map(|list| list.parameters())
        .filter_map(|parameter| {
            let name = parameter.name()?.text()?;
            if !available.contains(&name.to_ascii_lowercase()) {
                return None;
            }
            if !in_aggregate
                && header.is_component
                && (parameter.reads_rows()
                    || parameter.is_measure_param()
                    || parameter.is_columns_param())
            {
                return None;
            }
            let amp = parameter
                .mode()
                .is_some_and(|m| matches!(m.kind(), SyntaxKind::OUT_KW | SyntaxKind::INOUT_KW));
            Some(CompletionItem {
                filter: None,
                sort: sort(rank::ARGUMENT, &name),
                insert: if amp {
                    format!("{name} => &")
                } else {
                    format!("{name} => ")
                },
                label: name,
                kind: CompletionKind::Parameter,
                detail: Some(header.parameter_label(&parameter)),
                documentation: crate::hover::parameter_doc(&parameter),
            })
        })
        .chain(
            header
                .call_options
                .iter()
                .filter(|o| available.contains(o.name))
                .map(|o| CompletionItem {
                    filter: None,
                    sort: sort(rank::ARGUMENT, o.name),
                    insert: format!("{} => ", o.name),
                    label: o.name.into(),
                    kind: CompletionKind::Parameter,
                    detail: Some(format!("{} => {}", o.name, o.ty)),
                    documentation: Some(o.doc.into()),
                }),
        )
        .collect()
}

/// Which plot-host array (`tools => [...]` or `controls => [...]` on a mark or `layer`) encloses
/// an expression or cursor position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostArray {
    Tools,
    Controls,
}

fn hosted_item_list(node: &SyntaxNode, library: &avenger_sql::library::Library) -> bool {
    let Some(call) = node.parent().and_then(ast::CallExpr::cast) else {
        return false;
    };
    call.path()
        .and_then(|p| p.names())
        .is_some_and(|n| n.len() == 1 && n[0].eq_ignore_ascii_case("item"))
        && call
            .syntax()
            .parent()
            .and_then(ast::ArrayExpr::cast)
            .is_some_and(|a| host_array_of(a.syntax(), library) == Some(HostArray::Controls))
}

fn table_parameters(list: ast::ParamList, items: &mut Items) {
    for parameter in list.parameters() {
        if matches!(parameter.param_type(), Some(ast::ParamType::AnyTable(_))) {
            if let Some(name) = parameter.name().and_then(|n| n.text()) {
                items.simple(quote(&name), CompletionKind::Table, None, rank::COLUMN);
            }
        }
    }
}

/// Returns the plot-host array (`tools => [...]` or `controls => [...]` on a mark or `layer`)
/// directly enclosing `node`, stopping at any nested call argument list so arguments inside a
/// tool or control call are not misclassified as direct elements of the host array.
pub(crate) fn host_array_of(
    node: &SyntaxNode,
    library: &avenger_sql::library::Library,
) -> Option<HostArray> {
    let mut array = None;
    for ancestor in node.ancestors() {
        match ancestor.kind() {
            SyntaxKind::ARRAY_EXPR => {
                array = Some(ancestor);
                break;
            }
            SyntaxKind::ARG_LIST
                if hosted_item_list(&ancestor, library)
                    && !ancestor.children_with_tokens().any(|c| {
                        c.kind() == SyntaxKind::COMMA
                            && c.text_range().start() < node.text_range().start()
                    }) =>
            {
                return Some(HostArray::Controls)
            }
            SyntaxKind::ARG_LIST | SyntaxKind::CALL_EXPR => return None,
            _ => {}
        }
    }
    let named = array?.parent().and_then(ast::NamedArg::cast)?;
    let param = named.name_ref()?.text()?;
    let kind = if param.eq_ignore_ascii_case("tools") {
        HostArray::Tools
    } else if param.eq_ignore_ascii_case("controls") {
        HostArray::Controls
    } else {
        return None;
    };
    let call = named
        .syntax()
        .parent()
        .and_then(ast::ArgList::cast)
        .and_then(|list| list.syntax().parent())
        .and_then(ast::CallExpr::cast)?;
    let names = call.path()?.names()?;
    let [fname] = names.as_slice() else {
        return None;
    };
    let is_plot_host = library.get(fname).is_some_and(|function| {
        function.family == Family::Mark
            || (function.family == Family::Composition && function.name == "layer")
    });
    is_plot_host.then_some(kind)
}

/// Whether the component or tool of `create` takes a row-like parameter: a row parameter,
/// `MEASURE<...>`, or `COLUMNS` / `COLUMNS<T>`.
pub(crate) fn reads_rows(create: &ast::CreateComponentStmt) -> bool {
    (create.param_list().iter())
        .flat_map(|list| list.parameters())
        .any(|parameter| {
            parameter.reads_rows() || parameter.is_measure_param() || parameter.is_columns_param()
        })
}

/// Whether the component or tool of `create` requires an aggregate context: at least one
/// row-like parameter has no scalar-compatible default (`DEFAULT` for rows, `DEFAULT NULL` for
/// `MEASURE<...>`, or `DEFAULT []` for `COLUMNS`).
pub(crate) fn requires_rows(create: &ast::CreateComponentStmt) -> bool {
    (create.param_list().iter())
        .flat_map(|list| list.parameters())
        .any(|parameter| {
            (parameter.reads_rows() && parameter.expr().is_none())
                || (parameter.is_measure_param()
                    && !matches!(
                        parameter.expr(),
                        Some(ast::Expr::Literal(lit)) if lit.null_kw().is_some()
                    ))
                || (parameter.is_columns_param()
                    && !matches!(
                        parameter.expr(),
                        Some(ast::Expr::ArrayExpr(arr)) if arr.exprs().next().is_none()
                    ))
        })
}

/// The detail of an item of a component or tool: its name and its parameters as a call gives
/// them, each `OUT`/`INOUT` target with its mode and the `&` that its argument takes, as
/// `counter(OUT &n_clicks INT64, color STRING)`.
pub(crate) fn component_detail(name: &str, create: &ast::CreateComponentStmt) -> String {
    let parameters: Vec<String> = (create.param_list().iter())
        .flat_map(|list| list.parameters())
        .map(|parameter| {
            let name = (parameter.name().and_then(|name| name.text())).unwrap_or_default();
            let mut ty = (parameter.param_type())
                .map(|ty| crate::collapse(&ty.syntax().to_string()))
                .unwrap_or_default();
            if parameter.column_kw().is_some() {
                ty.push_str(" COLUMN");
            }
            match parameter.mode() {
                Some(mode) if !mode.text().eq_ignore_ascii_case("IN") => {
                    format!("{} &{name} {ty}", mode.text().to_ascii_uppercase())
                }
                Some(mode) => format!("{} {name} {ty}", mode.text().to_ascii_uppercase()),
                None => format!("{name} {ty}"),
            }
        })
        .collect();
    let generics = create
        .generic_list()
        .map(|g| crate::collapse(&g.syntax().to_string()))
        .unwrap_or_default();
    format!("{name}{generics}({})", parameters.join(", "))
}

impl Items {
    /// Adds the item of the component or tool of `create`.
    fn extend_component(&mut self, create: &ast::CreateComponentStmt) {
        self.extend_component_ranked(create, rank::FUNCTION);
    }

    fn extend_component_ranked(&mut self, create: &ast::CreateComponentStmt, group: u8) {
        let Some(name) = create.path().map(|path| path.syntax().to_string()) else {
            return;
        };
        self.push(CompletionItem {
            filter: None,
            sort: sort(group, &name),
            insert: name.clone(),
            detail: Some(component_detail(&name, create)),
            label: name,
            kind: CompletionKind::Function(FunctionRole::Component),
            documentation: create.options().as_ref().and_then(options_description),
        });
    }

    fn extend_temporary(&mut self, create: &ast::CreateFunctionStmt, role: FunctionRole) {
        let Some(name) = create.name_path().map(|path| path.syntax().to_string()) else {
            return;
        };
        self.push(CompletionItem {
            filter: None,
            sort: sort(rank::FUNCTION, &name),
            insert: name.clone(),
            detail: Some(
                crate::signature::Header::from(create)
                    .signature(&name, None)
                    .label,
            ),
            label: name,
            kind: CompletionKind::Function(role),
            documentation: create.options().as_ref().and_then(options_description),
        });
    }
}

/// The parameter of the positional argument at `position` in some form of `function` that takes
/// a value of a set or a constructor there.
fn positional_param(function: &Function, position: usize) -> Option<String> {
    (function.forms.iter()).find_map(|form| {
        let arg = (form.signature.args.iter())
            .filter(|arg| !arg.named_only)
            .nth(position)?;
        let constructors = (function.param_named(&arg.param))
            .is_some_and(|param| !param.takes.constructors.is_empty());
        let is_enum = arg.accept.is_string_enum();
        (is_enum || constructors).then(|| arg.param.clone())
    })
}

/// The value of the part `text` of the body of a string, with its escapes of a backslash and of
/// quotes, which the paths of files hold, decoded, unless the string is raw, `raw`. Other escapes
/// stay as they are, since no path of a project holds them.
fn unescape(text: &str, raw: bool) -> String {
    if raw {
        return text.to_string();
    }
    let mut value = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('\\', Some(next @ ('\\' | '\'' | '"' | '`'))) => {
                value.push(next);
                chars.next();
            }
            _ => value.push(c),
        }
    }
    value
}

/// `path` as the body of a string that `quote` quotes writes it, with `\` before a backslash
/// and before the quote.
fn escape_string(path: &str, quote: char) -> String {
    let mut text = String::with_capacity(path.len());
    for c in path.chars() {
        if c == '\\' || c == quote {
            text.push('\\');
        }
        text.push(c);
    }
    text
}

/// The values that `option` accepts, as string literals, and `TRUE`
/// and `FALSE` for a `BOOL` outside of a string, `in_string`.
fn push_option_values(option: &FileOption, in_string: bool, items: &mut Items) {
    for value in data::values(option) {
        let literal = format!("'{value}'");
        items.push(CompletionItem {
            filter: None,
            sort: sort(rank::ARGUMENT, value),
            insert: literal.clone(),
            label: literal,
            kind: CompletionKind::EnumValue,
            detail: Some(format!("a value of `{}`", option.name)),
            documentation: Some(option.meaning.to_string()),
        });
    }
    if option.ty == OptionType::Bool && !in_string {
        for value in ["TRUE", "FALSE"] {
            items.simple(
                value.to_string(),
                CompletionKind::Keyword,
                None,
                rank::KEYWORD,
            );
        }
    }
}

/// Find the peer expression being compared against `node` inside `=`, `!=`, `<>`,
/// `IS [NOT] DISTINCT FROM`, `IN (...)`, or simple `CASE <operand> WHEN ...`.
fn comparison_peer_for_node(node: &SyntaxNode) -> Option<ast::Expr> {
    let mut cur = node.clone();
    loop {
        let parent = cur.parent()?;
        match parent.kind() {
            SyntaxKind::BIN_EXPR => {
                let bin = ast::BinExpr::cast(parent)?;
                if matches!(
                    bin.operator(),
                    Some(ast::BinaryOp::Eq | ast::BinaryOp::NotEq)
                ) {
                    let lhs = bin.lhs()?;
                    let rhs = bin.rhs()?;
                    if rhs.syntax().text_range().contains_range(node.text_range()) {
                        return Some(lhs);
                    }
                    if lhs.syntax().text_range().contains_range(node.text_range()) {
                        return Some(rhs);
                    }
                }
                return None;
            }
            SyntaxKind::IS_DISTINCT_EXPR => {
                let is = ast::IsDistinctExpr::cast(parent)?;
                let lhs = is.lhs()?;
                let rhs = is.rhs()?;
                if rhs.syntax().text_range().contains_range(node.text_range()) {
                    return Some(lhs);
                }
                if lhs.syntax().text_range().contains_range(node.text_range()) {
                    return Some(rhs);
                }
                return None;
            }
            SyntaxKind::IN_EXPR => {
                let in_expr = ast::InExpr::cast(parent)?;
                let set = in_expr.in_set()?;
                if !set.syntax().text_range().contains_range(node.text_range()) {
                    return None;
                }
                return in_expr.expr();
            }
            SyntaxKind::WHEN_CLAUSE => {
                let when = ast::WhenClause::cast(parent)?;
                let cond = when.condition()?;
                if !cond.syntax().text_range().contains_range(node.text_range()) {
                    return None;
                }
                let case = ast::CaseExpr::cast(when.syntax().parent()?)?;
                return case.operand();
            }
            SyntaxKind::PAREN_EXPR | SyntaxKind::LITERAL | SyntaxKind::IN_LIST => {
                cur = parent;
            }
            _ => return None,
        }
    }
}

fn push_enum_items(
    values: Vec<String>,
    detail: String,
    documentation: Option<String>,
    items: &mut Items,
) {
    for value in values {
        let literal = avenger_sql::types::format_string_literal(&value);
        items.push(CompletionItem {
            filter: None,
            sort: sort(rank::ARGUMENT, &value),
            insert: literal.clone(),
            label: literal,
            kind: CompletionKind::EnumValue,
            detail: Some(detail.clone()),
            documentation: documentation.clone(),
        });
    }
}

/// The string-literal values of a string-literal or string-enum union type, in declaration order.
fn string_enum_values(ty: &Ty) -> Option<Vec<String>> {
    ty.string_enum_values()
        .map(|vs| vs.into_iter().map(str::to_string).collect())
}

/// The name of the chart's option of a column whose value starts after `before`, the `=` of its
/// entry in the `OPTIONS (...)` of a column.
fn column_option(before: &SyntaxToken) -> Option<String> {
    if before.kind() != SyntaxKind::EQ {
        return None;
    }
    let entry = before.parent().and_then(ast::OptionEntry::cast)?;
    let list = entry.syntax().parent()?;
    let column = matches!(
        list.parent()?.kind(),
        SyntaxKind::COLUMN_DEF | SyntaxKind::ALTER_COLUMN
    );
    let name = entry.name()?.text()?;
    let option = avenger_sql::data::file_option(&name)?;
    (list.kind() == SyntaxKind::OPTIONS && column && option.ty == OptionType::ChannelOption)
        .then(|| option.name.to_string())
}

/// The values of the sets that `param` of `function` takes, as string literals.
fn push_values(function: &Function, param: &str, items: &mut Items) {
    let named = function.param_named(param);
    let doc = named.map(|param| param.doc.clone());
    let name = named.map_or(param, |param| param.name.as_str());
    for value in function.values_of(param) {
        let literal = format!("'{value}'");
        items.push(CompletionItem {
            filter: None,
            sort: sort(rank::ARGUMENT, value),
            insert: literal.clone(),
            label: literal,
            kind: CompletionKind::EnumValue,
            detail: Some(format!("a value of `{name}`")),
            documentation: doc.clone(),
        });
    }
}

/// The `CREATE FUNCTION`s of the script before `start`.
fn temporary_functions(
    text: &str,
    root: &SyntaxNode,
    start: Offset,
) -> Vec<ast::CreateFunctionStmt> {
    statements(root)
        .filter(|stmt| before_statement(text, stmt, start))
        .filter_map(|stmt| match stmt {
            ast::Stmt::CreateFunctionStmt(create) => Some(create),
            _ => None,
        })
        .collect()
}

/// Whether `function` declares a parameter named `param` with type `TOOLS`.
fn function_has_tools_param(function: &Function, param: &str) -> bool {
    function.forms.iter().any(|form| {
        form.signature.args.iter().any(|arg| {
            arg.param.eq_ignore_ascii_case(param)
                && matches!(
                    &arg.accept,
                    avenger_sql::library::Accept::Value(avenger_sql::library::Ty::Tools)
                )
        })
    })
}

/// The `CREATE COMPONENT` and `CREATE TOOL` statements of the script before `start`.
fn temporary_components(
    text: &str,
    root: &SyntaxNode,
    start: Offset,
) -> Vec<ast::CreateComponentStmt> {
    statements(root)
        .filter(|stmt| before_statement(text, stmt, start))
        .filter_map(|stmt| match stmt {
            ast::Stmt::CreateComponentStmt(create) => Some(create),
            _ => None,
        })
        .collect()
}

/// Whether `stmt` of `text` is a statement before the one at `start`, which a `;` ends before
/// it, so that its definitions are in scope there. A statement's own name is not in scope in the
/// statement.
fn before_statement(text: &str, stmt: &ast::Stmt, start: Offset) -> bool {
    let end = stmt.syntax().text_range().end();
    end <= start && text[usize::from(end)..usize::from(start)].contains(';')
}

/// The fields of a struct, as items.
fn push_fields(fields: Vec<(String, String)>, items: &mut Items) {
    for (name, ty) in fields {
        items.push(CompletionItem {
            filter: None,
            sort: sort(rank::COLUMN, &name),
            insert: quote(&name),
            label: name,
            kind: CompletionKind::Field,
            detail: Some(ty),
            documentation: None,
        });
    }
}

pub(crate) struct ConstructorField {
    pub(crate) name: String,
    pub(crate) ty: String,
    pub(crate) default: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) auto_filled: bool,
}

fn push_constructor_fields(fields: Vec<ConstructorField>, items: &mut Items) {
    for field in fields {
        let (rank_prefix, detail) = if field.auto_filled {
            (2, format!("{} (auto-filled)", field.ty))
        } else if let Some(default) = &field.default {
            (1, format!("{} = {default}", field.ty))
        } else {
            (0, field.ty)
        };
        items.push(CompletionItem {
            filter: None,
            sort: format!(
                "{}{rank_prefix}{}",
                rank::COLUMN,
                field.name.to_ascii_lowercase()
            ),
            insert: quote(&field.name),
            label: field.name,
            kind: CompletionKind::Field,
            detail: Some(detail),
            documentation: field.description,
        });
    }
}

/// The item of `column`, whose rank is `rank`, after the columns of the type `expected`.
fn column_item(column: &Column, rank: u8, expected: Option<&Field>) -> CompletionItem {
    let unexpected = match (expected, &column.ty) {
        (Some(expected), Some(ty)) => field_name(expected) != field_name(ty),
        _ => false,
    };
    CompletionItem {
        filter: None,
        sort: format!(
            "{rank}{}{}",
            u8::from(unexpected),
            column.name.to_ascii_lowercase()
        ),
        insert: quote(&column.name),
        label: column.name.clone(),
        kind: CompletionKind::Column,
        detail: column.ty.as_ref().map(field_name),
        documentation: column.description.clone(),
    }
}

/// The fields of a struct or shared fields of a tagged-struct union, formatted for editor menus.
/// Never exposes internal tagged-union storage fields (`__tag`, `_0`, `_1`).
fn struct_fields(ty: &Field) -> Option<Vec<(String, String)>> {
    if avenger_sql::types::is_union(ty) {
        return Ty::of_field(ty)?
            .shared_fields()
            .map(|fs| fs.into_iter().map(|(n, t)| (n, t.to_string())).collect());
    }
    let fields = struct_field_list(ty)?;
    valid_fields(fields.iter().map(|f| f.name())).then(|| {
        fields
            .iter()
            .map(|f| (f.name().clone(), field_name(f)))
            .collect()
    })
}

/// Only a stream definition can read a producer directly. A SET or a typed table
/// can keep a cursor across deliveries and read NEW_EVENTS, even in a subquery.
fn event_sources(root: &SyntaxNode, before: &SyntaxToken, _start: Offset, items: &mut Items) {
    let Some(producer) = before
        .parent_ancestors()
        .find_map(|node| match ast::Stmt::cast(node)? {
            ast::Stmt::CreateStreamStmt(_) => Some(true),
            ast::Stmt::SetStmt(_) | ast::Stmt::InsertStmt(_) => Some(false),
            ast::Stmt::CreateTableStmt(_) => Some(false),
            _ => None,
        })
    else {
        return;
    };
    let component = |node: &SyntaxNode| {
        node.ancestors()
            .find(|n| n.kind() == SyntaxKind::COMPONENT_BODY)
    };
    let owner = before.parent().as_ref().and_then(component);
    if producer {
        items.simple(
            "avenger.events".into(),
            CompletionKind::Table,
            None,
            rank::COLUMN,
        );
        items.simple(
            "STREAM_MERGE".into(),
            CompletionKind::Query,
            None,
            rank::COLUMN,
        );
        items.simple(
            "STREAM_CHANGES".into(),
            CompletionKind::Query,
            None,
            rank::COLUMN,
        );
        items.simple(
            "STREAM_DEBOUNCE".into(),
            CompletionKind::Query,
            None,
            rank::COLUMN,
        );
    } else {
        items.simple(
            "STREAM_NEW(avenger.events)".into(),
            CompletionKind::Query,
            Some("new input events".into()),
            rank::COLUMN,
        );
    }
    for stream in root.descendants().filter_map(ast::CreateStreamStmt::cast) {
        if component(stream.syntax()).is_some_and(|body| Some(&body) != owner.as_ref()) {
            continue;
        }
        if let Some(names) = stream.path().and_then(|p| p.names()) {
            let name = crate::quote(&names.join("."));
            let label = if producer {
                name
            } else {
                format!("STREAM_NEW({name})")
            };
            let detail = if stream.column_list().is_some() {
                "writable stream"
            } else {
                "derived stream"
            };
            items.simple(
                label,
                CompletionKind::Query,
                Some(detail.into()),
                rank::COLUMN,
            );
        }
    }
    for decl in root.descendants().filter_map(ast::DeclareStmt::cast) {
        if decl.with_stream_clause().is_none() {
            continue;
        }
        if component(decl.syntax()).is_some_and(|body| Some(&body) != owner.as_ref()) {
            continue;
        }
        for name_node in decl.names() {
            if let Some(raw) = name_node.text() {
                let name = crate::quote(&raw);
                let label = if producer {
                    name
                } else {
                    format!("STREAM_NEW({name})")
                };
                items.simple(
                    label,
                    CompletionKind::Query,
                    Some("variable stream".into()),
                    rank::COLUMN,
                );
            }
        }
    }
}

/// Whether the `FROM` `before` can take the source `GROUP ROWS`: the `FROM` of a scalar, `ARRAY`,
/// or `EXISTS` subquery in an item of a pipe `AGGREGATE`, outside the arguments of calls, or in the
/// body of a SQL aggregate function, and not in a subquery of such a subquery.
fn group_rows_fit(before: &SyntaxToken) -> bool {
    // In a component, a leftmost FROM can also read the projected input.
    // A nested aggregate keeps its own GROUP ROWS rules below.
    if let Some(from) = before
        .parent()
        .filter(|n| n.kind() == SyntaxKind::FROM_CLAUSE)
    {
        let body = from
            .ancestors()
            .take_while(|n| n.kind() != SyntaxKind::AGGREGATE_ITEM)
            .find(|n| n.kind() == SyntaxKind::COMPONENT_BODY);
        if let Some(body) = body {
            let Some(create) = body.parent().and_then(ast::CreateComponentStmt::cast) else {
                return false;
            };
            if !reads_rows(&create) {
                return false;
            }
            let stmt = from
                .ancestors()
                .find(|n| n.parent().as_ref() == Some(&body))
                .and_then(ast::Stmt::cast);
            let options = match stmt {
                Some(ast::Stmt::CreateViewStmt(_) | ast::Stmt::Query(_)) => return true,
                Some(ast::Stmt::CreateTableStmt(table)) => table.options(),
                Some(ast::Stmt::SetStmt(set)) => {
                    if let Some(target) = set.name_ref().and_then(|n| n.text()) {
                        if create
                            .param_list()
                            .iter()
                            .flat_map(|list| list.parameters())
                            .any(|p| {
                                p.param_type().is_some_and(|ty| ty.is_selection())
                                    && p.name()
                                        .and_then(|n| n.text())
                                        .is_some_and(|n| n.eq_ignore_ascii_case(&target))
                            })
                        {
                            return false;
                        }
                    }
                    set.options()
                }
                _ => return false,
            };
            return options.is_none_or(|options| {
                !options
                    .syntax()
                    .children()
                    .filter_map(ast::OptionEntry::cast)
                    .filter_map(|o| o.name()?.text())
                    .any(|name| name.eq_ignore_ascii_case("every"))
            });
        }
    }
    let subquery = (before.parent())
        .filter(|clause| clause.kind() == SyntaxKind::FROM_CLAUSE)
        .and_then(|clause| clause.parent())
        .filter(|query| query.kind() == SyntaxKind::QUERY)
        .and_then(|query| query.parent())
        .filter(|paren| paren.kind() == SyntaxKind::PAREN_QUERY)
        .and_then(|paren| paren.parent())
        .filter(|expr| {
            matches!(
                expr.kind(),
                SyntaxKind::SUBQUERY_EXPR
                    | SyntaxKind::ARRAY_SUBQUERY_EXPR
                    | SyntaxKind::EXISTS_EXPR
            )
        });
    let Some(subquery) = subquery else {
        return false;
    };
    for node in subquery.ancestors().skip(1) {
        match node.kind() {
            SyntaxKind::AGGREGATE_ITEM => return true,
            SyntaxKind::CREATE_FUNCTION_STMT => {
                return ast::CreateFunctionStmt::cast(node)
                    .is_some_and(|create| create.aggregate_kw().is_some())
            }
            SyntaxKind::QUERY | SyntaxKind::ARG_LIST => return false,
            _ => {}
        }
    }
    false
}

/// The text of the keyword of `kind`, such as `BY` for `BY_KW`, with the `BY` that always follows
/// `GROUP`, `ORDER`, and `PARTITION`.
fn keyword(kind: SyntaxKind) -> String {
    match kind {
        SyntaxKind::GROUP_KW => "GROUP BY".to_string(),
        SyntaxKind::ORDER_KW => "ORDER BY".to_string(),
        SyntaxKind::PARTITION_KW => "PARTITION BY".to_string(),
        _ => {
            let name = format!("{kind:?}");
            name.strip_suffix("_KW").unwrap_or(&name).to_string()
        }
    }
}

/// The named windows of the `WINDOW` clause of the operator that holds `before`, and in the body of
/// a window function, the window of its call.
fn windows(before: &SyntaxToken, items: &mut Items) {
    // The `OVER` of the declaration names the window, so it offers no name.
    let declaring =
        (before.parent_ancestors()).any(|node| node.kind() == SyntaxKind::CALLER_WINDOW);
    let caller = (before.parent_ancestors())
        .find_map(ast::CreateFunctionStmt::cast)
        .and_then(|create| create.caller_window())
        .and_then(|window| window.name())
        .and_then(|name| name.text());
    if let (false, Some(name)) = (declaring, caller) {
        items.simple(
            name,
            CompletionKind::Window,
            Some("the window of the call".to_string()),
            rank::VARIABLE,
        );
    }
    let Some(clause) = (before.parent_ancestors())
        .find(|node| {
            matches!(
                node.kind(),
                SyntaxKind::PIPE_SELECT | SyntaxKind::PIPE_EXTEND
            )
        })
        .and_then(|operator| operator.children().find_map(ast::WindowClause::cast))
    else {
        return;
    };
    for window in clause.named_windows() {
        if let Some(name) = window.name().and_then(|name| name.text()) {
            let detail = window
                .window_spec()
                .map(|spec| collapse(&spec.syntax().to_string()));
            items.simple(name, CompletionKind::Window, detail, rank::VARIABLE);
        }
    }
}

/// A name without its backticks.
fn unquote(text: &str) -> String {
    text.strip_prefix('`')
        .and_then(|text| text.strip_suffix('`'))
        .unwrap_or(text)
        .to_string()
}

/// The start of the word of letters, digits, and `_` that ends at `offset`, as
/// [`expected_at`] takes it.
fn word_start(text: &str, offset: Offset) -> Offset {
    let end = usize::from(offset);
    let len = text[..end]
        .bytes()
        .rev()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    Offset::from((end - len) as u32)
}

/// The end of the word of letters, digits, and `_` that starts at `offset`.
fn word_end(text: &str, offset: Offset) -> Offset {
    let start = usize::from(offset);
    let len = text[start..]
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    Offset::from((start + len) as u32)
}

/// The items in the order of their sort keys.
///
/// In a quoted name, `quote` says whether the name has its closing backtick. There the items are
/// names, which insert without their backticks, and with the closing backtick that the name
/// lacks.
fn finish(range: TextRange, replace: TextRange, items: Items, quote: Option<bool>) -> Completions {
    let mut items = items.entries;
    if let Some(closed) = quote {
        items.retain(|item| {
            !matches!(
                item.kind,
                CompletionKind::Keyword
                    | CompletionKind::Type
                    | CompletionKind::Parameter
                    | CompletionKind::EnumValue
            )
        });
        for item in &mut items {
            // A table's label quotes the names of its path that need it.
            let name = match item.kind {
                CompletionKind::Table => item.label.replace('`', ""),
                _ => item.label.clone(),
            };
            let escaped = escape(&name);
            item.insert = match closed {
                true => escaped,
                false => format!("{escaped}`"),
            };
        }
    }
    group(&mut items);
    Completions {
        range,
        replace,
        items,
    }
}

/// Puts the items of each kind together, a function's kind by its role, the kinds in the order of
/// their first items, so that the most relevant kind leads, and the items of a kind in the order
/// of their keys, and starts each key with the two digits of its group.
fn group(items: &mut [CompletionItem]) {
    items.sort_by(|a, b| a.sort.cmp(&b.sort));
    let mut groups: Vec<CompletionKind> = Vec::new();
    for item in items.iter() {
        if !groups.contains(&item.kind) {
            groups.push(item.kind);
        }
    }
    let position = |kind| groups.iter().position(|g| *g == kind).unwrap_or(0);
    items.sort_by_key(|item| position(item.kind));
    for item in items.iter_mut() {
        item.sort = format!("{:02}{}", position(item.kind), item.sort);
    }
}

/// Adds `extra`, whose keys start with their ranks, to the items of `completions`, which
/// [`Document::completions`] grouped, and groups them all again.
pub(crate) fn merge(completions: &mut Completions, extra: Vec<CompletionItem>) {
    if extra.is_empty() {
        return;
    }
    for item in &mut completions.items {
        item.sort = item.sort.get(2..).unwrap_or_default().to_string();
    }
    completions.items.extend(extra);
    group(&mut completions.items);
}

/// The key of a member of a module that an import or a qualifier reaches, by its kind: a
/// function's among the functions, and a constant's among the variables.
pub(crate) fn member_sort(kind: CompletionKind, label: &str) -> String {
    let rank = match kind {
        CompletionKind::Constant => rank::VARIABLE,
        _ => rank::FUNCTION,
    };
    sort(rank, label)
}

/// The item of a range variable.
fn range_variable_item(range_variable: &RangeVariable) -> CompletionItem {
    CompletionItem {
        filter: None,
        sort: sort(rank::VARIABLE, &range_variable.name),
        insert: quote(&range_variable.name),
        label: range_variable.name.clone(),
        kind: CompletionKind::RangeVariable,
        detail: Some(format!("{} columns", range_variable.columns.len())),
        documentation: None,
    }
}

/// The nearest arm owns the cursor until its THEN. Its subpipeline has ordinary SQL scope.
pub(crate) fn static_guard(token: &SyntaxToken) -> bool {
    for node in token.parent_ancestors() {
        match node.kind() {
            SyntaxKind::SUBPIPELINE | SyntaxKind::IF_ELSE => return false,
            SyntaxKind::PIPE_IF | SyntaxKind::IF_ELSE_IF => {
                return token.kind() != SyntaxKind::PIPE
                    && !node.children_with_tokens().any(|child| {
                        child.kind() == SyntaxKind::THEN_KW
                            && child.text_range().end() <= token.text_range().end()
                    });
            }
            _ => {}
        }
    }
    false
}

fn parameters_at(token: &SyntaxToken) -> impl Iterator<Item = ast::GenericParam> {
    token
        .parent_ancestors()
        .find(|n| {
            ast::CreateFunctionStmt::can_cast(n.kind())
                || ast::CreateComponentStmt::can_cast(n.kind())
        })
        .and_then(|n| n.children().find_map(ast::GenericList::cast))
        .into_iter()
        .flat_map(|g| g.generic_params())
}

fn alias_parameters(token: &SyntaxToken) -> impl Iterator<Item = ast::AliasParam> {
    token
        .parent_ancestors()
        .find_map(ast::CreateTypeStmt::cast)
        .and_then(|decl| decl.alias_param_list())
        .into_iter()
        .flat_map(|l| l.alias_params())
}

pub(crate) fn shadows_type(before: Option<&SyntaxToken>, name: &str) -> bool {
    before.is_some_and(|token| {
        alias_parameters(token).any(|p| {
            p.name()
                .and_then(|n| n.text())
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        }) || parameters_at(token).any(|p| {
            p.name()
                .and_then(|n| n.text())
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
    })
}

// The final query sees the row types. State can only use types that a
// non-row argument can bind before that query runs.
fn available_parameters<'a>(
    token: &'a SyntaxToken,
    doc: &'a Document,
) -> impl Iterator<Item = ast::GenericParam> + 'a {
    fn mentions(ty: &Ty, name: &str) -> bool {
        match ty {
            Ty::Var(n) => n.eq_ignore_ascii_case(name),
            Ty::Array(t) => mentions(t, name),
            Ty::Struct(fields) => fields.iter().any(|(_, t)| mentions(t, name)),
            _ => false,
        }
    }
    let private = token
        .parent_ancestors()
        .find_map(ast::ComponentBody::cast)
        .and_then(|body| {
            if let Some(ast::Stmt::Query(view)) = body.stmts().last() {
                if view.range().contains_range(token.text_range()) {
                    return None;
                }
            }
            ast::CreateComponentStmt::cast(body.syntax().parent()?)?.param_list()
        });
    parameters_at(token).filter(move |p| {
        let Some(list) = &private else { return true };
        let Some(name) = p.name().and_then(|n| n.text()) else {
            return false;
        };
        list.parameters().filter(|p| !p.reads_rows()).any(|p| {
            let Some(ast::ParamType::Type(t)) = p.param_type() else {
                return false;
            };
            pattern(doc, &t).is_some_and(|ty| mentions(&ty, &name))
        })
    })
}

fn generic_names<'a>(
    token: &'a SyntaxToken,
    doc: &'a Document,
) -> impl Iterator<Item = String> + 'a {
    available_parameters(token, doc).filter_map(|param| param.name()?.text())
}

fn generic_items(token: &SyntaxToken, items: &mut Items, document: &Document) {
    let context = AliasContext::at(Some(token));
    if token.kind() == SyntaxKind::DOT || context == AliasContext::Constructor {
        return;
    }
    if !token
        .parent_ancestors()
        .any(|n| ast::AliasParamList::can_cast(n.kind()))
    {
        for name in alias_parameters(token).filter_map(|p| p.name()?.text()) {
            items.simple(quote(&name), CompletionKind::Type, None, rank::KEYWORD);
        }
    }
    let slot = token.parent_ancestors().find(|n| {
        matches!(
            n.kind(),
            SyntaxKind::PARAM_LIST
                | SyntaxKind::RETURNS_CLAUSE
                | SyntaxKind::DECLARE_STMT
                | SyntaxKind::COLUMN_DEF
        ) || ast::Expr::can_cast(n.kind())
            || ast::Options::can_cast(n.kind())
            || ast::RangeType::can_cast(n.kind())
    });
    let editing_is = matches!(token.kind(), SyntaxKind::IS_KW | SyntaxKind::NOT_KW);
    match slot.map(|n| n.kind()) {
        Some(SyntaxKind::PARAM_LIST | SyntaxKind::RETURNS_CLAUSE) => (),
        Some(SyntaxKind::IS_EXPR | SyntaxKind::IS_DISTINCT_EXPR)
            if in_body(token) && editing_is => {}
        Some(
            SyntaxKind::DECLARE_STMT
            | SyntaxKind::COLUMN_DEF
            | SyntaxKind::TYPE_TEST_EXPR
            | SyntaxKind::BRACED_EXPR
            | SyntaxKind::CAST_EXPR
            | SyntaxKind::ARRAY_EXPR
            | SyntaxKind::STRUCT_EXPR,
        ) if in_body(token) => (),
        _ => return,
    }
    for p in available_parameters(token, document) {
        let Some(name) = p.name().and_then(|n| n.text()) else {
            continue;
        };
        if context == AliasContext::GuardCast
            && p.types().next().is_some()
            && !p.types().any(|t| {
                let data = avenger_sql::types::field(&t).ok().or_else(|| {
                    let ast::Type::NamedType(n) = t else {
                        return None;
                    };
                    let at = n.name_refs().last()?.range();
                    document
                        .model()
                        .names
                        .iter()
                        .find_map(|u| match &u.definition {
                            Definition::TypeAlias { ty, .. } if u.range == at => ty.clone(),
                            _ => None,
                        })
                });
                context.accepts(data.as_ref())
            })
        {
            continue;
        }
        items.simple(quote(&name), CompletionKind::Type, None, rank::KEYWORD);
    }
}

fn in_body(token: &SyntaxToken) -> bool {
    token.parent_ancestors().any(|n| {
        matches!(
            n.kind(),
            SyntaxKind::FUNCTION_BODY | SyntaxKind::COMPONENT_BODY
        )
    })
}

fn type_test_items(doc: &Document, token: &SyntaxToken, items: &mut Items) {
    if in_body(token) {
        for name in generic_names(token, doc) {
            items.simple(
                format!("{} IS", quote(&name)),
                CompletionKind::Keyword,
                None,
                rank::KEYWORD,
            );
        }
    }
}

pub(crate) fn accepts_type(doc: &Document, token: &SyntaxToken) -> bool {
    let test = if matches!(token.kind(), SyntaxKind::IS_KW | SyntaxKind::NOT_KW) {
        token.parent()
    } else {
        token
            .parent_ancestors()
            .find(|node| ast::TypeTestExpr::can_cast(node.kind()))
    };
    let Some(test) = test else { return true };
    if test
        .children()
        .find_map(ast::Expr::cast)
        .is_some_and(|e| e.range().contains_range(token.text_range()))
    {
        return true;
    }
    if !in_body(token) {
        return false;
    }
    let Some(ast::Expr::PathExpr(path)) = test.children().find_map(ast::Expr::cast) else {
        return false;
    };
    let Some(names) = path.path().and_then(|p| p.names()) else {
        return false;
    };
    matches!(names.as_slice(), [name] if generic_names(token, doc).any(|n| n.eq_ignore_ascii_case(name)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AliasContext {
    Any,
    Constructor,
    GuardCast,
}

impl AliasContext {
    pub(crate) fn at(token: Option<&SyntaxToken>) -> Self {
        let Some(token) = token else { return Self::Any };
        if token
            .parent_ancestors()
            .any(|node| ast::TypeArgs::can_cast(node.kind()))
        {
            return Self::Any;
        }
        if token.kind() == SyntaxKind::NEW_KW
            || token
                .parent_ancestors()
                .find_map(ast::NamedType::cast)
                .and_then(|ty| ty.syntax().parent())
                .is_some_and(|n| ast::BracedExpr::can_cast(n.kind()))
        {
            Self::Constructor
        } else if static_guard(token)
            && token
                .parent_ancestors()
                .find_map(ast::Expr::cast)
                .is_some_and(|expr| {
                    let ast::Expr::CastExpr(cast) = expr else {
                        return false;
                    };
                    cast.expr()
                        .is_none_or(|e| !e.range().contains_range(token.text_range()))
                })
        {
            Self::GuardCast
        } else {
            Self::Any
        }
    }

    pub(crate) fn alias(
        self,
        ty: Option<&Field>,
        template: Option<&avenger_sql::analysis::AliasTemplate>,
    ) -> bool {
        if let Some(t) = template {
            match (self, &t.body) {
                (_, Ty::Var(_)) => return true,
                (Self::Constructor, body) => {
                    return constructible_ty(body);
                }
                (Self::GuardCast, Ty::String | Ty::Int64 | Ty::Float64 | Ty::Bool) => return true,
                _ => {}
            }
        }
        self.accepts(ty)
    }

    pub(crate) fn accepts(self, ty: Option<&Field>) -> bool {
        match self {
            Self::Any => true,
            Self::Constructor => constructible(ty),
            Self::GuardCast => matches!(
                ty.map(|f| f.data_type()),
                Some(
                    DataType::Boolean
                        | DataType::Int64
                        | DataType::Float64
                        | DataType::Utf8
                        | DataType::LargeUtf8
                        | DataType::Utf8View
                )
            ),
        }
    }
}

fn struct_field_list(field: &Field) -> Option<&datafusion::arrow::datatypes::Fields> {
    if avenger_sql::types::is_union(field) {
        return None;
    }
    match field.data_type() {
        DataType::Struct(fields) => Some(fields),
        _ => None,
    }
}

fn constructible_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Struct(fields) => valid_fields(fields.iter().map(|(k, _)| k)),
        Ty::Union(variants) => variants.iter().any(|v| {
            matches!(v, Ty::Var(_))
                || matches!(v, Ty::Struct(fields) if valid_fields(fields.iter().map(|(k, _)| k)))
        }),
        _ => false,
    }
}

fn constructible(ty: Option<&Field>) -> bool {
    let Some(field) = ty else {
        return false;
    };
    if avenger_sql::types::is_union(field) {
        return Ty::of_field(field).is_some_and(|t| constructible_ty(&t));
    }
    struct_field_list(field).is_some_and(|fields| valid_fields(fields.iter().map(|f| f.name())))
}

fn valid_fields<'a>(names: impl Iterator<Item = &'a String>) -> bool {
    let mut seen = HashSet::new();
    for name in names {
        if name.is_empty() || name.starts_with("_field_") || !seen.insert(name.to_ascii_lowercase())
        {
            return false;
        }
    }
    !seen.is_empty()
}

fn filter_union_struct_variant_indices(
    variants: &[Ty],
    fields: &ast::BracedFields,
    exclude_offset: Option<Offset>,
) -> Vec<usize> {
    let structs: Vec<(usize, &[(String, Ty)])> = variants
        .iter()
        .enumerate()
        .filter_map(|(i, v)| match v {
            Ty::Struct(fs) if valid_fields(fs.iter().map(|(k, _)| k)) => Some((i, fs.as_slice())),
            _ => None,
        })
        .collect();
    if structs.is_empty() {
        return Vec::new();
    }
    let written: Vec<(String, Option<String>)> = fields
        .braced_fields()
        .filter_map(|f| {
            let key = f.name()?;
            if exclude_offset.is_some_and(|at| key.range().contains_inclusive(at)) {
                return None;
            }
            let name = key.text()?.to_ascii_lowercase();
            let lit = f.expr().and_then(|mut e| {
                while let ast::Expr::ParenExpr(p) = e {
                    e = p.expr()?;
                }
                match e {
                    ast::Expr::Literal(l) => Some(l.decoded_string()?.text),
                    _ => None,
                }
            });
            Some((name, lit))
        })
        .collect();
    if written.is_empty() {
        return structs.into_iter().map(|(i, _)| i).collect();
    }
    let matching: Vec<usize> = structs
        .iter()
        .filter(|(_, fs)| {
            written.iter().all(|(wname, wlit)| {
                let Some((_, fty)) = fs.iter().find(|(k, _)| k.eq_ignore_ascii_case(wname)) else {
                    return false;
                };
                match (fty, wlit) {
                    (Ty::StringLiteral(expected), Some(actual)) => actual == expected,
                    _ => true,
                }
            })
        })
        .map(|(i, _)| *i)
        .collect();
    if matching.is_empty() {
        structs.into_iter().map(|(i, _)| i).collect()
    } else {
        matching
    }
}

fn union_field_doc(
    defaults: &BracedDefaults,
    variant_idx: usize,
    field_idx: usize,
) -> Option<&BracedFieldDoc> {
    let vdef = match defaults {
        BracedDefaults::Union(vs) => vs.get(variant_idx)?,
        _ => return None,
    };
    match vdef {
        BracedDefaults::Struct(fs) => fs.get(field_idx)?.1.as_ref(),
        _ => None,
    }
}

fn struct_child_defaults(defaults: &BracedDefaults, field_idx: usize) -> BracedDefaults {
    match defaults {
        BracedDefaults::Struct(fds) => fds
            .get(field_idx)
            .map(|(_, _, cd)| cd.clone())
            .unwrap_or_default(),
        _ => BracedDefaults::None,
    }
}

fn union_child_shape(
    variants: &[Ty],
    defaults: &BracedDefaults,
    outer_fields: &ast::BracedFields,
    name: &str,
) -> Option<(Ty, BracedDefaults)> {
    let matching = filter_union_struct_variant_indices(variants, outer_fields, None);
    let pairs: Vec<(Ty, BracedDefaults)> = matching
        .into_iter()
        .filter_map(|vi| {
            let Ty::Struct(fs) = &variants[vi] else {
                return None;
            };
            let (fi, (_, t)) = fs
                .iter()
                .enumerate()
                .find(|(_, (key, _))| key.eq_ignore_ascii_case(name))?;
            let vdef = match defaults {
                BracedDefaults::Union(vds) => vds.get(vi),
                _ => None,
            };
            let cdef = vdef
                .map(|vd| struct_child_defaults(vd, fi))
                .unwrap_or_default();
            Some((t.clone(), cdef))
        })
        .collect();
    match pairs.len() {
        0 => None,
        1 => pairs.into_iter().next(),
        _ => {
            let (ty, metas) = Ty::union_with_meta(pairs, |d, len| match d {
                BracedDefaults::Union(v) if v.len() == len => v,
                _ => vec![BracedDefaults::None; len],
            })
            .ok()?;
            let defs = if metas.iter().all(BracedDefaults::is_none) {
                BracedDefaults::None
            } else if matches!(ty, Ty::Union(_)) {
                BracedDefaults::Union(metas)
            } else {
                metas.into_iter().next().unwrap_or_default()
            };
            Some((ty, defs))
        }
    }
}

fn union_constructor_fields(
    variants: &[Ty],
    defaults: &BracedDefaults,
    fields: &ast::BracedFields,
    exclude_offset: Option<Offset>,
) -> Option<Vec<ConstructorField>> {
    let matching = filter_union_struct_variant_indices(variants, fields, exclude_offset);
    if matching.is_empty() {
        return None;
    }
    struct MergedField {
        name: String,
        tys: Vec<String>,
        default: Option<Option<String>>,
        description: Option<Option<String>>,
    }
    let mut merged: Vec<MergedField> = Vec::new();
    for vi in matching {
        let Ty::Struct(fs) = &variants[vi] else {
            continue;
        };
        for (fi, (name, ty)) in fs.iter().enumerate() {
            let ty_str = ty.to_string();
            let doc = union_field_doc(defaults, vi, fi);
            let def = doc.and_then(|d| d.default.clone());
            let desc = doc.and_then(|d| d.description.clone());
            if let Some(entry) = merged
                .iter_mut()
                .find(|m| m.name.eq_ignore_ascii_case(name))
            {
                if !entry.tys.contains(&ty_str) {
                    entry.tys.push(ty_str);
                }
                if entry.default.as_ref() != Some(&def) {
                    entry.default = Some(None);
                }
                if entry.description.as_ref() != Some(&desc) {
                    entry.description = Some(None);
                }
            } else {
                merged.push(MergedField {
                    name: name.clone(),
                    tys: vec![ty_str],
                    default: Some(def),
                    description: Some(desc),
                });
            }
        }
    }
    Some(
        merged
            .into_iter()
            .map(|m| ConstructorField {
                name: m.name,
                ty: m.tys.join(" | "),
                default: m.default.flatten(),
                description: m.description.flatten(),
                auto_filled: false,
            })
            .collect(),
    )
}

fn braced_fields_from_ty(
    ty: &Ty,
    defaults: &BracedDefaults,
    fields: &ast::BracedFields,
    exclude_offset: Option<Offset>,
) -> Option<Vec<ConstructorField>> {
    match ty {
        Ty::Struct(fs) => {
            if !valid_fields(fs.iter().map(|(k, _)| k)) {
                return None;
            }
            let fdefs = match defaults {
                BracedDefaults::Struct(ds) => Some(ds.as_slice()),
                _ => None,
            };
            Some(
                fs.iter()
                    .enumerate()
                    .map(|(i, (k, t))| {
                        let doc = fdefs
                            .and_then(|ds| ds.get(i))
                            .and_then(|(_, d, _)| d.as_ref());
                        ConstructorField {
                            name: k.clone(),
                            ty: t.to_string(),
                            default: doc.and_then(|d| d.default.clone()),
                            description: doc.and_then(|d| d.description.clone()),
                            auto_filled: matches!(t, Ty::StringLiteral(_)),
                        }
                    })
                    .collect(),
            )
        }
        Ty::Union(vs) => union_constructor_fields(vs, defaults, fields, exclude_offset),
        _ => None,
    }
}

fn collect_pattern_binding_names(pat: &ast::Pattern, out: &mut Vec<ast::Name>) {
    match pat {
        ast::Pattern::OrPattern(or) => {
            if let Some(first) = or.patterns().next() {
                collect_pattern_binding_names(&first, out);
            }
        }
        ast::Pattern::AsPattern(ap) => {
            if let Some(inner) = ap.pattern() {
                collect_pattern_binding_names(&inner, out);
            }
            if let Some(name) = ap.name() {
                out.push(name);
            }
        }
        ast::Pattern::StructPattern(sp) => {
            for entry in sp.struct_pattern_entries() {
                if let ast::StructPatternEntry::StructPatternField(fe) = entry {
                    if let Some(sub) = fe.pattern() {
                        collect_pattern_binding_names(&sub, out);
                    } else if let Some(name) =
                        fe.alias().and_then(|a| a.name()).or_else(|| fe.name())
                    {
                        out.push(name);
                    }
                }
            }
        }
        ast::Pattern::TuplePattern(tp) => {
            for sub in tp.patterns() {
                collect_pattern_binding_names(&sub, out);
            }
        }
        ast::Pattern::TypePattern(_)
        | ast::Pattern::LiteralPattern(_)
        | ast::Pattern::NullPattern(_)
        | ast::Pattern::WildcardPattern(_) => {}
    }
}

pub(crate) fn constructor_shape(
    fields: &ast::BracedFields,
    model: &avenger_sql::analysis::Model,
    exclude_offset: Option<Offset>,
) -> Option<Vec<ConstructorField>> {
    if let Some(recorded) = model.braced_shape_at(fields.range()) {
        if let Some(out) =
            braced_fields_from_ty(&recorded.ty, &recorded.defaults, fields, exclude_offset)
        {
            return Some(out);
        }
    }
    enum Shape {
        Fields(Vec<ast::StructEntry>),
        Data(Field, BracedDefaults),
        Pattern(Ty, BracedDefaults),
    }
    let from_type = |ty: ast::Type| match ty {
        ast::Type::StructType(s) => Some(Shape::Fields(s.struct_entries().collect())),
        ast::Type::NamedType(n) => {
            let at = n.name_refs().last()?.range();
            model.names.iter().find_map(|u| match &u.definition {
                Definition::TypeAlias {
                    ty,
                    expansion,
                    defaults,
                    ..
                } if u.range == at => {
                    let defs = defaults.as_deref().cloned().unwrap_or_default();
                    expansion
                        .as_deref()
                        .cloned()
                        .map(|t| Shape::Pattern(t, defs.clone()))
                        .or_else(|| ty.clone().map(|f| Shape::Data(f, defs)))
                }
                _ => None,
            })
        }
        _ => None,
    };
    let mut node = fields.syntax().parent()?;
    let mut path: Vec<(String, ast::BracedFields)> = Vec::new();
    let mut shape = loop {
        if let Some(s) = ast::StructExpr::cast(node.clone()) {
            s.lt()?;
            break Shape::Fields(s.struct_entries().collect());
        }
        let b = ast::BracedExpr::cast(node.clone())?;
        if let Some(named) = b.named_type() {
            break from_type(ast::Type::NamedType(named))?;
        }
        let parent = node.parent()?;
        if let Some(field) = ast::BracedField::cast(parent.clone()) {
            let outer_fields = ast::BracedFields::cast(parent.parent()?)?;
            path.push((field.name()?.text()?, outer_fields));
            node = parent.parent()?.parent()?;
        } else if matches!(
            parent.kind(),
            SyntaxKind::ARRAY_EXPR | SyntaxKind::CAST_EXPR
        ) {
            break from_type(parent.children().find_map(ast::Type::cast)?)?;
        } else {
            return None;
        }
    };
    for (name, outer_fields) in path.into_iter().rev() {
        shape = match shape {
            Shape::Data(field, defs) if avenger_sql::types::is_union(&field) => {
                let Ty::Union(vs) = Ty::of_field(&field)? else {
                    return None;
                };
                let (inner, inner_defs) = union_child_shape(&vs, &defs, &outer_fields, &name)?;
                Shape::Pattern(inner, inner_defs)
            }
            Shape::Pattern(Ty::Union(vs), defs) => {
                let (inner, inner_defs) = union_child_shape(&vs, &defs, &outer_fields, &name)?;
                Shape::Pattern(inner, inner_defs)
            }
            Shape::Pattern(Ty::Struct(fs), defs) => {
                let (fi, (_, t)) = fs
                    .into_iter()
                    .enumerate()
                    .find(|(_, (key, _))| key.eq_ignore_ascii_case(&name))?;
                Shape::Pattern(t, struct_child_defaults(&defs, fi))
            }
            Shape::Data(field, defs) => {
                let list = struct_field_list(&field)?;
                let (fi, f) = list
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.name().eq_ignore_ascii_case(&name))?;
                Shape::Data(f.as_ref().clone(), struct_child_defaults(&defs, fi))
            }
            Shape::Fields(fs) => {
                let mut matched = None;
                for entry in fs {
                    match entry {
                        ast::StructEntry::StructField(f) => {
                            if f.name()
                                .and_then(|n| n.text())
                                .is_some_and(|key| key.eq_ignore_ascii_case(&name))
                            {
                                matched = from_type(f.ty()?);
                                break;
                            }
                        }
                        ast::StructEntry::StructSpread(spread) => {
                            let except: Vec<String> = spread
                                .name_list()
                                .into_iter()
                                .flat_map(|l| l.name_refs())
                                .filter_map(|r| r.text())
                                .collect();
                            if except.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
                                continue;
                            }
                            if let Some(s) = spread.ty().and_then(&from_type) {
                                matched = match s {
                                    Shape::Pattern(Ty::Struct(inner), inner_defs) => inner
                                        .into_iter()
                                        .enumerate()
                                        .find(|(_, (k, _))| k.eq_ignore_ascii_case(&name))
                                        .map(|(fi, (_, t))| {
                                            Shape::Pattern(
                                                t,
                                                struct_child_defaults(&inner_defs, fi),
                                            )
                                        }),
                                    Shape::Data(ref inner_field, inner_defs) => {
                                        struct_field_list(inner_field).and_then(|inner| {
                                            inner
                                                .iter()
                                                .enumerate()
                                                .find(|(_, f)| f.name().eq_ignore_ascii_case(&name))
                                                .map(|(fi, f)| {
                                                    Shape::Data(
                                                        f.as_ref().clone(),
                                                        struct_child_defaults(&inner_defs, fi),
                                                    )
                                                })
                                        })
                                    }
                                    _ => None,
                                };
                                if matched.is_some() {
                                    break;
                                }
                            }
                        }
                    }
                }
                matched?
            }
            _ => return None,
        };
    }
    let data_constructor_fields =
        |field: &Field, defs: &BracedDefaults| -> Option<Vec<ConstructorField>> {
            if avenger_sql::types::is_union(field) {
                let Ty::Union(vs) = Ty::of_field(field)? else {
                    return None;
                };
                return union_constructor_fields(&vs, defs, fields, exclude_offset);
            }
            let fs = struct_field_list(field)?;
            let fdefs = match defs {
                BracedDefaults::Struct(ds) => Some(ds.as_slice()),
                _ => None,
            };
            valid_fields(fs.iter().map(|f| f.name())).then(|| {
                fs.iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let doc = fdefs
                            .and_then(|ds| ds.get(i))
                            .and_then(|(_, d, _)| d.as_ref());
                        ConstructorField {
                            name: f.name().clone(),
                            ty: field_name(f),
                            default: doc.and_then(|d| d.default.clone()),
                            description: doc.and_then(|d| d.description.clone()),
                            auto_filled: avenger_sql::types::is_literal(f),
                        }
                    })
                    .collect()
            })
        };
    match shape {
        Shape::Fields(fs) => {
            let mut out = Vec::new();
            for entry in fs {
                match entry {
                    ast::StructEntry::StructField(f) => {
                        if let (Some(name), Some(ty)) = (f.name().and_then(|n| n.text()), f.ty()) {
                            let auto_filled = matches!(ty, ast::Type::LiteralType(_));
                            let default = f
                                .expr()
                                .map(|e| avenger_sql::analysis::normalize_default_text(e.syntax()));
                            let description = f.options().as_ref().and_then(options_description);
                            out.push(ConstructorField {
                                name,
                                ty: ty.syntax().to_string(),
                                default,
                                description,
                                auto_filled,
                            });
                        } else if let Some(ast::Type::NamedType(n)) = f.ty() {
                            if let Some(name) = n
                                .field_path()
                                .and_then(|fp| fp.name_refs().last()?.text())
                                .or_else(|| {
                                    (n.name_refs().count() >= 2)
                                        .then(|| n.name_refs().last()?.text())
                                        .flatten()
                                })
                            {
                                out.push(ConstructorField {
                                    name,
                                    ty: n.syntax().to_string(),
                                    default: None,
                                    description: None,
                                    auto_filled: false,
                                });
                            }
                        }
                    }
                    ast::StructEntry::StructSpread(spread) => {
                        let except: Vec<String> = spread
                            .name_list()
                            .into_iter()
                            .flat_map(|l| l.name_refs())
                            .filter_map(|r| r.text())
                            .collect();
                        if let Some(s) = spread.ty().and_then(&from_type) {
                            let expanded = match s {
                                Shape::Pattern(t, inner_defs) => {
                                    braced_fields_from_ty(&t, &inner_defs, fields, exclude_offset)
                                        .unwrap_or_default()
                                }
                                Shape::Data(ty, inner_defs) => {
                                    data_constructor_fields(&ty, &inner_defs).unwrap_or_default()
                                }
                                _ => Vec::new(),
                            };
                            for field in expanded {
                                if !except.iter().any(|e| e.eq_ignore_ascii_case(&field.name)) {
                                    out.push(field);
                                }
                            }
                        }
                    }
                }
            }
            Some(out)
        }
        Shape::Pattern(ty, defs) => braced_fields_from_ty(&ty, &defs, fields, exclude_offset),
        Shape::Data(ty, defs) => data_constructor_fields(&ty, &defs),
    }
}

fn pattern(doc: &Document, ty: &ast::Type) -> Option<Ty> {
    match ty {
        ast::Type::LiteralType(l) => return Some(Ty::StringLiteral(l.string_value()?)),
        ast::Type::UnionType(u) => {
            let members = u
                .types()
                .map(|member| pattern(doc, &member))
                .collect::<Option<Vec<_>>>()?;
            return Ty::union_with_meta(
                members.into_iter().map(|t| (t, ())).collect(),
                |(), len| vec![(); len],
            )
            .ok()
            .map(|(ty, _)| ty);
        }
        ast::Type::ArrayType(a) => return Some(Ty::Array(Box::new(pattern(doc, &a.ty()?)?))),
        ast::Type::StructType(s) => {
            let mut fields = Vec::new();
            for entry in s.struct_entries() {
                match entry {
                    ast::StructEntry::StructField(f) => {
                        fields.push((
                            f.name().and_then(|n| n.text()).unwrap_or_default(),
                            pattern(doc, &f.ty()?)?,
                        ));
                    }
                    ast::StructEntry::StructSpread(spread) => {
                        let Ty::Struct(inner) = pattern(doc, &spread.ty()?)? else {
                            return None;
                        };
                        let except: Vec<String> = spread
                            .name_list()
                            .into_iter()
                            .flat_map(|l| l.name_refs())
                            .filter_map(|r| r.text())
                            .collect();
                        for (k, t) in inner {
                            if !except.iter().any(|e| e.eq_ignore_ascii_case(&k)) {
                                fields.push((k, t));
                            }
                        }
                    }
                }
            }
            return Some(Ty::Struct(fields));
        }
        ast::Type::NamedType(n) => {
            if let Some(usage) = doc.model().name_at(n.name_refs().last()?.range().start()) {
                match &usage.definition {
                    Definition::TypeAlias { expansion, ty, .. } => {
                        return expansion
                            .as_deref()
                            .cloned()
                            .or_else(|| Ty::of_field(ty.as_ref()?))
                    }
                    Definition::TypeParameter { .. } => {
                        return Some(Ty::Var(n.name_ref()?.text()?.to_ascii_uppercase()))
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ty::of_field(&avenger_sql::types::field(ty).ok()?)
}
fn accepts_chain(
    document: &Document,
    create: &ast::CreateFunctionStmt,
    receiver: Option<&Field>,
) -> bool {
    use avenger_sql::library::{binding::accepts_receiver, Ty};
    let Some(first) = create.param_list().and_then(|l| l.parameters().next()) else {
        return false;
    };
    let Some(input) = receiver.and_then(Ty::of_field) else {
        return true;
    };
    let Some(ast::ParamType::Type(ty)) = first.param_type() else {
        return true;
    };
    let Some(receiver) = pattern(document, &ty) else {
        return true;
    };
    let mut vars = Vec::new();
    for param in create
        .generic_list()
        .iter()
        .flat_map(|g| g.generic_params())
    {
        let Some(name) = param.name().and_then(|n| n.text()) else {
            return true;
        };
        let Some(bounds) = param
            .types()
            .map(|t| pattern(document, &t))
            .collect::<Option<Vec<_>>>()
        else {
            return true;
        };
        vars.push((name, bounds));
    }
    accepts_receiver(&input, &receiver, &vars)
}
