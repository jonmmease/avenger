//! Scripts: variables, temporary tables, temporary functions, and modules.
//!
//! A `DECLARE` or a `SET` is a plan of its own, of one row and one column, and a variable is a
//! placeholder of its type in the plans after it, which a column of the same name hides, so a
//! runner evaluates each variable once and binds its value, as [`super::Analysis::run`] does. A
//! widget whose target is a variable sets it after its `DEFAULT`, so no `SET` assigns it, and a
//! host that follows the widget runs the graph of the script's charts with the widget's value
//! in place of the `DEFAULT`. A
//! table holds the result of its query for all readers. Each read of a view expands
//! the query under its own qualifier. A temporary function is inlined: a call plans its body with each parameter bound to its
//! argument, `ANY TYPE` taking the argument's type; an aggregate function's body computes its
//! aggregates in the caller's `AGGREGATE`, and a `NOT AGGREGATE` parameter takes a constant; a
//! table function's body is a query whose table parameters are the tables of its arguments.
//! A function is visible to the statements after its `CREATE`.
//!
//! `IMPORT MODULE` reads a module's text from the catalog, and the names that the module gives its
//! importers are visible under the import's alias, as `m.f(x)` and `m.c`: its public functions
//! and constants, and the names that its `PUBLIC` imports bind. An import of one item, as
//! `IMPORT MODULE m.f`, binds the item's name or the import's alias, and an import of all items,
//! as `IMPORT MODULE m.*`, binds each of the names that the module gives. A scope's own items hide
//! the names of its imports of one item, which hide those of its imports of all items, which hide
//! the library's functions. Within the module, its private functions and the modules it imports
//! are visible too. An error in a module is reported at the import, or at the call of the
//! module's function.

use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt, Scope as CreateScope},
    FunctionRole, TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::{Column, DFSchema, ScalarValue},
    logical_expr::{expr::Placeholder, Expr, LogicalPlan, LogicalPlanBuilder},
};
use std::sync::Arc;

use super::{
    build::cast,
    expr::Scope,
    lifting,
    model::{CallForm, Definition, EnumValue, ModuleItem, PlaceKind},
    query::alias_name,
    rows::{Col, Rows},
    Pass, StatementPlan, WithName,
};
use crate::{
    catalog::same_path,
    data::{column_list_with, ColumnDef},
    library::{form::coercion, standard, Need, Over, Ty},
    types,
};

pub(super) mod table;
use super::generic::{self, Evidence, Generics};
use table::{Binding, Columns, ReturnTable, Selector};

/// A script variable.
#[derive(Clone, Debug)]
pub(crate) struct Variable {
    pub name: String,
    /// The placeholder of its value.
    pub id: String,
    /// The field of its type, without a name: a geometry has its extension.
    pub ty: Field,
    pub definition: TextRange,
    /// The `description` of its `OPTIONS`.
    pub description: Option<String>,
}

/// When a statement with a schedule runs again: the `every` of its `OPTIONS`.
#[derive(Clone, Debug, PartialEq)]
pub enum Every {
    /// Keep state between changes to current inputs. Previous reads are passive.
    Input,
    /// Evaluate a table on demand when an input changes. No timer is armed.
    OnChange,
    /// After each period of this many milliseconds, a literal.
    Millis(u64),
    /// Once for each frame that the host draws.
    Frame,
    /// After each period of the milliseconds that this plan gives: the plan of an expression
    /// of an `INT64`, of one row and one column, as the plan of the value of a `SET` is. A
    /// host computes it when a period starts: in the tick where the statement is enabled,
    /// and after each run of the statement. It reads the variables and the tables as the
    /// value of a `SET` with a schedule does, and the variable of its own statement as the
    /// value that the variable holds.
    Plan(LogicalPlan),
}

impl Every {
    /// Whether a statement of this period runs at the first tick of its script, which is also
    /// the one tick of a run that happens once: a statement of each frame does, and so does
    /// a statement whose `OPTIONS` hold `immediate = TRUE`. Another statement first runs
    /// one period after the first tick.
    pub fn runs_first(&self, immediate: bool) -> bool {
        immediate || matches!(self, Every::Input | Every::Frame | Every::OnChange)
    }
}

/// The schedule of a statement, as its `OPTIONS` write it: its period, whether a `SET` asks for
/// a row of the events for each new value, whether the statement runs in the tick where it
/// is enabled, and the plan of its condition `enabled`, when it has one.
#[derive(Clone, Debug)]
struct Schedule {
    every: Every,
    events: bool,
    immediate: bool,
    enabled: Option<LogicalPlan>,
}

/// A `SET` with a schedule: the names that it assigns, as their `DECLARE`s write them, and the
/// range of the statement.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(super) struct ScheduledSet {
    pub input: bool,
    pub names: Vec<String>,
    pub statement: TextRange,
    /// The instance whose body holds the `SET`.
    pub instance: Option<usize>,
}

/// What the checks of the schedules and of the `DEFAULT`s read after the pass, for the script
/// and for the body of each instance.
#[allow(dead_code)]
pub(super) struct Checked<'c> {
    pub scheduled: Vec<ScheduledSet>,
    pub defaults: Vec<(String, TextRange, Option<usize>)>,
    pub previous: Vec<(String, TextRange, Option<usize>)>,
    pub sets: &'c [(String, TextRange, Option<usize>)],
}

/// The prefix of the name of the placeholder of a variable's value.
const VARIABLE: &str = "__var_";

/// The prefix of the name of the placeholder of the value that a variable takes from one of its
/// statements.
const STATEMENT: &str = "__set_";

/// The name of the placeholder of the value of the variable `name`, as its `DECLARE` writes the
/// name, without its `$`, as a run binds it. A script has one variable of a name, and a `SET`
/// gives the placeholder its next value, so the plans of two scripts that declare a variable
/// read it by one placeholder.
pub fn variable_placeholder(name: &str) -> String {
    format!("{VARIABLE}{name}")
}

/// The name of a placeholder of the value that the variable `name` takes from its statement
/// `index`, where 0 is its `DECLARE` and the others are its `SET`s in the order of the script,
/// without its `$`. A host that holds the plans of several places of one script at once, as a
/// graph of a document's charts does, reads each value of a variable by a placeholder of its own.
pub fn statement_placeholder(name: &str, index: usize) -> String {
    format!("{STATEMENT}{index}_{name}")
}

/// The prefix of the name of the placeholder of the value that a variable held when the latest
/// tick began.
const PREVIOUS: &str = "__prev_";

/// The name of the placeholder of the value that the variable `name` with a schedule held when
/// the latest tick began, as its `DECLARE` writes the name, without its `$`: what
/// `avenger.previous.name` reads in an expression. Before the first tick, it is the value that
/// the variable has before its `SET` with a schedule.
pub fn previous_placeholder(name: &str) -> String {
    format!("{PREVIOUS}{name}")
}

/// Whether `id`, the id of a placeholder with or without its `$`, is that of the value of a
/// variable, as [`variable_placeholder`], [`statement_placeholder`], and
/// [`previous_placeholder`] name them.
pub fn is_variable_placeholder(id: &str) -> bool {
    let id = id.trim_start_matches('$');
    id.starts_with(VARIABLE) || id.starts_with(STATEMENT) || id.starts_with(PREVIOUS)
}

/// Whether the `OPTIONS` clause `options` names `every`, the period of a schedule.
pub(super) fn names_every(options: &avenger_sql_syntax::SyntaxNode) -> bool {
    (options.children())
        .filter_map(ast::OptionEntry::cast)
        .filter_map(|entry| entry.name()?.text())
        .any(|name| name.eq_ignore_ascii_case("every"))
}

/// Whether `stmt` is a statement with a schedule: a `SET`, `INSERT`, or `CREATE TABLE` whose
/// `OPTIONS` name `every`.
pub(super) fn has_schedule(stmt: &ast::Stmt) -> bool {
    let options = match stmt {
        ast::Stmt::SetStmt(set) => set.options().map(|options| options.syntax().clone()),
        ast::Stmt::InsertStmt(insert) => insert.options().map(|options| options.syntax().clone()),
        ast::Stmt::CreateTableStmt(create) => {
            create.options().map(|options| options.syntax().clone())
        }
        _ => None,
    };
    options.is_some_and(|options| names_every(&options))
}

/// Deferred synthetic reducer for `DECLARE x T ... WITH STREAM [REDUCE (cur, next) -> expr]`,
/// planned in Stage 4 after all declarations, tables, and views in scope are visible.
#[derive(Clone, Debug)]
pub(super) struct PendingWithStream {
    pub name: String,
    pub id: String,
    pub ty: Field,
    pub stream: Arc<avenger_streaming::declaration::Stream>,
    pub lambda: Option<ast::LambdaArg>,
    pub range: TextRange,
    pub instance: Option<usize>,
}

/// The kind of a temporary function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Scalar,
    Aggregate,
    /// A function with the caller's window, `OVER name`, whose body reads the window of its call.
    Window,
    Table,
}

impl Kind {
    /// The role of a function of this kind, for highlighting.
    pub(crate) fn role(self) -> FunctionRole {
        match self {
            Kind::Scalar => FunctionRole::Scalar,
            Kind::Aggregate => FunctionRole::Aggregate,
            Kind::Window => FunctionRole::Window,
            Kind::Table => FunctionRole::Table,
        }
    }
}

/// The window of a call of a window function, which its body reads by `name`, the name of the
/// `OVER` of its `CREATE`: the call's partition and order, planned in the caller's scope. The
/// body adds the frames.
#[derive(Clone, Debug)]
pub(crate) struct CallerWindow {
    pub interval_order: bool,
    pub name: String,
    pub partition: Vec<Expr>,
    pub order: Vec<datafusion::logical_expr::SortExpr>,
    /// Whether the pass plans the body once at its `CREATE`, with the parameters that take one
    /// value for the call as placeholders, which a frame bound takes there.
    pub at_create: bool,
}

/// What a parameter of a temporary function takes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ParamTy {
    Value(Ty),
    /// `ANY TYPE`, which takes the type of its argument.
    Any,
    /// `AGGREGATE<T>` or `AGGREGATE<ANY TYPE>` on an aggregate function.
    Aggregate(Box<ParamTy>),
    /// `ANY TABLE`, whose columns are bound through selectors.
    Table,
    Selector(Selector),
    /// Required, optional with no name, or optional with a default name.
    OutputName(Option<Option<String>>),
}

#[derive(Clone, Debug)]
pub(crate) struct Param {
    pub name: String,
    /// Retain the declared spelling for diagnostics on concrete aliases.
    alias: Option<String>,
    pub ty: ParamTy,
    pub not_aggregate: bool,
    /// The value of a call that omits the argument, a literal in the parameter's type, which its
    /// `DEFAULT` gives.
    pub default: Option<Expr>,
    /// The `DEFAULT` of an `AGGREGATE<T>` parameter (`NULL` or closed aggregate expression).
    pub aggregate_default: Option<super::aggregate_params::AggregateDefault>,
    default_origin: super::pipe_if::Origin,
    default_syntax: Option<ast::Expr>,
    /// The values that an argument can take, in the parameter's type, which the `values` of its
    /// `OPTIONS` gives.
    pub values: Option<Vec<ScalarValue>>,
}

impl Param {
    fn slot(&self) -> crate::library::binding::Slot<'_> {
        use crate::library::binding::{Role, Slot};
        let role = match &self.ty {
            ParamTy::Table => Role::Table,
            ParamTy::Selector(s) if s.many => Role::Columns,
            ParamTy::Selector(_) => Role::Column,
            ParamTy::OutputName(_) => Role::OutputName,
            _ if self.not_aggregate => Role::Constant,
            _ => Role::Value,
        };
        Slot::declared(&self.name, role, self.optional())
    }
}

/// The clause of the body of a function in the check of the body at its definition.
pub(super) const FUNCTION_BODY: &str = "the function's body";

#[derive(Clone, Debug)]
pub(crate) enum External {
    Js(Arc<avenger_sql_js_functions::Definition>),
    Wasm(Arc<avenger_sql_wasm_functions::Definition>),
}
fn external_type(ty: &Ty) -> Option<avenger_sql_external_functions::ValueType> {
    use avenger_sql_external_functions::ValueType;
    Some(match ty {
        Ty::Bool => ValueType::Boolean,
        Ty::Int64 => ValueType::Int64,
        Ty::Float64 => ValueType::Float64,
        Ty::Numeric => ValueType::Numeric,
        Ty::BigNumeric => ValueType::BigNumeric,
        Ty::Bytes => ValueType::Bytes,
        Ty::Date => ValueType::Date,
        Ty::Timestamp => ValueType::Timestamp,
        Ty::Array(t) => ValueType::Array(Box::new(external_type(t)?)),
        Ty::Struct(fields) => ValueType::Struct(
            fields
                .iter()
                .map(|(name, t)| Some((name.clone(), external_type(t)?)))
                .collect::<Option<_>>()?,
        ),
        Ty::String => ValueType::String,
        _ => return None,
    })
}

impl External {
    fn output(&self) -> &avenger_sql_external_functions::ValueType {
        match self {
            Self::Js(d) => &d.output,
            Self::Wasm(d) => &d.output,
        }
    }
}
#[derive(Clone, Debug)]
enum ResultType {
    Forward(Box<Col>, DataType, Option<Ty>),
    Declared(Ty, usize),
}

#[derive(Clone, Debug)]
struct ResultField {
    name: String,
    ty: ResultType,
    range: TextRange,
}

/// A temporary function, or a function of a module.
#[derive(Clone, Debug)]
pub(crate) struct TempFunction {
    generics: Generics,
    types: generic::Types,
    /// The name as its `CREATE` writes it.
    pub name: String,
    pub kind: Kind,
    pub params: Vec<Param>,
    pub returns: Option<Ty>,
    /// An omitted RETURNS TABLE takes the schema of the specialized body.
    table_result: Option<ReturnTable>,
    /// The name of the caller's window of a window function, which its `OVER` gives.
    pub window: Option<String>,
    /// The window of a mark call, `panel`, `position`, or `series`, that a call of a window
    /// function without `OVER` takes in a mark's channel, which the `mark_window` of its
    /// `OPTIONS` names.
    pub mark_window: Option<String>,
    /// Whether the `OVER` of a call takes an `ORDER BY`, which the `order_by` of its `OPTIONS`
    /// says.
    pub order_by: Need,
    /// The parameter whose argument titles a call in a mark's channel, which the `mark_title` of
    /// its `OPTIONS` names.
    pub mark_title: Option<String>,
    pub body: ast::FunctionBody,
    pub external: Option<External>,
    pub libraries: Vec<String>,
    pub entry_point: Option<String>,
    pub fresh: bool,
    /// Whether a call from outside its module sees it.
    pub public: bool,
    /// The key of the import of its module, whose scope its body reads, or `None` for a
    /// function of the script.
    pub module: Option<String>,
    /// The range of the name that its `CREATE` writes, for a function of the script. A function
    /// of a module has none: its range is in the module's text.
    pub definition: Option<TextRange>,
    /// The `description` of its `OPTIONS`.
    pub description: Option<String>,
    /// The type of its result: of the body that the pass plans once with a `NULL` of each
    /// parameter's type, after the cast to its `RETURNS` type. `None` for a function whose body
    /// the pass plans at each call, of a parameter of any type or a table, or a table function,
    /// and for a body with errors.
    pub result: Option<DataType>,
}

/// A function or a constant of a module, from its declaration until the pass resolves it.
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    pub item: Item,
    /// The key of the import of its module.
    pub key: String,
    /// The name as its `CREATE` writes it.
    pub name: String,
    /// The name that the errors of cycles write, as `m.f` for the module `m`.
    pub display: String,
    pub public: bool,
    pub decl: Decl,
    pub state: State,
}

/// The `CREATE` of a pending item.
#[derive(Clone, Debug)]
pub(crate) enum Decl {
    Function(ast::CreateFunctionStmt),
    Constant(ast::CreateConstantStmt),
}

/// What the resolutions of pending items add to the model, the errors, and the reads of the
/// catalog. The pass sets them aside until the statements of their module end, so that a call
/// whose body reads an item first does not move them to the call.
#[derive(Default, Clone)]
pub(crate) struct Resolved {
    names: Vec<super::model::NameUse>,
    operators: Vec<super::model::OperatorScope>,
    calls: Vec<CallForm>,
    places: Vec<super::model::Place>,
    diagnostics: Vec<super::Diagnostic>,
    reads: Vec<crate::catalog::Reference>,
}

/// Whether the pass has resolved a pending item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Waiting,
    /// The pass resolves it, so a read of it closes a cycle.
    Resolving,
    Done,
    /// It has an error, so a read of it plans to nothing, without another error.
    Invalid,
}

/// The kind of an item of a module that a name reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Function,
    Constant,
}

/// A constant of a module.
#[derive(Clone, Debug)]
pub(crate) struct Constant {
    pub eligible: bool,
    /// The name as its `CREATE` writes it.
    pub name: String,
    /// The key of the import of its module.
    pub module: String,
    pub expr: Expr,
    pub public: bool,
    /// The `description` of its `OPTIONS`.
    pub description: Option<String>,
}

/// The module that a `CREATE` or an `IMPORT` of a module belongs to.
#[derive(Clone, Debug)]
pub(crate) struct InModule {
    /// The key of the module's import, which the module's functions and constants take as
    /// their module.
    pub path: String,
    /// The range of the import, where the module's errors go, or `None` for a module that the
    /// pass analyzes on its own, whose errors are at their places in its text and whose imports'
    /// errors are at their paths.
    pub import: Option<TextRange>,
}

/// An `IMPORT MODULE` of a script or of a module.
#[derive(Clone, Debug)]
pub(crate) struct ScopeImport {
    /// Prefix for a wildcard import of a schema.
    pub schema: Vec<String>,
    /// The path of the import of the module that imports, or `None` for the script.
    pub scope: Option<String>,
    pub binds: Binds,
    /// The path of the import of the imported module, the `module` of its functions and
    /// constants.
    pub key: String,
    /// The path of the imported module, as the `IMPORT` writes it: for an import of one item,
    /// the path without the item's name.
    pub names: Vec<String>,
    /// Whether the import is `PUBLIC`, so that the importers of its module read what it binds.
    pub public: bool,
    /// The range of the import's path, where the error of a name that it binds goes.
    pub range: TextRange,
}

/// What an `IMPORT MODULE` binds in its scope.
#[derive(Clone, Debug)]
pub(crate) enum Binds {
    /// The module, under an alias in lower case, which qualified names start with.
    Module(String),
    /// The function or the constant, or both, that the module gives its importers as `item`,
    /// under the name `name`, in lower case.
    Item { name: String, item: Vec<String> },
    /// Each name that the module gives its importers, by its own name.
    All,
    /// Each name that `avenger.prelude` gives, by the implicit import of every scope but a
    /// standard module's, below the names of the other imports.
    Prelude,
}

impl ScopeImport {
    /// The path of the imported module, as the `IMPORT` writes it.
    pub fn module(&self) -> String {
        self.names.join(".")
    }

    /// The name that the import binds in its scope: the alias of a module, or the name of an
    /// item, in lower case.
    pub fn alias(&self) -> Option<&str> {
        match &self.binds {
            Binds::Module(alias) | Binds::Item { name: alias, .. } => Some(alias),
            Binds::All | Binds::Prelude => None,
        }
    }
}

/// The items of a scope at one name.
pub(crate) enum Found<'i, T> {
    One(&'i T),
    /// Items of the name from more than one module through imports of all of their items, with
    /// the paths of those modules as the imports write them.
    Ambiguous(Vec<String>),
    Missing,
}

impl<'i, T> Found<'i, T> {
    /// The one item, if there is one.
    pub(super) fn one(self) -> Option<&'i T> {
        match self {
            Found::One(item) => Some(item),
            Found::Ambiguous(_) | Found::Missing => None,
        }
    }
}

/// An item that a scope can bind: a function, a constant, or a pending one.
pub(crate) trait ScopeItem {
    /// The key of the import of its module, or `None` for an item of the script.
    fn module_key(&self) -> Option<&str>;
    /// The name as its `CREATE` writes it.
    fn item_name(&self) -> &str;
    /// Whether a read from outside its module sees it.
    fn is_public(&self) -> bool;
}

impl ScopeItem for TempFunction {
    fn module_key(&self) -> Option<&str> {
        self.module.as_deref()
    }
    fn item_name(&self) -> &str {
        &self.name
    }
    fn is_public(&self) -> bool {
        self.public
    }
}

impl ScopeItem for Constant {
    fn module_key(&self) -> Option<&str> {
        Some(&self.module)
    }
    fn item_name(&self) -> &str {
        &self.name
    }
    fn is_public(&self) -> bool {
        self.public
    }
}

impl ScopeItem for Pending {
    fn module_key(&self) -> Option<&str> {
        Some(&self.key)
    }
    fn item_name(&self) -> &str {
        &self.name
    }
    fn is_public(&self) -> bool {
        self.public
    }
}

impl ScopeItem for standard::StandardBuiltin {
    fn module_key(&self) -> Option<&str> {
        Some(self.key)
    }
    fn item_name(&self) -> &str {
        self.name
    }
    fn is_public(&self) -> bool {
        true
    }
}

/// Report the first incompatible leaf, including its position in a nested assignment.
pub(super) fn interval_mismatch(want: &Ty, found: &Ty, path: &str) -> Option<String> {
    let expected = match (want, found) {
        (Ty::Array(a), Ty::Array(b)) => return interval_mismatch(a, b, &format!("{path}[]")),
        (Ty::Struct(a), Ty::Struct(b)) if a.len() == b.len() => {
            return a.iter().zip(b).find_map(|((field, w), (_, f))| {
                interval_mismatch(w, f, &format!("{path}.{field}"))
            });
        }
        (Ty::Calendar, Ty::Fixed | Ty::Interval) => "calendar months",
        (Ty::Fixed, Ty::Calendar | Ty::Interval) => "a fixed duration",
        _ => return None,
    };
    let actual = match found {
        Ty::Calendar => "calendar months",
        Ty::Fixed => "a fixed duration",
        _ => "mixed or unknown units",
    };
    let at = if path.is_empty() {
        String::new()
    } else {
        format!(" at {path}")
    };
    Some(format!(
        "Incompatible INTERVAL families{at}. Expected {expected}, found {actual}"
    ))
}

impl Pass<'_> {
    /// The plan of the value `expr` in one row, as its column `$value`.
    pub(super) fn value_plan(
        &mut self,
        expr: Expr,
        range: TextRange,
    ) -> Option<datafusion::logical_expr::LogicalPlan> {
        let one = self.one_row();
        let plan = LogicalPlanBuilder::from(one.plan.expect("one row"))
            .project(vec![expr.alias("$value")])
            .and_then(|b| b.build());
        match plan {
            Ok(plan) => Some(plan),
            Err(error) => {
                self.datafusion_error(range, error);
                None
            }
        }
    }

    // Keep SQL-only types such as CHART until the final coercion.
    pub(super) fn generic_value(
        &mut self,
        expr: Expr,
        want: &Ty,
        at: TextRange,
        scope: Scope,
        syntax: Option<&ast::Expr>,
    ) -> Option<Expr> {
        let input = self.call_input(&expr, syntax, scope)?;
        let found = &input.ty;
        if input.cost(want).is_none() {
            self.error(at, format!("Expected type {want}, found {found}"));
            return None;
        }
        let mut expr = expr;
        if let Some(syntax) = syntax {
            self.contextual_literal(syntax.clone(), found, want, &mut expr, at)?;
        }
        if want.contains_open_struct() {
            return Some(if *found == Ty::Null {
                cast(expr, want.open_null_arrow())
            } else {
                expr
            });
        }
        self.coerce_to(expr, want, scope)
    }

    /// `expr` as a value of the type `ty`, or `None` with GoogleSQL's error at `range`.
    pub(super) fn value_of_type(
        &mut self,
        expr: Expr,
        ty: &DataType,
        range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        self.value_of(expr, &Ty::of_arrow(ty)?, range, scope)
    }

    /// `expr` as a value of the type `want`, or `None` with GoogleSQL's error at `range`.
    pub(super) fn value_of(
        &mut self,
        expr: Expr,
        want: &Ty,
        range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        let found = self.observed_ty(&expr, scope)?;
        let literal = matches!(expr, Expr::Literal(..));
        if coercion(&found, literal, want).is_none() {
            let message = interval_mismatch(want, &found, "")
                .unwrap_or_else(|| format!("Expected type {want}; found {found}"));
            self.error(range, message);
            return None;
        }
        if want.contains_open_struct() {
            return Some(if found == Ty::Null {
                cast(expr, want.open_null_arrow())
            } else {
                expr
            });
        }
        self.coerce_to(expr, want, scope)
    }

    /// The plans of a `DECLARE`: a variable for each name, of the type, of the value of its
    /// `DEFAULT` or `NULL`.
    pub(super) fn declare(&mut self, declare: &ast::DeclareStmt) -> Vec<StatementPlan> {
        if crate::data::declares_selection(declare) {
            return self.declare_selection(declare);
        }
        let description = crate::data::description(
            declare.options().as_ref(),
            "a variable",
            &mut self.diagnostics,
        );
        let names: Vec<(String, TextRange)> = declare
            .names()
            .filter_map(|name| Some((name.text()?, name.syntax().text_range())))
            .collect();
        let mut declared = match declare.ty() {
            Some(ty) => match self.type_args.state_type(&self.aliases, &ty) {
                Ok(ty) => Some(ty),
                Err(error) => {
                    self.error(error.range, error.message);
                    return Vec::new();
                }
            },
            None => None,
        };
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "DECLARE");
        let value = match declare.expr() {
            Some(expr) => {
                let at = expr.syntax().text_range();
                let Some(planned) = self.expr(&expr, scope) else {
                    return Vec::new();
                };
                if self.instance.is_some()
                    && self.type_args.binds_chart()
                    && self
                        .call_input(&planned, None, scope)
                        .is_some_and(|v| generic::has_chart(&v.ty))
                {
                    self.error(at, "A chart cannot be a private state type");
                    return Vec::new();
                }
                if let (Some(ty), Some(found)) = (&declared, self.type_of(&planned, scope)) {
                    let refined = Self::refine_interval(ty.data_type().clone(), &found);
                    declared = Some(ty.clone().with_data_type(refined));
                }
                match &declared {
                    Some(ty) => {
                        let value = Ty::of_field(ty)
                            .and_then(|want| self.value_of(planned, &want, at, scope));
                        match value {
                            Some(value) => value,
                            None => return Vec::new(),
                        }
                    }
                    None => planned,
                }
            }
            None => match &declared {
                Some(ty) if types::is_geometry(ty) => crate::library::form::null_geometry(),
                Some(ty) => cast(
                    Expr::Literal(ScalarValue::Null, None),
                    ty.data_type().clone(),
                ),
                None => cast(Expr::Literal(ScalarValue::Null, None), DataType::Int64),
            },
        };
        let ty = match (&declared, self.field_of(&value, scope)) {
            (Some(ty), _) => ty.clone(),
            (None, Some(ty)) if *ty.data_type() != DataType::Null => ty,
            (None, _) => types::plain(DataType::Int64),
        };
        let value = match self.type_of(&value, scope) {
            Some(current) if current == *ty.data_type() => value,
            _ => crate::library::form::cast_to_field(value, &ty),
        };
        let with_stream = declare.with_stream_clause();
        if with_stream.is_some() {
            if names.len() != 1 {
                self.error(
                    declare.range(),
                    "DECLARE ... WITH STREAM declares one variable at a time",
                );
                return Vec::new();
            }
            if declared.is_none()
                && (declare.expr().is_none() || self.type_of(&value, scope) == Some(DataType::Null))
            {
                self.error(
                    declare.range(),
                    "DECLARE ... WITH STREAM requires a declared type or a typed DEFAULT",
                );
                return Vec::new();
            }
        }
        let mut plans = Vec::new();
        for (name, definition) in names {
            let local = name.clone();
            let name = self.declared_name(name);
            if let Some(instance) = self
                .instance
                .filter(|_| self.declared(&name) && name != local)
            {
                let id = self.instances[instance].id.clone();
                self.own_name_taken(&id, &local, &name, definition);
                continue;
            }
            if self.declared(&name) {
                self.error(definition, format!("Variable '{name}' redeclaration"));
                continue;
            }
            let id = format!("${}", variable_placeholder(&name));
            let Some(plan) = self.value_plan(value.clone(), definition) else {
                continue;
            };
            if let Some(expr) = declare.expr() {
                // The name that the text of the `DEFAULT` reads, which its errors name.
                (self.defaults).push((local.clone(), expr.syntax().text_range(), self.instance));
            }
            self.variables.push(Variable {
                name: name.clone(),
                id: id.clone(),
                ty: ty.clone(),
                definition,
                description: description.clone(),
            });
            if let Some(ws) = &with_stream {
                let stream_name = self.created_table(local.clone());
                if !self.duplicate_relation(&stream_name, definition, std::slice::from_ref(&local))
                {
                    let schema = Arc::new(datafusion::arrow::datatypes::Schema::new(vec![
                        Field::new("seq", DataType::Int64, false),
                        ty.clone().with_name("value").with_nullable(true),
                    ]));
                    let stream = Arc::new(avenger_streaming::declaration::Stream::writable(
                        stream_name,
                        schema,
                    ));
                    self.streams.register_named(definition, stream.clone());
                    self.streams.record_with_stream_var(&name);
                    self.pending_with_streams.push(PendingWithStream {
                        name: name.clone(),
                        id: id.clone(),
                        ty: ty.clone(),
                        stream,
                        lambda: ws.lambda_arg(),
                        range: declare.range(),
                        instance: self.instance,
                    });
                }
            }
            plans.push(StatementPlan::Variable {
                name,
                id,
                plan,
                every: None,
                immediate: false,
                events: false,
                enabled: None,
                default: true,
                skip_initial_if_empty: false,
            });
        }
        plans
    }

    /// Plan the synthetic reducer `SET` for a `DECLARE ... WITH STREAM [REDUCE ...]`.
    pub(super) fn plan_with_stream_reducer(
        &mut self,
        pending: PendingWithStream,
    ) -> Option<StatementPlan> {
        let value = self.with_stream_reduce(
            pending.stream,
            &pending.name,
            &pending.ty,
            pending.lambda.as_ref(),
            pending.range,
        )?;
        let plan = self.value_plan(value, pending.range)?;
        self.scheduled_sets.push(ScheduledSet {
            input: true,
            names: vec![pending.name.clone()],
            statement: pending.range,
            instance: pending.instance,
        });
        Some(StatementPlan::Variable {
            name: pending.name,
            id: pending.id,
            plan,
            every: Some(Every::Input),
            immediate: false,
            events: false,
            enabled: None,
            default: false,
            skip_initial_if_empty: true,
        })
    }

    /// The plans of a `SET` of one variable, or of several from the fields of a struct.
    pub(super) fn set_variable(&mut self, set: &ast::SetStmt) -> Vec<StatementPlan> {
        let targets: Vec<ast::NameRef> = match (set.name_ref(), set.name_list()) {
            (Some(name), _) => vec![name],
            (None, Some(list)) => list.name_refs().collect(),
            (None, None) => return Vec::new(),
        };
        let mut variables = Vec::new();
        let mut locals = Vec::new();
        for target in &targets {
            let Some(name) = target.text() else {
                return Vec::new();
            };
            let at = target.syntax().text_range();
            match self.use_variable(&name, at) {
                Some(variable) => {
                    if self.streams.is_with_stream_var(&variable.name) {
                        self.report(
                            at,
                            format!(
                                "Variable `{name}` is declared WITH STREAM and cannot be assigned by SET"
                            ),
                        )
                        .help(format!(
                            "write to `{name}` with `INSERT INTO {name} ...` or pass `&{name}` to a component"
                        ));
                        return Vec::new();
                    }
                    if self
                        .variable_sets
                        .iter()
                        .any(|(known, _, inst)| known == &variable.name && *inst == self.instance)
                    {
                        self.report(
                            at,
                            format!(
                                "Variable `{name}` already has a defining SET statement"
                            ),
                        )
                        .help("each variable has at most one SET; combine updates into one SET or use a writable stream with INSERT INTO".to_string());
                        return Vec::new();
                    }
                    self.variable_sets
                        .push((variable.name.clone(), at, self.instance));
                    variables.push(variable);
                    locals.push(name);
                }
                None => {
                    if let Some(selection) = self.use_selection(&name, at) {
                        if set.name_list().is_some() {
                            self.error(at, "A selection SET takes a single target");
                            return Vec::new();
                        }
                        return self.set_selection(set, selection).into_iter().collect();
                    }
                    self.error(at, format!("Undeclared variable: {name}"));
                    return Vec::new();
                }
            }
        }
        let Some(expr) = set.expr() else {
            return Vec::new();
        };
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "SET");
        let expected = match variables.as_slice() {
            [variable] => Some(variable.ty.data_type().clone()),
            _ => None,
        };
        self.place(at, PlaceKind::Variable, &scope, expected);
        let Some(value) = self.expr(&expr, scope) else {
            return Vec::new();
        };
        let values: Vec<Expr> = match variables.len() {
            1 => vec![value],
            n => match self.type_of(&value, scope) {
                Some(DataType::Struct(fields)) if fields.len() == n => (fields.iter())
                    .map(|field| {
                        datafusion::functions::core::expr_fn::get_field(
                            value.clone(),
                            field.name().as_str(),
                        )
                    })
                    .collect(),
                _ => {
                    self.error(
                        at,
                        format!("SET of {n} variables takes a struct of {n} fields"),
                    );
                    return Vec::new();
                }
            },
        };
        let schedule = match set.options() {
            Some(options) => self.schedule(options.syntax(), Some(&variables)),
            None => None,
        };
        let (every, events, immediate, enabled) = match schedule {
            Some(Schedule {
                every,
                events,
                immediate,
                enabled,
            }) => (Some(every), events, immediate, enabled),
            None => (None, false, false, None),
        };
        if every.is_some() {
            self.scheduled_sets.push(ScheduledSet {
                input: false,
                names: variables.iter().map(|v| v.name.clone()).collect(),
                statement: set.syntax().text_range(),
                instance: self.instance,
            });
        }
        let mut plans = Vec::new();
        for ((variable, local), value) in variables.into_iter().zip(locals).zip(values) {
            let errors = self.diagnostics.len();
            let value =
                Ty::of_field(&variable.ty).and_then(|want| self.value_of(value, &want, at, scope));
            let Some(value) = value else {
                if let Some(d) = self.diagnostics.get_mut(errors) {
                    if d.message.starts_with("Incompatible INTERVAL") {
                        d.message = format!("Cannot SET `{local}`. {}", d.message);
                        return Vec::new();
                    }
                }
                // A target of a body writes the caller's variable, whose type the body may not
                // know, as for a target of ANY TYPE.
                if self.writes_caller(&local, &variable.name) {
                    let ty = types::field_name(&variable.ty);
                    if let Some(diagnostic) = self.diagnostics.get_mut(errors) {
                        diagnostic.help = Some(format!(
                            "the target `{local}` writes `{}` of the call, which is {ty}, so a \
                             value of another type takes `CAST(... AS {ty})` in the body",
                            variable.name
                        ));
                    }
                }
                return Vec::new();
            };
            if let Some(plan) = self.value_plan(value, at) {
                let skip_initial_if_empty = every.is_none() && self.streams.used_reduce;
                plans.push(StatementPlan::Variable {
                    name: variable.name,
                    id: variable.id,
                    plan,
                    every: every.clone(),
                    events,
                    immediate,
                    enabled: enabled.clone(),
                    default: false,
                    skip_initial_if_empty,
                });
            }
        }
        plans
    }

    /// The plan of the option `name` of a schedule, whose value is the expression `expr` of
    /// the type `ty`: one row of one column, as the plan of the value of a `SET` is. The
    /// expression reads the variables and the tables as that value does. It does not read the
    /// events since the last tick, which are those of a run of the statement.
    fn option(&mut self, name: &str, expr: &ast::Expr, ty: &DataType) -> Option<LogicalPlan> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "OPTIONS");
        self.place(at, PlaceKind::Variable, &scope, Some(ty.clone()));
        let reads = self.statement_new_events.len();
        self.option = true;
        let value = self.expr(expr, scope);
        self.option = false;
        let new_events = self.statement_new_events[reads..].to_vec();
        for read in &new_events {
            self.error(
                *read,
                format!(
                    "`{name}` cannot read STREAM_NEW or STREAM_REDUCE. Keep the state this option needs in a variable SET or CREATE TABLE."
                ),
            );
        }
        let value = self.value_of_type(value?, ty, at, scope)?;
        match new_events.is_empty() {
            true => self.value_plan(value, at),
            false => None,
        }
    }

    /// Parse `OPTIONS (every = ..., enabled = ..., immediate = ...)` for an `INSERT INTO`.
    pub(super) fn insert_schedule(
        &mut self,
        options: &avenger_sql_syntax::SyntaxNode,
    ) -> Option<(Every, bool, Option<LogicalPlan>)> {
        let Schedule {
            every,
            immediate,
            enabled,
            ..
        } = self.schedule(options, None)?;
        Some((every, immediate, enabled))
    }

    /// The schedule of a statement, from its `OPTIONS` clause `options`: `every`, a whole
    /// number of milliseconds, `'frame'`, or an expression of an `INT64`, `enabled`, an
    /// expression of a `BOOL`, whether `immediate` asks for a run in the tick where the
    /// statement is enabled, and, for a `SET` of `variables`, whether `events` asks for a row
    /// of the table of events for each new value. A temporary table has no `variables`, and
    /// takes no `events`. `OPTIONS` that give no schedule are an error, and the statement
    /// then has none.
    fn schedule(
        &mut self,
        options: &avenger_sql_syntax::SyntaxNode,
        variables: Option<&[Variable]>,
    ) -> Option<Schedule> {
        let what = match variables {
            Some(_) => "SET",
            None => "table",
        };
        let mut every = None;
        let mut immediate = None;
        // The plan of `enabled`, or `None` for `TRUE` and after an error.
        let mut enabled: Option<Option<LogicalPlan>> = None;
        // Whether the options name `every`, and whether they name an option that a schedule
        // does not take, whose error stands for the missing `every`.
        let mut named = false;
        let mut unknown = false;
        for entry in (options.children()).filter_map(ast::OptionEntry::cast) {
            let Some(name) = entry.name() else {
                continue;
            };
            let (text, at) = (name.text().unwrap_or_default(), name.syntax().text_range());
            // The value of an option that takes TRUE or FALSE, and its range.
            let flag = || {
                let value = match entry.expr() {
                    Some(ast::Expr::Literal(literal)) => match literal.kind() {
                        Some(ast::LiteralKind::True) => Some(true),
                        Some(ast::LiteralKind::False) => Some(false),
                        _ => None,
                    },
                    _ => None,
                };
                let value_at = (entry.expr()).map_or(at, |expr| expr.syntax().text_range());
                (value, value_at)
            };
            if text.eq_ignore_ascii_case("immediate") {
                let (value, value_at) = flag();
                match (value, immediate) {
                    (_, Some(_)) => self.error(at, format!("a {what} sets `immediate` once")),
                    (None, None) => self.error(value_at, "`immediate` is TRUE or FALSE"),
                    (Some(value), None) => immediate = Some(value),
                }
                continue;
            }
            if text.eq_ignore_ascii_case("enabled") {
                if enabled.is_some() {
                    self.error(at, format!("a {what} sets `enabled` once"));
                    continue;
                }
                enabled = Some(match entry.expr() {
                    // `TRUE` is the default, which a host does not test.
                    Some(ast::Expr::Literal(literal))
                        if literal.kind() == Some(ast::LiteralKind::True) =>
                    {
                        None
                    }
                    Some(expr) => self.option("enabled", &expr, &DataType::Boolean),
                    None => {
                        self.error(at, "`enabled` is a condition, an expression of a BOOL");
                        None
                    }
                });
                continue;
            }
            if text.eq_ignore_ascii_case("events") {
                self.report(
                    at,
                    "`OPTIONS (events = ...)` has been removed; observe variable changes with `STREAM_CHANGES(<var>)`",
                )
                .help("remove `events = ...` and read `STREAM_NEW(STREAM_CHANGES(<var>))`");
                unknown = true;
                continue;
            }
            if !text.eq_ignore_ascii_case("every") {
                let message = match variables {
                    Some(_) => format!(
                        "a SET takes the options `every`, `enabled`, and `immediate`, not `{text}`"
                    ),
                    None => format!(
                        "a temporary table takes the options `every`, `enabled`, and \
                         `immediate`, not `{text}`"
                    ),
                };
                self.error(at, message);
                unknown = true;
                continue;
            }
            if named {
                self.error(at, format!("a {what} sets `every` once"));
                continue;
            }
            named = true;
            every = match entry.expr() {
                Some(ast::Expr::Literal(literal)) => {
                    let found = match (literal.int_value(), literal.string_value()) {
                        (Some(millis), _) if millis > 0 => Some(Every::Millis(millis)),
                        (None, Some(text)) if text.eq_ignore_ascii_case("frame") => {
                            Some(Every::Frame)
                        }
                        _ => None,
                    };
                    if found.is_none() {
                        self.error(
                            literal.syntax().text_range(),
                            "`every` is a whole number of milliseconds, more than 0, or 'frame'",
                        );
                    }
                    found
                }
                // An expression, which a host computes when a period starts.
                Some(expr) => (self.option("every", &expr, &DataType::Int64)).map(Every::Plan),
                None => {
                    self.error(
                        at,
                        "`every` is a whole number of milliseconds, more than 0, or 'frame'",
                    );
                    None
                }
            };
        }
        if !named && !unknown {
            self.error(
                options.text_range(),
                format!(
                    "the OPTIONS of a {what} hold its schedule: give them `every`, a number of \
                     milliseconds or 'frame', as in `OPTIONS (every = 1000)`"
                ),
            );
        }
        every.map(|every| Schedule {
            every,
            events: false,
            immediate: immediate == Some(true),
            enabled: enabled.flatten(),
        })
    }

    /// The script variable `name`, as the name at `range` of the model, when the script declares
    /// one.
    pub(super) fn use_variable(&mut self, name: &str, range: TextRange) -> Option<Variable> {
        // In a component's body or view, a name reads the instance's names alone.
        let bound;
        let name = match self.instance {
            Some(instance) => {
                bound = self.instance_variable(instance, name)?;
                bound.as_str()
            }
            None => name,
        };
        let variable = (self.variables.iter())
            .find(|v| v.name.eq_ignore_ascii_case(name))
            .or_else(|| {
                (self.instance.is_none() && self.module_context.is_empty()).then(|| {
                    self.predeclared_variables
                        .iter()
                        .find(|v| v.name.eq_ignore_ascii_case(name))
                })?
            })
            .cloned();
        let Some(variable) = variable else {
            // The variable of a statement that waits has no type in this round.
            let waits = &self.waiting_variables;
            self.waited |= waits.iter().any(|known| known.eq_ignore_ascii_case(name));
            return None;
        };
        self.use_name(
            range,
            Definition::Variable {
                name: variable.name.clone(),
                definition: Some(variable.definition),
                ty: Some(variable.ty.data_type().clone()),
                description: variable.description.clone(),
            },
        );
        Some(variable)
    }

    /// The name of the script variable `name` as its `DECLARE` writes it, when the script
    /// declares one.
    pub(super) fn declared_variable(&self, name: &str) -> Option<String> {
        let bound;
        let name = match self.instance {
            Some(instance) => {
                bound = self.instance_variable(instance, name)?;
                bound.as_str()
            }
            None => name,
        };
        (self.variables.iter())
            .find(|variable| variable.name.eq_ignore_ascii_case(name))
            .map(|variable| variable.name.clone())
    }

    /// The errors of the variables that the widgets of the script set, and those variables. A
    /// widget is the one writer of its variable after the `DEFAULT`, so a `SET` of the variable
    /// is an error, wherever it stands, and so is a second widget of another id. A typed variable
    /// may start as NULL except for a text input, which requires a string. The
    /// checks run after the pass, so a widget in one statement or one Quarto cell checks the
    /// `SET`s and the widgets of every other.
    pub(super) fn check_variables(&mut self) {
        let sets = std::mem::take(&mut self.variable_sets);
        // The checks of the schedules and of the `DEFAULT`s of the script, then those of the body
        // of each instance, whose ranges are in the text of its component.
        let checked = Checked {
            scheduled: std::mem::take(&mut self.scheduled_sets),
            defaults: std::mem::take(&mut self.defaults),
            previous: std::mem::take(&mut self.previous_reads),
            sets: &sets,
        };
        let names = self.model.names.clone();
        self.check_schedules(None, &checked, &names);
        let instance_names = std::mem::take(&mut self.instance_names);
        for instance in 0..self.instances.len() {
            let names: Vec<_> = (instance_names.iter())
                .filter(|(of, _)| *of == instance)
                .map(|(_, name)| name.clone())
                .collect();
            self.check_schedules(Some(instance), &checked, &names);
        }
        let targets = std::mem::take(&mut self.component_targets);
        self.check_component_targets(&targets, &sets);
    }

    /// The errors of the targets of the instances of components, by the rule of one writer:
    /// a variable that an instance writes is written by no other instance and no
    /// `SET` of the script. A part writes a target that its parent passes it for the parent,
    /// which writes it through the part alone: two parts of one target are two writers, as are
    /// a part and a `SET` of a component above it. Each error stands at the first
    /// call of the later writer, or at the script's `SET`, and the error of a part at the call of
    /// its instance of the script, with the prefix of its parents.
    fn check_component_targets(
        &mut self,
        targets: &[super::component::Target],
        sets: &[(String, TextRange, Option<usize>)],
    ) {
        let mut writers: Vec<&super::component::Target> = Vec::new();
        for target in targets {
            let name = &target.variable;
            let written = &target.written;
            let instance = &self.instances[target.instance];
            let (id, local, parent) =
                (instance.id.clone(), instance.local.clone(), instance.parent);
            let (prefix, at) = match parent {
                Some(parent) => (
                    self.instance_errors(parent).0,
                    self.instance_errors(target.instance).1,
                ),
                None => (String::new(), instance.range()),
            };
            // Whether `ancestor` is strictly above `descendant` in the instance tree.
            let is_ancestor = |ancestor: usize, mut descendant: usize| {
                while let Some(p) = self.instances[descendant].parent {
                    if p == ancestor {
                        return true;
                    }
                    descendant = p;
                }
                false
            };
            let above = |index: usize| is_ancestor(index, target.instance);
            if (writers.iter())
                .any(|known| &known.variable == name && known.instance == target.instance)
            {
                continue;
            }
            let other =
                (writers.iter()).find(|known| &known.variable == name && !above(known.instance));
            if let Some(other) = other {
                let other = &self.instances[other.instance];
                let message = match other.parent == parent {
                    true => format!(
                        "the instances `{}` and `{local}` write `{written}`, and one writer sets \
                         a variable. Give this call a variable of its own",
                        other.local
                    ),
                    false => format!(
                        "the instances `{}` and `{id}` write `{name}`, and one writer sets a \
                         variable: give this call a variable of its own",
                        other.id
                    ),
                };
                self.error(at, format!("{prefix}{message}"));
                continue;
            }
            // A SET in the body of a component above the part writes the target too.
            let set = (sets.iter())
                .find_map(|(known, _, by)| by.filter(|by| known == name && above(*by)));
            if let Some(by) = set {
                let component = self.instances[by].component.clone();
                self.error(
                    at,
                    format!(
                        "{prefix}the instance `{local}` writes `{written}`, which the body of \
                         component {component} sets too, and one writer sets a variable: give \
                         the instance a variable of its own"
                    ),
                );
                continue;
            }
            writers.push(target);
            // A SET of the script writes the target of an instance of the script, which the
            // instance reports, and a part, whose target its instance passes, reports nothing.
            let set = (sets.iter()).find(|(known, _, instance)| {
                known == name && instance.is_none() && parent.is_none()
            });
            if let Some((_, set, _)) = set {
                self.error(
                    *set,
                    format!(
                        "the instance `{id}` writes `{name}`, so SET can't assign it: SET \
                         another variable to a value that reads `{name}`"
                    ),
                );
            }
        }
    }

    /// The errors of the variables of the `SET`s with a schedule. Such a `SET` is the one
    /// `SET` of each of its variables, wherever another stands, since the variable keeps its
    /// value between the runs of the schedule. A read of the variable stands below the
    /// statement, as it does for every `SET`, so a run that happens once reads the value that
    /// the first tick gives the variable.
    fn check_schedules(
        &mut self,
        scope: Option<usize>,
        checked: &Checked,
        names: &[super::model::NameUse],
    ) {
        // Under the unified reactive DAG:
        // - `avenger.previous.<v>` is valid even on constant variables (evaluates to DEFAULT).
        // - Plain `name` reads are order-independent (no `above` error).
        // - Single-SET-per-variable is enforced in `set_variable`.
        // - `DEFAULT` purity & cycle checks run in `dag::sort_defaults`.
        let _ = (scope, checked, names);
    }

    /// The read of the placeholder `id` of a variable of the type of `ty`. A run binds the value
    /// of a placeholder without the extension of its field, so the placeholder of a geometry has
    /// its storage, and the read declares the geometry again.
    pub(super) fn variable_read(id: String, ty: &Field) -> Expr {
        let storage = Field::new(id.clone(), ty.data_type().clone(), true);
        let placeholder =
            Expr::Placeholder(Placeholder::new_with_field(id, Some(Arc::new(storage))));
        match types::is_geometry(ty) {
            true => crate::library::form::as_geometry(placeholder),
            false => placeholder,
        }
    }

    /// The placeholder of the script variable `name`, when the script declares one.
    pub(super) fn variable(&mut self, name: &str, range: TextRange) -> Option<Expr> {
        let variable = self.use_variable(name, range)?;
        Some(Self::variable_read(variable.id, &variable.ty))
    }

    pub(super) fn duplicate_relation(
        &mut self,
        name: &str,
        at: TextRange,
        names: &[String],
    ) -> bool {
        if let Some((first, _)) = self.stream_named(name) {
            self.error(
                at,
                format!("An event stream named `{name}` already exists at {first:?}"),
            );
            return true;
        }
        if let Some(table) = self
            .temp_tables
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
        {
            let first = table.definition;
            self.report(at, format!("Table {name} already exists"))
                .help(format!(
                "The first definition starts at byte {}. Give each table or view a distinct name.",
                u32::from(first.start())
            ));
            true
        } else if self.data_tables.iter().any(|t| same_path(&t.names, names)) {
            self.error(at, format!("Table {name} already exists"));
            true
        } else {
            false
        }
    }

    pub(super) fn create_view(&mut self, view: &ast::CreateViewStmt) -> StatementPlan {
        if view.or_replace() || view.if_not_exists() {
            self.error(
                view.syntax().text_range(),
                "A script defines each view once, without OR REPLACE or IF NOT EXISTS",
            );
            return StatementPlan::Definition;
        }
        if let (Some(path), Some(query)) = (view.name_path(), view.query()) {
            if let Some(names) = path.names() {
                let name = self.created_table(names.join("."));
                let definition = path.syntax().text_range();
                if !self.duplicate_relation(&name, definition, &names) {
                    let rows = self.query(&query);
                    if rows.plan.is_some() {
                        self.view_names.insert(name.to_ascii_lowercase());
                        self.temp_tables.push(WithName {
                            name,
                            definition,
                            rows,
                            recursion: None,
                        });
                    }
                }
            }
        }
        StatementPlan::Definition
    }

    /// Name resolution distinguishes a previous value from a field of a struct.
    /// Use those bindings after the whole script, including later writers, is known.
    pub(super) fn infer_schedules(
        &mut self,
        statements: &mut [super::Statement],
        entries: &[super::component::Entry],
    ) {
        use std::collections::BTreeSet;
        if self.previous_reads.is_empty()
            && self.new_event_reads.is_empty()
            && self.scheduled.is_empty()
        {
            return;
        }
        let mut inputs = BTreeSet::new();
        let mut previous = BTreeSet::new();
        let mut tables = BTreeSet::new();
        for stmt in statements.iter() {
            match &stmt.plan {
                StatementPlan::Variable {
                    name,
                    every: None,
                    default: false,
                    ..
                } if self.previous_reads.iter().any(|(n, _, instance)| {
                    n == name && *instance == entries[stmt.index].instance()
                }) =>
                {
                    inputs.insert(stmt.index);
                }
                StatementPlan::Table {
                    name,
                    every: Every::Input,
                    ..
                } => {
                    tables.insert(name.clone());
                }
                _ => {}
            }
        }
        for stmt in statements.iter() {
            if inputs.contains(&stmt.index) {
                if let StatementPlan::Variable { name, .. } = &stmt.plan {
                    previous.insert(previous_placeholder(name));
                }
            }
        }
        for stmt in statements.iter() {
            let plan = match &stmt.plan {
                StatementPlan::Variable {
                    plan,
                    every: None,
                    default: false,
                    ..
                }
                | StatementPlan::Table {
                    plan,
                    every: Every::OnChange,
                    ..
                } => plan,
                _ => continue,
            };
            if super::reads_new_events(plan)
                || (!previous.is_empty()
                    && crate::bake::variable_placeholders(plan)
                        .iter()
                        .any(|p| previous.contains(p.trim_start_matches('$'))))
                || (!tables.is_empty()
                    && super::scheduled_reads(plan).iter().any(|(name, tick)| {
                        *tick == super::Tick::Previous && tables.contains(name)
                    }))
            {
                inputs.insert(stmt.index);
            }
        }
        for stmt in statements {
            if !inputs.contains(&stmt.index) {
                continue;
            }
            let entry = &entries[stmt.index];
            match &mut stmt.plan {
                StatementPlan::Variable { name, every, .. } => {
                    *every = Some(Every::Input);
                    self.scheduled_sets.push(ScheduledSet {
                        input: true,
                        names: vec![name.clone()],
                        statement: stmt.range,
                        instance: entry.instance(),
                    });
                }
                StatementPlan::Table { every, .. } => {
                    if let Some(ast::Stmt::CreateTableStmt(create)) = entry.statement() {
                        if let Some(list) = create.column_list() {
                            self.check_held_columns(&list, entry.instance());
                        }
                    }
                    *every = Every::Input;
                }
                _ => {}
            }
        }
    }

    /// Bind later reads to a typed stand-in for the result at this statement.
    pub(super) fn create_table(&mut self, create: &ast::CreateTableStmt) -> StatementPlan {
        let range = create.syntax().text_range();
        let Some(path) = create.name_path() else {
            return StatementPlan::Definition;
        };
        let Some(names) = path.names() else {
            return StatementPlan::Definition;
        };
        let path_range = path.syntax().text_range();
        let name = self.created_table(names.join("."));
        if self.duplicate_relation(&name, path_range, &names) {
            return StatementPlan::Definition;
        }
        if let Some(options) = create.options() {
            let scheduled = names_every(options.syntax());
            let schedule = self.schedule(options.syntax(), None);
            if scheduled {
                return self.scheduled_table(create, name, path_range, schedule);
            }
        }
        if self
            .scheduled
            .iter()
            .any(|table| table.statement == self.statement)
        {
            let schedule = Schedule {
                every: Every::Input,
                events: false,
                immediate: false,
                enabled: None,
            };
            return self.scheduled_table(create, name, path_range, Some(schedule));
        }
        if create.or_replace() || create.if_not_exists() {
            self.error(
                range,
                "A script defines each table once, without OR REPLACE or IF NOT EXISTS",
            );
            return StatementPlan::Definition;
        }
        let scheduled = &self.scheduled;
        if (scheduled.iter()).any(|table| table.name.eq_ignore_ascii_case(&name)) {
            self.error(
                path_range,
                format!(
                    "`{name}` is a table with a schedule, which is the one table of its name: \
                     no other statement creates it"
                ),
            );
            return StatementPlan::Definition;
        }
        // A column with an error leaves the list, and the table keeps its other columns, so its
        // reads add no errors.
        let columns = (create.column_list()).map(|list| {
            column_list_with(&list, &mut self.diagnostics, |ty| {
                self.type_args.state_type(&self.aliases, ty)
            })
        });
        let rows = match (create.query(), columns) {
            (Some(query), columns) => {
                // Pre-register a typed table's stand-in before planning its query so a
                // self-read `FROM buf` resolves and is diagnosed as a cycle suggesting
                // `FROM avenger.previous.buf` rather than "Table not found".
                let pre_len = self.temp_tables.len();
                if let Some(cols) = &columns {
                    let fields: Vec<_> = cols
                        .iter()
                        .map(|c| c.field.clone().with_nullable(true))
                        .collect();
                    let pre_schema = Arc::new(datafusion::arrow::datatypes::Schema::new(fields));
                    let pre_provider = Arc::new(super::ScheduledRows::new(
                        name.clone(),
                        super::Tick::Now,
                        pre_schema,
                    ));
                    let pre_scan =
                        self.scan_rows(pre_provider, &[], name.clone(), path_range, path_range);
                    self.temp_tables.push(WithName {
                        name: name.clone(),
                        definition: path_range,
                        rows: pre_scan,
                        recursion: None,
                    });
                }
                let rows = self.query(&query);
                if columns.is_some() && self.temp_tables.len() > pre_len {
                    self.temp_tables.truncate(pre_len);
                }
                if self.instance.is_some()
                    && self.type_args.binds_chart()
                    && rows.plan.as_ref().is_some_and(|plan| {
                        plan.schema()
                            .fields()
                            .iter()
                            .any(|f| Ty::of_field(f).is_some_and(|ty| generic::has_chart(&ty)))
                    })
                {
                    self.error(range, "A chart cannot be a private state type");
                    return StatementPlan::Definition;
                }
                match columns {
                    None => rows,
                    Some(columns) => self.typed_columns(rows, &columns, range),
                }
            }
            (None, Some(columns)) => match self.empty_table(&columns, range) {
                Some(rows) => rows,
                None => return StatementPlan::Definition,
            },
            (None, None) => {
                self.error(range, "CREATE TABLE takes columns or AS and a query");
                return StatementPlan::Definition;
            }
        };
        let value_table = rows.value_var().is_some();
        let columns = rows.columns.clone();
        let plan = match super::rows::finish(&mut self.qualifiers, rows) {
            Ok(Some(plan)) => plan,
            Ok(None) => return StatementPlan::Definition,
            Err(error) => {
                self.datafusion_error(range, error);
                return StatementPlan::Definition;
            }
        };
        let schema = Arc::new(plan.schema().as_arrow().clone());
        let provider = Arc::new(super::ScheduledRows::new(
            name.clone(),
            super::Tick::Now,
            schema.clone(),
        ));
        let mut scan = self.scan_rows(provider, &[], name.clone(), path_range, path_range);
        for (target, source) in scan.columns.iter_mut().zip(columns) {
            target.name = source.name;
            target.record = source.record;
            target.description = source.description;
            target.definition = source.definition;
        }
        if value_table {
            // Materialization stores the struct once. Recreate its hidden
            // fields so a later query can still select them by name.
            let (mut projected, fields) = self.with_value_fields(scan, range);
            projected.vars = vec![super::rows::RangeVar {
                name: name.clone(),
                definition: Some(path_range),
                columns: fields,
                value: Some(projected.columns[0].column.clone()),
            }];
            scan = projected;
        } else if let Some(var) = scan.vars.first_mut() {
            var.columns = scan.columns.clone();
        }
        self.temp_tables.push(WithName {
            name: name.clone(),
            definition: path_range,
            rows: scan,
            recursion: None,
        });
        StatementPlan::Table {
            name,
            schema,
            plan,
            every: Every::OnChange,
            immediate: false,
            enabled: None,
        }
    }

    fn check_held_columns(&mut self, list: &ast::ColumnList, instance: Option<usize>) {
        for def in list.column_defs() {
            let Some(options) = def.options() else {
                continue;
            };
            let channel = crate::data::column_syntax(Some(&options), &mut Vec::new()).channel;
            if channel.is_empty() {
                continue;
            }
            let message = format!(
                "A column of a table with a schedule takes only a description among its options, not {}",
                channel.iter().map(|(name,_)|format!("`{name}`")).collect::<Vec<_>>().join(" or ")
            );
            let (at, message) = self.check_span(instance, options.range(), message);
            self.report(at, message).help(
                "set the title and the options of a channel in the channel function of a mark",
            );
        }
    }

    /// The temporary table `name` with a schedule, of the statement `create`, whose schedule
    /// is `schedule`, or `None` after an error of its `OPTIONS`. The query of the statement is the
    /// plan of the table, with the columns of its column list, and the statements after it
    /// read the rows that the table holds, by its stand-in.
    fn scheduled_table(
        &mut self,
        create: &ast::CreateTableStmt,
        name: String,
        path_range: TextRange,
        schedule: Option<Schedule>,
    ) -> StatementPlan {
        let range = create.syntax().text_range();
        if create.or_replace() || create.if_not_exists() {
            self.error(
                range,
                "a table with a schedule takes no OR REPLACE and no IF NOT EXISTS: it is the \
                 one table of its name",
            );
        }
        let Some(list) = create.column_list() else {
            self.error(
                path_range,
                format!(
                    "a table with a schedule takes its columns, as in `CREATE TABLE {name} \
                     (x INT64) OPTIONS (every = 16) AS (...)`: a statement reads \
                     `avenger.previous.{name}` before the statement of the table ran"
                ),
            );
            return StatementPlan::Definition;
        };
        let mut columns = column_list_with(&list, &mut self.diagnostics, |ty| {
            self.type_args.state_type(&self.aliases, ty)
        });
        self.check_held_columns(&list, None);
        for column in &mut columns {
            column.channel.clear();
        }
        let Some(query) = create.query() else {
            self.error(
                range,
                "a table with a schedule takes AS and a query, which gives its rows at each tick",
            );
            return StatementPlan::Definition;
        };
        let statement = self.statement;
        let Some(table) = (self
            .scheduled
            .iter()
            .find(|table| table.statement == statement))
        .cloned() else {
            return StatementPlan::Definition;
        };
        // Register the table's stand-in before planning its query so a self-read
        // `FROM buf` resolves and is caught by DAG cycle detection with a clear hint.
        let held = self.scan_rows(
            table.now.clone(),
            &table.options,
            name.clone(),
            path_range,
            path_range,
        );
        self.temp_tables.push(WithName {
            name: name.clone(),
            definition: path_range,
            rows: held,
            recursion: None,
        });
        let rows = self.query(&query);
        let rows = self.typed_columns(rows, &columns, range);
        let plan = match super::rows::finish(&mut self.qualifiers, rows) {
            Ok(Some(plan)) => plan,
            Ok(None) => return StatementPlan::Definition,
            Err(error) => {
                self.datafusion_error(range, error);
                return StatementPlan::Definition;
            }
        };
        match schedule {
            Some(schedule) => StatementPlan::Table {
                name,
                schema: table.now.schema(),
                plan,
                every: schedule.every,
                immediate: schedule.immediate,
                enabled: schedule.enabled,
            },
            None => StatementPlan::Definition,
        }
    }

    /// The placeholder of the value that the script variable `name` held when the latest tick
    /// began, when the script declares the variable: `avenger.previous.name`, read at `range`.
    pub(super) fn previous_variable(&mut self, name: &str, range: TextRange) -> Option<Expr> {
        let variable = self.use_variable(name, range)?;
        self.previous_reads
            .push((variable.name.clone(), range, self.instance));
        let id = format!("${}", previous_placeholder(&variable.name));
        Some(Self::variable_read(id, &variable.ty))
    }

    /// The rows of the empty table of `columns`, or `None` with an error at `range`.
    fn empty_table(&mut self, columns: &[ColumnDef], range: TextRange) -> Option<Rows> {
        let exprs: Vec<Expr> = (columns.iter())
            .map(|column| {
                let ty = column.field.data_type().clone();
                cast(Expr::Literal(ScalarValue::Null, None), ty).alias(column.field.name())
            })
            .collect();
        let plan = LogicalPlanBuilder::empty(false)
            .project(exprs)
            .and_then(|b| b.build());
        let cols = (columns.iter())
            .map(|column| {
                let name = column.field.name();
                let options = self.column_options(name, None, &column.channel);
                Col {
                    origins: Vec::new(),
                    name: name.clone(),
                    column: Column::from_name(name),
                    definition: Some(column.range),
                    description: column.description.as_deref().map(Arc::from),
                    record: self.column_record(Some(&options), column.range),
                    open_bound: None,
                }
            })
            .collect();
        match plan {
            Ok(plan) => Some(Rows::new(plan, cols, Vec::new())),
            Err(error) => {
                self.datafusion_error(range, error);
                None
            }
        }
    }

    /// What the statement `stmt` defines in a round in which it waits for the record of a mark
    /// below it. A variable whose `DECLARE` has a type is of the type, and a temporary table
    /// with a column list is the empty table of its columns, by which the statements below read
    /// them. A variable without a type and a table without columns define no name, so their
    /// readers wait too. The statement records no mark.
    pub(super) fn wait(&mut self, stmt: &ast::Stmt) {
        let statement = self.statement;
        self.marks.retain(|mark| mark.statement != statement);
        self.facets.retain(|facet| facet.statement != statement);
        self.missing.clear();
        match stmt {
            ast::Stmt::DeclareStmt(declare) if !crate::data::declares_selection(declare) => {
                // The statement reports the errors of its options when it runs.
                let description = crate::data::description(
                    declare.options().as_ref(),
                    "a variable",
                    &mut Vec::new(),
                );
                let declared = (declare.ty())
                    .and_then(|ty| self.type_args.state_type(&self.aliases, &ty).ok())
                    .filter(|ty| !Ty::of_field(ty).is_some_and(|t| t.has_general()));
                for name in declare.names() {
                    let (Some(text), definition) = (name.text(), name.syntax().text_range()) else {
                        continue;
                    };
                    let text = self.declared_name(text);
                    if self.declared(&text) {
                        continue;
                    }
                    match &declared {
                        Some(ty) => self.variables.push(Variable {
                            id: format!("${}", variable_placeholder(&text)),
                            name: text,
                            ty: ty.clone(),
                            definition,
                            description: description.clone(),
                        }),
                        None => self.waiting_variables.push(text),
                    }
                }
            }
            // A typed table reading a stream must also wait for the mark
            // that supplies its keys. Its declared columns can unblock the view.
            ast::Stmt::CreateStreamStmt(create) => {
                if let Some(name) = create
                    .path()
                    .and_then(|p| p.names())
                    .and_then(|names| self.read_table(&names.join(".")))
                {
                    self.waiting_tables.push(name);
                }
            }
            ast::Stmt::CreateViewStmt(create) => {
                if let Some(names) = create.name_path().and_then(|p| p.names()) {
                    let name = self.created_table(names.join("."));
                    self.waiting_tables.push(name);
                }
            }
            ast::Stmt::CreateTableStmt(create) => {
                let Some(path) = create.name_path() else {
                    return;
                };
                let Some(names) = path.names() else {
                    return;
                };
                let name = self.created_table(names.join("."));
                if (self.temp_tables.iter()).any(|table| table.name.eq_ignore_ascii_case(&name)) {
                    return;
                }
                let Some(list) = create.column_list() else {
                    self.waiting_tables.push(name);
                    return;
                };
                let columns = column_list_with(&list, &mut Vec::new(), |ty| {
                    self.type_args.state_type(&self.aliases, ty)
                });
                if let Some(rows) = self.empty_table(&columns, create.syntax().text_range()) {
                    self.temp_tables.push(WithName {
                        name,
                        definition: path.syntax().text_range(),
                        rows,
                        recursion: None,
                    });
                }
            }
            _ => {}
        }
    }

    /// `rows` with the names and the types of `columns`, by place. Each column keeps the
    /// description and the record of the column of `rows` at its place, over which the
    /// description and the options of the list win.
    pub(super) fn typed_columns(
        &mut self,
        rows: Rows,
        columns: &[ColumnDef],
        range: TextRange,
    ) -> Rows {
        if rows.columns.len() != columns.len() {
            self.error(
                range,
                format!(
                    "The table has {} columns but its query has {}",
                    columns.len(),
                    rows.columns.len()
                ),
            );
            return rows.fail();
        }
        let carried: Vec<(Option<Arc<str>>, Option<usize>)> = (rows.columns.iter())
            .map(|col| (col.description.clone(), col.record))
            .collect();
        // A geometry casts from no other type, so a column of one takes a geometry or a `NULL`.
        if let Some(schema) = rows.plan.as_ref().map(|plan| plan.schema().clone()) {
            let scope = Scope::of(&rows, "CREATE TABLE");
            let mut failed = false;
            for (col, column) in rows.columns.iter().zip(columns) {
                let expr = Expr::Column(col.column.clone());
                let geometry = super::expr::is_geometry_expr(&expr, Some(schema.as_ref()));
                let null = self.type_of(&expr, scope) == Some(DataType::Null);
                if types::is_geometry(&column.field) != geometry && !null {
                    let found = (self.field_of(&expr, scope))
                        .map_or("an unknown type".to_string(), |field| {
                            types::field_name(&field)
                        });
                    self.error(
                        column.range,
                        format!(
                            "The column `{}` is {}, and its query gives {found}",
                            column.field.name(),
                            types::field_name(&column.field),
                        ),
                    );
                    failed = true;
                }
            }
            if failed {
                return rows.fail();
            }
        }
        let items = (rows.columns.iter().zip(columns))
            .map(|(col, column)| super::rows::Item::Compute {
                name: column.field.name().clone(),
                expr: {
                    let expr = Expr::Column(col.column.clone());
                    let target = column.field.data_type();
                    if types::is_geometry(&column.field) {
                        crate::library::form::as_geometry(expr)
                    } else if Ty::of_arrow(target).is_some_and(|ty| ty.has_general()) {
                        crate::library::structure::positional(expr, target.clone())
                    } else {
                        cast(expr, target.clone())
                    }
                },
                definition: Some(column.range),
            })
            .collect();
        let mut rows = self.projected(rows, items, false, false, range);
        for ((at, (description, record)), column) in carried.into_iter().enumerate().zip(columns) {
            let name = column.field.name();
            let options = self.column_options(name, None, &column.channel);
            let record = self.merged_record(&options, record, column.range);
            let col = &mut rows.columns[at];
            col.description = column.description.as_deref().map(Arc::from).or(description);
            col.record = record;
        }
        rows
    }

    /// The rows of the temporary table `names`, or of a table argument of a table function.
    pub(super) fn temp_table(&mut self, names: &[String], range: TextRange) -> Option<WithName> {
        let name = self.read_table(&names.join("."))?;
        let found = (self.temp_tables.iter().rev())
            .find(|table| table.name.eq_ignore_ascii_case(&name))
            .cloned();
        let Some(found) = found else {
            // The table of a statement that waits has no rows in this round.
            let waits = &self.waiting_tables;
            self.waited |= waits.iter().any(|table| table.eq_ignore_ascii_case(&name));
            return None;
        };
        self.read_input_view(&found.name);
        self.use_name(
            range,
            Definition::Query {
                name: found.name.clone(),
                definition: Some(found.definition),
            },
        );
        Some(found)
    }

    /// A `CREATE FUNCTION`, or a function of the module `module`.
    pub(super) fn create_function(
        &mut self,
        create: &ast::CreateFunctionStmt,
        module: Option<&InModule>,
    ) {
        let Some((mut function, existing)) = self.declare_function(create, module) else {
            return;
        };
        if module.is_none() && !self.check_function(&mut function, create) {
            return;
        }
        if let Some(existing) = existing {
            self.functions.remove(existing);
        }
        self.functions.push(function);
    }

    /// The function that `create` defines, in the module `module` or the script, before the
    /// check of its body, and the index of the function of its name that an `OR REPLACE`
    /// replaces, or `None` with an error.
    fn declare_function(
        &mut self,
        create: &ast::CreateFunctionStmt,
        module: Option<&InModule>,
    ) -> Option<(TempFunction, Option<usize>)> {
        let range = create.syntax().text_range();
        let name_path = create.name_path()?;
        let names = name_path.names()?;
        let name = names.join(".");
        let public = match (module, create.scope_kind()) {
            (Some(_), Some(CreateScope::Public)) => true,
            (Some(_), _) => false,
            (None, _) => true,
        };
        let kind = match create.function_kind() {
            ast::FunctionKind::Scalar => Kind::Scalar,
            ast::FunctionKind::Aggregate => Kind::Aggregate,
            ast::FunctionKind::Window => Kind::Window,
            ast::FunctionKind::Table => Kind::Table,
        };
        let mut generics = Generics::declare(self, create.generic_list())?;
        generics.validate_body_types(self, create.syntax())?;
        if !generics.is_empty()
            && (create.js_language().is_some() || create.wasm_language().is_some())
        {
            self.error(range, "Type parameters require a SQL body");
            return None;
        }
        let window = (create.caller_window())
            .and_then(|window| window.name())
            .and_then(|name| name.text());
        let mut params = Vec::new();
        for parameter in create
            .param_list()
            .iter()
            .flat_map(|list| list.parameters())
        {
            let param_name = parameter.name().and_then(|n| n.text())?;
            if params
                .iter()
                .any(|p: &Param| p.name.eq_ignore_ascii_case(&param_name))
            {
                self.error(
                    parameter.range(),
                    format!("Duplicate parameter {param_name}"),
                );
                return None;
            }
            let ty = match parameter.param_type() {
                Some(ast::ParamType::SelectorType(s)) => {
                    self.selector_type(&create.param_list()?, &parameter, &s, &mut generics)?
                }
                Some(ast::ParamType::OutputNameType(_)) => {
                    ParamTy::OutputName(match parameter.expr() {
                        Some(e) => Some(self.output_name(&e, true)?),
                        None => None,
                    })
                }
                Some(ast::ParamType::Type(ty)) => {
                    let external =
                        create.js_language().is_some() || create.wasm_language().is_some();
                    let resolved = if external {
                        generics.pattern(self, &ty)?
                    } else {
                        generics.open_pattern(self, &ty)?
                    };
                    ParamTy::Value(resolved)
                }
                Some(ast::ParamType::AggregateType(agg_ty)) => {
                    let inner = match agg_ty.ty() {
                        Some(ty) => {
                            let resolved = generics.pattern(self, &ty)?;
                            if generic::has_chart(&resolved) || resolved.contains_open_struct() {
                                self.error(
                                    ty.range(),
                                    "an AGGREGATE<T> parameter cannot hold a chart or open struct",
                                );
                                return None;
                            }
                            ParamTy::Value(resolved)
                        }
                        None => ParamTy::Any,
                    };
                    ParamTy::Aggregate(Box::new(inner))
                }
                Some(ast::ParamType::AnyType(_)) => ParamTy::Any,
                Some(ast::ParamType::AnyTable(_)) => ParamTy::Table,
                Some(ast::ParamType::StreamType(_)) => return None,
                None => return None,
            };
            let mut aggregate_default = None;
            let default = match parameter.expr() {
                _ if matches!(ty, ParamTy::Selector(_) | ParamTy::OutputName(_)) => None,
                Some(default) => match &ty {
                    ParamTy::Aggregate(inner) => {
                        let want = match inner.as_ref() {
                            ParamTy::Value(t) => Some(t),
                            _ => None,
                        };
                        match self.check_aggregate_default(&param_name, &default, want) {
                            Some(def) => {
                                aggregate_default = Some(def);
                                None
                            }
                            None => return None,
                        }
                    }
                    _ => match self.param_default(&default, &ty) {
                        Some(default) => Some(default),
                        None => return None,
                    },
                },
                None => None,
            };
            let options =
                crate::data::parameter_options(parameter.options().as_ref(), &mut self.diagnostics);
            if let Some((_, at)) = options.excludes.first() {
                self.error(*at, "`excludes` applies only to components and tools");
            }
            if options.values.is_some()
                && matches!(&ty, ParamTy::Value(t) if generic::symbolic(t) || t.contains_open_struct())
            {
                self.error(
                    parameter.range(),
                    "OPTIONS(values) requires a concrete parameter type",
                );
                return None;
            }
            let values = match options.values {
                Some((exprs, at)) => Some(self.param_values(
                    &exprs,
                    at,
                    &ty,
                    create.js_language().is_some() || create.wasm_language().is_some(),
                )?),
                None => None,
            };
            // A call that omits the argument takes the default, so the default is one of the
            // values, and the call needs no check.
            if let (Some(values), Some(default), Some(at)) = (&values, &default, parameter.expr()) {
                let accepted = if create.js_language().is_some() || create.wasm_language().is_some()
                {
                    avenger_sql_js_functions::constant(default)
                        .is_ok_and(|v| js_allowed(values, &v))
                } else {
                    literal_value(default).is_some_and(|default| values.contains(&default))
                };
                if !accepted {
                    self.error(at.syntax().text_range(), takes_one_of(&param_name, values));
                    return None;
                }
            }
            let alias = match (&ty, parameter.param_type()) {
                (ParamTy::Value(value), Some(ast::ParamType::Type(t)))
                    if !generic::symbolic(value) && crate::types::arrow_type(&t).is_err() =>
                {
                    Some(t.syntax().to_string())
                }
                _ => None,
            };
            params.push(Param {
                name: param_name,
                alias,
                ty,
                not_aggregate: parameter.aggregate_kw().is_some(),
                default_syntax: parameter.expr(),
                default_origin: parameter
                    .expr()
                    .filter(|_| default.is_some())
                    .map(|expr| self.origin(&expr))
                    .unwrap_or(super::pipe_if::Origin::Runtime(None)),
                default,
                aggregate_default,
                values,
            });
        }
        let table_result = if let Some(table) = create.returns_clause().and_then(|r| r.table_type())
        {
            Some(self.return_table(&params, table, &mut generics)?)
        } else {
            None
        };
        generics.check_inputs(
            self,
            params.iter().filter_map(|p| match &p.ty {
                ParamTy::Value(t) => Some(t),
                ParamTy::Aggregate(inner) => match inner.as_ref() {
                    ParamTy::Value(t) => Some(t),
                    _ => None,
                },
                ParamTy::Selector(s) => s.ty.as_ref(),
                _ => None,
            }),
        )?;
        let returns = match create.returns_clause().and_then(|r| r.ty()) {
            Some(ty) => Some(generics.pattern(self, &ty)?),
            None => None,
        };
        let body = create.function_body()?;
        let crate::data::FunctionOptions {
            libraries,
            entry_point,
            fresh,
            description,
            mark_window,
            order_by,
            mark_title,
            ..
        } = crate::data::function_options(create.options().as_ref(), &mut self.diagnostics);
        // The parameter whose argument titles a call in a mark's channel: one that takes the
        // values of the rows.
        let mark_title = match mark_title {
            Some((_, at)) if kind == Kind::Table => {
                self.error(
                    at,
                    format!(
                        "Table function {name} goes in FROM, so mark_title titles none of its calls"
                    ),
                );
                None
            }
            Some((title, at)) => {
                match params
                    .iter()
                    .find(|param| param.name.eq_ignore_ascii_case(&title))
                {
                    None => {
                        self.error(
                            at,
                            format!("mark_title names no parameter of {name}: {title}"),
                        );
                        None
                    }
                    Some(param) if param.not_aggregate => {
                        self.report(
                            at,
                            format!(
                                "mark_title names {}, a NOT AGGREGATE parameter, which takes one value for the call",
                                param.name
                            ),
                        )
                        .help("mark_title names the parameter of the values that a call plots");
                        None
                    }
                    Some(param) => Some(param.name.clone()),
                }
            }
            None => None,
        };
        let scope = module.map(|m| m.path.clone());
        let imported = (self.imports.iter()).find(|import| {
            import.scope == scope
                && matches!(&import.binds, Binds::Item { name: bound, item } if bound.eq_ignore_ascii_case(&name) && !self.aliases.type_only(&import.names,item))
        });
        if let Some(range) = imported.map(|import| import.range) {
            self.import_conflict(range, &name.to_ascii_lowercase(), Item::Function);
        }
        let module_key = module.map(|m| m.path.as_str());
        let existing = (self.functions.iter())
            .position(|f| f.module.as_deref() == module_key && f.name.eq_ignore_ascii_case(&name));
        if let Some(component) = self
            .components
            .iter()
            .find(|c| c.module.as_deref() == module_key && c.name.eq_ignore_ascii_case(&name))
        {
            self.report(
                range,
                format!("Function {name} has the name of a {}", component.noun()),
            )
            .help("give the function a name of its own");
            return None;
        }
        if existing.is_some() && create.if_not_exists() {
            return None;
        }
        if existing.is_some() && !create.or_replace() {
            let message = match module {
                Some(_) => format!(
                    "Modules do not support function overloads yet but found multiple CREATE FUNCTION statements for function {name}"
                ),
                None => format!("Function {name} already exists"),
            };
            self.error(range, message);
            return None;
        }
        let function = TempFunction {
            generics,
            types: generic::Types::new(),
            name,
            kind,
            params,
            returns,
            table_result,
            window,
            mark_window,
            order_by,
            mark_title,
            body,
            external: None,
            libraries,
            entry_point,
            fresh,
            public,
            module: module.map(|m| m.path.clone()),
            definition: module.is_none().then(|| name_path.syntax().text_range()),
            description,
            result: None,
        };
        Some((function, existing))
    }

    fn external_definition(
        &mut self,
        function: &TempFunction,
        create: &ast::CreateFunctionStmt,
    ) -> Option<External> {
        use avenger_sql_js_functions::{Definition, Parameter, ValueType};
        // Check expanded shapes also for selectors and RETURNS TABLE fields.
        fn invalid_field(ty: &DataType) -> bool {
            match ty {
                DataType::List(f) => invalid_field(f.data_type()),
                DataType::Struct(fields) => {
                    let mut names = std::collections::HashSet::new();
                    fields.iter().any(|f| {
                        f.name().is_empty()
                            || !names.insert(f.name().to_ascii_lowercase())
                            || invalid_field(f.data_type())
                    })
                }
                _ => false,
            }
        }
        let declared = create
            .param_list()?
            .parameters()
            .filter_map(|p| p.param_type())
            .flat_map(|t| t.syntax().descendants())
            .chain(
                create
                    .returns_clause()
                    .into_iter()
                    .flat_map(|r| r.syntax().descendants()),
            );
        // Validate the expanded ABI, including nested fields, once per root.
        // A well-formed type argument can disappear during alias expansion.
        for ty in declared.filter_map(ast::Type::cast).filter(|ty| {
            !ty.syntax()
                .ancestors()
                .skip(1)
                .any(|node| ast::Type::can_cast(node.kind()))
        }) {
            if self
                .aliases
                .resolve(&ty)
                .is_ok_and(|data| invalid_field(data.data_type()))
            {
                self.error(
                    ty.range(),
                    "External function structs require unique named fields",
                );
                return None;
            }
        }
        let wasm = create.wasm_language().is_some();
        let at = if wasm {
            create.wasm_language()?.syntax().text_range()
        } else {
            create.js_language()?.syntax().text_range()
        };
        let table = if function.kind == Kind::Table {
            Some(self.table_signature(function, create, at, wasm)?)
        } else {
            None
        };
        let Some(output) = table
            .as_ref()
            .map(|s| ValueType::Struct(s.outputs.clone()))
            .or_else(|| function.returns.as_ref().and_then(external_type))
        else {
            self.error(
                at,
                "An external function requires RETURNS BOOL, FLOAT64, INT64, NUMERIC, BIGNUMERIC, STRING, BYTES, DATE, TIMESTAMP, ARRAY or named STRUCT",
            );
            return None;
        };
        let mut params = Vec::new();
        for (i, (p, node)) in function
            .params
            .iter()
            .zip(create.param_list()?.parameters())
            .enumerate()
        {
            let at = node.syntax().text_range();
            if table.is_some() {
                break;
            }
            let Some(ty) = (match &p.ty {
                ParamTy::Value(ty) => external_type(ty),
                _ => None,
            }) else {
                self.error(
                    at,
                    "External function parameters require BOOL, FLOAT64, INT64, NUMERIC, BIGNUMERIC, STRING, BYTES, DATE, TIMESTAMP, ARRAY or named STRUCT",
                );
                return None;
            };
            if function.params[..i]
                .iter()
                .any(|other| other.name.eq_ignore_ascii_case(&p.name))
            {
                self.error(
                    at,
                    format!("Duplicate external function parameter {}", p.name),
                );
                return None;
            }
            if !wasm && !avenger_sql_js_functions::binding_name(&p.name) {
                self.error(at, "Expected a strict JavaScript parameter name");
                return None;
            }
            if p.not_aggregate
                && (function.kind == Kind::Scalar
                    || (function.kind == Kind::Aggregate && i + 1 != function.params.len()))
            {
                self.error(
                    at,
                    "Only the final parameter of an external aggregate can be NOT AGGREGATE",
                );
                return None;
            }
            params.push(Parameter {
                name: p.name.clone(),
                ty,
                constant: p.not_aggregate,
                allowed: p
                    .values
                    .as_ref()
                    .map(|allowed| {
                        allowed
                            .iter()
                            .map(avenger_sql_js_functions::option_bytes)
                            .collect::<datafusion::common::Result<Vec<_>>>()
                    })
                    .transpose()
                    .map_err(|e| self.error(at, e.to_string()))
                    .ok()?,
            });
        }
        if table.is_none() && function.kind != Kind::Scalar && params.iter().all(|p| p.constant) {
            self.error(
                at,
                "External aggregates and windows require a row parameter",
            );
            return None;
        }
        if wasm {
            let file = function.body.wasm_file()?.literal()?;
            let at = file.syntax().text_range();
            let path = file.string_value()?;
            if !function.libraries.is_empty() {
                self.error(at, "Wasm functions take no libraries");
                return None;
            }
            let artifact = match self.catalog.wasm(&path) {
                Some(Ok(m)) => m,
                Some(Err(error)) => {
                    self.error(at, format!("Wasm file {path}: {error}"));
                    return None;
                }
                None => {
                    self.error(
                        at,
                        format!("Expected a readable project-local .wasm file at {path}"),
                    );
                    return None;
                }
            };
            use avenger_sql_wasm_functions::{Definition, Instance};
            let kind = match function.kind {
                Kind::Scalar => avenger_sql_wasm_functions::Kind::Scalar,
                Kind::Window => avenger_sql_wasm_functions::Kind::Window,
                Kind::Aggregate => avenger_sql_wasm_functions::Kind::Aggregate,
                Kind::Table => avenger_sql_wasm_functions::Kind::Table,
            };
            let interface = artifact.interface();
            let entry_point = match interface.select(
                kind == avenger_sql_wasm_functions::Kind::Aggregate,
                function.entry_point.as_deref(),
            ) {
                Ok(entry) => entry.to_owned(),
                Err(e) => {
                    self.error(at, format!("{path}: {e}"));
                    return None;
                }
            };
            let functions = match Definition::signatures(interface, kind, &entry_point) {
                Ok(signatures) => signatures,
                Err(e) => {
                    self.error(at, e.to_string());
                    return None;
                }
            };
            let def = Definition {
                entry_point,
                functions,
                kind,
                instance: if function.fresh {
                    Instance::Fresh
                } else {
                    Instance::Reuse
                },
                name: function.name.clone(),
                module: function.module.clone(),
                params,
                output,
                path,
                digest: interface.digest,
                artifact: Some(artifact),
                table,
                order_required: match function.order_by {
                    Need::Allowed => None,
                    Need::Required => Some(true),
                    Need::Forbidden => Some(false),
                },
            };
            if let Err(e) = def.validate() {
                self.error(at, format!("{} with {}: {e}", def.name, def.path));
                return None;
            }
            return Some(External::Wasm(Arc::new(def)));
        }
        let file = function.body.js_file();
        let literal = if let Some(file) = &file {
            file.literal()?
        } else {
            function.body.js_inline()?.literal()?
        };
        let at = literal.syntax().text_range();
        let decoded = literal.decoded_string()?;
        let file = file.map(|_| decoded.text.clone());
        let source = match &file {
            Some(path) => match self.catalog.javascript(path) {
                Some(source) => source.to_owned(),
                None => {
                    self.error(
                        at,
                        "AS FILE requires a readable JavaScript module in this project",
                    );
                    return None;
                }
            },
            None => decoded.text.clone(),
        };
        if source.len() > avenger_sql_js_functions::SOURCE_LIMIT {
            self.error(at, "JavaScript source exceeds 256 KiB");
            return None;
        }
        let def = Definition {
            name: function.name.clone(),
            module: function.module.clone(),
            params,
            output,
            origin: match file {
                Some(path) => avenger_sql_js_functions::Source::File(path),
                None if function.libraries.is_empty() => avenger_sql_js_functions::Source::Inline,
                None => avenger_sql_js_functions::Source::Pending(function.libraries.clone()),
            },
            source: source.into(),
            kind: match function.kind {
                Kind::Window => avenger_sql_js_functions::Kind::Window,
                Kind::Scalar => avenger_sql_js_functions::Kind::Scalar,
                Kind::Aggregate => avenger_sql_js_functions::Kind::Aggregate,
                Kind::Table => avenger_sql_js_functions::Kind::Table,
            },
            table,
            layouts: vec![],
            order_required: match function.order_by {
                Need::Allowed => None,
                Need::Required => Some(true),
                Need::Forbidden => Some(false),
            },
        };
        def.validate()
            .map_err(|e| self.error(at, e.to_string()))
            .ok()?;
        #[cfg(not(target_arch = "wasm32"))]
        match avenger_sql_js_functions_analysis::check(&def) {
            Ok(unused) => {
                for request in unused {
                    self.warnings.push(super::Diagnostic::new(at,format!("Unused JavaScript library {request}. Remove it to avoid fetching the package.")));
                }
            }
            Err(e) => {
                if let avenger_sql_js_functions::Source::File(file) = &def.origin {
                    self.error(
                        at,
                        format!("JavaScript in {file} at byte {}: {}", e.offset, e.message),
                    );
                } else {
                    self.error(
                        decoded.spans.get(e.offset).copied().unwrap_or(at),
                        format!("JavaScript: {}", e.message),
                    );
                }
                return None;
            }
        }
        #[cfg(target_arch = "wasm32")]
        self.warnings.push(super::Diagnostic::new(
            at,
            "SQL checked. JavaScript syntax is unchecked in the browser.",
        ));
        Some(External::Js(Arc::new(def)))
    }

    /// Plans the body of `function`, which `create` defines, once for its errors, the model, and
    /// the type of its result, unless a parameter of any type or a table makes the body plan at
    /// each call. False when the body has errors.
    fn check_function(
        &mut self,
        function: &mut TempFunction,
        create: &ast::CreateFunctionStmt,
    ) -> bool {
        let range = create.syntax().text_range();
        let kind = function.kind;
        if create.js_language().is_some() || create.wasm_language().is_some() {
            let Some(def) = self.external_definition(function, create) else {
                return false;
            };
            if kind != Kind::Table {
                function.result = Some(def.output().arrow());
            }
            function.external = Some(def);
            return true;
        }
        // The scope of the body, whose columns are the parameters that take values, for an
        // editor. A table function plans its body only where a query calls it.
        let input: Vec<super::model::Column> = (create.param_list().iter())
            .flat_map(|list| list.parameters())
            .zip(&function.params)
            .filter_map(|(parameter, param)| {
                let ty = match &param.ty {
                    ParamTy::Value(ty) => {
                        (!generic::symbolic(ty) && !ty.contains_open_struct()).then(|| ty.arrow())
                    }
                    ParamTy::Any => None,
                    ParamTy::Aggregate(inner) => match inner.as_ref() {
                        ParamTy::Value(ty)
                            if !generic::symbolic(ty) && !ty.contains_open_struct() =>
                        {
                            Some(ty.arrow())
                        }
                        _ => None,
                    },
                    ParamTy::Table | ParamTy::Selector(_) | ParamTy::OutputName(_) => return None,
                };
                Some(super::model::Column {
                    name: param.name.clone(),
                    qualifiers: Vec::new(),
                    definition: parameter.name().map(|name| name.syntax().text_range()),
                    ty,
                    description: None,
                })
            })
            .collect();
        let body = function.body.syntax().text_range();
        let reads_parameters = !input.is_empty();
        self.model.operators.push(super::model::OperatorScope {
            range: body,
            input,
            range_variables: Vec::new(),
            output: Vec::new(),
            queries: self.queries_in_scope(),
            outer: Vec::new(),
            outer_range_variables: Vec::new(),
        });
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, FUNCTION_BODY);
        let scope = match kind {
            Kind::Aggregate => scope.aggregates(),
            Kind::Window => scope.windows(),
            _ => scope,
        };
        // The body reads its parameters, which the pass binds when it plans the body.
        self.model.places.push(super::model::Place {
            range: body,
            kind: PlaceKind::Body,
            columns: reads_parameters,
            aggregates: scope.aggregates,
            windows: scope.windows,
            match_recognize: None,
            expected: None,
        });
        // The body, with each parameter of a type, planned once for its errors and the model. A
        // function with a parameter of any type or a table plans its body at each call.
        if !function.generics.is_empty() {
            return true;
        }
        let typed: Option<Vec<(String, Field)>> = (function.params.iter())
            .map(|param| match &param.ty {
                ParamTy::Value(ty) if !ty.contains_open_struct() => {
                    Some((param.name.clone(), ty.field("")))
                }
                ParamTy::Aggregate(inner) => match inner.as_ref() {
                    ParamTy::Value(ty) if !generic::symbolic(ty) && !ty.contains_open_struct() => {
                        Some((param.name.clone(), ty.field("")))
                    }
                    _ => None,
                },
                ParamTy::Value(_)
                | ParamTy::Any
                | ParamTy::Table
                | ParamTy::Selector(_)
                | ParamTy::OutputName(_) => None,
            })
            .collect();
        if let Some(typed) = typed {
            // A definition check has no actual arguments. Discard the trial if a
            // guard depends on a formal, including inside a forwarded call.
            if !self.conditional_bodies {
                return self.check_typed_body(function, typed, scope, range);
            }
            let mut trial = self.clone();
            trial.deferred = None;
            trial.static_args = typed
                .iter()
                .map(|(name, _)| {
                    (
                        name.clone(),
                        match kind {
                            Kind::Table | Kind::Scalar => super::pipe_if::Origin::Formal,
                            _ => super::pipe_if::Origin::Runtime(None),
                        },
                    )
                })
                .collect();
            let mut checked = function.clone();
            let ok = trial.check_typed_body(&mut checked, typed, scope, range);
            if let Some(end) = trial.deferred {
                // Keep errors that predate the unknown schema, never the trial's bindings.
                let start = self.diagnostics.len();
                self.diagnostics
                    .extend(trial.diagnostics.into_iter().take(end).skip(start));
                return self.diagnostics.len() == start;
            }
            trial.static_args = std::mem::take(&mut self.static_args);
            trial.deferred = self.deferred;
            *self = trial;
            *function = checked;
            return ok;
        }
        true
    }

    fn check_typed_body(
        &mut self,
        function: &mut TempFunction,
        typed: Vec<(String, Field)>,
        scope: Scope,
        range: TextRange,
    ) -> bool {
        let kind = function.kind;
        {
            self.planned_bodies.extend(function.definition);
            match kind {
                // A parameter of a table function is a query parameter of its body, which a
                // `LIMIT` takes.
                Kind::Table => {
                    let Some(query) = self.body_query(function, range) else {
                        return false;
                    };
                    let bindings = (typed.into_iter())
                        .map(|(name, ty)| {
                            let id = format!("${name}");
                            let field = Arc::new(ty.with_name(id.clone()));
                            let placeholder = Placeholder::new_with_field(id, Some(field));
                            (name, Expr::Placeholder(placeholder))
                        })
                        .collect();
                    let errors = self.diagnostics.len();
                    self.plan_table_body(
                        function,
                        &query,
                        bindings,
                        Vec::new(),
                        Vec::new(),
                        Columns::default(),
                    );
                    if self.diagnostics.len() > errors {
                        return false;
                    }
                }
                Kind::Scalar | Kind::Aggregate => {
                    // A `NOT AGGREGATE` parameter is a placeholder, one value for the call, which
                    // a place that takes one, as the percentile of `PERCENTILE_CONT`, takes.
                    let mut placeholder_aggs = Vec::new();
                    let args = (function.params.iter().zip(typed))
                        .map(|(param, (name, ty))| {
                            if let ParamTy::Aggregate(inner) = &param.ty {
                                let inner_ty = match inner.as_ref() {
                                    ParamTy::Value(t) => Some(t),
                                    _ => None,
                                };
                                placeholder_aggs.push(
                                    super::aggregate_params::BoundAggregateParam {
                                        name: name.clone(),
                                        expr: Some(
                                            super::aggregate_params::placeholder_aggregate_expr(
                                                inner_ty,
                                            ),
                                        ),
                                        hidden_cols: Vec::new(),
                                        definition: function.definition.unwrap_or(range),
                                    },
                                );
                                return crate::library::form::cast_to_field(
                                    Expr::Literal(ScalarValue::Null, None),
                                    &ty,
                                );
                            }
                            match param.not_aggregate {
                                true => {
                                    let id = format!("${name}");
                                    let field = Arc::new(ty.with_name(id.clone()));
                                    Expr::Placeholder(Placeholder::new_with_field(id, Some(field)))
                                }
                                false => crate::library::form::cast_to_field(
                                    Expr::Literal(ScalarValue::Null, None),
                                    &ty,
                                ),
                            }
                        })
                        .collect();
                    let saved = std::mem::replace(&mut self.defining, true);
                    let saved_aggs =
                        std::mem::replace(&mut self.aggregate_params, placeholder_aggs);
                    let planned =
                        self.body(function, args, Vec::new(), Vec::new(), Vec::new(), scope);
                    self.aggregate_params = saved_aggs;
                    self.defining = saved;
                    let Some(planned) = planned else {
                        return false;
                    };
                    function.result = self.type_of(&planned, scope);
                }
                Kind::Window => {
                    // A parameter of each row is a column of the rows of the call, so a place
                    // that takes one value for the call, as the offset of `LAG`, rejects it. A
                    // `NOT AGGREGATE` parameter is a placeholder, one value for the call.
                    let fields: Vec<Field> = (function.params.iter().zip(&typed))
                        .filter(|(param, _)| !param.not_aggregate)
                        .map(|(_, (name, ty))| ty.clone().with_name(name.clone()))
                        .collect();
                    let Ok(rows) =
                        DFSchema::from_unqualified_fields(fields.into(), Default::default())
                    else {
                        return false;
                    };
                    let args = (function.params.iter().zip(typed))
                        .map(|(param, (name, ty))| match param.not_aggregate {
                            true => {
                                let id = format!("${name}");
                                let field = Arc::new(ty.with_name(id.clone()));
                                Expr::Placeholder(Placeholder::new_with_field(id, Some(field)))
                            }
                            false => Expr::Column(Column::new_unqualified(name)),
                        })
                        .collect();
                    let scope = Scope::constant(&rows, FUNCTION_BODY).windows();
                    // The window of a call with an order, so that the body's calls that need
                    // one plan here, and a call without one reports them.
                    let caller = CallerWindow {
                        interval_order: false,
                        name: function.window.clone().unwrap_or_default(),
                        partition: Vec::new(),
                        order: vec![datafusion::logical_expr::SortExpr::new(
                            Expr::Literal(ScalarValue::Int64(Some(0)), None),
                            true,
                            false,
                        )],
                        at_create: true,
                    };
                    let saved = self.caller_window.replace(caller);
                    let defining = std::mem::replace(&mut self.defining, true);
                    let planned =
                        self.body(function, args, Vec::new(), Vec::new(), Vec::new(), scope);
                    self.defining = defining;
                    self.caller_window = saved;
                    let Some(planned) = planned else {
                        return false;
                    };
                    function.result = self.type_of(&planned, scope);
                }
            }
        }
        true
    }

    /// The temporary function or the module function that a call names, in the scope of the
    /// body that the pass plans.
    pub(super) fn temp_function(&self, names: &[String]) -> Option<TempFunction> {
        self.in_scope(&self.functions, names).one().cloned()
    }

    /// The function that a call names at `range`, as [`Pass::temp_function`] finds it, or `Err`
    /// after the error of a name that imports of all items of more than one module bind.
    pub(super) fn scope_function(
        &mut self,
        names: &[String],
        range: TextRange,
    ) -> Result<Option<TempFunction>, ()> {
        match self.in_scope(&self.functions, names) {
            Found::One(function) => Ok(Some(function.clone())),
            Found::Missing => Ok(None),
            Found::Ambiguous(modules) => {
                self.ambiguous(names, Item::Function, &modules, range);
                Err(())
            }
        }
    }

    /// The Rust-implemented standard-module built-in (a tool in `avenger.tools` or a widget
    /// control in `avenger.controls`) that `names` resolves to in the current scope, if any.
    pub(super) fn imported_builtin(
        &self,
        names: &[String],
    ) -> Option<&'static standard::StandardBuiltin> {
        self.in_scope(standard::BUILTINS, names).one()
    }

    /// The Rust-implemented standard-module built-in that `names` resolves to at `range`, or
    /// `Err` after reporting an ambiguity across wildcard imports.
    pub(super) fn scope_builtin(
        &mut self,
        names: &[String],
        range: TextRange,
    ) -> Result<Option<&'static standard::StandardBuiltin>, ()> {
        match self.in_scope(standard::BUILTINS, names) {
            Found::One(builtin) => Ok(Some(builtin)),
            Found::Missing => Ok(None),
            Found::Ambiguous(modules) => {
                self.ambiguous(names, Item::Function, &modules, range);
                Err(())
            }
        }
    }

    /// The library [`Function`](crate::library::Function) descriptor for an imported standard
    /// built-in named `names`, if any.
    pub(super) fn imported_builtin_function(
        &self,
        names: &[String],
    ) -> Option<&crate::library::Function> {
        let builtin = self.imported_builtin(names)?;
        self.library.standard_builtin(
            &builtin
                .module
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>(),
            builtin.name,
        )
    }

    /// The [`Definition`] of a Rust-implemented standard-module built-in, carrying its defining
    /// module path so hover and navigation identify it cleanly.
    pub(super) fn builtin_definition(&self, builtin: &standard::StandardBuiltin) -> Definition {
        let role = self
            .library
            .standard_builtin(
                &builtin
                    .module
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect::<Vec<_>>(),
                builtin.name,
            )
            .map_or(FunctionRole::Scalar, |f| f.role());
        Definition::Function {
            name: builtin.name.to_string(),
            role,
            definition: None,
            description: None,
            mark_window: None,
            mark_title: None,
            item: Some(ModuleItem {
                module: builtin.module.iter().map(|s| (*s).to_string()).collect(),
                name: builtin.name.to_string(),
            }),
        }
    }

    /// The paths that calls write for the functions that the scope of the body that the pass
    /// plans reads, such as `f` and `m.f`.
    pub(super) fn function_paths(&self) -> Vec<String> {
        let scope = self.module_context.last().map(String::as_str);
        let bare =
            (self.bound_names(&self.functions, scope, false).into_iter()).map(|(name, _)| name);
        let qualified = self.scope_imports().flat_map(|import| {
            let Binds::Module(alias) = &import.binds else {
                return Vec::new();
            };
            (self
                .bound_names(&self.functions, Some(&import.key), true)
                .into_iter())
            .map(|(name, _)| format!("{alias}.{name}"))
            .collect()
        });
        bare.chain(qualified).collect()
    }

    /// The constant of a module at `names` that a name reads at `range`, in the scope of the body
    /// that the pass plans, or `Err` after the error of a name that imports of all items of more
    /// than one module bind.
    pub(super) fn scope_constant(
        &mut self,
        names: &[String],
        range: TextRange,
    ) -> Result<Option<Constant>, ()> {
        match self.in_scope(&self.constants, names) {
            Found::One(constant) => Ok(Some(constant.clone())),
            Found::Missing => Ok(None),
            Found::Ambiguous(modules) => {
                self.ambiguous(names, Item::Constant, &modules, range);
                Err(())
            }
        }
    }

    /// Reports at `range` that imports of all of the items of `modules` bind the name `names`
    /// to functions or constants, as `what` says.
    fn ambiguous(&mut self, names: &[String], what: Item, modules: &[String], range: TextRange) {
        let name = names.join(".");
        let kind = match what {
            Item::Function => "Function",
            Item::Constant => "Constant",
        };
        let listed = (modules.iter())
            .map(|module| format!("`{module}`"))
            .collect::<Vec<_>>()
            .join(" and ");
        self.report(
            range,
            format!("{kind} name {name} is ambiguous: the imports of all of the items of {listed} bind it"),
        )
        .help(format!(
            "import the one to read by its name, as `IMPORT MODULE {}.{name}`",
            modules[0]
        ));
    }

    /// The imports of the scope of the body that the pass plans: of the innermost module whose
    /// body it plans, or of the script.
    fn scope_imports(&self) -> impl Iterator<Item = &ScopeImport> {
        let scope = self.module_context.last();
        (self.imports.iter()).filter(move |import| import.scope.as_ref() == scope)
    }

    /// The path of the module of the import `key`, as the import writes it, or `None` for the
    /// script and for a module that the pass analyzes on its own.
    pub(super) fn module_of_key(&self, key: Option<&str>) -> Option<&[String]> {
        let key = key?;
        let import = (self.imports.iter()).find(|import| import.key == key)?;
        Some(&import.names)
    }

    /// The item of `items` at the path `names`, in the scope of the body that the pass plans:
    /// the innermost module whose body it plans, or the script. The path is the name of an item
    /// that the scope binds, as [`Pass::bound_names`] lists them, or the alias of an import of a module
    /// and the name that the module gives its importers.
    pub(super) fn in_scope<'i, T: ScopeItem>(
        &self,
        items: &'i [T],
        names: &[String],
    ) -> Found<'i, T> {
        let scope = self.module_context.last().map(String::as_str);
        let path = names.join(".");
        let own = (items.iter()).find(|item| {
            item.module_key() == scope && item.item_name().eq_ignore_ascii_case(&path)
        });
        if let Some(own) = own {
            return Found::One(own);
        }
        let (bound, name) = match names {
            [name] => (self.bound_names(items, scope, false), name.clone()),
            [alias, rest @ ..] => {
                let alias = alias.to_ascii_lowercase();
                let import = self
                    .scope_imports()
                    .find(|import| matches!(&import.binds, Binds::Module(name) if *name == alias));
                let Some(import) = import else {
                    return Found::Missing;
                };
                let bound = self.bound_names(items, Some(&import.key), true);
                (bound, rest.join("."))
            }
            [] => return Found::Missing,
        };
        let mut found: Vec<(&T, String)> = Vec::new();
        for (bound_name, (item, via)) in bound {
            if !bound_name.eq_ignore_ascii_case(&name) {
                continue;
            }
            let same = |other: &&T| {
                other.item_name().eq_ignore_ascii_case(item.item_name())
                    && same_module(
                        self.module_of_key(other.module_key()),
                        self.module_of_key(item.module_key()),
                    )
            };
            if !found.iter().any(|(other, _)| same(other)) {
                found.push((item, via));
            }
        }
        match found.as_slice() {
            [] => Found::Missing,
            [(one, _)] => Found::One(one),
            _ => Found::Ambiguous(found.into_iter().map(|(_, via)| via).collect()),
        }
    }

    /// The names that the scope `scope` binds to items of `items`, a module's import key or
    /// `None` for the script, with each item and the path of the module of the import that
    /// binds it, as the import writes it. Highest first: the scope's own items, the names that
    /// its imports of one item bind, and the names that its imports of all of a module's items
    /// bind, which a name of a higher level hides. With `outside`, these are the names that the
    /// module gives its importers: its public items and the names of its public imports, which
    /// read the modules that those import in turn.
    fn bound_names<'i, T: ScopeItem>(
        &self,
        items: &'i [T],
        scope: Option<&str>,
        outside: bool,
    ) -> Vec<(String, (&'i T, String))> {
        let own_module = self.module_of_key(scope).map(|names| names.join("."));
        let mut bound: Vec<(String, (&'i T, String))> = (items.iter())
            .filter(|item| item.module_key() == scope && (!outside || item.is_public()))
            .map(|item| {
                let via = own_module.clone().unwrap_or_default();
                (item.item_name().to_string(), (item, via))
            })
            .collect();
        let imports: Vec<&ScopeImport> = (self.imports.iter())
            .filter(|import| {
                import.schema.is_empty()
                    && import.scope.as_deref() == scope
                    && (!outside || import.public)
            })
            .collect();
        for import in &imports {
            let Binds::Item { name, item } = &import.binds else {
                continue;
            };
            let [item] = item.as_slice() else { continue };
            let given = self.bound_names(items, Some(&import.key), true);
            bound.extend(
                (given.into_iter())
                    .filter(|(given, _)| given.eq_ignore_ascii_case(item))
                    .map(|(_, (found, _))| (name.clone(), (found, import.module()))),
            );
        }
        // The imports of all items, then the prelude's, each below the names above it.
        for prelude in [false, true] {
            let higher: Vec<String> = (bound.iter())
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect();
            for import in &imports {
                let level = match import.binds {
                    Binds::All => false,
                    Binds::Prelude => true,
                    Binds::Module(_) | Binds::Item { .. } => continue,
                };
                if level != prelude {
                    continue;
                }
                let given = self.bound_names(items, Some(&import.key), true);
                bound.extend(
                    (given.into_iter())
                        .filter(|(name, _)| !higher.contains(&name.to_ascii_lowercase()))
                        .map(|(name, (found, _))| (name, (found, import.module()))),
                );
            }
        }
        bound
    }

    /// Why the scope of the body that the pass plans does not read the function or the constant
    /// at `names` (`what`) when an item of another scope is there, for the help of the error
    /// of an unknown name.
    pub(super) fn hidden(&self, names: &[String], what: Item) -> Option<String> {
        let scope = self.module_context.last();
        let (verb, items) = match what {
            Item::Function => ("call", "functions"),
            Item::Constant => ("read", "constants"),
        };
        // A call names a function, component, or tool.
        let exists = |module: Option<&String>, name: &str| match what {
            Item::Function => {
                (self.functions.iter())
                    .any(|f| f.module.as_ref() == module && f.name.eq_ignore_ascii_case(name))
                    || (self.components.iter())
                        .any(|c| c.module.as_ref() == module && c.name.eq_ignore_ascii_case(name))
            }
            Item::Constant => (self.constants.iter())
                .any(|c| Some(&c.module) == module && c.name.eq_ignore_ascii_case(name)),
        };
        let import_of = |scope: Option<&String>, alias: &str| {
            (self.imports.iter()).find(|import| {
                import.scope.as_ref() == scope
                    && matches!(&import.binds, Binds::Module(name) if name.eq_ignore_ascii_case(alias))
            })
        };
        // A private item of a module whose items an import of the scope binds.
        if let [name] = names {
            let private = (self.imports.iter()).find(|import| {
                import.scope.as_ref() == scope
                    && match &import.binds {
                        Binds::All => exists(Some(&import.key), name),
                        Binds::Item { name: bound, item } => {
                            bound.eq_ignore_ascii_case(name)
                                && matches!(item.as_slice(),[one] if exists(Some(&import.key),one))
                        }
                        Binds::Module(_) | Binds::Prelude => false,
                    }
            });
            if let Some(import) = private {
                return Some(format!(
                    "`{name}` is private to the module `{}`",
                    import.module()
                ));
            }
        }
        if let [first, rest @ ..] = names {
            if let Some(import) = (!rest.is_empty())
                .then(|| import_of(scope, first))
                .flatten()
            {
                // A private item of an import, or an item of an import of an import.
                if exists(Some(&import.key), &rest.join(".")) {
                    return Some(format!(
                        "`{}` is private to the module `{}`",
                        rest.join("."),
                        import.module()
                    ));
                }
                if let [second, inner @ ..] = rest {
                    if let Some(nested) = (!inner.is_empty())
                        .then(|| import_of(Some(&import.key), second))
                        .flatten()
                    {
                        return Some(format!(
                            "the imports of `{first}` are its own: import `{}` to {verb} `{second}.{}`",
                            nested.module(),
                            inner.join(".")
                        ));
                    }
                }
            }
            // A module's own item, written with its module's name.
            if let Some(key) = scope {
                let own = (self.imports.iter()).find(|import| &import.key == key);
                let named = own.is_some_and(|import| {
                    import
                        .alias()
                        .is_some_and(|alias| alias.eq_ignore_ascii_case(first))
                        || (import.names.last())
                            .is_some_and(|last| last.eq_ignore_ascii_case(first))
                });
                if named && !rest.is_empty() && exists(Some(key), &rest.join(".")) {
                    return Some(format!(
                        "a module's function {verb}s its module's {items} by their names alone, as `{}`",
                        rest.join(".")
                    ));
                }
            }
        }
        // An item of the script or of another module, which a module's body does not read.
        let path = names.join(".");
        let elsewhere = match what {
            Item::Function => (self.functions.iter()).any(|f| {
                f.module.as_ref() != scope
                    && !f.module.as_deref().is_some_and(standard::is_key)
                    && f.name.eq_ignore_ascii_case(&path)
            }),
            Item::Constant => (self.constants.iter())
                .any(|c| Some(&c.module) != scope && c.name.eq_ignore_ascii_case(&path)),
        };
        let imported_elsewhere = names.len() > 1
            && (self.imports.iter()).any(|import| {
                import.scope.as_ref() != scope
                    && import
                        .alias()
                        .is_some_and(|alias| alias.eq_ignore_ascii_case(&names[0]))
            });
        (scope.is_some() && (elsewhere || imported_elsewhere)).then(|| {
            "a module's function reads only its module, the public items of its imports, and the library"
                .to_string()
        })
    }

    // Resolve guards in the definition's scope while the caller still owns
    // the aggregate frame and its depth. Aggregate parameters are runtime values.
    fn reads_group_rows(&self, function: &TempFunction) -> bool {
        let body = function.body.syntax();
        body.descendants().any(|node| {
            if node.kind() != avenger_sql_syntax::SyntaxKind::GROUP_ROWS_SOURCE {
                return false;
            }
            if !node.ancestors().any(|n| ast::PipeIf::can_cast(n.kind())) {
                return true;
            }
            let mut pass = self.clone();
            pass.static_args.clear();
            let bindings = function
                .params
                .iter()
                .map(|p| (p.name.clone(), Expr::Literal(ScalarValue::Null, None)))
                .collect();
            pass.in_body(function, bindings, Vec::new(), Vec::new(), |pass| {
                pass.selected(body, &node)
            })
        })
    }

    /// The plan of the body of `function`, of a scalar or an aggregate function, with its
    /// parameters bound to `args`, in the caller's `scope`, which the body reads only for the types
    /// of the arguments and its permission of aggregates.
    fn body(
        &mut self,
        function: &TempFunction,
        args: Vec<Expr>,
        hidden: Vec<(String, Expr)>,
        records: Vec<(String, usize)>,
        bounds: Vec<(String, Ty)>,
        scope: Scope,
    ) -> Option<Expr> {
        let expr = function.body.expr()?;
        let bindings: Vec<(String, Expr)> = (function.params.iter().zip(args))
            .map(|(param, arg)| (param.name.clone(), arg))
            .collect();
        let body_scope = Scope {
            columns: &[],
            vars: &[],
            ..scope
        };
        // The `GROUP ROWS` of an aggregate function's body is the rows of the call, with a column
        // for each aggregate parameter.
        let rows = match function.kind {
            Kind::Aggregate => {
                let params = (function.params.iter().zip(&bindings))
                    .filter(|(param, _)| {
                        !param.not_aggregate && !matches!(param.ty, ParamTy::Aggregate(_))
                    })
                    .map(|(_, binding)| binding.clone())
                    .collect();
                self.begin_body_rows(
                    self.reads_group_rows(function),
                    params,
                    hidden,
                    scope,
                    Some(FUNCTION_BODY),
                )
            }
            _ => None,
        };
        let planned = self.with_body_rows(rows, |pass| {
            pass.in_body(function, bindings, records, bounds, |pass| {
                pass.expr(&expr, body_scope)
            })
        })?;
        let Some(returns) = &function.returns else {
            return Some(planned);
        };
        let found = self.observed_ty(&planned, scope)?;
        if coercion(&found, matches!(planned, Expr::Literal(..)), returns).is_none() {
            self.error(
                expr.syntax().text_range(),
                format!(
                    "Function declared to return {returns} but the function body produces incompatible type {found}"
                ),
            );
            return None;
        }
        self.coerce_to(planned, returns, scope)
    }

    /// The result of `plan` in the body of `function`: its parameters bound to `bindings`, without
    /// the scopes of the enclosing queries, and in its module, whose names a call reads first.
    fn in_body<R>(
        &mut self,
        function: &TempFunction,
        bindings: Vec<(String, Expr)>,
        records: Vec<(String, usize)>,
        bounds: Vec<(String, Ty)>,
        plan: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let old_types = std::mem::replace(
            &mut self.type_args,
            function.generics.scope(&function.types),
        );
        let saved_columns = std::mem::take(&mut self.table_columns);
        let saved_params = std::mem::replace(&mut self.params, bindings);
        let saved_bounds = std::mem::replace(&mut self.param_bounds, bounds);
        let saved_with = std::mem::take(&mut self.with_names);
        let saved_records = std::mem::replace(&mut self.param_records, records);
        let saved_outers = std::mem::take(&mut self.outers);
        self.bodies += 1;
        let result = match &function.module {
            Some(module) => {
                self.module_context.push(module.clone());
                let result = self.in_module(plan);
                self.module_context.pop();
                result
            }
            None => plan(self),
        };
        self.bodies -= 1;
        self.outers = saved_outers;
        self.params = saved_params;
        self.param_bounds = saved_bounds;
        self.table_columns = saved_columns;
        self.type_args = old_types;
        self.with_names = saved_with;
        self.param_records = saved_records;
        result
    }

    /// The result of `plan`, which plans the code of a module, apart from the script that imports
    /// it: the code reads the tables of the catalog, and not the script's pipe `WITH` names, its
    /// temporary tables, or the tables that the statements of a data script define, before or
    /// after the statement that plans the code.
    pub(super) fn in_module<R>(&mut self, plan: impl FnOnce(&mut Self) -> R) -> R {
        let saved = (
            // A variable or selection of the caller must never hide a module constant.
            std::mem::take(&mut self.variables),
            std::mem::take(&mut self.waiting_variables),
            std::mem::take(&mut self.selections),
            std::mem::take(&mut self.with_names),
            std::mem::take(&mut self.temp_tables),
            std::mem::take(&mut self.data_tables),
            std::mem::take(&mut self.later_tables),
        );
        let result = plan(self);
        (
            self.variables,
            self.waiting_variables,
            self.selections,
            self.with_names,
            self.temp_tables,
            self.data_tables,
            self.later_tables,
        ) = saved;
        result
    }

    /// The argument of the parameter `name` of the body of the function that the pass inlines.
    pub(super) fn param_arg(&self, name: &str) -> Option<Expr> {
        (self.params.iter())
            .find(|(param, _)| param.eq_ignore_ascii_case(name))
            .map(|(_, arg)| arg.clone())
    }

    /// The open-struct bound of the parameter `name` of the body being inlined, if any.
    pub(super) fn param_bound(&self, name: &str) -> Option<Ty> {
        (self.param_bounds.iter())
            .find(|(param, _)| param.eq_ignore_ascii_case(name))
            .map(|(_, bound)| bound.clone())
    }

    /// The default of a parameter of the type `ty`: a literal, as GoogleSQL takes one, an array or
    /// a struct of literals, or a cast of one, in the parameter's type, or `None` with an error.
    pub(super) fn param_default(&mut self, default: &ast::Expr, ty: &ParamTy) -> Option<Expr> {
        fn literal(expr: &Expr) -> bool {
            match expr {
                Expr::Literal(..) => true,
                Expr::Cast(cast) => literal(&cast.expr),
                Expr::TryCast(cast) => literal(&cast.expr),
                Expr::Negative(expr) => literal(expr),
                // An array or a struct literal, which the analysis plans as a constructor.
                Expr::ScalarFunction(function) => {
                    matches!(function.name(), "make_array" | "struct" | "named_struct")
                        && function.args.iter().all(literal)
                }
                _ => false,
            }
        }
        let range = default.syntax().text_range();
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "a parameter's default");
        let value = self.expr(default, scope)?;
        if !literal(&value) {
            self.error(range, "Function parameter default value must be a literal");
            return None;
        }
        match ty {
            ParamTy::Value(want) if want.contains_open_struct() => {
                if matches!(value, Expr::Literal(ScalarValue::Null, None)) {
                    Some(value)
                } else {
                    self.error(
                        range,
                        "Open STRUCT<..., ...> parameters only accept DEFAULT NULL",
                    );
                    None
                }
            }
            ParamTy::Value(want) if generic::symbolic(want) => Some(value),
            ParamTy::Value(want) => {
                let found = self
                    .type_of(&value, scope)
                    .and_then(|ty| crate::library::observed_type(&value, &ty))?;
                if self
                    .call_input(&value, Some(default), scope)?
                    .cost(want)
                    .is_none()
                {
                    self.error(
                        range,
                        format!(
                            "Default argument value does not match the argument type. Got: {found}, expected: {want}"
                        ),
                    );
                    return None;
                }
                let mut value = value;
                self.contextual_literal(default.clone(), &found, want, &mut value, range)?;
                self.coerce_to(value, want, scope)
            }
            ParamTy::Any => Some(value),
            // The validation pass reports the default of a table.
            ParamTy::Table
            | ParamTy::Selector(_)
            | ParamTy::OutputName(_)
            | ParamTy::Aggregate(_) => None,
        }
    }

    /// The `values` of a parameter of the type `ty`, the elements `exprs` of the option's value at
    /// `at`, in the parameter's type, or `None` with an error: literals, none of them `NULL`, and
    /// none twice.
    fn param_values(
        &mut self,
        exprs: &[ast::Expr],
        at: TextRange,
        ty: &ParamTy,
        js: bool,
    ) -> Option<Vec<ScalarValue>> {
        let want = match ty {
            ParamTy::Value(want) => want,
            ParamTy::Any => {
                self.error(
                    at,
                    "Option values belongs to a parameter of a type, not of ANY TYPE",
                );
                return None;
            }
            ParamTy::Table
            | ParamTy::Selector(_)
            | ParamTy::OutputName(_)
            | ParamTy::Aggregate(_) => {
                self.error(
                    at,
                    "Option values belongs to a parameter of a value, not of a table",
                );
                return None;
            }
        };
        if exprs.is_empty() {
            self.error(at, "Option values takes one value or more");
            return None;
        }
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "a parameter's values");
        let mut values: Vec<ScalarValue> = Vec::new();
        for expr in exprs {
            let range = expr.syntax().text_range();
            let planned = self.expr(expr, scope)?;
            let found = self
                .type_of(&planned, scope)
                .and_then(|ty| Ty::of_arrow(&ty))?;
            if coercion(&found, true, want).is_none() {
                self.error(
                    range,
                    format!("A value of the option values is of type {found}, not {want}"),
                );
                return None;
            }
            let coerced = self.coerce_to(planned, want, scope)?;
            let Some(value) = (if js {
                avenger_sql_js_functions::constant(&coerced).ok()
            } else {
                literal_value(&coerced)
            }) else {
                self.error(range, "A value of the option values is a literal");
                return None;
            };
            if value.is_null() {
                self.error(range, "The option values takes no NULL");
                return None;
            }
            if (js && js_allowed(&values, &value)) || (!js && values.contains(&value)) {
                self.error(
                    range,
                    format!("The option values takes {} twice", value_text(&value)),
                );
                return None;
            }
            values.push(value);
        }
        Some(values)
    }

    /// The arguments of a call of `function`, by the place or the name of each parameter, with
    /// `None` for an omitted argument of a parameter with a default, or `None` with an error.
    fn bind<T: Clone>(
        &mut self,
        function: &TempFunction,
        args: Vec<(Option<String>, T, TextRange)>,
        range: TextRange,
    ) -> Option<Vec<Option<(T, TextRange)>>> {
        let slots = function.params.iter().map(Param::slot).collect::<Vec<_>>();
        let labels = args.iter().map(|(n, ..)| n.as_deref()).collect::<Vec<_>>();
        let binding = crate::library::binding::bind(&slots, &labels, false)
            .map_err(|e| {
                self.error(
                    e.argument().map_or(range, |i| args[i].2),
                    e.message(&function.name, &slots, &labels),
                );
            })
            .ok()?;
        let mut bound = vec![None; slots.len()];
        for ((_, value, at), slot) in args.into_iter().zip(binding.slots) {
            bound[slot] = Some((value, at));
        }
        Some(bound)
    }

    /// A call of the temporary scalar or aggregate function `function`.
    pub(super) fn call_temp(
        &mut self,
        function: TempFunction,
        call: &ast::CallExpr,
        scope: Scope,
        name_range: TextRange,
    ) -> Option<Expr> {
        let range = call.syntax().text_range();
        let function = if let Some(key) = function.module.clone() {
            if !self.resolve_member(Item::Function, &key, &function.name, name_range) {
                return None;
            }
            // Resolution checks the declaration and installs its typed external body.
            self.functions
                .iter()
                .find(|f| {
                    f.module == function.module && f.name.eq_ignore_ascii_case(&function.name)
                })?
                .clone()
        } else {
            function
        };
        let definition = self.function_definition(&function);
        self.use_name(name_range, definition);
        self.planned_bodies.extend(function.definition);
        if function.kind == Kind::Table {
            self.error(
                range,
                format!("Table-valued function {} goes in FROM", function.name),
            );
            return None;
        }
        if let Some(condition) = call.arg_list().and_then(|list| list.call_where()) {
            let at = condition.syntax().text_range();
            match function.kind {
                Kind::Scalar => {
                    self.error(
                        at,
                        "WHERE in arguments is not supported on scalar functions",
                    );
                }
                Kind::Aggregate => {
                    self.report(
                        at,
                        format!(
                            "Aggregate function {} is a SQL function, so it takes no WHERE modifier",
                            function.name
                        ),
                    )
                    .help("a pipe WHERE before the AGGREGATE selects the rows of each of its aggregates, as `|> WHERE condition |> AGGREGATE f(x)`");
                }
                Kind::Window | Kind::Table => {
                    self.error(
                        at,
                        "WHERE modifier is not supported for non-aggregate function calls",
                    );
                }
            }
            return None;
        }
        let external_aggregate = function.external.is_some() && function.kind == Kind::Aggregate;
        if external_aggregate && !self.match_recognize.is_empty() {
            self.error(range, "External aggregates cannot run in MATCH_RECOGNIZE");
            return None;
        }
        // A call of a SQL function passes its arguments to the body, which takes none of the
        // clauses of an aggregate's arguments.
        let clause = call.arg_list().and_then(|list| {
            [
                (list.distinct_kw().map(|kw| kw.text_range()), "DISTINCT"),
                (
                    list.null_treatment()
                        .filter(|_| !external_aggregate)
                        .map(|nulls| nulls.syntax().text_range()),
                    "IGNORE NULLS or RESPECT NULLS",
                ),
                (
                    list.order_by().map(|order| order.syntax().text_range()),
                    "ORDER BY in its arguments",
                ),
                (
                    list.having_clause()
                        .map(|having| having.syntax().text_range()),
                    "HAVING MAX or HAVING MIN",
                ),
                (
                    list.call_limit().map(|limit| limit.syntax().text_range()),
                    "LIMIT in its arguments",
                ),
            ]
            .into_iter()
            .find_map(|(at, clause)| Some((at?, clause)))
        });
        if let Some((at, clause)) = clause {
            let kind = match function.kind {
                Kind::Aggregate => "Aggregate function",
                _ => "Function",
            };
            self.error(
                at,
                format!(
                    "{kind} {} is a SQL function, so it takes no {clause}",
                    function.name
                ),
            );
            return None;
        }
        if function.kind == Kind::Aggregate && !scope.aggregates {
            self.error(
                range,
                format!(
                    "Aggregate function {} not allowed in {}",
                    function.name, scope.clause
                ),
            );
            return None;
        }
        let over = call.over_clause();
        // In a mark's channel, a call without `OVER` takes the function's window of a mark call.
        let in_mark = scope.marked && self.categories.is_none();
        let mark_window = (function.mark_window.clone()).filter(|_| in_mark && over.is_none());
        match (function.kind, &over) {
            (Kind::Window, None) if mark_window.is_none() => {
                let help = match &function.mark_window {
                    Some(window) => format!(
                        "outside a mark's channel, the OVER of a call gives the rows that it reads, as `{}(...) OVER (PARTITION BY ... ORDER BY ...)`; its mark_window, {window}, is the window of a call in a mark's channel",
                        function.name
                    ),
                    None => format!(
                        "the OVER of a call gives the rows that it reads, as `{}(...) OVER (PARTITION BY ... ORDER BY ...)`",
                        function.name
                    ),
                };
                self.report(
                    range,
                    format!("Window function {} takes OVER", function.name),
                )
                .help(help);
                return None;
            }
            (Kind::Aggregate, Some(over)) if function.external.is_some() => {
                self.error(
                    over.syntax().text_range(),
                    "External aggregate functions take no OVER",
                );
                return None;
            }
            (Kind::Scalar, Some(over)) => {
                self.error(
                    over.syntax().text_range(),
                    format!(
                        "Function {} is not a window function, so it takes no OVER",
                        function.name
                    ),
                );
                return None;
            }
            _ => {}
        }
        if function.kind == Kind::Window && !scope.windows {
            self.error(
                range,
                format!(
                    "Analytic function {} not allowed in {}",
                    function.name, scope.clause
                ),
            );
            return None;
        }
        if function
            .params
            .iter()
            .any(|p| matches!(p.ty, ParamTy::Aggregate(_)))
        {
            return self.call_with_aggregate_params(function, call, scope, range, over);
        }
        let arg_scope = match function.kind {
            Kind::Aggregate => scope.arguments(),
            // The arguments of a window function are values of each row of the call, as the
            // arguments of a window function of the library are.
            Kind::Window if self.categories.is_some() || (scope.marked && scope.aggregates) => {
                scope.arguments().aggregates()
            }
            Kind::Window => scope.arguments(),
            _ => scope,
        };
        // The arguments of an aggregate or a window function are a place of their own, as those of
        // the library's are, where columns stand by themselves in an item of `|> AGGREGATE`.
        if let (Kind::Aggregate | Kind::Window, Some(list)) = (function.kind, call.arg_list()) {
            if let Some(receiver) = call.receiver() {
                self.place(receiver.range(), PlaceKind::Argument, &arg_scope, None);
            }
            self.place(
                list.syntax().text_range(),
                PlaceKind::Argument,
                &arg_scope,
                None,
            );
        }
        let mut originals = Vec::new();
        let mut args = Vec::new();
        // The records that the arguments make, which the call checks after its body, and not
        // those of the calls inside the arguments, which those calls check.
        let mut made = Vec::new();
        // The string literal of each argument, by the argument's range.
        let mut strings: Vec<(TextRange, Option<TextRange>)> = Vec::new();
        for argument in call.arg_list().iter().flat_map(|list| list.arguments()) {
            let at = argument.syntax().text_range();
            let (name, expr) = match &argument {
                ast::Argument::LambdaArg(arg) => {
                    self.unexpected_lambda(arg);
                    return None;
                }
                ast::Argument::Arg(arg) if arg.replacement_path().is_some() => {
                    self.error(
                        at,
                        "Argument aliases require the built-in REPLACE_FIELDS or ARRAY_ZIP function",
                    );
                    return None;
                }
                ast::Argument::Arg(arg) => (None, arg.expr()),
                ast::Argument::NamedArg(arg) => (arg.name_ref().and_then(|n| n.text()), arg.expr()),
                _ => {
                    self.error(at, format!("{} takes no TABLE argument", function.name));
                    return None;
                }
            };
            let expr = expr?;
            originals.push((at, expr.clone()));
            strings.push((at, super::expr::string_literal(&expr)));
            // The record of the argument, before its coercion, which would hide its channel
            // function.
            let planned = (self.expr(&expr, arg_scope)).and_then(|planned| {
                let first = self.records.len();
                let (value, record) =
                    self.argument_record(&function.name, &expr, planned, arg_scope)?;
                made.extend((record >= first).then_some(record));
                Some((value, record))
            });
            args.push((name, planned, at));
        }
        let args: Vec<(Option<String>, (Expr, usize), TextRange)> = (args.into_iter())
            .map(|(name, planned, at)| Some((name, planned?, at)))
            .collect::<Option<_>>()?;
        let bound = self.bind(&function, args, range)?;
        let mut function = function;
        if !function.generics.is_empty() {
            let mut evidence = Evidence::default();
            for (arg, p) in bound.iter().zip(&function.params) {
                if let (Some(((value, _), at)), ParamTy::Value(t)) = (arg, &p.ty) {
                    if generic::symbolic(t) {
                        let syntax = originals.iter().find(|(pos, _)| pos == at).map(|(_, e)| e);
                        let input = self.call_input(value, syntax, arg_scope)?;
                        evidence.add(self, t, input, *at)?;
                    }
                }
            }
            let types = function.generics.resolve(self, &evidence, range)?;
            for param in &mut function.params {
                if let ParamTy::Value(t) = &mut param.ty {
                    *t = generic::concrete(self, t, &types, range)?;
                }
            }
            if let Some(t) = &mut function.returns {
                *t = generic::concrete(self, t, &types, range)?;
            }
            function.types = types;
        }
        if let (Kind::Aggregate, Some(over)) = (function.kind, over.as_ref()) {
            if self.reads_group_rows(&function) {
                self.report(
                    over.syntax().text_range(),
                    format!(
                        "Function {} reads GROUP ROWS, so a call takes no OVER",
                        function.name
                    ),
                )
                .help("GROUP ROWS is the rows of the group of a call in the items of a pipe AGGREGATE, and a window is not a group");
                return None;
            }
        }

        // The frame of a window function's call is the body's to choose.
        if let Some(frame) = (over.as_ref())
            .and_then(|over| over.window_spec())
            .and_then(|spec| spec.frame())
        {
            self.report(
                frame.syntax().text_range(),
                format!("Window function {} takes no frame", function.name),
            )
            .help("the OVER of a call of a window function gives its PARTITION BY and ORDER BY, and its body chooses the frames");
            return None;
        }
        // The record of each argument, and of each parameter that the call leaves out with a `NULL`
        // default.
        let mut records = Vec::new();
        for (arg, param) in bound.iter().zip(&function.params) {
            let record = match (arg, &param.default) {
                (Some(((_, record), _)), _) => *record,
                (None, Some(default)) if super::records::null_value(default) => {
                    self.null_record(&function.name, range)
                }
                (None, _) => continue,
            };
            records.push((param.name.clone(), record));
        }
        let bound: Vec<Option<(Expr, TextRange)>> = (bound.into_iter())
            .map(|arg| arg.map(|((value, _), at)| (value, at)))
            .collect();
        let captures = bound
            .iter()
            .zip(&function.params)
            .filter_map(|(v, p)| Some((p.name.clone(), v.as_ref()?.1)))
            .collect();
        // Each argument in the type of its parameter.
        let mut origins = Vec::new();
        let mut values = Vec::new();
        let mut param_bounds = Vec::new();
        let mut types = Vec::new();
        // The one-value arguments that the call's result checks against their parameters' values.
        let mut guards: Vec<(Expr, &Param)> = Vec::new();
        for (arg, param) in bound.into_iter().zip(&function.params) {
            // An omitted argument takes the parameter's default, a literal of its type.
            let (value, at, given) = match arg {
                Some((value, at)) => (value, at, true),
                None => (param.default.clone().expect("a default"), range, false),
            };
            let origin = if function.kind != Kind::Scalar {
                super::pipe_if::Origin::Runtime(None)
            } else if let Some((_, original)) = originals.iter().find(|(span, _)| *span == at) {
                self.argument_origin(original, at)
            } else {
                param.default_origin
            };
            origins.push((param.name.clone(), origin));
            let syntax = originals.iter().find(|(pos, _)| *pos == at).map(|(_, e)| e);
            let syntax = if given {
                syntax
            } else {
                param.default_syntax.as_ref()
            };
            let input = self.call_input(&value, syntax, arg_scope)?;
            let found = input.ty.clone();
            types.push(super::CallArgument {
                slot: types.len(),
                range: given.then_some(at),
                ty: match &param.ty {
                    ParamTy::Value(t) => t.to_string(),
                    _ => found.to_string(),
                },
            });
            let value = match &param.ty {
                ParamTy::Value(want) => {
                    if input.cost(want).is_none() {
                        self.error(
                            at,
                            format!(
                                "No matching signature for function {}: unable to coerce type {found} to expected type {}",
                                function.name, param.alias.clone().unwrap_or_else(||want.to_string())
                            ),
                        );
                        return None;
                    }
                    if want.contains_open_struct() {
                        param_bounds.push((param.name.clone(), want.clone()));
                        if found == Ty::Null {
                            cast(value, want.open_null_arrow())
                        } else {
                            value
                        }
                    } else if function.external.is_some()
                        && found == *want
                        && matches!(
                            want,
                            Ty::Numeric
                                | Ty::BigNumeric
                                | Ty::Date
                                | Ty::Timestamp
                                | Ty::Bytes
                                | Ty::Array(_)
                                | Ty::Struct(_)
                        )
                    {
                        value
                    } else {
                        let mut value = value;
                        if let Some(s) = syntax {
                            self.contextual_literal(s.clone(), &found, want, &mut value, at)?;
                        }
                        self.coerce_to(value, want, arg_scope)?
                    }
                }
                ParamTy::Any => {
                    if let Some(bound) = syntax.and_then(|s| self.expr_open_bound(s, arg_scope)) {
                        param_bounds.push((param.name.clone(), bound));
                    }
                    value
                }
                ParamTy::Table
                | ParamTy::Selector(_)
                | ParamTy::OutputName(_)
                | ParamTy::Aggregate(_) => {
                    self.error(at, format!("{} takes no table", function.name));
                    return None;
                }
            };
            if param.not_aggregate
                && given
                && !one_value(&value)
                && !(function.external.is_some()
                    && avenger_sql_js_functions::constant(&value).is_ok())
            {
                self.error(
                    at,
                    format!(
                        "The argument {} of {} takes one value for the call: a literal, an array of literals, a variable, or a query parameter",
                        param.name, function.name
                    ),
                );
                return None;
            }
            // An argument outside the parameter's values: a literal is an error of the call, and
            // any other value fails the query when it runs. A one-value argument stays in the
            // body as it is, where a place that takes one value reads it, and the call's result
            // checks it.
            let value = match (&param.values, given) {
                (Some(allowed), true) if function.external.is_some() => {
                    if let Ok(v) = avenger_sql_js_functions::constant(&value) {
                        if !js_allowed(allowed, &v) {
                            self.error(at, takes_one_of(&param.name, allowed));
                            return None;
                        }
                        if let Some((_, Some(range))) = strings.iter().find(|(arg, _)| *arg == at) {
                            self.model.enum_values.push(EnumValue {
                                range: *range,
                                param: param.name.clone(),
                            });
                        }
                    }
                    value
                }
                (Some(allowed), true) => {
                    match self.literal_in(&value, allowed, param, at, &strings)? {
                        true => value,
                        false if param.not_aggregate => {
                            guards.push((value.clone(), param));
                            value
                        }
                        false => values_guard(value.clone(), allowed, &param.name, value),
                    }
                }
                _ => value,
            };
            values.push(value);
        }
        if self.call_depth > 32 {
            self.error(
                range,
                format!("The calls of {} recur too deeply", function.name),
            );
            return None;
        }
        // The window of a window function's call, in the caller's scope, which its body reads by
        // its name. Another function's body reads no window of a call.
        let caller = match (function.kind, &over) {
            (Kind::Window, Some(over)) => {
                let clause = Over::Required {
                    order_by: function.order_by,
                    frame: false,
                };
                let mut window = self.over(over, &function.name, clause, scope)?;
                // A window of a mark call takes its default order for each window call of the
                // body, so that the body reads one window, which the printer of the stages writes.
                if lifting::names_mark_window(&window.partition) {
                    window.order.push(lifting::mark_default_order());
                }
                Some(CallerWindow {
                    interval_order: window.interval_order,
                    name: function.window.clone().unwrap_or_default(),
                    partition: window.partition,
                    order: window.order,
                    at_create: false,
                })
            }
            (Kind::Window, None) => Some(CallerWindow {
                interval_order: false,
                name: function.window.clone().unwrap_or_default(),
                partition: vec![lifting::mark_window(
                    mark_window.as_deref().unwrap_or_default(),
                )],
                order: vec![lifting::mark_default_order()],
                at_create: false,
            }),
            _ => None,
        };
        if let Some(def) = &function.external {
            let (partition, order) = caller.map(|w| (w.partition, w.order)).unwrap_or_default();
            let respect = external_aggregate
                && call
                    .arg_list()
                    .and_then(|list| list.null_treatment())
                    .is_some_and(|nulls| nulls.ignore_kw().is_none());
            let mut body = match def {
                External::Js(d) => d.expression(values, partition, order, respect),
                External::Wasm(d) => d.expression(values, partition, order, respect),
            };
            self.check_records(&made);
            for (arg, param) in guards {
                body = values_guard(
                    arg,
                    param.values.as_deref().unwrap_or_default(),
                    &param.name,
                    body,
                );
            }
            let result = types::googlesql_name(&def.output().arrow());
            self.model.calls.push(CallForm {
                range,
                form: super::CallSignature::Bound {
                    name: function.name.clone(),
                    definition: function.definition,
                    module: function.module.clone(),
                    arguments: types,
                    result,
                    columns: Vec::new(),
                },
                index: None,
            });
            return Some(body);
        }
        let body_scope = match caller {
            Some(_) => Scope {
                aggregates: false,
                windows: true,
                marked: false,
                ..scope
            },
            None => Scope {
                aggregates: function.kind == Kind::Aggregate,
                windows: false,
                marked: false,
                ..scope
            },
        };
        // Remember the caller's clause before entering the function.
        let clause = self.mr_correlated_clause().or(self.capture_clause);
        let saved_clause = std::mem::replace(&mut self.capture_clause, clause);
        let saved_captures = std::mem::replace(&mut self.captures, captures);
        let saved_error = self.capture_error.take();
        // A body is not in the clause of a `MATCH_RECOGNIZE` that calls it, as in GoogleSQL.
        let frames = std::mem::take(&mut self.match_recognize);
        let saved_window = std::mem::replace(&mut self.caller_window, caller);
        self.call_depth += 1;
        let prefix = format!("In {}: ", function.name);
        // A module's function is on the stack of the items that resolve while its body plans at
        // a call, so that a call of a function of any type that reaches it again is a cycle.
        let member = self.member_index(&function);
        self.resolving.extend(member);
        let body = self.inlined(&prefix, range, |pass| {
            let saved = std::mem::replace(&mut pass.static_args, origins);
            let result = pass.body(
                &function,
                values,
                Vec::new(),
                records,
                param_bounds,
                body_scope,
            );
            pass.static_args = saved;
            result
        });
        if member.is_some() {
            self.resolving.pop();
        }
        self.call_depth -= 1;
        self.caller_window = saved_window;
        self.match_recognize = frames;
        self.capture_clause = saved_clause;
        self.captures = saved_captures;
        if let Some((index, at)) = std::mem::replace(&mut self.capture_error, saved_error) {
            // A forwarded parameter has a range in the enclosing function,
            // possibly in a different module. Translate at each call boundary.
            let forwarded = call
                .arg_list()
                .into_iter()
                .flat_map(|list| list.arguments())
                .find(|arg| arg.syntax().text_range() == at)
                .and_then(|arg| match arg {
                    ast::Argument::Arg(arg) => arg.expr(),
                    ast::Argument::NamedArg(arg) => arg.expr(),
                    _ => None,
                })
                .and_then(|expr| match expr {
                    ast::Expr::PathExpr(path) => path.path()?.name_refs().next()?.text(),
                    _ => None,
                });
            if let Some((_, caller)) = self.captures.iter().find(|(param, _)| {
                forwarded
                    .as_ref()
                    .is_some_and(|name| param.eq_ignore_ascii_case(name))
            }) {
                self.capture_error = Some((index, *caller));
            } else if let Some(diagnostic) = self.diagnostics.get_mut(index) {
                diagnostic.range = at;
            }
        }
        let mut body = body?;
        self.check_records(&made);
        for (arg, param) in guards {
            let allowed = param.values.as_deref().unwrap_or_default();
            body = values_guard(arg, allowed, &param.name, body);
        }
        let result = self
            .type_of(&body, scope)
            .map(|ty| types::googlesql_name(&ty))
            .unwrap_or_default();
        self.model.calls.push(CallForm {
            range,
            form: super::CallSignature::Bound {
                name: function.name.clone(),
                definition: function.definition,
                module: function.module.clone(),
                arguments: types,
                result,
                columns: Vec::new(),
            },
            index: None,
        });
        Some(body)
    }

    /// Plans a call of a `CREATE AGGREGATE FUNCTION` that declares one or more `AGGREGATE<T>`
    /// parameters. Raw arguments are bound first so `AGGREGATE<T>` arguments can be planned in an
    /// aggregate scope while ordinary parameters remain in row-argument scope.
    fn call_with_aggregate_params(
        &mut self,
        function: TempFunction,
        call: &ast::CallExpr,
        scope: Scope,
        range: TextRange,
        over: Option<ast::OverClause>,
    ) -> Option<Expr> {
        let reads_rows = self.reads_group_rows(&function);
        if let Some(over) = over.as_ref() {
            if reads_rows {
                self.report(
                    over.syntax().text_range(),
                    format!(
                        "Function {} reads GROUP ROWS, so a call takes no OVER",
                        function.name
                    ),
                )
                .help("GROUP ROWS is the rows of the group of a call in the items of a pipe AGGREGATE, and a window is not a group");
                return None;
            }
        }
        let arg_scope = scope.arguments();
        let agg_scope = Scope {
            windows: false,
            groups: None,
            having_inputs: None,
            marked: false,
            raster_cell: true,
            ..scope.aggregates()
        };
        if let Some(list) = call.arg_list() {
            if let Some(receiver) = call.receiver() {
                self.place(receiver.range(), PlaceKind::Argument, &arg_scope, None);
            }
            self.place(
                list.syntax().text_range(),
                PlaceKind::Argument,
                &arg_scope,
                None,
            );
        }
        let mut raw_args: Vec<(Option<String>, ast::Expr, TextRange)> = Vec::new();
        for argument in call.arg_list().iter().flat_map(|list| list.arguments()) {
            let at = argument.syntax().text_range();
            let (name, expr) = match &argument {
                ast::Argument::LambdaArg(arg) => {
                    self.unexpected_lambda(arg);
                    return None;
                }
                ast::Argument::Arg(arg) if arg.replacement_path().is_some() => {
                    self.error(
                        at,
                        "Argument aliases require the built-in REPLACE_FIELDS or ARRAY_ZIP function",
                    );
                    return None;
                }
                ast::Argument::Arg(arg) => (None, arg.expr()),
                ast::Argument::NamedArg(arg) => (arg.name_ref().and_then(|n| n.text()), arg.expr()),
                _ => {
                    self.error(at, format!("{} takes no TABLE argument", function.name));
                    return None;
                }
            };
            raw_args.push((name, expr?, at));
        }
        let bound = self.bind(&function, raw_args, range)?;
        let mut function = function;
        let mut evidence = Evidence::default();
        let mut made = Vec::new();
        let mut records = Vec::new();
        let mut param_bounds = Vec::new();
        let mut hidden_columns: Vec<(String, Expr)> = Vec::new();
        let mut bound_aggs: Vec<(
            usize,
            super::aggregate_params::BoundAggregateParam,
            Option<Ty>,
        )> = Vec::new();
        let mut planned_regular: Vec<(usize, Expr, Option<ast::Expr>, TextRange, bool)> =
            Vec::new();
        let mut placeholder_values =
            vec![Expr::Literal(ScalarValue::Null, None); function.params.len()];

        let def_range = function.definition.unwrap_or(range);
        for (index, (arg, param)) in bound.into_iter().zip(&function.params).enumerate() {
            if let ParamTy::Aggregate(inner) = &param.ty {
                let (want_ty, is_generic) = match inner.as_ref() {
                    ParamTy::Value(t) => (Some(t), generic::symbolic(t)),
                    _ => (None, false),
                };
                let (bound_agg, extracted, found_ty, ev_at) = if let Some((expr_ast, at)) = arg {
                    let allow_null = matches!(
                        param.aggregate_default,
                        Some(super::aggregate_params::AggregateDefault::Null)
                    );
                    if reads_rows {
                        let (b, ext, f) = self.bind_aggregate_arg(
                            &param.name,
                            index,
                            def_range,
                            &expr_ast,
                            agg_scope,
                            want_ty,
                            is_generic,
                            allow_null,
                        )?;
                        (b, ext, f, at)
                    } else if allow_null
                        && matches!(&expr_ast, ast::Expr::Literal(lit) if lit.kind() == Some(ast::LiteralKind::Null))
                    {
                        (
                            super::aggregate_params::BoundAggregateParam {
                                name: param.name.clone(),
                                expr: None,
                                hidden_cols: Vec::new(),
                                definition: def_range,
                            },
                            Vec::new(),
                            None,
                            at,
                        )
                    } else {
                        let planned = self.expr(&expr_ast, agg_scope)?;
                        if datafusion::logical_expr::utils::find_aggregate_exprs([&planned])
                            .is_empty()
                        {
                            self.error(
                                at,
                                format!(
                                    "`{}` expects an aggregate expression such as `COUNT(*)` or `AVG(x)`",
                                    param.name
                                ),
                            );
                            return None;
                        }
                        let found = self.observed_ty(&planned, agg_scope)?;
                        let planned = match (want_ty, is_generic) {
                            (Some(want), false) => {
                                if coercion(&found, false, want).is_none() {
                                    self.error(
                                        at,
                                        format!(
                                            "`{}` expects AGGREGATE<{want}>, and the call gives {found}",
                                            param.name
                                        ),
                                    );
                                    return None;
                                }
                                if found != *want {
                                    self.coerce_to(planned, want, agg_scope)?
                                } else {
                                    planned
                                }
                            }
                            _ => planned,
                        };
                        (
                            super::aggregate_params::BoundAggregateParam {
                                name: param.name.clone(),
                                expr: Some(planned),
                                hidden_cols: Vec::new(),
                                definition: def_range,
                            },
                            Vec::new(),
                            Some(found),
                            at,
                        )
                    }
                } else {
                    match &param.aggregate_default {
                        Some(super::aggregate_params::AggregateDefault::Null) => (
                            super::aggregate_params::BoundAggregateParam {
                                name: param.name.clone(),
                                expr: None,
                                hidden_cols: Vec::new(),
                                definition: def_range,
                            },
                            Vec::new(),
                            None,
                            range,
                        ),
                        Some(super::aggregate_params::AggregateDefault::Expr(def_ast)) => {
                            let (b, f) = self.bind_aggregate_default_expr(
                                &param.name,
                                def_range,
                                def_ast,
                                want_ty,
                                is_generic,
                            )?;
                            (b, Vec::new(), f, range)
                        }
                        None => return None,
                    }
                };
                if let (Some(want), true, Some(found)) = (want_ty, is_generic, &found_ty) {
                    evidence.observe(self, want, found, None, false, ev_at)?;
                }
                hidden_columns.extend(extracted);
                bound_aggs.push((index, bound_agg, found_ty));
                continue;
            }
            let (value, at, given, syntax) = if let Some((expr_ast, at)) = arg {
                let planned = self.expr(&expr_ast, arg_scope)?;
                let first = self.records.len();
                let (value, record) =
                    self.argument_record(&function.name, &expr_ast, planned, arg_scope)?;
                made.extend((record >= first).then_some(record));
                records.push((param.name.clone(), record));
                (value, at, true, Some(expr_ast))
            } else {
                let default = param.default.clone().expect("a default");
                if super::records::null_value(&default) {
                    let record = self.null_record(&function.name, range);
                    records.push((param.name.clone(), record));
                }
                (default, range, false, param.default_syntax.clone())
            };
            if let ParamTy::Value(t) = &param.ty {
                if generic::symbolic(t) && given {
                    let input = self.call_input(&value, syntax.as_ref(), arg_scope)?;
                    evidence.add(self, t, input, at)?;
                }
            }
            planned_regular.push((index, value, syntax, at, given));
        }

        if !function.generics.is_empty() {
            let types = function.generics.resolve(self, &evidence, range)?;
            for (p_index, bound_agg, found_ty) in &mut bound_aggs {
                let ParamTy::Aggregate(inner) = &function.params[*p_index].ty else {
                    continue;
                };
                let ParamTy::Value(pattern) = inner.as_ref() else {
                    continue;
                };
                if !generic::symbolic(pattern) {
                    continue;
                }
                let target = generic::concrete(self, pattern, &types, range)?;
                if let Some(expr) = bound_agg.expr.take() {
                    let coerced = if found_ty.as_ref() != Some(&target) {
                        self.coerce_to(expr, &target, agg_scope)?
                    } else {
                        expr
                    };
                    bound_agg.expr = Some(coerced);
                }
            }
            for param in &mut function.params {
                match &mut param.ty {
                    ParamTy::Value(t) => {
                        *t = generic::concrete(self, t, &types, range)?;
                    }
                    ParamTy::Aggregate(inner) => {
                        if let ParamTy::Value(t) = inner.as_mut() {
                            *t = generic::concrete(self, t, &types, range)?;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(t) = &mut function.returns {
                *t = generic::concrete(self, t, &types, range)?;
            }
            function.types = types;
        }

        let mut arg_types = Vec::with_capacity(function.params.len());
        for (index, value, syntax, at, given) in planned_regular {
            let param = &function.params[index];
            let input = self.call_input(&value, syntax.as_ref(), arg_scope)?;
            let found = input.ty.clone();
            let coerced = match &param.ty {
                ParamTy::Value(want) => {
                    if input.cost(want).is_none() {
                        self.error(
                            at,
                            format!(
                                "No matching signature for function {}: unable to coerce type {found} to expected type {}",
                                function.name,
                                param.alias.clone().unwrap_or_else(|| want.to_string())
                            ),
                        );
                        return None;
                    }
                    if want.contains_open_struct() {
                        param_bounds.push((param.name.clone(), want.clone()));
                        if found == Ty::Null {
                            cast(value, want.open_null_arrow())
                        } else {
                            value
                        }
                    } else {
                        let mut value = value;
                        if let Some(s) = syntax {
                            self.contextual_literal(s, &found, want, &mut value, at)?;
                        }
                        self.coerce_to(value, want, arg_scope)?
                    }
                }
                ParamTy::Any => {
                    if let Some(bound) = syntax.and_then(|s| self.expr_open_bound(&s, arg_scope)) {
                        param_bounds.push((param.name.clone(), bound));
                    }
                    value
                }
                _ => value,
            };
            if param.not_aggregate && given && !one_value(&coerced) {
                self.error(
                    at,
                    format!(
                        "The argument {} of {} takes one value for the call: a literal, an array of literals, a variable, or a query parameter",
                        param.name, function.name
                    ),
                );
                return None;
            }
            placeholder_values[index] = coerced;
            arg_types.push((
                index,
                super::CallArgument {
                    slot: index,
                    range: given.then_some(at),
                    ty: match &param.ty {
                        ParamTy::Value(t) => t.to_string(),
                        _ => found.to_string(),
                    },
                },
            ));
        }
        for (index, bound_agg, found_ty) in &bound_aggs {
            let param = &function.params[*index];
            let ty_str = match &param.ty {
                ParamTy::Aggregate(inner) => match inner.as_ref() {
                    ParamTy::Value(t) => format!("AGGREGATE<{t}>"),
                    _ => found_ty.as_ref().map_or_else(
                        || "AGGREGATE<ANY TYPE>".to_string(),
                        |t| format!("AGGREGATE<{t}>"),
                    ),
                },
                _ => unreachable!(),
            };
            arg_types.push((
                *index,
                super::CallArgument {
                    slot: *index,
                    range: None,
                    ty: ty_str,
                },
            ));
            let _ = bound_agg;
        }
        arg_types.sort_by_key(|(i, _)| *i);
        let types: Vec<super::CallArgument> = arg_types.into_iter().map(|(_, t)| t).collect();

        let has_visible_rows = function
            .params
            .iter()
            .any(|p| !p.not_aggregate && !matches!(p.ty, ParamTy::Aggregate(_)));
        if reads_rows && !has_visible_rows && hidden_columns.is_empty() {
            hidden_columns.push((
                "__agg_dummy".to_string(),
                Expr::Literal(ScalarValue::Int64(Some(1)), None),
            ));
        }

        let bound_aggs: Vec<super::aggregate_params::BoundAggregateParam> =
            bound_aggs.into_iter().map(|(_, b, _)| b).collect();
        let body_scope = Scope {
            aggregates: true,
            windows: false,
            marked: false,
            ..scope
        };
        if self.call_depth > 32 {
            self.error(
                range,
                format!("The calls of {} recur too deeply", function.name),
            );
            return None;
        }
        let frames = std::mem::take(&mut self.match_recognize);
        self.call_depth += 1;
        let prefix = format!("In {}: ", function.name);
        let member = self.member_index(&function);
        self.resolving.extend(member);
        let body = self.inlined(&prefix, range, |pass| {
            let saved_aggs = std::mem::replace(&mut pass.aggregate_params, bound_aggs);
            let saved_origins = std::mem::take(&mut pass.static_args);
            let result = pass.body(
                &function,
                placeholder_values,
                hidden_columns,
                records,
                param_bounds,
                body_scope,
            );
            pass.static_args = saved_origins;
            pass.aggregate_params = saved_aggs;
            result
        });
        if member.is_some() {
            self.resolving.pop();
        }
        self.call_depth -= 1;
        self.match_recognize = frames;
        let body = body?;
        self.check_records(&made);
        let result = self
            .type_of(&body, scope)
            .map(|ty| types::googlesql_name(&ty))
            .unwrap_or_default();
        self.model.calls.push(CallForm {
            range,
            form: super::CallSignature::Bound {
                name: function.name.clone(),
                definition: function.definition,
                module: function.module.clone(),
                arguments: types,
                result,
                columns: Vec::new(),
            },
            index: None,
        });
        Some(body)
    }

    /// The rows of a call of a table function in `FROM`.
    pub(super) fn table_function(&mut self, source: &ast::TvfSource) -> Rows {
        let range = source.syntax().text_range();
        let failed = Rows::failed(Vec::new(), Vec::new());
        let Some(path) = source.path() else {
            return failed;
        };
        let Some(names) = path.names() else {
            return failed;
        };
        let Ok(function) = self.scope_function(&names, path.syntax().text_range()) else {
            return failed;
        };
        let function = function.filter(|f| f.kind == Kind::Table);
        if function.is_none() {
            if let [name] = names.as_slice() {
                if name.eq_ignore_ascii_case("stream_new") {
                    return self.stream_reader(source);
                }
                if name.eq_ignore_ascii_case("stream_merge") {
                    self.error(
                        range,
                        "STREAM_MERGE belongs in CREATE STREAM ... AS (...), STREAM_NEW(...), STREAM_REDUCE(...), or an IN stream argument",
                    );
                    return failed;
                }
                if name.eq_ignore_ascii_case("stream_changes") {
                    self.error(
                        range,
                        "STREAM_CHANGES produces a stream. Use FROM STREAM_NEW(STREAM_CHANGES(...)) here, or FROM STREAM_CHANGES(...) inside CREATE STREAM ... AS (...).",
                    );
                    return failed;
                }
                if name.eq_ignore_ascii_case("new_events") {
                    self.error(range, "NEW_EVENTS has been renamed to STREAM_NEW");
                    return failed;
                }
                if name.eq_ignore_ascii_case("merge_events") {
                    self.error(range, "MERGE_EVENTS has been renamed to STREAM_MERGE");
                    return failed;
                }
            }
        }
        if function.is_none()
            && matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case("impute"))
        {
            return self.impute_source(source, path.syntax().text_range());
        }
        let Some(function) = function else {
            self.hidden_error(
                path.syntax().text_range(),
                format!("Table-valued function not found: {}", names.join(".")),
                &names,
                Item::Function,
            );
            return failed;
        };
        let arguments: Vec<ast::Argument> = source
            .arg_list()
            .iter()
            .flat_map(|list| list.arguments())
            .collect();
        self.call_table_function(function, &path, None, arguments, source.alias(), range)
    }

    fn table_projection<'f>(
        &mut self,
        rows: Rows,
        fields: impl IntoIterator<Item = (usize, &'f String, Option<&'f Ty>, TextRange)>,
        at: TextRange,
    ) -> Option<Rows> {
        let mut items = Vec::new();
        let mut metadata = Vec::new();
        for (index, name, want, range) in fields {
            let col = &rows.columns[index];
            let Some(want) = want else {
                let mut passthrough = col.clone();
                passthrough.name = name.clone();
                metadata.push((col.description.clone(), col.record, col.origins.clone()));
                items.push(super::rows::Item::Carry(passthrough));
                continue;
            };
            let Some(found) = rows.sql_type(col) else {
                self.error(
                    range,
                    format!("Column {name} of RETURNS TABLE has an unsupported type"),
                );
                return None;
            };
            if coercion(&found, false, want).is_none() {
                self.error(
                    range,
                    format!("Column {name} of RETURNS TABLE requires {want}, found {found}"),
                );
                return None;
            }
            let Some(expr) = self.coerce_to(
                Expr::Column(col.column.clone()),
                want,
                Scope::of(&rows, "table column"),
            ) else {
                self.error(
                    range,
                    format!("Cannot convert column {name} of RETURNS TABLE to {want}"),
                );
                return None;
            };
            metadata.push((col.description.clone(), col.record, col.origins.clone()));
            items.push(super::rows::Item::Compute {
                name: name.clone(),
                expr,
                definition: col.definition,
            });
        }
        let mut rows = self.projected(rows, items, false, true, at);
        for (column, (description, record, origins)) in rows.columns.iter_mut().zip(metadata) {
            column.origins = origins;
            column.description = description;
            column.record = record;
        }
        Some(rows)
    }

    /// The rows of a call of the table function `function`, named by `path`, with `arguments`,
    /// and in a pipe `CALL`, with `input`, the pipe input, which binds the first table parameter.
    pub(super) fn call_table_function(
        &mut self,
        function: TempFunction,
        path: &ast::Path,
        input: Option<Rows>,
        arguments: Vec<ast::Argument>,
        alias: Option<ast::Alias>,
        range: TextRange,
    ) -> Rows {
        let failed = Rows::failed(Vec::new(), Vec::new());
        if input.as_ref().is_some_and(|r| r.plan.is_none()) {
            return failed;
        }
        let function = if let Some(key) = function.module.clone() {
            if !self.resolve_member(
                Item::Function,
                &key,
                &function.name,
                path.syntax().text_range(),
            ) {
                return failed;
            }
            let Some(resolved) = self.functions.iter().find(|f| {
                f.module == function.module && f.name.eq_ignore_ascii_case(&function.name)
            }) else {
                return failed;
            };
            resolved.clone()
        } else {
            function
        };
        let definition = self.function_definition(&function);
        self.use_name(path.syntax().text_range(), definition);
        self.planned_bodies.extend(function.definition);
        // The arguments: values, which read only the script's variables, and tables.
        enum Value {
            Syntax(ast::Expr),
            Expr(Expr),
            Table(Rows),
        }
        let mut args: Vec<(Option<String>, Value, TextRange)> = Vec::new();
        // The string literal of each argument, by the argument's range.
        let mut strings: Vec<(TextRange, Option<TextRange>)> = Vec::new();
        // The pipe input binds the first table parameter, in its place among the positional
        // arguments.
        let input = match input {
            Some(input) => {
                let Some(index) =
                    (function.params.iter()).position(|p| matches!(p.ty, ParamTy::Table))
                else {
                    self.error(
                        path.syntax().text_range(),
                        "Table-valued function cannot be called with pipe CALL syntax because its signature does not include a table-typed argument",
                    );
                    return failed;
                };
                Some((index, input))
            }
            None => None,
        };
        for argument in arguments {
            let at = argument.syntax().text_range();
            let (name, value) = match &argument {
                ast::Argument::LambdaArg(arg) => {
                    self.unexpected_lambda(arg);
                    return failed;
                }
                ast::Argument::Arg(arg) => (None, arg.expr().map(Ok)),
                ast::Argument::NamedArg(arg) => {
                    (arg.name_ref().and_then(|n| n.text()), arg.expr().map(Ok))
                }
                ast::Argument::TableArg(arg) => (None, arg.path().map(Err)),
                ast::Argument::NamedTableArg(arg) => {
                    (arg.name_ref().and_then(|n| n.text()), arg.path().map(Err))
                }
            };
            if name.is_none() && args.last().is_some_and(|(n, ..)| n.is_some()) {
                self.error(at, "A positional argument cannot follow a named argument");
                return failed;
            }
            let value = match value {
                Some(Ok(expr)) => {
                    strings.push((at, super::expr::string_literal(&expr)));
                    Value::Syntax(expr)
                }
                Some(Err(table)) => {
                    let Some(table_names) = table.names() else {
                        return failed;
                    };
                    let rows = self.table_rows(&table_names, table.syntax().text_range());
                    if rows.plan.is_none() {
                        return failed;
                    }
                    Value::Table(rows)
                }
                None => return failed,
            };
            args.push((name, value, at));
        }
        if let Some((index, input)) = input {
            let positional = args.iter().take_while(|(name, ..)| name.is_none()).count();
            let name = (index > positional).then(|| function.params[index].name.clone());
            args.insert(index.min(positional), (name, Value::Table(input), range));
        }
        // Bind by index, since `Value` doesn't clone cheaply.
        let indexed: Vec<(Option<String>, usize, TextRange)> = (args.iter().enumerate())
            .map(|(i, (name, _, at))| (name.clone(), i, *at))
            .collect();
        let Some(bound) = self.bind(&function, indexed, range) else {
            return failed;
        };
        let supplied = bound
            .iter()
            .map(|arg| arg.as_ref().map(|(_, at)| *at))
            .collect::<Vec<_>>();
        let mut values: Vec<Option<Value>> =
            args.into_iter().map(|(_, value, _)| Some(value)).collect();
        let mut origins = Vec::new();
        let mut bindings = Vec::new();
        let mut param_bounds = Vec::new();
        let mut tables = Vec::new();
        // The arguments that the call checks once against their parameters' values.
        let mut guards: Vec<(Expr, &Param)> = Vec::new();
        let mut columns = Columns::default();
        let mut evidence = Evidence::default();
        let mut pending = Vec::new();
        let mut invalid_selector = false;
        let mut actual_types = vec![None; function.params.len()];
        let mut arguments = bound
            .into_iter()
            .zip(&function.params)
            .enumerate()
            .collect::<Vec<_>>();
        // The relation may follow its selectors in both the declaration and the call.
        arguments.sort_by_key(|(_, (_, p))| match p.ty {
            ParamTy::Table => 0,
            ParamTy::Selector(_) | ParamTy::OutputName(_) => 1,
            _ => 2,
        });
        for (slot, (arg, param)) in arguments {
            if matches!(param.ty, ParamTy::Selector(_) | ParamTy::OutputName(_)) {
                let expr = match arg {
                    Some((i, at)) => match &values[i] {
                        Some(Value::Syntax(e)) => Some(e),
                        _ => {
                            self.error(
                                at,
                                format!("Expected a column argument for {}", param.name),
                            );
                            return failed;
                        }
                    },
                    None => None,
                };
                let binding = match &param.ty {
                    ParamTy::Selector(selector) => {
                        let Some(table) = tables
                            .iter()
                            .find(|t: &&WithName| t.name == function.params[selector.source].name)
                        else {
                            return failed;
                        };
                        let Some(binding) = self.select_fields(
                            selector,
                            &param.name,
                            &table.name,
                            &table.rows,
                            &mut evidence,
                            &function.generics,
                            expr,
                            range,
                        ) else {
                            invalid_selector = true;
                            continue;
                        };
                        binding
                    }
                    ParamTy::OutputName(default) => {
                        if let Some(e) = expr
                            .filter(|_| self.inline_depth == 0 && self.module_context.is_empty())
                        {
                            self.model.selector_scopes.push((e.range(), vec![]));
                        }
                        let name = match expr {
                            Some(e) => self.output_name(e, *default == Some(None)),
                            None => default.clone(),
                        };
                        let Some(name) = name else {
                            invalid_selector = true;
                            continue;
                        };
                        Binding::Name(name)
                    }
                    _ => unreachable!(),
                };
                columns.0.push((slot, param.name.clone(), binding));
                continue;
            }
            // An omitted argument takes the parameter's default, a literal of its type, which
            // is one of the parameter's values.
            let (value, at) = match arg {
                Some((index, at)) => (values[index].take().expect("a bound argument"), at),
                None => (
                    Value::Expr(param.default.clone().expect("a default")),
                    range,
                ),
            };
            let given = at != range;
            let syntax = match &value {
                Value::Syntax(s) => Some(s.clone()),
                _ => None,
            };
            // Only the bound parameter decides whether (FROM ...) is a
            // scalar subquery or a relation, including named arguments.
            let value = match (value, &param.ty) {
                (Value::Syntax(ast::Expr::SubqueryExpr(q)), ParamTy::Table) => {
                    let Some(query) = q.paren_query().and_then(|p| p.query()) else {
                        return failed;
                    };
                    let saved = std::mem::take(&mut self.outers);
                    let rows = self.query(&query);
                    self.outers = saved;
                    if rows.plan.is_none() {
                        return failed;
                    }
                    Value::Table(rows)
                }
                (Value::Syntax(expr), _) => {
                    let empty = DFSchema::empty();
                    let Some(v) = self.expr(
                        &expr,
                        Scope::constant(&empty, "a table function's argument"),
                    ) else {
                        return failed;
                    };
                    origins.push((param.name.clone(), self.argument_origin(&expr, at)));
                    Value::Expr(v)
                }
                (Value::Expr(default), _) => {
                    origins.push((param.name.clone(), param.default_origin));
                    Value::Expr(default)
                }
                (other, _) => other,
            };
            match (value, &param.ty) {
                (Value::Table(rows), ParamTy::Table) => {
                    // The pipe operator checks its own input before dispatch.
                    if given {
                        if let Some(at) = self.reference(&rows) {
                            self.error(at, super::recursive::CALL);
                            return failed;
                        }
                    }
                    // A table argument binds visible columns only. In particular,
                    // an UNNEST alias must not expose its struct fields by name.
                    tables.push(WithName {
                        name: param.name.clone(),
                        definition: at,
                        rows: rows.without_vars(),
                        recursion: None,
                    });
                }
                (Value::Expr(expr), ParamTy::Value(want)) => {
                    let empty = DFSchema::empty();
                    let scope = Scope::constant(&empty, "a table function's argument");
                    if generic::symbolic(want) {
                        if given {
                            let Some(input) = self.call_input(&expr, syntax.as_ref(), scope) else {
                                return failed;
                            };
                            if evidence.add(self, want, input, at).is_none() {
                                return failed;
                            }
                        }
                        pending.push((
                            param,
                            expr,
                            at,
                            syntax.or_else(|| param.default_syntax.clone()),
                        ));
                        continue;
                    }
                    let Some(value) = (if want.contains_open_struct() {
                        param_bounds.push((param.name.clone(), want.clone()));
                        self.generic_value(expr, want, at, scope, syntax.as_ref())
                    } else {
                        self.value_of_type(expr, &want.arrow(), at, scope)
                    }) else {
                        return failed;
                    };
                    if let (Some(allowed), true) = (&param.values, given) {
                        match self.literal_in(&value, allowed, param, at, &strings) {
                            Some(true) => {}
                            Some(false) => guards.push((value.clone(), param)),
                            None => return failed,
                        }
                    }
                    bindings.push((param.name.clone(), value));
                }
                (Value::Expr(expr), ParamTy::Any) => {
                    let empty = DFSchema::empty();
                    let scope = Scope::constant(&empty, "a table function's argument");
                    actual_types[slot] = self
                        .call_input(&expr, syntax.as_ref(), scope)
                        .map(|i| i.ty.to_string());
                    if let Some(bound) =
                        syntax.as_ref().and_then(|s| self.expr_open_bound(s, scope))
                    {
                        param_bounds.push((param.name.clone(), bound));
                    }
                    bindings.push((param.name.clone(), expr));
                }
                _ => {
                    self.error(
                        at,
                        format!(
                            "The argument {} of {} is of the wrong kind",
                            param.name, function.name
                        ),
                    );
                    return failed;
                }
            }
        }
        if invalid_selector {
            return failed;
        }
        let specialized;
        let function = if function.generics.is_empty() {
            &function
        } else {
            let Some(types) = function.generics.resolve(self, &evidence, range) else {
                return failed;
            };
            let mut local = function.clone();
            if self
                .specialize_table(&mut local, &mut columns, &tables, &types, range)
                .is_none()
            {
                return failed;
            }
            let empty = DFSchema::empty();
            let scope = Scope::constant(&empty, "a table function's argument");
            for (param, expr, at, syntax) in pending {
                let ParamTy::Value(pattern) = &param.ty else {
                    unreachable!()
                };
                let Some(target) = generic::concrete(self, pattern, &types, at) else {
                    return failed;
                };
                let Some(value) = self.generic_value(expr, &target, at, scope, syntax.as_ref())
                else {
                    return failed;
                };
                if target.contains_open_struct() {
                    param_bounds.push((param.name.clone(), target));
                }
                bindings.push((param.name.clone(), value));
            }
            local.types = types;
            specialized = local;
            &specialized
        };
        let mut rows = if let Some(def) = &function.external {
            let Some(rows) = self.external_table(function, def, bindings, tables, columns, range)
            else {
                return failed;
            };
            rows
        } else {
            let Some(query) = self.body_query(function, range) else {
                return failed;
            };
            // The errors of the body point at the call, and the model keeps the names of the body
            // from its definition, or from no plan for a function of a table or of any type.
            let prefix = format!("In {}: ", function.name);
            let member = self.member_index(function);
            self.resolving.extend(member);
            let rows = self.inlined(&prefix, range, |pass| {
                let saved = std::mem::replace(&mut pass.static_args, origins);
                let result =
                    pass.plan_table_body(function, &query, bindings, param_bounds, tables, columns);
                pass.static_args = saved;
                result
            });
            if member.is_some() {
                self.resolving.pop();
            }
            rows
        };
        rows.plan = match (rows.plan.take(), guards.is_empty()) {
            (Some(plan), false) => checked_once(plan, &guards),
            (plan, _) => plan,
        };
        if rows.plan.is_some() {
            let arguments = function
                .params
                .iter()
                .enumerate()
                .map(|(slot, p)| super::CallArgument {
                    slot,
                    range: supplied[slot],
                    ty: match &p.ty {
                        ParamTy::Table => "ANY TABLE".to_owned(),
                        ParamTy::Any => actual_types[slot]
                            .take()
                            .unwrap_or_else(|| "ANY TYPE".to_owned()),
                        ParamTy::Value(t) => t.to_string(),
                        ParamTy::Selector(s) => {
                            let name = if s.many { "COLUMNS" } else { "COLUMN" };
                            s.ty.as_ref()
                                .map_or_else(|| name.into(), |t| format!("{name}<{t}>"))
                        }
                        ParamTy::OutputName(_) => "COLUMN NAME".to_owned(),
                        ParamTy::Aggregate(inner) => match inner.as_ref() {
                            ParamTy::Value(t) => format!("AGGREGATE<{t}>"),
                            _ => "AGGREGATE<ANY TYPE>".to_owned(),
                        },
                    },
                })
                .collect();
            let columns = rows
                .columns
                .iter()
                .map(|col| (col.name.clone(), rows.sql_type(col).unwrap_or(Ty::Any)))
                .collect();
            self.model.calls.push(CallForm {
                range,
                index: None,
                form: super::CallSignature::Bound {
                    name: function.name.clone(),
                    definition: function.definition,
                    module: function.module.clone(),
                    arguments,
                    result: "TABLE".into(),
                    columns,
                },
            });
        }
        let alias =
            alias_name(alias).or_else(|| Some((function.name.clone(), path.syntax().text_range())));
        self.close(rows, alias, false, range)
    }

    /// Whether `value`, the argument at `at` of `param`, whose values are `allowed`, is a literal
    /// of them, which the editor marks at its string in `strings`: `Some(false)` when it is not a
    /// literal, and `None` after the error of a literal outside them.
    fn literal_in(
        &mut self,
        value: &Expr,
        allowed: &[ScalarValue],
        param: &Param,
        at: TextRange,
        strings: &[(TextRange, Option<TextRange>)],
    ) -> Option<bool> {
        let Some(literal) = literal_value(value) else {
            return Some(false);
        };
        if !allowed.contains(&literal) {
            self.error(at, takes_one_of(&param.name, allowed));
            return None;
        }
        if let Some((_, Some(range))) = strings.iter().find(|(arg, _)| *arg == at) {
            self.model.enum_values.push(EnumValue {
                range: *range,
                param: param.name.clone(),
            });
        }
        Some(true)
    }

    /// The query of the body of the table function `function`, or `None` with an error at
    /// `range`.
    fn body_query(&mut self, function: &TempFunction, range: TextRange) -> Option<ast::Query> {
        let query = match (function.body.query(), function.body.expr()) {
            (Some(query), _) => Some(query),
            (None, Some(ast::Expr::SubqueryExpr(subquery))) => {
                subquery.paren_query().and_then(|p| p.query())
            }
            _ => None,
        };
        if query.is_none() {
            self.error(range, format!("The body of {} is no query", function.name));
        }
        query
    }

    /// The rows of `query`, the body of the table function `function`, with its value
    /// parameters bound to `bindings` and its table parameters to `tables`.
    fn plan_table_body(
        &mut self,
        function: &TempFunction,
        query: &ast::Query,
        bindings: Vec<(String, Expr)>,
        param_bounds: Vec<(String, Ty)>,
        tables: Vec<WithName>,
        columns: Columns,
    ) -> Rows {
        let fields = if let Some(result) = &function.table_result {
            let Some(fields) =
                self.expand_result(result, &function.params, &tables, &columns, query.range())
            else {
                return Rows::failed(Vec::new(), Vec::new());
            };
            Some(fields)
        } else {
            None
        };
        self.in_body(function, bindings, Vec::new(), param_bounds, |pass| {
            pass.table_columns = columns;
            let saved_tables = pass.temp_tables.len();
            let mut arguments = avenger_datafusion_shared::TableArguments::default();
            for mut table in tables {
                table.rows.plan = table.rows.plan.take().map(|plan| arguments.bind(plan));
                if let Some(source) = function.params.iter().position(|p| p.name == table.name) {
                    for (index, col) in table.rows.columns.iter_mut().enumerate() {
                        col.origins.push(super::rows::InputColumn {
                            id: (pass.bodies, source, index),
                            access: super::rows::Access::Passthrough,
                        });
                    }
                }
                pass.temp_tables.push(table);
            }
            let mut rows = pass.query(query);
            pass.temp_tables.truncate(saved_tables);
            if let Some(plan) = rows.plan.take() {
                match arguments.finish(plan) {
                    Ok(plan) => rows.plan = Some(plan),
                    Err(err) => pass.datafusion_error(query.range(), err),
                }
            }
            for col in rows
                .columns
                .iter_mut()
                .chain(rows.vars.iter_mut().flat_map(|v| &mut v.columns))
            {
                col.origins.retain(|origin| origin.id.0 != pass.bodies);
                col.open_bound = None;
            }

            let Some(fields) = &fields else {
                return rows;
            };
            if rows.plan.is_none() {
                return rows;
            }
            pass.check_table_result(rows, fields, query.syntax().text_range())
                .unwrap_or_else(|| Rows::failed(Vec::new(), Vec::new()))
        })
    }

    /// Result columns must match the declaration in order.
    fn check_table_result(
        &mut self,
        rows: Rows,
        fields: &[ResultField],
        at: TextRange,
    ) -> Option<Rows> {
        if rows.columns.len() != fields.len() {
            self.error(
                at,
                format!(
                    "RETURNS TABLE declares {} columns, the query returns {}",
                    fields.len(),
                    rows.columns.len()
                ),
            );
            return None;
        }
        for (i, (field, col)) in fields.iter().zip(&rows.columns).enumerate() {
            if !field.name.eq_ignore_ascii_case(&col.name) {
                self.error(
                    field.range,
                    format!(
                        "RETURNS TABLE column {} expects {}, found {}",
                        i + 1,
                        field.name,
                        if col.name.is_empty() {
                            "an unnamed column"
                        } else {
                            &col.name
                        }
                    ),
                );
                return None;
            }
            if let ResultType::Forward(_, ty, logical) = &field.ty {
                if rows.ty(col).as_ref() != Some(ty)
                    || rows.sql_type(col).as_ref() != logical.as_ref()
                {
                    self.error(
                        field.range,
                        format!("Forwarded column {} must keep its type {ty}", field.name),
                    );
                    return None;
                }
            }
        }
        let projection = fields.iter().enumerate().map(|(i, f)| {
            (
                i,
                &f.name,
                match &f.ty {
                    ResultType::Forward(..) => None,
                    ResultType::Declared(ty, _) => Some(ty),
                },
                f.range,
            )
        });
        let mut rows = self.table_projection(rows, projection, at)?;
        for (field, col) in fields.iter().zip(&mut rows.columns) {
            if let ResultType::Forward(source, ..) = &field.ty {
                col.description = source.description.clone();
                col.record = source.record;
            }
        }
        Some(rows)
    }

    /// The rows of the table at `names` as a source: a pipe `WITH` name, a temporary table, or a
    /// table of the catalog.
    pub(super) fn table_rows(&mut self, names: &[String], range: TextRange) -> Rows {
        let name = names.last().cloned().unwrap_or_default();
        if let Some(rows) = self.with_table(names, range, name.clone(), range) {
            return rows;
        }
        if let Some(rows) = self.previous_table(names, range, range, name.clone(), range) {
            return rows;
        }
        if let Some(table) = self.temp_table(names, range) {
            let alias = Some((names.last().cloned().unwrap_or_default(), range));
            return self.close(table.rows, alias, false, range);
        }
        self.stored_table(names, range, name, range)
    }

    /// `IMPORT MODULE`, within the module `parent` for an import of a module: the module's
    /// functions and constants under the import's alias, one item that the module at the prefix
    /// of the path gives its importers under its name or the alias, or with `.*`, each name that
    /// the module gives its importers.
    pub(super) fn import(&mut self, import: &ast::ImportStmt, parent: Option<&InModule>) {
        let Some(path) = import.path() else {
            return;
        };
        let Some(names) = path.names() else {
            return;
        };
        let path_range = path.syntax().text_range();
        let scope = parent.map(|parent| parent.path.clone());
        let public = import.public_kw().is_some();
        let alias = import_alias(import, &names).to_ascii_lowercase();
        let wildcard = import.star().is_some();
        let mut split = names.len();
        let mut target = if wildcard {
            self.parsed_module(&names)
                .map_or(Target::Missing(None), Target::All)
        } else {
            self.import_target(&names)
        };
        if matches!(target, Target::Item(_)) {
            split -= 1;
        }
        for len in (1..names.len()).rev() {
            if !wildcard && len + 1 == names.len() {
                continue;
            }
            let prefix = &names[..len];
            let Some(parse) = self.parsed_module(prefix) else {
                continue;
            };
            let item = &names[len..];
            if !self.exports_relation(prefix, &parse, item, wildcard) {
                if matches!(target, Target::Missing(_))
                    && super::relations::relation_visibility(&parse, item, wildcard) == Some(false)
                {
                    target = Target::Missing(Some(format!(
                        "`{}` is private to the module `{}`",
                        item.join("."),
                        prefix.join(".")
                    )));
                }
                continue;
            }
            if !matches!(target, Target::Missing(_)) {
                self.error(
                    path_range,
                    format!(
                        "Ambiguous import {} through modules {} and {}",
                        names.join("."),
                        prefix.join("."),
                        names[..split].join(".")
                    ),
                );
                return;
            }
            split = len;
            target = if wildcard {
                Target::All(parse)
            } else {
                Target::Item(parse)
            };
        }
        let (binds, module, parse) = match target {
            Target::All(parse) => (Binds::All, names[..split].to_vec(), parse),
            Target::Module(parse) => {
                if public {
                    self.report(
                        path_range,
                        format!(
                            "A PUBLIC import binds one item or all of a module's items, and {} is a module",
                            names.join(".")
                        ),
                    )
                    .help(format!(
                        "import `{0}.*` to give the importers of this module the items of {0}",
                        names.join(".")
                    ));
                    return;
                }
                (Binds::Module(alias), names.clone(), parse)
            }
            Target::Item(parse) => {
                let item = names[split..].to_vec();
                let module = names[..split].to_vec();
                (Binds::Item { name: alias, item }, module, parse)
            }
            Target::Both => {
                let [prefix @ .., last] = names.as_slice() else {
                    return;
                };
                let path = names.join(".");
                self.error(
                    path_range,
                    format!(
                        "IMPORT MODULE {path} names both the module {path} and the item {last} of the module {}",
                        prefix.join(".")
                    ),
                );
                return;
            }
            Target::Missing(help) => {
                let error =
                    self.report(path_range, format!("Module not found: {}", names.join(".")));
                if let Some(help) = help {
                    error.help(help);
                }
                return;
            }
        };
        if let Err(e) = self.aliases.check_import(import) {
            self.error(e.range, e.message);
        }
        let scope_import = ScopeImport {
            schema: if wildcard {
                names[split..].to_vec()
            } else {
                vec![]
            },
            scope,
            binds,
            key: String::new(),
            names: module.clone(),
            public,
            range: path_range,
        };
        if let Some(alias) = scope_import.alias() {
            let first = (self.imports.iter())
                .find(|other| other.scope == scope_import.scope && other.alias() == Some(alias));
            if let Some(first) = first {
                let help = match &first.binds {
                    Binds::Item { item, .. } => format!(
                        "`{alias}` already names the item {} of the module {}",
                        item.join("."),
                        first.module()
                    ),
                    _ => format!(
                        "`{alias}` already names the import of the module {}",
                        first.module()
                    ),
                };
                self.report(
                    path_range,
                    format!(
                        "IMPORT MODULE statements must have unique aliases, but found duplicate alias {alias}"
                    ),
                )
                .help(help);
                return;
            }
        }
        let item = match &scope_import.binds {
            Binds::Item { name, item } => {
                let own = (self.functions.iter()).any(|function| {
                    function.module == scope_import.scope
                        && function.name.eq_ignore_ascii_case(name)
                }) || (self.components.iter()).any(|component| {
                    component.module == scope_import.scope
                        && component.name.eq_ignore_ascii_case(name)
                });
                if own && !self.aliases.type_only(&scope_import.names, item) {
                    self.import_conflict(path_range, name, Item::Function);
                }
                Some(item.clone())
            }
            Binds::Module(_) | Binds::All | Binds::Prelude => None,
        };
        let Some((key, description)) = self.plan_import(scope_import, &parse, parent) else {
            return;
        };
        let Some(item) = item else {
            self.use_name(path_range, Definition::Module { names, description });
            return;
        };
        // The module's path, and the item's name, which reads the function, or the constant.
        let refs: Vec<ast::NameRef> = path.name_refs().collect();
        let Some(before) = refs.get(module.len().saturating_sub(1)) else {
            return;
        };
        let first = refs[0].syntax().text_range().start();
        self.use_name(
            TextRange::new(first, before.syntax().text_range().end()),
            Definition::Module {
                names: module,
                description,
            },
        );
        let [item] = item.as_slice() else {
            return;
        };
        let Some(last) = refs.last() else { return };
        let at = last.syntax().text_range();
        if let Some(function) = self.given(&self.functions, &key, item) {
            let definition = self.function_definition(&function);
            self.use_name(at, definition);
            return;
        }
        if let Some(constant) = self.given(&self.constants, &key, item) {
            let definition = self.constant_definition(&constant, std::slice::from_ref(item));
            self.use_name(at, definition);
            return;
        }
        if let Some(component) = self.given(&self.components, &key, item) {
            let definition = self.component_definition(&component);
            self.use_name(at, definition);
            return;
        }
        if let Some(builtin) = self.given(standard::BUILTINS, &key, item) {
            let definition = self.builtin_definition(&builtin);
            self.use_name(at, definition);
        }
    }

    /// The item of `items` that the module of the import `key` gives its importers as `name`.
    fn given<T: ScopeItem + Clone>(&self, items: &[T], key: &str, name: &str) -> Option<T> {
        (self.bound_names(items, Some(key), true).into_iter())
            .find(|(given, _)| given.eq_ignore_ascii_case(name))
            .map(|(_, (item, _))| item.clone())
    }

    pub(super) fn parsed_module(&self, names: &[String]) -> Option<avenger_sql_syntax::Parse> {
        self.module_text(names)
            .map(|text| avenger_sql_syntax::parse_module(&text))
    }

    /// What the path `names` of an `IMPORT MODULE` without `.*` names, from the texts of the
    /// catalog's modules: a module, or a function or a constant that the module at its prefix
    /// gives its importers.
    fn import_target(&self, names: &[String]) -> Target {
        let module = self.parsed_module(names);
        let [prefix @ .., last] = names else {
            return Target::Missing(None);
        };
        let modules = |names: &[String]| self.module_text(names);
        let prefix_parse = (!prefix.is_empty())
            .then(|| self.parsed_module(prefix))
            .flatten();
        let item = prefix_parse.as_ref().is_some_and(|parse| {
            self.exports_relation(prefix, parse, std::slice::from_ref(last), false)
                || crate::catalog::parsed_exports(prefix, parse, &modules, &mut Vec::new())
                    .iter()
                    .any(|export| export.name.eq_ignore_ascii_case(last))
        });
        match (module, prefix_parse) {
            (Some(_), Some(_)) if item => Target::Both,
            (Some(parse), _) => Target::Module(parse),
            (None, Some(parse)) if item => Target::Item(parse),
            (None, Some(parse)) => {
                let prefix = prefix.join(".");
                let help = match private_item(&parse, last)
                    || super::relations::relation_visibility(
                        &parse,
                        std::slice::from_ref(last),
                        false,
                    ) == Some(false)
                {
                    true => format!("`{last}` is private to the module `{prefix}`"),
                    false => format!("the module `{prefix}` exports no item named `{last}`"),
                };
                Target::Missing(Some(help))
            }
            (None, None) => Target::Missing(None),
        }
    }

    /// Reports that the item that an import binds at `range` as `name` and an item of the
    /// import's scope have one name.
    pub(super) fn import_conflict(&mut self, range: TextRange, name: &str, what: Item) {
        let what = match what {
            Item::Function => "a function",
            Item::Constant => "a named constant",
        };
        self.report(
            range,
            format!(
                "Imported name '{name}' conflicts with {what} of the same scope with the same name"
            ),
        )
        .help("give the import another name with AS");
    }

    /// Plans the parsed module for the import `import`, under a new key, within the
    /// module `parent` for an import of a module, and records the import. The import's key and
    /// the module's description, or `None` when the import closes a cycle or the module does
    /// not parse.
    pub(super) fn plan_import(
        &mut self,
        mut import: ScopeImport,
        parse: &avenger_sql_syntax::Parse,
        parent: Option<&InModule>,
    ) -> Option<(String, Option<String>)> {
        let names = import.names.clone();
        if standard::is_internal(&names)
            && !parent
                .is_some_and(|p| standard::is_key(&p.path) || p.path == super::module::STANDARD_KEY)
        {
            self.report(
                import.range,
                format!(
                    "Module {} is internal to the standard library",
                    names.join(".")
                ),
            )
            .help("Import controls from avenger.controls instead, such as avenger.controls.button, avenger.controls.listbox, or avenger.controls.text_input");
            return None;
        }
        // Each import of a project's module has a key of its own, which no alias can write, since
        // a quoted alias can hold a dot. The imports of a standard module share the key of its
        // path, so that the pass declares it once.
        let standard = standard::is_standard(&names);
        let key = match standard {
            true => standard::key(&names),
            false => format!("#{}", self.imports.len()),
        };
        let declared = standard && (self.imports.iter()).any(|other| other.key == key);
        import.key = key.clone();
        let path_range = import.range;
        self.imports.push(import);
        let at = parent
            .and_then(|parent| parent.import)
            .unwrap_or(path_range);
        if let Some(start) = self
            .importing
            .iter()
            .position(|module| same_path(module, &names))
        {
            let cycle: Vec<_> = self.importing[start..]
                .iter()
                .chain(std::iter::once(&names))
                .map(|path| path.join(".").to_ascii_lowercase())
                .collect();
            self.error(
                at,
                format!(
                    "Module {} imports itself: {}",
                    names.join("."),
                    cycle.join(" imports ")
                ),
            );
            return None;
        }
        if let Some(diagnostic) = parse.diagnostics().first() {
            self.error(
                at,
                format!("In module {}: {}", names.join("."), diagnostic.message),
            );
            return None;
        }
        let module = parse.module()?;
        // A module's name is the path that finds it, which its statement states.
        let stated = (module.module_stmt().and_then(|stmt| stmt.path()))
            .and_then(|path| path.names())
            .filter(|stated| !same_path(stated, &names));
        if let Some(stated) = stated {
            self.error(
                at,
                format!(
                    "In module {}: Its MODULE statement names {}",
                    names.join("."),
                    stated.join(".")
                ),
            );
            return None;
        }
        let module = ast::Module::cast(self.aliases.register_module(&names, module.syntax()))?;
        if declared {
            let options = module.module_stmt().and_then(|stmt| stmt.options());
            let description =
                crate::data::description(options.as_ref(), "a module", &mut Vec::new());
            return Some((key, description));
        }
        let context = InModule {
            path: key.clone(),
            import: Some(at),
        };
        let prefix = format!("In module {}: ", names.join("."));
        self.importing.push(names);
        let types = std::mem::take(&mut self.type_args);
        let description = self.inlined(&prefix, at, |pass| {
            pass.in_module(|pass| pass.module_body(&module, &context))
        });
        self.type_args = types;
        self.importing.pop();
        Some((key, description))
    }

    /// The module and the name of the item named `name` of the module of the import `key`, for
    /// the model of a name that reads it.
    pub(super) fn module_item(&self, key: Option<&str>, name: &str) -> Option<ModuleItem> {
        Some(ModuleItem {
            module: self.module_of_key(key)?.to_vec(),
            name: name.to_string(),
        })
    }

    /// The model's definition of the constant `constant`, which a name reads as `names`.
    pub(super) fn constant_definition(&self, constant: &Constant, names: &[String]) -> Definition {
        Definition::Constant {
            names: names.to_vec(),
            ty: datafusion::logical_expr::ExprSchemable::get_type(
                &constant.expr,
                &DFSchema::empty(),
            )
            .ok(),
            description: constant.description.clone(),
            item: self.module_item(Some(&constant.module), &constant.name),
        }
    }

    /// What a call of `function` computes, for highlighting: of a function of the standard
    /// library, the role of its entry in the library, as `stack` is a transform.
    fn role(&self, function: &TempFunction) -> FunctionRole {
        let entry = (function.module.as_deref())
            .filter(|key| standard::is_key(key))
            .and_then(|_| self.library.get(&function.name));
        entry.map_or(function.kind.role(), |entry| entry.role())
    }

    /// The implicit `IMPORT MODULE avenger.prelude.*` of the scope `scope`, of `parent` for a
    /// module or of the script, which binds the prelude's names below every other name of the
    /// scope.
    pub(super) fn import_prelude(&mut self, parent: Option<&InModule>) {
        let names: Vec<String> = standard::PRELUDE
            .iter()
            .map(|name| name.to_string())
            .collect();
        let Some(parse) = self.parsed_module(&names) else {
            return;
        };
        let import = ScopeImport {
            schema: Vec::new(),
            scope: parent.map(|parent| parent.path.clone()),
            binds: Binds::Prelude,
            key: String::new(),
            names,
            public: false,
            range: TextRange::default(),
        };
        self.plan_import(import, &parse, parent);
    }

    /// The text of the module at the path `names` of an import: of the standard library for a
    /// path that starts with `avenger`, and otherwise of the catalog.
    pub(super) fn module_text(&self, names: &[String]) -> Option<String> {
        match standard::is_standard(names) {
            true => standard::text(names),
            false => self.catalog.module(names),
        }
    }

    /// The model's definition of the function `function`, which a name reads.
    pub(super) fn function_definition(&self, function: &TempFunction) -> Definition {
        Definition::Function {
            name: function.name.clone(),
            role: self.role(function),
            definition: function.definition,
            description: function.description.clone(),
            mark_window: function.mark_window.clone(),
            mark_title: function.mark_title.clone(),
            item: self.module_item(function.module.as_deref(), &function.name),
        }
    }

    /// The statements of the module `module` of the import `context`, and the module's
    /// description. A module's statements hold in any order: the pass plans its imports, then
    /// declares its functions and constants, then resolves each of them in the order of the
    /// text, and each item that a body reads first. The aliases of its imports and the names of
    /// its constants differ, without regard to case.
    pub(super) fn module_body(
        &mut self,
        module: &ast::Module,
        context: &InModule,
    ) -> Option<String> {
        self.conditional_bodies |= super::pipe_if::has_conditional_body(module.syntax());
        let key = &context.path;
        let options = module.module_stmt().and_then(|stmt| stmt.options());
        let description =
            crate::data::description(options.as_ref(), "a module", &mut self.diagnostics);
        let module_name = (module.module_stmt())
            .and_then(|stmt| stmt.path())
            .and_then(|path| path.names())
            .map(|names| names.join("."))
            .unwrap_or_default();
        self.module_context.push(key.clone());
        // A standard module reads only what it imports, also in a pass that analyzes one on its
        // own, and its bodies plan at their first reads, apart from such a pass.
        let standard = standard::is_key(key);
        if !standard && key != super::module::STANDARD_KEY {
            self.import_prelude(Some(context));
        }
        let stmts: Vec<ast::Stmt> = module.stmts().collect();
        let mut skipped = vec![false; stmts.len()];
        // The names that the imports of one module or one item bind and the names of the
        // constants, as written, with the index of their statements.
        let mut aliases: Vec<(String, usize, Vec<String>)> = Vec::new();
        let mut constants: Vec<(String, usize)> = Vec::new();
        for (index, stmt) in stmts.iter().enumerate() {
            match stmt {
                ast::Stmt::ImportStmt(import) if import.star().is_none() => {
                    if let Some(names) = import.path().and_then(|path| path.names()) {
                        aliases.push((import_alias(import, &names), index, names));
                    }
                }
                ast::Stmt::ImportStmt(_) => {}
                ast::Stmt::CreateConstantStmt(constant) => {
                    let Some(name) = constant.name_path().and_then(|path| path.names()) else {
                        continue;
                    };
                    let name = name.join(".");
                    if (constants.iter()).any(|(other, _)| other.eq_ignore_ascii_case(&name)) {
                        self.error(
                            name_range(stmt),
                            format!(
                                "Constants must have unique names, but found duplicate name {name}"
                            ),
                        );
                        skipped[index] = true;
                        continue;
                    }
                    constants.push((name, index));
                }
                ast::Stmt::CreateTypeStmt(alias) => self.check_alias(alias),
                ast::Stmt::CreateFunctionStmt(_) | ast::Stmt::CreateComponentStmt(_) => {}
                ast::Stmt::CreateTableStmt(_)
                | ast::Stmt::CreateViewStmt(_)
                | ast::Stmt::CreateSchemaStmt(_)
                | ast::Stmt::CreateExternalTableStmt(_)
                | ast::Stmt::AlterTableStmt(_)
                | ast::Stmt::AlterViewStmt(_) => {}
                other => self.error(
                    other.syntax().text_range(),
                    "A module holds declarations, column options and imports",
                ),
            }
        }
        // A constant and an import alias of one name: the later statement is the error, and an
        // import of one item is the error, as the name of an item of the scope.
        for (constant, at) in &constants {
            for (alias, import, names) in &aliases {
                if !constant.eq_ignore_ascii_case(alias) {
                    continue;
                }
                if let Some((last, prefix)) = names.split_last() {
                    if self.aliases.type_only(prefix, std::slice::from_ref(last)) {
                        continue;
                    }
                }
                if matches!(self.import_target(names), Target::Item(_)) {
                    self.import_conflict(name_range(&stmts[*import]), alias, Item::Constant);
                    skipped[*import] = true;
                    continue;
                }
                let (index, message) = match import < at {
                    true => (
                        *at,
                        format!(
                            "Named constant '{constant}' conflicts with an imported module with the same alias"
                        ),
                    ),
                    false => (
                        *import,
                        format!(
                            "Module name '{alias}' conflicts with a named constant with the same name"
                        ),
                    ),
                };
                self.error(name_range(&stmts[index]), message);
                skipped[index] = true;
            }
        }
        for (stmt, _) in stmts.iter().zip(&skipped).filter(|(_, skipped)| !**skipped) {
            if let ast::Stmt::ImportStmt(import) = stmt {
                self.import(import, Some(context));
            }
        }
        let first = self.pending.len();
        for (stmt, _) in stmts.iter().zip(&skipped).filter(|(_, skipped)| !**skipped) {
            let (item, name, public, decl) = match stmt {
                ast::Stmt::CreateFunctionStmt(create) => {
                    let Some((function, existing)) = self.declare_function(create, Some(context))
                    else {
                        continue;
                    };
                    if let Some(existing) = existing {
                        self.functions.remove(existing);
                    }
                    let (name, public) = (function.name.clone(), function.public);
                    self.functions.push(function);
                    (Item::Function, name, public, Decl::Function(create.clone()))
                }
                ast::Stmt::CreateConstantStmt(constant) => {
                    let Some(name) = constant.name_path().and_then(|path| path.names()) else {
                        continue;
                    };
                    (
                        Item::Constant,
                        name.join("."),
                        constant.scope_kind() == Some(CreateScope::Public),
                        Decl::Constant(constant.clone()),
                    )
                }
                _ => continue,
            };
            self.pending.push(Pending {
                item,
                key: key.clone(),
                display: format!("{module_name}.{name}"),
                name,
                public,
                decl,
                state: State::Waiting,
            });
        }
        let first_relation = self.relations.len();
        self.declare_relations(key, &stmts);
        for index in first_relation..self.relations.len() {
            self.plan_relation(index);
        }
        // A standard module's bodies plan at their first reads.
        for index in (first..self.pending.len()).filter(|_| !standard) {
            let Pending {
                item, name, decl, ..
            } = self.pending[index].clone();
            let at = match &decl {
                Decl::Function(create) => create.syntax().text_range(),
                Decl::Constant(constant) => constant.syntax().text_range(),
            };
            self.resolve_member(item, key, &name, at);
        }
        // The components and tools, whose bodies plan at each instance of their calls.
        for (stmt, _) in stmts.iter().zip(&skipped).filter(|(_, skipped)| !**skipped) {
            if let ast::Stmt::CreateComponentStmt(create) = stmt {
                self.component(create);
            }
        }
        let resolved = std::mem::take(&mut self.resolved);
        self.model.names.extend(resolved.names);
        self.model.operators.extend(resolved.operators);
        self.model.calls.extend(resolved.calls);
        self.model.places.extend(resolved.places);
        self.diagnostics.extend(resolved.diagnostics);
        self.reads.extend(resolved.reads);
        self.module_context.pop();
        description
    }

    /// Resolves the item `what` named `name` of the module of the import `key` when it waits:
    /// checks a function's body, or plans a constant's value, apart from the body that reads
    /// it. False when the item is invalid, with an error at `at` when the read closes a cycle.
    pub(super) fn resolve_member(
        &mut self,
        what: Item,
        key: &str,
        name: &str,
        at: TextRange,
    ) -> bool {
        let Some(index) = (self.pending.iter()).position(|pending| {
            pending.item == what && pending.key == key && pending.name.eq_ignore_ascii_case(name)
        }) else {
            return true;
        };
        if self.resolving.contains(&index) {
            self.member_cycle(index, at);
            return false;
        }
        match self.pending[index].state {
            State::Done => true,
            State::Invalid | State::Resolving => false,
            State::Waiting => {
                self.pending[index].state = State::Resolving;
                self.resolving.push(index);
                let field_bases = self.model.field_bases.len();
                let (names, operators, calls, places, errors, reads) = (
                    self.model.names.len(),
                    self.model.operators.len(),
                    self.model.calls.len(),
                    self.model.places.len(),
                    self.diagnostics.len(),
                    self.reads.len(),
                );
                let resolved = self.apart(|pass| pass.resolve_item(index));
                let valid = resolved && self.diagnostics.len() == errors;
                if standard::is_key(key) {
                    // The text of a standard function is no part of the script: its errors go to
                    // the read, as `In stack: `, and the model keeps none of its names.
                    self.model.names.truncate(names);
                    self.model.field_bases.truncate(field_bases);
                    self.model.operators.truncate(operators);
                    self.model.calls.truncate(calls);
                    self.model.places.truncate(places);
                    self.reads.truncate(reads);
                    let prefix = format!("In {}: ", self.pending[index].name);
                    for diagnostic in &mut self.diagnostics[errors..] {
                        diagnostic.message = format!("{prefix}{}", diagnostic.message);
                        diagnostic.range = at;
                    }
                } else {
                    self.guard_errors.retain(|(index, _)| *index < errors);
                    let set_aside = &mut self.resolved;
                    set_aside.names.extend(self.model.names.drain(names..));
                    set_aside
                        .operators
                        .extend(self.model.operators.drain(operators..));
                    set_aside.calls.extend(self.model.calls.drain(calls..));
                    set_aside.places.extend(self.model.places.drain(places..));
                    set_aside
                        .diagnostics
                        .extend(self.diagnostics.drain(errors..));
                    set_aside.reads.extend(self.reads.drain(reads..));
                }
                self.resolving.pop();
                self.pending[index].state = match valid {
                    true => State::Done,
                    false => State::Invalid,
                };
                valid
            }
        }
    }

    /// The index of the pending item of the module's function `function`, which is `None` for a
    /// function of the script.
    fn member_index(&self, function: &TempFunction) -> Option<usize> {
        let key = function.module.as_deref()?;
        (self.pending.iter()).position(|pending| {
            pending.item == Item::Function
                && pending.key == key
                && pending.name.eq_ignore_ascii_case(&function.name)
        })
    }

    /// The error at `at` of a read of the item `index` of the pending items while the pass
    /// resolves it, or plans its body at a call.
    fn member_cycle(&mut self, index: usize, at: TextRange) {
        let pending = &self.pending[index];
        let kind = match pending.item {
            Item::Function => "function",
            Item::Constant => "constant",
        };
        let message = match self.resolving.last() == Some(&index) {
            true => format!("The {kind} {} is recursive", pending.display),
            false => {
                let start = (self.resolving.iter())
                    .position(|other| *other == index)
                    .unwrap_or_default();
                let objects: Vec<&str> = (self.resolving[start..].iter())
                    .map(|other| self.pending[*other].display.as_str())
                    .chain([pending.display.as_str()])
                    .collect();
                format!(
                    "Recursive dependencies detected when resolving {kind} {}, which include objects ({})",
                    pending.display,
                    objects.join(", ")
                )
            }
        };
        self.error(at, message);
    }

    /// Checks the body of the pending function `index`, or plans the value of the pending
    /// constant `index`. False when it has an error.
    fn resolve_item(&mut self, index: usize) -> bool {
        let Pending {
            key, name, decl, ..
        } = self.pending[index].clone();
        let position = |pass: &Self| {
            (pass.functions.iter()).position(|function| {
                function.module.as_deref() == Some(key.as_str())
                    && function.name.eq_ignore_ascii_case(&name)
            })
        };
        match decl {
            Decl::Function(create) => {
                let Some(at) = position(self) else {
                    return false;
                };
                let mut function = self.functions[at].clone();
                let valid = self.check_function(&mut function, &create);
                if let Some(at) = position(self) {
                    self.functions[at] = function;
                }
                valid
            }
            Decl::Constant(constant) => self.constant_value(&constant, &key),
        }
    }

    /// Plans the value of the constant `constant` of the module of the import `key`, and adds
    /// the constant. False when the value has an error.
    fn constant_value(&mut self, constant: &ast::CreateConstantStmt, key: &str) -> bool {
        let (Some(name), Some(expr)) = (
            constant.name_path().and_then(|path| path.names()),
            constant.expr(),
        ) else {
            return false;
        };
        let description = crate::data::description(
            constant.options().as_ref(),
            "a constant",
            &mut self.diagnostics,
        );
        let empty = DFSchema::empty();
        let Some(value) = self.expr(&expr, Scope::constant(&empty, "a constant")) else {
            return false;
        };
        let eligible = matches!(self.origin(&expr), super::pipe_if::Origin::Static);
        self.constants.push(Constant {
            eligible,
            name: name.join("."),
            module: key.to_string(),
            expr: value,
            public: constant.scope_kind() == Some(CreateScope::Public),
            description,
        });
        true
    }

    /// The result of `plan`, apart from the body that the pass plans: without its parameters,
    /// its enclosing queries, the window of its call, its rows of a group, the clauses of a
    /// `MATCH_RECOGNIZE`, the script's variables, and the order of the categories of a `lump`.
    fn apart<R>(&mut self, plan: impl FnOnce(&mut Self) -> R) -> R {
        let types = std::mem::take(&mut self.type_args);
        let params = std::mem::take(&mut self.params);
        let param_bounds = std::mem::take(&mut self.param_bounds);
        let origins = std::mem::take(&mut self.static_args);
        let deferred = self.deferred.take();
        let param_records = std::mem::take(&mut self.param_records);
        let outers = std::mem::take(&mut self.outers);
        let caller_window = self.caller_window.take();
        let group_rows = std::mem::take(&mut self.group_rows);
        let match_recognize = std::mem::take(&mut self.match_recognize);
        let variables = std::mem::take(&mut self.variables);
        let categories = self.categories.take();
        let result = plan(self);
        self.params = params;
        self.param_bounds = param_bounds;
        self.static_args = origins;
        self.type_args = types;
        self.deferred = deferred;
        self.param_records = param_records;
        self.outers = outers;
        self.caller_window = caller_window;
        self.group_rows = group_rows;
        self.match_recognize = match_recognize;
        self.variables = variables;
        self.categories = categories;
        result
    }

    /// The place of the item `what` named `name` of the module of the import `key` among the
    /// declarations of the modules, which follows the text of its module.
    pub(super) fn declared_at(&self, what: Item, key: &str, name: &str) -> Option<usize> {
        (self.pending.iter()).position(|pending| {
            pending.item == what && pending.key == key && pending.name.eq_ignore_ascii_case(name)
        })
    }

    /// Whether the item `what` named `name` of the module of the import `key` has an error.
    pub(super) fn invalid(&self, what: Item, key: &str, name: &str) -> bool {
        (self.pending.iter()).any(|pending| {
            pending.item == what
                && pending.key == key
                && pending.name.eq_ignore_ascii_case(name)
                && pending.state == State::Invalid
        })
    }

    /// Resolves the pending constant at the path `names`, or at a first part of it, in the scope
    /// of the body that the pass plans, before a read of it. False when that constant is
    /// invalid.
    pub(super) fn resolve_constant(&mut self, names: &[String], at: TextRange) -> bool {
        let constants: Vec<Pending> = (self.pending.iter())
            .filter(|pending| pending.item == Item::Constant)
            .cloned()
            .collect();
        for count in (1..=names.len()).rev() {
            let found = self.in_scope(&constants, &names[..count]).one().cloned();
            if let Some(Pending { key, name, .. }) = found {
                return self.resolve_member(Item::Constant, &key, &name, at);
            }
        }
        true
    }

    /// The result of `plan`, which plans the code of a definition at its call or its import. The
    /// model keeps the names, the operators, the call forms and the places of the code from the
    /// definition, and each error of the code goes to `range`, after `prefix`, as `In f: `, as
    /// does each read of a table of the catalog.
    pub(super) fn inlined<R>(
        &mut self,
        prefix: &str,
        range: TextRange,
        plan: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let field_bases = self.model.field_bases.len();
        let (names, operators, calls, places, errors, reads) = (
            self.model.names.len(),
            self.model.operators.len(),
            self.model.calls.len(),
            self.model.places.len(),
            self.diagnostics.len(),
            self.reads.len(),
        );
        let descriptions = self.streams.descriptions.len();
        let (event_reads, new_event_reads, new_events) = (
            self.event_reads.len(),
            self.new_event_reads.len(),
            self.statement_new_events.len(),
        );
        self.inline_depth += 1;
        let result = plan(self);
        self.inline_depth -= 1;
        // The names of an instance's body stay out of the model, and its checks read them. The
        // name of a call of a component in the view of a component of the script stays, once,
        // since it names one definition in the script's text for every instance.
        let dropped = self.model.names.split_off(names);
        if let Some(instance) = self.instance {
            let script = (self.instances[instance].definition.as_ref())
                .is_some_and(|component| component.module.is_none());
            self.keep_input_scopes(instance, operators);
            for name in dropped {
                let call = script && matches!(name.definition, Definition::Component { .. });
                if call && !(self.model.names.iter()).any(|known| known.range == name.range) {
                    self.model.names.push(name);
                } else if !call {
                    self.instance_names.push((instance, name));
                }
            }
        }
        self.model.field_bases.truncate(field_bases);
        self.model.operators.truncate(operators);
        self.model.calls.truncate(calls);
        self.model.places.truncate(places);
        for diagnostic in &mut self.diagnostics[errors..] {
            diagnostic.message = format!("{prefix}{}", diagnostic.message);
            diagnostic.range = range;
            diagnostic.fixes.clear();
        }
        if self.inline_depth == 0 {
            for (index, at) in self.guard_errors.drain(..) {
                if index >= errors && index < self.diagnostics.len() && range.contains_range(at) {
                    self.diagnostics[index].range = at;
                }
            }
        }
        for read in &mut self.reads[reads..] {
            read.range = range;
        }
        for (at, text) in &mut self.streams.descriptions[descriptions..] {
            *at = range;
            text.insert_str(0, prefix);
        }
        for at in &mut self.event_reads[event_reads..] {
            *at = range;
        }
        for at in &mut self.new_event_reads[new_event_reads..] {
            *at = range;
        }
        // A statement of a body takes the reads of its own statement before the end.
        for at in (self.statement_new_events.get_mut(new_events..))
            .into_iter()
            .flatten()
        {
            *at = range;
        }
        result
    }
}

/// What the path of an `IMPORT MODULE` names.
enum Target {
    /// With `.*`, a module, with its parse.
    All(avenger_sql_syntax::Parse),
    /// A module, with its parse.
    Module(avenger_sql_syntax::Parse),
    /// A function or a constant that the module at the prefix of the path gives its importers,
    /// with that module’s parse.
    Item(avenger_sql_syntax::Parse),
    /// Both a module and an item.
    Both,
    /// Neither, with the help of a module at the prefix that gives no item of the name.
    Missing(Option<String>),
}

/// Whether the module creates a private function or constant named `name`.
fn private_item(parse: &avenger_sql_syntax::Parse, name: &str) -> bool {
    let Some(module) = ast::Module::cast(parse.syntax()) else {
        return false;
    };
    let private = |path: Option<ast::Path>, scope: Option<CreateScope>| {
        scope != Some(CreateScope::Public)
            && (path.and_then(|path| path.names()))
                .is_some_and(|names| names.len() == 1 && names[0].eq_ignore_ascii_case(name))
    };
    module.stmts().any(|stmt| match stmt {
        ast::Stmt::CreateFunctionStmt(create) => private(create.name_path(), create.scope_kind()),
        ast::Stmt::CreateTypeStmt(create) => private(create.name_path(), create.scope_kind()),
        ast::Stmt::CreateConstantStmt(create) => private(create.name_path(), create.scope_kind()),
        ast::Stmt::CreateComponentStmt(create) => private(create.path(), create.scope_kind()),
        _ => false,
    })
}

/// Whether two paths of modules are one, without regard to case.
fn same_module(a: Option<&[String]>, b: Option<&[String]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => crate::catalog::same_path(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// The alias of the import `import` of the module at `names`: the alias that it writes, or the
/// last name of the path.
pub(super) fn import_alias(import: &ast::ImportStmt, names: &[String]) -> String {
    (alias_name(import.alias()).map(|(name, _)| name))
        .unwrap_or_else(|| names.last().cloned().unwrap_or_default())
}

/// The range of the name of a module's statement: the path of an `IMPORT` or of a `CREATE`, or
/// the statement.
fn name_range(stmt: &ast::Stmt) -> TextRange {
    let path = match stmt {
        ast::Stmt::ImportStmt(import) => import.path(),
        ast::Stmt::CreateConstantStmt(constant) => constant.name_path(),
        _ => None,
    };
    path.map_or(stmt.syntax().text_range(), |path| {
        path.syntax().text_range()
    })
}

fn js_allowed(values: &[ScalarValue], value: &ScalarValue) -> bool {
    let Ok(bytes) = avenger_sql_js_functions::option_bytes(value) else {
        return false;
    };
    values
        .iter()
        .any(|v| avenger_sql_js_functions::option_bytes(v).is_ok_and(|b| b == bytes))
}

/// Whether `value`, an argument in its parameter's type, is one value for the call: a literal,
/// a variable or a query parameter, or a cast or a negation of one.
pub(super) fn one_value(value: &Expr) -> bool {
    match value {
        Expr::Literal(..) | Expr::Placeholder(_) => true,
        Expr::ScalarFunction(call)
            if matches!(call.name(), "make_array" | "struct" | "named_struct") =>
        {
            call.args.iter().all(one_value)
        }
        Expr::Cast(cast) => one_value(&cast.expr),
        Expr::TryCast(cast) => one_value(&cast.expr),
        Expr::Negative(expr) => one_value(expr),
        _ => false,
    }
}

/// The value of `expr` when it is a literal, or a cast or a negation of one, as the analysis
/// plans a literal in the type of a parameter.
pub(super) fn literal_value(expr: &Expr) -> Option<ScalarValue> {
    match expr {
        Expr::Literal(value, _) => Some(value.clone()),
        Expr::Cast(cast) => literal_value(&cast.expr)?
            .cast_to(cast.field.data_type())
            .ok(),
        Expr::TryCast(cast) => literal_value(&cast.expr)?
            .cast_to(cast.field.data_type())
            .ok(),
        Expr::Negative(expr) => literal_value(expr)?.arithmetic_negate().ok(),
        _ => None,
    }
}

/// The text of `value` in a message, as a GoogleSQL literal writes it.
fn value_text(value: &ScalarValue) -> String {
    match value.try_as_str().flatten() {
        Some(text) => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'")),
        None => value.to_string(),
    }
}

/// The error of an argument of the parameter `name` outside its values `allowed`, as the
/// library's check of a parameter's values writes it.
fn takes_one_of(name: &str, allowed: &[ScalarValue]) -> String {
    let values: Vec<String> = allowed.iter().map(value_text).collect();
    format!("`{name}` takes one of {}", values.join(", "))
}

/// `result`, which fails the query with the error of the parameter `name` where `arg` is not one
/// of `allowed`, a `NULL` included.
fn values_guard(arg: Expr, allowed: &[ScalarValue], name: &str, result: Expr) -> Expr {
    use datafusion::{functions::expr_fn::coalesce, logical_expr::lit};
    let listed = (allowed.iter()).map(|value| Expr::Literal(value.clone(), None));
    let invalid = Expr::Not(Box::new(coalesce(vec![
        arg.in_list(listed.collect(), false),
        lit(false),
    ])));
    let message = crate::library::lit_str(&takes_one_of(name, allowed));
    crate::library::error::error_when(invalid, result, "{}", vec![message])
}

/// The rows of `plan`, after one row that checks each argument of `guards` against its
/// parameter's values, so that the query fails once for an argument outside them, whatever rows
/// `plan` gives. The row has no columns, so the rows keep the columns of `plan`.
fn checked_once(plan: LogicalPlan, guards: &[(Expr, &Param)]) -> Option<LogicalPlan> {
    use datafusion::logical_expr::lit;
    let check = (guards.iter()).fold(lit(true), |check, (arg, param)| {
        let allowed = param.values.as_deref().unwrap_or_default();
        values_guard(arg.clone(), allowed, &param.name, check)
    });
    (LogicalPlanBuilder::empty(true).filter(check))
        .and_then(|row| row.cross_join(plan))
        .and_then(|rows| rows.build())
        .ok()
}
