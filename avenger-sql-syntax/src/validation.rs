//! The validation pass: the checks that GoogleSQL makes after its parser, in its resolver or
//! module catalog, when they are about syntax, and the statements that each role of a text
//! holds. [`crate::parse`], [`crate::parse_module`] and [`crate::parse_data`] run it on every
//! tree.
//!
//! The pass reads the typed tree of [`crate::ast`] and checks:
//!
//! - the rules of modules: a `CREATE` in a module is `PUBLIC` or `PRIVATE`, takes no `OR
//!   REPLACE` or `IF NOT EXISTS`, names its object by one name, and creates no table, and a
//!   script's `CREATE` is not `PUBLIC` or `PRIVATE` and creates no constant, and only a
//!   module's `IMPORT` is `PUBLIC`;
//! - the rules of data scripts: a data script holds `CREATE EXTERNAL TABLE`, `LOAD DATA`,
//!   `CREATE VIEW`, `CREATE TABLE ... AS`, `CREATE SCHEMA`, `CREATE TEMP FUNCTION` and `IMPORT
//!   MODULE`, and no query, `DECLARE` or `SET`, while a module holds none of the statements of
//!   data scripts, and a script holds of them only `CREATE TEMP EXTERNAL TABLE` and `LOAD DATA
//!   ... TEMP TABLE`, since a script's tables are `TEMP`;
//! - `OR REPLACE` with `IF NOT EXISTS`;
//! - the order of `DECLARE`, which comes before a script's other statements, and that a
//!   `DECLARE` takes a type or a `DEFAULT`;
//! - that a `CREATE TABLE` takes columns or a query, and in a data script a query;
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
    diagnostic::{Diagnostic, DiagnosticCode},
    escape, Role,
    SyntaxKind::{self, *},
    SyntaxNode, SyntaxToken,
};

/// The help of a statement of a data script in a script or a module.
const IN_DATA_SCRIPT: &str =
    "a project's data scripts register the tables, views and schemas that its scripts read";

/// The help of a script's `CREATE EXTERNAL TABLE` without `TEMP`.
const EXTERNAL_TEMP: &str = "`CREATE TEMP EXTERNAL TABLE t OPTIONS (...)` keeps the table in this file, and a project's data scripts share the tables that its scripts read";

/// The help of a script's `LOAD DATA` without `TEMP TABLE`.
const LOAD_TEMP: &str = "`LOAD DATA OVERWRITE TEMP TABLE t FROM FILES (...)` keeps the table in this file, and a project's data scripts share the tables that its scripts read";

/// The help of a statement of a script in a data script.
const IN_SCRIPT: &str =
    "a data script only registers tables, and queries, DECLARE and SET go in a chart script";

/// The diagnostics of the checks of the validation pass on the tree `root` of a text of `role`,
/// a script of cells that start at `cells`, or none.
pub(crate) fn validate(root: &SyntaxNode, role: Role, cells: &[TextSize]) -> Vec<Diagnostic> {
    let mut validator = Validator {
        in_module: role == Role::Module,
        in_data: role == Role::Data,
        diagnostics: Vec::new(),
    };
    if let (Some(script), Role::Script) = (ast::Script::cast(root.clone()), role) {
        validator.declare_order(script.stmts(), cells);
    }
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
    "`CREATE TEMP COMPONENT` keeps a component in a chart script or a cell, and a module shares components with `CREATE PUBLIC COMPONENT`";

/// The forms of a tool by the file that defines it.
const TOOL_FORMS: &str =
    "`CREATE TEMP TOOL` keeps a tool in a chart script or a cell, and a module shares tools with `CREATE PUBLIC TOOL`";

/// The help of a statement that a component's or a tool's body does not hold, also in the parser.
pub(crate) fn body_holds(tool: bool) -> &'static str {
    match tool {
        true => "a tool's body holds DECLARE statements, then SET, CREATE TEMP TABLE and CREATE TEMP FUNCTION statements, then one query, its view",
        false => "a component's body holds DECLARE statements, then SET, CREATE TEMP TABLE and CREATE TEMP FUNCTION statements, then one query, its view",
    }
}

struct Validator {
    in_module: bool,
    in_data: bool,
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
        if (self.in_module || self.in_data) && in_body() {
            let saved = (self.in_module, self.in_data);
            (self.in_module, self.in_data) = (false, false);
            self.node_kind(node);
            (self.in_module, self.in_data) = saved;
            return;
        }
        self.node_kind(node);
    }

    fn node_kind(&mut self, node: &SyntaxNode) {
        match node.kind() {
            DECLARE_STMT if self.in_data => {
                self.in_script(node, DECLARE_KW, "a data script declares no variables")
            }
            DECLARE_STMT => self.declare(node),
            SET_STMT if self.in_data => {
                self.in_script(node, SET_KW, "a data script sets no variables")
            }
            QUERY if self.in_data && node.parent().is_some_and(|p| p.kind() == SCRIPT) => {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    cast::<ast::Query>(node).range(),
                    "a data script runs no queries",
                )
                .help(IN_SCRIPT);
            }
            CREATE_TABLE_STMT => {
                let statement = cast::<ast::CreateTableStmt>(node);
                if self.permanent_table(&statement) {
                    return;
                }
                self.create(&statement, &[TABLE_KW]);
                self.create_table(&statement);
            }
            CREATE_FUNCTION_STMT => {
                let statement = cast::<ast::CreateFunctionStmt>(node);
                let object = [AGGREGATE_KW, TABLE_KW, FUNCTION_KW];
                self.create(&statement, &object);
                if let (true, None) = (self.in_data, statement.scope_token()) {
                    if let Some(range) = tokens_range(node, &object, FUNCTION_KW) {
                        self.error(
                            DiagnosticCode::InvalidStatement,
                            range,
                            "a data script shares no function, so its functions are TEMP",
                        )
                        .help(
                            "`CREATE TEMP FUNCTION` keeps a function in this file, and a module shares functions with `CREATE PUBLIC FUNCTION`",
                        );
                    }
                }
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
                if self.in_chart() && statement.scope_kind() == Some(Scope::Temp) {
                    self.create(&statement, &[EXTERNAL_KW, TABLE_KW]);
                    return;
                }
                self.data_statement(&statement, &[EXTERNAL_KW, TABLE_KW], "an EXTERNAL TABLE");
            }
            CREATE_VIEW_STMT => {
                let statement = cast::<ast::CreateViewStmt>(node);
                if self.in_chart() {
                    self.create(&statement, &[VIEW_KW]);
                    if statement.scope_kind() == Some(Scope::Temp) {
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
            LOAD_DATA_STMT if !self.in_data => {
                let load = cast::<ast::LoadDataStmt>(node);
                let Some(range) = tokens_range(node, &[LOAD_KW], DATA_KW) else {
                    return;
                };
                match (self.in_module, load.scope().is_some()) {
                    (false, true) => {}
                    // At the table's name, where `TEMP TABLE` goes.
                    (false, false) => {
                        if let Some(path) = load.path() {
                            self.error(
                                DiagnosticCode::Unsupported,
                                path.syntax().text_range(),
                                "a chart script shares no table, so its LOAD DATA loads a TEMP TABLE",
                            )
                            .help(LOAD_TEMP);
                        }
                    }
                    (true, _) => {
                        self.error(
                            DiagnosticCode::Unsupported,
                            range,
                            "LOAD DATA belongs to a data script",
                        )
                        .help(IN_DATA_SCRIPT);
                    }
                }
            }
            CREATE_CONSTANT_STMT => {
                let statement = cast::<ast::CreateConstantStmt>(node);
                self.create(&statement, &[CONSTANT_KW]);
            }
            ALTER_TABLE_STMT if !self.in_data => {
                if let Some(range) = tokens_range(node, &[ALTER_KW], TABLE_KW) {
                    self.error(
                        DiagnosticCode::Unsupported,
                        range,
                        "ALTER TABLE belongs to a data script",
                    )
                    .help(IN_DATA_SCRIPT);
                }
            }
            ALTER_VIEW_STMT if !self.in_data => {
                if let Some(range) = tokens_range(node, &[ALTER_KW], VIEW_KW) {
                    self.error(
                        DiagnosticCode::Unsupported,
                        range,
                        "ALTER VIEW belongs to a data script",
                    )
                    .help(IN_DATA_SCRIPT);
                }
            }
            PARAMETER => self.parameter(cast::<ast::Parameter>(node)),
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
            LITERAL | TYPED_LITERAL => self.literal(node),
            _ => {}
        }
    }

    /// As in GoogleSQL, every `DECLARE` of a script comes before its other statements, and in a
    /// script of cells, which start at `cells`, before the other statements of its cell.
    fn declare_order(&mut self, statements: impl Iterator<Item = ast::Stmt>, cells: &[TextSize]) {
        let mut after_others = false;
        let mut cell = 0;
        for statement in statements {
            let start = statement.range().start();
            while cell < cells.len() && cells[cell] <= start {
                cell += 1;
                after_others = false;
            }
            let declare = matches!(statement, ast::Stmt::DeclareStmt(_));
            if declare && after_others {
                let message = match cells.is_empty() {
                    true => "a DECLARE comes before the other statements of a script",
                    false => "a DECLARE comes before the other statements of its cell",
                };
                self.error(DiagnosticCode::DeclareOrder, statement.range(), message);
            }
            after_others |= !declare;
        }
    }

    /// Reports a statement of a script, whose first keyword is `keyword`, in a data script.
    fn in_script(&mut self, node: &SyntaxNode, keyword: SyntaxKind, message: &str) {
        if let Some(token) = tokens(node).find(|token| token.kind() == keyword) {
            self.error(
                DiagnosticCode::InvalidStatement,
                token.text_range(),
                message,
            )
            .help(IN_SCRIPT);
        }
    }

    /// Whether the text is a chart script.
    fn in_chart(&self) -> bool {
        !self.in_module && !self.in_data
    }

    /// Checks a statement of a data script, `name` of the object of the keywords `object`: in
    /// a data script, the modifiers of its `CREATE`, and in a script or a module, the statement
    /// itself, with one error. GoogleSQL takes these statements in a script, and avenger reads
    /// them in a data script. A script's external table without `TEMP` has the help of the
    /// script's own form.
    fn data_statement(&mut self, statement: &impl CreateStmt, object: &[SyntaxKind], name: &str) {
        if self.in_data {
            self.create(statement, object);
            return;
        }
        let last = *object.last().expect("an object's keywords");
        let Some(range) = tokens_range(statement.syntax(), object, last) else {
            return;
        };
        match (self.in_chart(), statement.syntax().kind()) {
            (true, CREATE_EXTERNAL_TABLE_STMT) => {
                self.error(
                    DiagnosticCode::Unsupported,
                    range,
                    &format!("a chart script shares no table, so {name} in it is TEMP"),
                )
                .help(EXTERNAL_TEMP);
            }
            _ => {
                self.error(
                    DiagnosticCode::Unsupported,
                    range,
                    &format!("{name} belongs to a data script"),
                )
                .help(IN_DATA_SCRIPT);
            }
        }
    }

    /// Whether `statement` is a script's `CREATE TABLE` without a scope, which it reports: a
    /// table that the charts read belongs to a data script, and a script's own tables are
    /// `TEMP`.
    fn permanent_table(&mut self, statement: &ast::CreateTableStmt) -> bool {
        if self.in_module || self.in_data || statement.scope_token().is_some() {
            return false;
        }
        let Some(table) = statement.table_kw() else {
            return false;
        };
        self.error(
            DiagnosticCode::Unsupported,
            table.text_range(),
            "a chart script shares no table, so its tables are TEMP",
        )
        .help("`CREATE TEMP TABLE t AS (FROM u)` keeps the table in this file, and a project's data scripts share the tables that its scripts read");
        true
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
                .help(
                    "PUBLIC objects are visible to the scripts and modules that import the module, and PRIVATE ones only in the module, as TEMP keeps a script's definition in its file",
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
            .help("PUBLIC and PRIVATE set what a module shares, and TEMP keeps a script's definition in its file");
        }
        if let Some(range) = object_range {
            match (node.kind(), self.in_module) {
                (CREATE_TABLE_STMT, true) => {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        range,
                        "a module creates functions, table functions and constants, not tables",
                    )
                    .help(IN_DATA_SCRIPT);
                }
                (CREATE_CONSTANT_STMT, false) => {
                    let in_data = self.in_data;
                    let error = self.error(
                        DiagnosticCode::Unsupported,
                        range,
                        "a CONSTANT belongs to a module",
                    );
                    if !in_data {
                        error.help("a script declares a variable, as in `DECLARE x DEFAULT 1`");
                    }
                }
                _ => {}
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
            if path.name_refs().nth(1).is_some() {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    path.range(),
                    "an object of a module has a one-part name",
                );
            }
        }
    }

    /// A `CREATE TABLE` takes columns or a query, and in a data script, which gives a table its
    /// rows, a query.
    fn create_table(&mut self, statement: &ast::CreateTableStmt) {
        let columns = statement.column_list().is_some() && !self.in_data;
        if columns || statement.as_kw().is_some() {
            return;
        }
        let range = match statement.options() {
            Some(options) => options.range(),
            None => TextRange::empty(next_token_start(statement.syntax())),
        };
        if self.in_data {
            self.error(
                DiagnosticCode::InvalidStatement,
                range,
                "a table of a data script takes AS and a query",
            )
            .help("a data script gives a table its rows with AS or LOAD DATA, and a table of columns alone goes in a chart script as a CREATE TEMP TABLE");
            return;
        }
        // GoogleSQL declares a table without either.
        self.error(
            DiagnosticCode::Unsupported,
            range,
            "avenger-sql's CREATE TABLE takes columns, AS and a query, or both",
        );
    }

    /// The scope of a component or a tool by the form of the file, and the statements of its body
    /// in their order: `DECLARE` statements, then `SET`, `CREATE TEMP TABLE` and `CREATE TEMP
    /// FUNCTION` statements, then one query, its view.
    fn create_component(&mut self, statement: ast::CreateComponentStmt) {
        let tool = statement.is_tool();
        let holds = body_holds(tool);
        let (kw, noun, plural, forms) = match tool {
            true => (TOOL_KW, "tool", "tools", TOOL_FORMS),
            false => (COMPONENT_KW, "component", "components", COMPONENT_FORMS),
        };
        self.create(&statement, &[kw]);
        let keyword = statement.kind_kw().map(|token| token.text_range());
        match (
            self.in_data,
            self.in_module,
            statement.scope_token(),
            keyword,
        ) {
            (true, _, _, Some(range)) => {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    &format!("a data script draws no chart, so it defines no {noun}"),
                )
                .help(forms);
            }
            (false, false, None, Some(range)) => {
                self.error(
                    DiagnosticCode::InvalidStatement,
                    range,
                    &format!("a chart script shares no {noun}, so its {plural} are TEMP"),
                )
                .help(forms);
            }
            _ => {}
        }
        let Some(body) = statement.component_body() else {
            return;
        };
        let statements: Vec<ast::Stmt> = body.stmts().collect();
        let mut after_others = false;
        for (index, stmt) in statements.iter().enumerate() {
            let last = index + 1 == statements.len();
            let range = stmt.range();
            match stmt {
                ast::Stmt::DeclareStmt(_) if after_others => {
                    self.error(
                        DiagnosticCode::DeclareOrder,
                        range,
                        &format!("a DECLARE comes before the other statements of a {noun}'s body"),
                    );
                }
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
                ast::Stmt::Query(_) | ast::Stmt::SetStmt(_) => {}
                // Non-TEMP CREATE TABLE and PUBLIC/PRIVATE CREATE FUNCTION already receive their
                // specific scope diagnostic from `permanent_table` / `create`.
                ast::Stmt::CreateTableStmt(_) | ast::Stmt::CreateViewStmt(_) => {}
                ast::Stmt::CreateFunctionStmt(function) if function.scope_kind().is_some() => {}
                _ => {
                    self.error(
                        DiagnosticCode::InvalidStatement,
                        range,
                        &format!("a {noun}'s body holds no such statement"),
                    )
                    .help(holds);
                }
            }
            after_others |= !matches!(stmt, ast::Stmt::DeclareStmt(_));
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
    fn component_parameter(&mut self, parameter: &ast::Parameter) {
        let Some(mode) = parameter.mode() else {
            return;
        };
        if mode.kind() == IN_KW {
            return;
        }
        if let Some(default) = parameter.default_kw() {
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
        let selection = (parameter.param_type()).is_some_and(|ty| ty.is_selection());
        if selection && mode.kind() == OUT_KW {
            self.error(
                DiagnosticCode::InvalidStatement,
                parameter.range(),
                "a selection target is INOUT, since the caller's selection holds its clauses",
            )
            .help("write `INOUT name SELECTION`");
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
        let table = (parameter.param_type()).filter(|ty| {
            matches!(
                ty,
                ast::ParamType::AnyTable(_) | ast::ParamType::TableType(_)
            )
        });
        let Some(function) = ast::CreateFunctionStmt::cast(owner.clone()) else {
            let noun = match ast::CreateComponentStmt::cast(owner) {
                Some(component) if component.is_tool() => "Tool",
                _ => "Component",
            };
            self.component_parameter(&parameter);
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
        let kind = function.function_kind();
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
        if !fields.is_empty() && fields.iter().all(|field| field.name().is_some()) {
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
