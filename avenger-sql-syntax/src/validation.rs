//! The validation pass: the checks that GoogleSQL makes after its parser, in its resolver or
//! module catalog, when they are about syntax, and the statements that each role of a text
//! holds. [`crate::parse`] and [`crate::parse_module`] run it on every tree.
//!
//! The pass checks the typed tree for
//!
//! - visibility and statement forms in scripts and modules. Scripts keep their definitions
//!   local. Module declarations require `PUBLIC` or `PRIVATE`.
//! - `OR REPLACE` with `IF NOT EXISTS`;
//! - the order of `DECLARE`, which comes before a script's other statements, and that a
//!   `DECLARE` takes a type or a `DEFAULT`;
//! - that a `CREATE TABLE` takes columns or a query, and in a module a query;
//! - the parameters of functions: a table parameter belongs to a table function, `NOT AGGREGATE`
//!   to an aggregate function or a window function, and the columns of `TABLE<...>` each take a
//!   name, and an aggregate or a table function takes no caller's window, `OVER name`;
//! - sources: a table function's name has no dashes, `LATERAL` goes before a query or a table
//!   function call, `UNNEST` takes only the named argument `mode`, a cross join takes no
//!   condition, and a `RIGHT` or `FULL` join after a comma join needs parentheses;
//! - set operations: a mode goes with `BY NAME` or `CORRESPONDING`, and not with `STRICT`;
//! - calls: a `*` is a call's only argument;
//! - literals: a typed literal takes a string, a string and a bytes literal don't concatenate,
//!   and the escapes of strings, bytes literals and quoted names are valid, the value of a
//!   string is UTF-8, and a quoted name isn't empty.

use rowan::{TextRange, TextSize};

use crate::{
    ast::{self, tokens, AstNode, CreateStmt, FunctionKind, Scope},
    diagnostic::{Diagnostic, DiagnosticCode, TextEdit},
    escape, Role,
    SyntaxKind::{self, *},
    SyntaxNode, SyntaxToken,
};

/// The help for column descriptions outside a module.
const IN_MODULE_TABLES: &str = "a module can describe columns of its own tables and views";

/// The diagnostics of the checks of the validation pass on the tree `root` of a text of `role`,
/// a script of cells that start at `cells`, or none.
pub(crate) fn validate(root: &SyntaxNode, role: Role, _cells: &[TextSize]) -> Vec<Diagnostic> {
    let mut validator = Validator {
        in_module: role == Role::Module,
        diagnostics: Vec::new(),
    };
    for node in root.descendants() {
        validator.node(&node);
    }
    for token in root
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
    {
        validator.quoted(&token);
    }
    validator.diagnostics
}

/// The forms of a component by the file that defines it.
const COMPONENT_FORMS: &str =
    "`CREATE COMPONENT` keeps a component in a chart script or a cell, and a module shares components with `CREATE PUBLIC COMPONENT`";

/// The forms of a tool by the file that defines it.
const TOOL_FORMS: &str =
    "`CREATE TOOL` keeps a tool in a chart script or a cell, and a module shares tools with `CREATE PUBLIC TOOL`";

/// The forms of a mark by the file that defines it.
const MARK_FORMS: &str =
    "`CREATE MARK` keeps a mark in a chart script or a cell, and a module shares marks with `CREATE PUBLIC MARK`";

/// The help of a statement that a component's, tool's, or mark's body does not hold, also in the
/// parser.
pub(crate) fn body_holds(kind: ast::ComponentKind) -> &'static str {
    match kind {
        ast::ComponentKind::Tool => "a tool's body holds DECLARE, SET, INSERT INTO, CREATE STREAM, CREATE TABLE, CREATE VIEW and CREATE FUNCTION statements, ending with one query, its view",
        ast::ComponentKind::Mark => "a mark's body holds DECLARE, SET, INSERT INTO, CREATE STREAM, CREATE TABLE, CREATE VIEW and CREATE FUNCTION statements, ending with one query, its view",
        ast::ComponentKind::Component => "a component's body holds DECLARE, SET, INSERT INTO, CREATE STREAM, CREATE TABLE, CREATE VIEW and CREATE FUNCTION statements, ending with one query, its view",
    }
}

struct Validator {
    in_module: bool,
    diagnostics: Vec<Diagnostic>,
}

/// `node` as the typed node of its kind.
fn cast<N: AstNode>(node: &SyntaxNode) -> N {
    N::cast(node.clone()).expect("a node of its kind")
}

/// The range from the first token of `node` whose kind is in `first` through the first token
/// of `last` from there.
fn tokens_range(node: &SyntaxNode, first: &[SyntaxKind], last: SyntaxKind) -> Option<TextRange> {
    let mut parts = tokens(node).skip_while(|token| !first.contains(&token.kind()));
    let start = parts.next()?;
    let end = match start.kind() == last {
        true => start.clone(),
        false => parts.find(|token| token.kind() == last)?,
    };
    Some(start.text_range().cover(end.text_range()))
}

/// The start of the first token after `node` that isn't trivia, or the end of the text.
fn next_token_start(node: &SyntaxNode) -> TextSize {
    let mut token = node.last_token();
    while let Some(next) = token.and_then(|token| token.next_token()) {
        if !next.kind().is_trivia() {
            return next.text_range().start();
        }
        token = Some(next);
    }
    node.ancestors()
        .last()
        .map_or(node.text_range().end(), |root| root.text_range().end())
}

impl Validator {
    fn error(&mut self, code: DiagnosticCode, range: TextRange, message: &str) -> &mut Diagnostic {
        self.diagnostics.push(Diagnostic::new(code, range, message));
        self.diagnostics
            .last_mut()
            .expect("a diagnostic was pushed")
    }

    /// The checks of `node`. The statements of a component's body are a script's, in a module
    /// too, so they take the rules of a chart script.
    fn node(&mut self, node: &SyntaxNode) {
        let in_body = || (node.ancestors().skip(1)).any(|node| node.kind() == COMPONENT_BODY);
        if self.in_module && in_body() {
            let saved = self.in_module;
            self.in_module = false;
            self.node_kind(node);
            self.in_module = saved;
            return;
        }
        self.node_kind(node);
    }

    fn node_kind(&mut self, node: &SyntaxNode) {
        match node.kind() {
            DECLARE_STMT => self.declare(node),
            INSERT_STMT => self.insert(cast::<ast::InsertStmt>(node)),
            CREATE_STREAM_STMT => self.create_stream(cast::<ast::CreateStreamStmt>(node)),
            CREATE_TABLE_STMT => {
                let statement = cast::<ast::CreateTableStmt>(node);
                self.create(&statement, &[TABLE_KW]);
                self.create_table(&statement);
            }
            CREATE_FUNCTION_STMT => {
                let statement = cast::<ast::CreateFunctionStmt>(node);
                let object = [AGGREGATE_KW, TABLE_KW, FUNCTION_KW];
                self.create(&statement, &object);
            }
            CREATE_COMPONENT_STMT => self.create_component(cast::<ast::CreateComponentStmt>(node)),
            IMPORT_STMT if !self.in_module => {
                if let Some(public) = cast::<ast::ImportStmt>(node).public_kw() {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        public.text_range(),
                        "PUBLIC belongs to the IMPORT statements of a module",
                    )
                    .help(
                        "a script's imports are its own, and a module's public imports pass their names on to the module's importers",
                    );
                }
            }
            CREATE_EXTERNAL_TABLE_STMT => {
                let statement = cast::<ast::CreateExternalTableStmt>(node);
                if self.in_chart() {
                    self.create(&statement, &[EXTERNAL_KW, TABLE_KW]);
                    return;
                }
                self.data_statement(&statement, &[EXTERNAL_KW, TABLE_KW], "an EXTERNAL TABLE");
            }
            CREATE_VIEW_STMT => {
                let statement = cast::<ast::CreateViewStmt>(node);
                if self.in_chart() {
                    self.create(&statement, &[VIEW_KW]);
                    if statement.or_replace()
                        || statement.if_not_exists()
                        || statement.recursive_kw().is_some()
                    {
                        self.error(
                            DiagnosticCode::InvalidStatement,
                            statement.range(),
                            "A script creates a view with CREATE VIEW",
                        );
                    }
                    if let Some(options) = statement.options() {
                        self.error(
                            DiagnosticCode::InvalidStatement,
                            options.syntax().text_range(),
                            "A script view reads its query on demand and takes no options",
                        );
                    }
                } else {
                    self.data_statement(&statement, &[VIEW_KW], "a VIEW");
                }
            }
            CREATE_SCHEMA_STMT => {
                let statement = cast::<ast::CreateSchemaStmt>(node);
                self.data_statement(&statement, &[SCHEMA_KW], "a SCHEMA");
            }
            LOAD_DATA_STMT => {
                let load = cast::<ast::LoadDataStmt>(node);
                let Some(range) = tokens_range(node, &[LOAD_KW], DATA_KW) else {
                    return;
                };
                if self.in_module {
                    self.error(
                        DiagnosticCode::Unsupported,
                        range,
                        "LOAD DATA belongs to a script",
                    )
                    .help("Use CREATE EXTERNAL TABLE in a module");
                } else {
                    if let Some(token) = load.scope() {
                        if let Some(table) = load.table_kw() {
                            self.local_scope(token.text_range(), table.text_range(), false);
                        }
                    }
                    if let Some(path) = load.path() {
                        self.local_path(&path);
                    }
                }
            }
            CREATE_TYPE_STMT => {
                let statement = cast::<ast::CreateTypeStmt>(node);
                self.create(&statement, &[TYPE_KW]);
                if !self.in_module && statement.or_replace() != statement.if_not_exists() {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        statement.range(),
                        "CREATE TYPE takes neither OR REPLACE nor IF NOT EXISTS",
                    );
                }
            }
            CREATE_CONSTANT_STMT => {
                let statement = cast::<ast::CreateConstantStmt>(node);
                self.create(&statement, &[CONSTANT_KW]);
            }
            ALTER_TABLE_STMT if self.in_chart() => {
                if let Some(range) = tokens_range(node, &[ALTER_KW], TABLE_KW) {
                    self.error(
                        DiagnosticCode::Unsupported,
                        range,
                        "ALTER TABLE belongs to a module",
                    )
                    .help(IN_MODULE_TABLES);
                }
            }
            ALTER_VIEW_STMT if self.in_chart() => {
                if let Some(range) = tokens_range(node, &[ALTER_KW], VIEW_KW) {
                    self.error(
                        DiagnosticCode::Unsupported,
                        range,
                        "ALTER VIEW belongs to a module",
                    )
                    .help(IN_MODULE_TABLES);
                }
            }
            PARAMETER => self.parameter(cast::<ast::Parameter>(node)),
            STRUCT_FIELD => self.struct_field(cast::<ast::StructField>(node)),
            STRUCT_PATTERN => self.struct_pattern(cast::<ast::StructPattern>(node)),
            MATCH_ARM => {
                if let Some(pattern) = cast::<ast::MatchArm>(node).pattern() {
                    self.check_pattern_bindings(&pattern, &mut Vec::new());
                }
            }
            PIPE_MATCH_ARM => {
                if let Some(pattern) = cast::<ast::PipeMatchArm>(node).pattern() {
                    self.check_pattern_bindings(&pattern, &mut Vec::new());
                }
            }
            CALLER_WINDOW => self.caller_window(cast::<ast::CallerWindow>(node)),
            TABLE_TYPE => self.table_type(node),
            TVF_SOURCE => self.tvf_source(cast::<ast::TvfSource>(node)),
            TABLE_SOURCE => {
                if let Some(lateral) = cast::<ast::TableSource>(node).lateral_kw() {
                    self.error(
                        DiagnosticCode::Expected,
                        lateral.text_range(),
                        "LATERAL comes before a query in parentheses or a table function call",
                    );
                }
            }
            UNNEST_SOURCE => self.unnest(cast::<ast::UnnestSource>(node)),
            GROUP_ROWS_SOURCE => self.group_rows(node),
            JOIN => self.join(cast::<ast::Join>(node)),
            PIPE_JOIN => {
                let join = cast::<ast::PipeJoin>(node);
                self.join_condition(join.join_op(), join.join_condition());
            }
            PIPE_SET_OPERATION => {
                let operation = cast::<ast::PipeSetOperation>(node);
                self.set_op_mode(
                    operation.set_op_mode(),
                    operation.by_name(),
                    operation.corresponding(),
                );
            }
            PIPE_RECURSIVE_UNION => self.recursive_union(cast::<ast::PipeRecursiveUnion>(node)),
            ARG_LIST => self.arguments(cast::<ast::ArgList>(node)),
            LITERAL | TYPED_LITERAL | LITERAL_TYPE => self.literal(node),
            _ => {}
        }
    }

    /// Whether the text is a chart script.
    fn in_chart(&self) -> bool {
        !self.in_module
    }

    /// Checks the modifiers of a stored object and rejects it outside its allowed scope.
    fn data_statement(&mut self, statement: &impl CreateStmt, object: &[SyntaxKind], name: &str) {
        if self.in_module {
            self.create(statement, object);
            return;
        }
        let last = *object.last().expect("an object's keywords");
        let Some(range) = tokens_range(statement.syntax(), object, last) else {
            return;
        };
        self.error(
            DiagnosticCode::Unsupported,
            range,
            &format!("{name} belongs to a module"),
        )
        .help("Define the object in a module and import it here");
    }

    fn local_path(&mut self, path: &ast::Path) {
        if path.name_refs().nth(1).is_some() {
            self.error(
                DiagnosticCode::InvalidStatement,
                path.range(),
                "A script definition has a one-part name",
            )
            .help("Declare schemas and qualified objects in a module");
        }
    }

    fn local_scope(&mut self, scope: TextRange, end: TextRange, view: bool) {
        let diagnostic = self.error(
            DiagnosticCode::InvalidStatement,
            scope,
            "Script definitions are local without TEMP or TEMPORARY",
        );
        if view {
            diagnostic.fix("Remove TEMP", vec![TextEdit::new(scope, "")]);
            diagnostic.fix(
                "Create a lazy view",
                vec![TextEdit::new(scope.cover(end), "VIEW")],
            );
        } else {
            diagnostic.fix(
                "Remove the temporary scope",
                vec![TextEdit::new(scope.cover(end), "")],
            );
        }
    }

    fn declare(&mut self, node: &SyntaxNode) {
        let declare = cast::<ast::DeclareStmt>(node);
        if declare.ty().is_none() && declare.default_kw().is_none() {
            // At the end of the names, where GoogleSQL expects the type.
            self.error(
                DiagnosticCode::InvalidStatement,
                TextRange::empty(declare.range().end()),
                "a DECLARE takes a type, a DEFAULT, or both",
            );
        }
        if let Some(with_stream) = declare.with_stream_clause() {
            if declare.names().count() > 1 {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    with_stream.range(),
                    "WITH STREAM requires a single variable declaration",
                );
            }
            if let Some(ty) = declare.ty() {
                if ty
                    .syntax()
                    .text()
                    .to_string()
                    .eq_ignore_ascii_case("SELECTION")
                {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        with_stream.range(),
                        "SELECTION variables cannot use WITH STREAM",
                    );
                }
            }
        }
    }

    fn stream_columns(&mut self, list: &ast::ColumnList) {
        let mut count = 0usize;
        for col in list.column_defs() {
            count += 1;
            if let Some(range) = tokens_range(col.syntax(), &[NOT_KW], NULL_KW) {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    "Stream columns are always nullable; remove NOT NULL",
                );
            }
        }
        if count == 0 {
            self.error(
                DiagnosticCode::InvalidStatement,
                list.range(),
                "A stream requires at least one column",
            );
        }
    }

    fn create_stream(&mut self, stream: ast::CreateStreamStmt) {
        let node = stream.syntax();
        if self.in_module {
            self.error(
                DiagnosticCode::InvalidStatement,
                node.text_range(),
                "Declare a stream in a script, component or tool body",
            );
        }
        if let Some(range) = tokens_range(node, &[OR_KW], REPLACE_KW) {
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                "CREATE STREAM does not support OR REPLACE",
            );
        }
        if let Some(range) = tokens_range(node, &[IF_KW], EXISTS_KW) {
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                "CREATE STREAM does not support IF NOT EXISTS",
            );
        }
        if let Some(scope) = stream.scope_token() {
            self.error(
                DiagnosticCode::InvalidStatement,
                scope.text_range(),
                "CREATE STREAM takes no visibility or TEMP modifier",
            );
        }
        if let Some(path) = stream.path() {
            if path.name_refs().count() > 1 {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    path.syntax().text_range(),
                    "A stream has a single local name",
                );
            }
        }
        let has_columns = stream.column_list().is_some();
        let has_as = stream.as_kw().is_some();
        match (has_columns, has_as) {
            (true, true) => {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    stream.range(),
                    "CREATE STREAM takes either a column list or AS query, not both",
                );
            }
            (false, false) if stream.path().is_some() => {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    stream.range(),
                    "CREATE STREAM requires a column list or AS query",
                );
            }
            (false, false) => {}
            (true, false) => {
                if let Some(list) = stream.column_list() {
                    self.stream_columns(&list);
                }
            }
            (false, true) => {}
        }
    }

    fn insert(&mut self, insert: ast::InsertStmt) {
        if self.in_module {
            self.error(
                DiagnosticCode::InvalidStatement,
                insert.range(),
                "INSERT belongs to a script, component or tool body",
            );
        }
        if let Some(path) = insert.path() {
            if path.name_refs().count() > 1 {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    path.syntax().text_range(),
                    "INSERT targets a single local stream name",
                );
            }
        }
        if let Some(values) = insert.values_clause() {
            for row in values.values_rows() {
                if row.exprs().next().is_none() {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        row.range(),
                        "VALUES row requires at least one expression",
                    );
                }
            }
        }
    }

    /// The modifiers of a `CREATE` whose object's keywords are `object`, against the rules of
    /// scripts and modules.
    fn create(&mut self, statement: &impl CreateStmt, object: &[SyntaxKind]) {
        let node = statement.syntax();
        let or_replace = tokens_range(node, &[OR_KW], REPLACE_KW);
        if let (Some(range), true) = (or_replace, self.in_module) {
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                "a module creates each object once, so no OR REPLACE",
            );
        }
        let scope_token = statement.scope_token();
        let object_range = tokens_range(node, object, *object.last().unwrap());
        if self.in_chart() {
            if let Some(path) = statement.name_path() {
                self.local_path(&path);
            }
            if let (Some(Scope::Temp), Some(token)) = (statement.scope_kind(), &scope_token) {
                let view = ast::CreateTableStmt::cast(node.clone()).is_some_and(|t| {
                    t.column_list().is_none()
                        && t.as_kw().is_some()
                        && t.options().is_none()
                        && !t.or_replace()
                        && !t.if_not_exists()
                });
                let range = token.text_range();
                self.local_scope(
                    range,
                    if view {
                        object_range.unwrap_or(range)
                    } else {
                        range
                    },
                    view,
                );
            }
        }
        let public = matches!(statement.scope_kind(), Some(Scope::Public | Scope::Private));
        if self.in_module && !public {
            // The range of the scope, or without one, of the object's first keyword.
            let range = scope_token
                .as_ref()
                .or(tokens(node)
                    .find(|token| object.contains(&token.kind()))
                    .as_ref())
                .map(|token| token.text_range());
            if let Some(range) = range {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    "a CREATE in a module is PUBLIC or PRIVATE",
                )
                .fix("Make public",vec![TextEdit::new(scope_token.as_ref().map_or(TextRange::empty(range.start()), |t|t.text_range()),"PUBLIC ")])
                .fix("Make private",vec![TextEdit::new(scope_token.as_ref().map_or(TextRange::empty(range.start()), |t|t.text_range()),"PRIVATE ")])
                .help(
                    "PUBLIC objects are visible to the scripts and modules that import the module, and PRIVATE ones only in the module",
                );
            }
        }
        // GoogleSQL takes them in a script, and avenger reads them in a module.
        if let (false, true, Some(token)) = (self.in_module, public, &scope_token) {
            self.error(
                DiagnosticCode::Unsupported,
                token.text_range(),
                "PUBLIC and PRIVATE belong to the CREATE statements of a module",
            )
            .help("PUBLIC and PRIVATE set what a module shares. Script definitions are local");
        }
        if let Some(range) = object_range {
            if node.kind() == CREATE_CONSTANT_STMT && !self.in_module {
                let error = self.error(
                    DiagnosticCode::Unsupported,
                    range,
                    "a CONSTANT belongs to a module",
                );
                error.help("a script declares a variable, as in `DECLARE x DEFAULT 1`");
            }
        }
        if let Some(range) = tokens_range(node, &[IF_KW], EXISTS_KW) {
            if or_replace.is_some() || self.in_module {
                let message = match self.in_module {
                    true => "a module creates each object once, so no IF NOT EXISTS",
                    false => "OR REPLACE and IF NOT EXISTS don't go together",
                };
                self.error(DiagnosticCode::InvalidStatement, range, message);
            }
        }
        if let (true, Some(path)) = (self.in_module, statement.name_path()) {
            if !matches!(
                node.kind(),
                CREATE_TABLE_STMT
                    | CREATE_EXTERNAL_TABLE_STMT
                    | CREATE_VIEW_STMT
                    | CREATE_SCHEMA_STMT
            ) && path.name_refs().nth(1).is_some()
            {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    path.range(),
                    "an object of a module has a one-part name",
                );
            }
        }
    }

    /// A `CREATE TABLE` takes columns or a query, and in a module, a query.
    fn create_table(&mut self, statement: &ast::CreateTableStmt) {
        if self.in_module && statement.as_kw().is_none() {
            self.error(
                DiagnosticCode::InvalidStatement,
                statement.range(),
                "A module table requires AS and a query",
            );
            return;
        }
        let columns = statement.column_list().is_some() && self.in_chart();
        if columns || statement.as_kw().is_some() {
            return;
        }
        let range = match statement.options() {
            Some(options) => options.range(),
            None => TextRange::empty(next_token_start(statement.syntax())),
        };
        // GoogleSQL declares a table without either.
        self.error(
            DiagnosticCode::Unsupported,
            range,
            "avenger-sql's CREATE TABLE takes columns, AS and a query, or both",
        );
    }

    /// The scope of a component or a tool by the form of the file, and the statements of its body
    /// in their order: `DECLARE` statements, then `SET`, `CREATE TABLE` and `CREATE TEMP
    /// FUNCTION` statements, then one query, its view.
    fn create_component(&mut self, statement: ast::CreateComponentStmt) {
        let kind = statement.kind();
        let holds = body_holds(kind);
        let (kw, noun, _plural, _forms) = match kind {
            ast::ComponentKind::Tool => (TOOL_KW, "tool", "tools", TOOL_FORMS),
            ast::ComponentKind::Mark => (MARK_KW, "mark", "marks", MARK_FORMS),
            ast::ComponentKind::Component => {
                (COMPONENT_KW, "component", "components", COMPONENT_FORMS)
            }
        };
        self.create(&statement, &[kw]);
        let Some(body) = statement.component_body() else {
            return;
        };
        let statements: Vec<ast::Stmt> = body.stmts().collect();
        for (index, stmt) in statements.iter().enumerate() {
            let last = index + 1 == statements.len();
            let range = stmt.range();
            match stmt {
                ast::Stmt::DeclareStmt(_) => {}
                ast::Stmt::Query(_) if !last => {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        range,
                        &format!(
                            "a {noun}'s body has one query, its last statement, which is its view"
                        ),
                    )
                    .help(holds);
                }
                ast::Stmt::Query(_) | ast::Stmt::SetStmt(_) | ast::Stmt::InsertStmt(_) => {}
                ast::Stmt::CreateTableStmt(_)
                | ast::Stmt::CreateViewStmt(_)
                | ast::Stmt::CreateStreamStmt(_) => {}
                ast::Stmt::CreateFunctionStmt(_) => {}
                _ => {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        range,
                        &format!("a {noun}'s body holds no such statement"),
                    )
                    .help(holds);
                }
            }
        }
        if !matches!(statements.last(), Some(ast::Stmt::Query(_))) {
            let range = match (body.begin_kw(), body.end_kw()) {
                (Some(begin), Some(end)) => begin.text_range().cover(end.text_range()),
                _ => body.syntax().text_range(),
            };
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                &format!("a {noun}'s body ends with a query, its view"),
            )
            .help(holds);
        }
    }

    /// The mode of a parameter of a component: a target takes no `DEFAULT` and no `NOT
    /// AGGREGATE`, and a selection target is `INOUT`.
    fn component_parameter(&mut self, parameter: &ast::Parameter, kind: ast::ComponentKind) {
        if let Some(ty) = parameter.param_type() {
            if ty.is_legacy_tool_type() {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    ty.range(),
                    "bare `TOOL` and `ARRAY<TOOL>` are not supported as parameter types",
                )
                .help("write `TOOLS` for a tool-forwarding parameter");
                return;
            }
            if ty.is_tools() {
                if kind == ast::ComponentKind::Tool {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        ty.range(),
                        "a TOOL cannot declare a TOOLS parameter",
                    );
                }
                if let Some(mode) = parameter.mode() {
                    if mode.kind() != IN_KW {
                        self.error(
                            DiagnosticCode::InvalidStatement,
                            mode.text_range(),
                            "a TOOLS parameter must be IN",
                        );
                    }
                }
                if let Some(range) = tokens_range(parameter.syntax(), &[NOT_KW], AGGREGATE_KW) {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        range,
                        "NOT AGGREGATE does not apply to a TOOLS parameter",
                    );
                }
                return;
            }
        }
        if let Some(ast::ParamType::StreamType(stream)) = parameter.param_type() {
            if let Some(list) = stream.column_list() {
                self.stream_columns(&list);
            }
            if let Some(mode) = parameter.mode() {
                if mode.kind() == INOUT_KW {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        mode.text_range(),
                        "a stream parameter is IN or OUT, not INOUT",
                    );
                }
            }
            if let Some(range) = tokens_range(parameter.syntax(), &[NOT_KW], AGGREGATE_KW) {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    "NOT AGGREGATE does not apply to a stream parameter",
                );
            }
            return;
        }
        if let Some(ast::ParamType::MeasureType(_)) = parameter.param_type() {
            if let Some(mode) = parameter.mode() {
                if mode.kind() != IN_KW {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        mode.text_range(),
                        "a MEASURE<T> parameter must be IN",
                    );
                }
            }
            if let Some(range) = tokens_range(parameter.syntax(), &[NOT_KW], AGGREGATE_KW) {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    "NOT AGGREGATE does not apply to a MEASURE<T> parameter",
                );
            }
            return;
        }
        if let Some(ast::ParamType::SelectorType(selector)) = parameter.param_type() {
            self.group_columns_selector(
                parameter,
                &selector,
                "bare `COLUMN` is not supported in a component, tool, or mark",
                "write `name T COLUMN` or `name ANY TYPE COLUMN` for a single column, or `COLUMNS` / `COLUMNS<T>` for a column list",
            );
            if let Some(mode) = parameter.mode() {
                if mode.kind() != IN_KW {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        mode.text_range(),
                        "a COLUMNS parameter must be IN",
                    );
                }
            }
            return;
        }
        let Some(mode) = parameter.mode() else {
            return;
        };
        if mode.kind() == IN_KW {
            return;
        }
        let selection = (parameter.param_type()).is_some_and(|ty| ty.is_selection());
        if let Some(default) = parameter
            .default_kw()
            .filter(|_| !(selection && mode.kind() == INOUT_KW))
        {
            let range = match parameter.expr() {
                Some(value) => default.text_range().cover(value.syntax().text_range()),
                None => default.text_range(),
            };
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                "a target takes no DEFAULT, since the caller's variable holds its starting state",
            )
            .help("give the caller's variable the DEFAULT, as in `DECLARE n INT64 DEFAULT 0`");
        }
        if let Some(range) = tokens_range(parameter.syntax(), &[NOT_KW], AGGREGATE_KW) {
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                "NOT AGGREGATE belongs to a parameter that a call gives a value, not to a target",
            );
        }
        if selection && mode.kind() == OUT_KW {
            self.error(
                DiagnosticCode::InvalidStatement,
                parameter.range(),
                "a selection target is INOUT, since the caller's selection holds its clauses",
            )
            .help("write `INOUT name SELECTION`");
        } else if !selection && mode.kind() == OUT_KW {
            self.error(
                DiagnosticCode::InvalidStatement,
                parameter.range(),
                "OUT parameters must be STREAM (...); non-stream scalar OUT parameters are not supported",
            )
            .help("use `OUT on_change STREAM (value T)` and emit updates with `INSERT INTO`");
        } else if !selection && mode.kind() == INOUT_KW {
            self.error(
                DiagnosticCode::InvalidStatement,
                parameter.range(),
                "INOUT parameters are only supported for SELECTION; variable INOUT parameters are not supported",
            )
            .help("accept `(value T NOT AGGREGATE, OUT on_change STREAM (value T))` and pass `(v, &v)`");
        }
    }

    /// Validate a `COLUMNS` / `COLUMNS<T>` selector over `GROUP ROWS`.
    fn group_columns_selector(
        &mut self,
        parameter: &ast::Parameter,
        selector: &ast::SelectorType,
        bare_column_msg: &str,
        bare_column_help: &str,
    ) {
        if selector.of_kw().is_some() || selector.name_ref().is_some() {
            self.error(
                DiagnosticCode::InvalidStatement,
                selector.range(),
                "`OF <table_param>` on a column selector belongs to a TABLE FUNCTION",
            )
            .help("write `COLUMNS` or `COLUMNS<T>` without `OF`");
        } else if selector.column_kw().is_some() {
            self.error(
                DiagnosticCode::InvalidStatement,
                selector.range(),
                bare_column_msg,
            )
            .help(bare_column_help);
        }
        if let Some(range) = tokens_range(parameter.syntax(), &[NOT_KW], AGGREGATE_KW) {
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                "NOT AGGREGATE does not apply to a COLUMNS parameter",
            );
        }
    }

    /// The error of a table parameter outside a `TABLE FUNCTION`.
    fn table_parameter(&mut self, ty: &ast::ParamType) {
        self.error(
            DiagnosticCode::InvalidStatement,
            ty.range(),
            "a table parameter belongs to a TABLE FUNCTION",
        );
    }

    fn parameter(&mut self, parameter: ast::Parameter) {
        // The nearest definition that holds the parameter: a component, or a function, also
        // one in the body of a component.
        let owner = (parameter.syntax().ancestors())
            .find(|node| matches!(node.kind(), CREATE_COMPONENT_STMT | CREATE_FUNCTION_STMT));
        let Some(owner) = owner else {
            return;
        };
        let table = (parameter.param_type()).filter(|ty| matches!(ty, ast::ParamType::AnyTable(_)));
        if let Some(column) = parameter.column_kw() {
            if owner.kind() != CREATE_COMPONENT_STMT || !parameter.reads_rows() {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    column.text_range(),
                    "COLUMN requires a row parameter of a component or tool",
                );
            }
        }
        let Some(function) = ast::CreateFunctionStmt::cast(owner.clone()) else {
            let kind = ast::CreateComponentStmt::cast(owner)
                .map(|component| component.kind())
                .unwrap_or(ast::ComponentKind::Component);
            let noun = kind.title();
            self.component_parameter(&parameter, kind);
            self.parameter_defaults(&parameter, noun);
            if let Some(ty) = table {
                self.table_parameter(&ty);
            }
            return;
        };
        if let Some(mode) = parameter.mode() {
            self.error(
                DiagnosticCode::InvalidStatement,
                mode.text_range(),
                "a mode belongs to a parameter of a component, and a function's parameters are values",
            );
        }
        if let Some(ast::ParamType::StreamType(stream)) = parameter.param_type() {
            self.error(
                DiagnosticCode::InvalidStatement,
                stream.range(),
                "a stream parameter belongs to a component or tool",
            );
        }
        if let Some(ty) = parameter
            .param_type()
            .filter(|ty| ty.is_tools() || ty.is_legacy_tool_type())
        {
            self.error(
                DiagnosticCode::InvalidStatement,
                ty.range(),
                "a TOOLS parameter belongs to a component or mark",
            );
        }
        let kind = function.function_kind();
        if let Some(ast::ParamType::MeasureType(measure)) = parameter.param_type() {
            if kind != FunctionKind::Aggregate {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    measure.range(),
                    "a MEASURE<T> parameter belongs to a component, tool, or aggregate function",
                );
            }
            if let Some(range) = tokens_range(parameter.syntax(), &[NOT_KW], AGGREGATE_KW) {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    "NOT AGGREGATE does not apply to a MEASURE<T> parameter",
                );
            }
        }
        if let Some(ast::ParamType::SelectorType(selector)) = parameter.param_type() {
            match kind {
                FunctionKind::Table => {
                    if selector.of_kw().is_none() {
                        self.error(
                            DiagnosticCode::InvalidStatement,
                            selector.range(),
                            "a column selector of a TABLE FUNCTION requires OF <table_param>",
                        );
                    }
                }
                FunctionKind::Aggregate => {
                    self.group_columns_selector(
                        &parameter,
                        &selector,
                        "bare `COLUMN` is not supported in an AGGREGATE FUNCTION",
                        "write `name T` or `name ANY TYPE` for a single column, or `COLUMNS` / `COLUMNS<T>` for a column list",
                    );
                }
                FunctionKind::Scalar | FunctionKind::Window => {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        selector.range(),
                        "a column selector belongs to a TABLE FUNCTION, AGGREGATE FUNCTION, component, tool, or mark",
                    );
                }
            }
        }
        if let Some(ty) = table {
            if kind != FunctionKind::Table {
                self.table_parameter(&ty);
            }
            if let Some(default) = parameter.default_kw() {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    default.text_range(),
                    "a table parameter takes no DEFAULT",
                );
            }
        }
        self.parameter_defaults(&parameter, "Function");
        if let Some(range) = tokens_range(parameter.syntax(), &[NOT_KW], AGGREGATE_KW) {
            if !matches!(kind, FunctionKind::Aggregate | FunctionKind::Window) {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    "NOT AGGREGATE belongs to a parameter of an AGGREGATE FUNCTION or of a window function",
                );
            }
        }
    }

    /// As in GoogleSQL, the parameters with defaults are the last.
    fn parameter_defaults(&mut self, parameter: &ast::Parameter, noun: &str) {
        let defaulted = std::iter::successors(parameter.syntax().prev_sibling(), |node| {
            node.prev_sibling()
        })
        .filter_map(ast::Parameter::cast)
        .any(|before| before.default_kw().is_some());
        if defaulted && parameter.default_kw().is_none() {
            self.error(
                DiagnosticCode::InvalidStatement,
                parameter.range(),
                &format!(
                    "{noun} parameter with a default value cannot be followed by non-default parameters"
                ),
            );
        }
    }

    /// The caller's window, `OVER name`, makes a `CREATE FUNCTION` a window function, and an
    /// aggregate or a table function takes none.
    fn caller_window(&mut self, window: ast::CallerWindow) {
        let Some(function) = window
            .syntax()
            .parent()
            .and_then(ast::CreateFunctionStmt::cast)
        else {
            return;
        };
        let kind = match function.function_kind() {
            FunctionKind::Aggregate => "an AGGREGATE FUNCTION",
            FunctionKind::Table => "a TABLE FUNCTION",
            FunctionKind::Scalar | FunctionKind::Window => return,
        };
        self.error(
            DiagnosticCode::InvalidStatement,
            window.syntax().text_range(),
            &format!("{kind} takes no OVER"),
        )
        .help("OVER after the parameters of a CREATE FUNCTION makes a window function, whose body reads the window of its call");
    }

    /// The columns of a table each take a name and a type.
    fn table_type(&mut self, node: &SyntaxNode) {
        let table = cast::<ast::TableType>(node);
        let fields: Vec<_> = table.struct_fields().collect();
        if (table.return_star().is_some() || !fields.is_empty())
            && fields
                .iter()
                .all(|field| field.name().is_some() || field.column_alias().is_some())
        {
            return;
        }
        let Some(lt) = table.lt() else { return };
        let range = TextRange::new(lt.text_range().start(), table.range().end());
        self.error(
            DiagnosticCode::InvalidStatement,
            range,
            "the columns of a table each take a name and a type",
        );
    }

    fn tvf_source(&mut self, source: ast::TvfSource) {
        let Some(path) = source.path() else { return };
        let dashed = path
            .name_refs()
            .next()
            .is_some_and(|name| tokens(name.syntax()).any(|token| token.kind() == MINUS));
        if dashed {
            self.error(
                DiagnosticCode::Expected,
                path.range(),
                "a table function's name has no dashes",
            )
            .help("quote the name in backticks");
        }
    }

    fn unnest(&mut self, unnest: ast::UnnestSource) {
        let Some(name) = unnest.named_arg().and_then(|arg| arg.name_ref()) else {
            return;
        };
        if !name
            .syntax()
            .text()
            .to_string()
            .eq_ignore_ascii_case("mode")
        {
            self.error(
                DiagnosticCode::Expected,
                name.range(),
                "UNNEST takes one named argument, `mode`",
            );
        }
    }

    /// As in GoogleSQL, `GROUP ROWS` is the left-most source of its `FROM`: it is not the right
    /// side of a join, in parentheses or not, or of a pipe `JOIN`.
    fn group_rows(&mut self, node: &SyntaxNode) {
        let mut source = node.clone();
        while let Some(parent) = source.parent() {
            let right = match parent.kind() {
                PIVOT_SOURCE
                | UNPIVOT_SOURCE
                | SAMPLE_SOURCE
                | MATCH_RECOGNIZE_SOURCE
                | PAREN_JOIN => false,
                JOIN => cast::<ast::Join>(&parent)
                    .lhs()
                    .is_none_or(|lhs| lhs.syntax() != &source),
                PIPE_JOIN => true,
                _ => return,
            };
            if right {
                self.error(
                    DiagnosticCode::Expected,
                    node.text_range(),
                    "GROUP ROWS must be the left-most thing in the FROM clause",
                );
                return;
            }
            source = parent;
        }
    }

    fn join(&mut self, join: ast::Join) {
        self.join_condition(join.join_op(), join.join_condition());
        let Some(op) = join.join_op() else { return };
        if op.right_kw().is_none() && op.full_kw().is_none() {
            return;
        }
        // As in GoogleSQL, a RIGHT or FULL join after a comma join in the same FROM needs
        // parentheses. The comma joins of the left operand are its leftmost joins.
        let mut left = join.lhs();
        while let Some(ast::Source::Join(inner)) = left {
            if inner.join_op().is_some_and(|op| op.comma().is_some()) {
                self.error(
                    DiagnosticCode::Expected,
                    op.range(),
                    "a RIGHT or FULL JOIN after a comma join needs parentheses",
                )
                .help("put the comma join in parentheses, as in `FROM (a, b) RIGHT JOIN c ON ...`");
                return;
            }
            left = inner.lhs();
        }
    }

    /// A cross join takes no condition.
    fn join_condition(&mut self, op: Option<ast::JoinOp>, condition: Option<ast::JoinCondition>) {
        let (Some(op), Some(condition)) = (op, condition) else {
            return;
        };
        if op.cross_kw().is_some() {
            self.error(
                DiagnosticCode::Expected,
                condition.range(),
                "a CROSS JOIN takes no condition",
            )
            .help("an INNER JOIN takes ON or USING");
        }
    }

    /// As in GoogleSQL, a recursive set operation is a `UNION`, which the grammar reads with
    /// `INTERSECT` and `EXCEPT`.
    fn recursive_union(&mut self, operation: ast::PipeRecursiveUnion) {
        if let Some(operator) = operation.intersect_kw().or_else(|| operation.except_kw()) {
            self.error(
                DiagnosticCode::Expected,
                operator.text_range(),
                "a recursive set operation is a UNION",
            )
            .help("write `|> RECURSIVE UNION ALL` or `|> RECURSIVE UNION DISTINCT`");
        }
        self.set_op_mode(
            operation.set_op_mode(),
            operation.by_name(),
            operation.corresponding(),
        );
    }

    /// The mode of a set operation, which goes with `BY NAME` or `CORRESPONDING` and not with
    /// `STRICT`.
    fn set_op_mode(
        &mut self,
        mode: Option<ast::SetOpMode>,
        by_name: Option<ast::ByName>,
        corresponding: Option<ast::Corresponding>,
    ) {
        let Some(mode) = mode else {
            return;
        };
        match (by_name, corresponding) {
            (None, None) => {
                self.error(
                    DiagnosticCode::Expected,
                    mode.range(),
                    "the mode of a set operation goes with BY NAME or CORRESPONDING",
                );
            }
            (_, Some(corresponding)) => {
                if let Some(strict) = corresponding.strict_kw() {
                    self.error(
                        DiagnosticCode::Expected,
                        strict.text_range(),
                        "STRICT can't go with the mode of a set operation",
                    );
                }
            }
            _ => {}
        }
    }

    fn arguments(&mut self, arguments: ast::ArgList) {
        for arg in arguments.arguments() {
            let ast::Argument::Arg(arg) = arg else {
                continue;
            };
            let Some(target) = arg.replacement_path() else {
                continue;
            };
            let name = arguments
                .syntax()
                .parent()
                .and_then(ast::CallExpr::cast)
                .and_then(|call| call.path())
                .and_then(|path| path.names());
            let name = name.unwrap_or_default().join(".").to_ascii_uppercase();
            let message = match name.as_str() {
                "REPLACE_FIELDS" | "SAFE.REPLACE_FIELDS" => continue,
                "ARRAY_ZIP" | "SAFE.ARRAY_ZIP" | "ARRAY_SORT" | "SAFE.ARRAY_SORT" => {
                    if target.path().and_then(|p| p.names()).is_some_and(|n| n.len() == 1) {
                        continue;
                    }
                    if name.ends_with("ARRAY_SORT") {
                        "ARRAY_SORT takes a single element name after AS"
                    } else {
                        "ARRAY_ZIP takes a single field name after AS"
                    }
                }
                _ => {
                    "AS field.path is only allowed in REPLACE_FIELDS. Use a single name in ARRAY_ZIP or ARRAY_SORT"
                }
            };
            self.error(DiagnosticCode::Expected, target.range(), message);
        }
        let Some(star) = arguments.star_arg() else {
            return;
        };
        if arguments.arguments().next().is_some() {
            self.error(
                DiagnosticCode::Expected,
                star.range(),
                "`*` is a call's only argument, as in `COUNT(*)`",
            );
        }
    }

    /// The strings and bytes literals of a literal, which don't mix, and of a typed literal,
    /// which takes strings, when every part is closed.
    fn literal(&mut self, node: &SyntaxNode) {
        let parts: Vec<SyntaxToken> = tokens(node)
            .filter(|token| matches!(token.kind(), STRING | BYTES))
            .collect();
        let Some(first) = parts.first() else { return };
        // A part whose closing quote is missing has the lexer's error, and the parts after it
        // are often text that the open quote took for a literal, so they get no others.
        if parts
            .iter()
            .any(|part| escape::split(part.text()).is_none())
        {
            return;
        }
        if node.kind() == TYPED_LITERAL && first.kind() == BYTES {
            self.error(
                DiagnosticCode::Expected,
                first.text_range(),
                "a typed literal takes a string, not bytes",
            );
        }
        for pair in parts.windows(2) {
            let adjacent = pair[0].text_range().end() == pair[1].text_range().start();
            if !adjacent && pair[1].kind() != first.kind() {
                self.error(
                    DiagnosticCode::InvalidToken,
                    pair[1].text_range(),
                    "a string literal and a bytes literal don't concatenate",
                );
            }
        }
    }

    fn struct_pattern(&mut self, pattern: ast::StructPattern) {
        let entries: Vec<_> = pattern.struct_pattern_entries().collect();
        let mut saw_rest = false;
        for (i, entry) in entries.iter().enumerate() {
            if let ast::StructPatternEntry::PatternRest(rest) = entry {
                if saw_rest || i + 1 < entries.len() {
                    self.error(
                        DiagnosticCode::Expected,
                        rest.syntax().text_range(),
                        "`...` must appear once as the final entry in a struct pattern",
                    );
                }
                saw_rest = true;
            }
        }
    }

    fn record_pattern_binding(&mut self, name: &ast::Name, seen: &mut Vec<String>) {
        let Some(text) = name.text() else { return };
        let key = text.to_ascii_lowercase();
        if seen.contains(&key) {
            self.error(
                DiagnosticCode::InvalidStatement,
                name.syntax().text_range(),
                &format!("Duplicate binding name `{text}` in pattern"),
            );
        } else {
            seen.push(key);
        }
    }

    fn struct_field(&mut self, field: ast::StructField) {
        let Some(parent) = field.syntax().parent() else {
            return;
        };
        if !matches!(parent.kind(), STRUCT_TYPE | STRUCT_EXPR) {
            return;
        }
        let has_name = field.name().is_some() || field.column_alias().is_some();
        if !has_name {
            if let Some(default_kw) = field.default_kw() {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    default_kw.text_range(),
                    "Unnamed struct field cannot have a DEFAULT value",
                );
            }
            if let Some(options) = field.options() {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    options.syntax().text_range(),
                    "Unnamed struct field cannot have OPTIONS",
                );
            }
        }
        let is_open_struct =
            ast::StructType::cast(parent).is_some_and(|st| st.struct_rest().is_some());
        if let Some(options) = field.options() {
            if is_open_struct {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    options.syntax().text_range(),
                    "Open STRUCT<..., ...> bound field cannot have OPTIONS",
                );
            }
        }
        if let Some(default_kw) = field.default_kw() {
            if is_open_struct {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    default_kw.text_range(),
                    "Open STRUCT<..., ...> bound field cannot have a DEFAULT value",
                );
            }
            if matches!(field.ty(), Some(ast::Type::LiteralType(_))) {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    default_kw.text_range(),
                    "Singleton literal struct field cannot have a DEFAULT value",
                );
            }
        }
    }

    fn check_pattern_bindings(&mut self, pattern: &ast::Pattern, seen: &mut Vec<String>) {
        match pattern {
            ast::Pattern::OrPattern(or) => {
                let mut combined = seen.clone();
                for alt in or.patterns() {
                    let mut branch_seen = seen.clone();
                    self.check_pattern_bindings(&alt, &mut branch_seen);
                    for name in branch_seen {
                        if !combined.contains(&name) {
                            combined.push(name);
                        }
                    }
                }
                *seen = combined;
            }
            ast::Pattern::AsPattern(as_pat) => {
                if let Some(inner) = as_pat.pattern() {
                    self.check_pattern_bindings(&inner, seen);
                }
                if let Some(name) = as_pat.name() {
                    self.record_pattern_binding(&name, seen);
                }
            }
            ast::Pattern::StructPattern(sp) => {
                for entry in sp.struct_pattern_entries() {
                    if let ast::StructPatternEntry::StructPatternField(field) = entry {
                        if let Some(sub) = field.pattern() {
                            self.check_pattern_bindings(&sub, seen);
                        } else if let Some(name) = field
                            .alias()
                            .and_then(|a| a.name())
                            .or_else(|| field.name())
                        {
                            self.record_pattern_binding(&name, seen);
                        }
                    }
                }
            }
            ast::Pattern::TuplePattern(tp) => {
                for sub in tp.patterns() {
                    self.check_pattern_bindings(&sub, seen);
                }
            }
            ast::Pattern::TypePattern(_)
            | ast::Pattern::LiteralPattern(_)
            | ast::Pattern::NullPattern(_)
            | ast::Pattern::WildcardPattern(_) => {}
        }
    }

    /// The escapes of a string, a bytes literal or a quoted name, its value as UTF-8 text, and
    /// for a name, that it isn't empty. A token whose closing quote is missing has the lexer's
    /// error instead.
    fn quoted(&mut self, token: &SyntaxToken) {
        let kind = token.kind();
        if !matches!(kind, STRING | BYTES | QUOTED_IDENT) {
            return;
        }
        let Some(quoted) = escape::split(token.text()) else {
            return;
        };
        let range = token.text_range();
        match escape::unescape(quoted.body, quoted.raw, kind == BYTES) {
            Ok(value) => {
                if kind == QUOTED_IDENT && value.is_empty() {
                    self.error(
                        DiagnosticCode::InvalidToken,
                        range,
                        "a quoted identifier can't be empty",
                    );
                } else if kind != BYTES && String::from_utf8(value).is_err() {
                    self.error(
                        DiagnosticCode::InvalidToken,
                        range,
                        "this string's escapes don't form UTF-8 text",
                    );
                }
            }
            Err(error) => {
                let at = range.start() + TextSize::from((quoted.body_offset + error.offset) as u32);
                self.error(
                    DiagnosticCode::InvalidToken,
                    TextRange::at(at, TextSize::from(error.len as u32)),
                    &error.message,
                );
            }
        }
    }
}
