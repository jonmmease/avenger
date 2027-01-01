//! Components and tools: the definitions of `CREATE COMPONENT` and `CREATE TOOL`,
//! and the instances of their calls.
//!
//! An instance is one id of a component's or tool's calls: the call's own `id`, or
//! `{component}_{n}` for the n-th call without one. The statements of its body, apart from its
//! view, run as statements of the script above the first statement that calls it, with private
//! names: a variable or temporary table that the body declares is the instance's own, and a
//! target names the caller's variable. The view takes the place of each call of the instance, as
//! a scalar subquery of one chart.

use super::generic::{self, Evidence, Generics, Types};
use crate::library::{standard::component_options, Ty};
use avenger_chart::proto::Focus;
use avenger_sql_syntax::ast::{self, AstNode, CreateStmt};
use avenger_sql_syntax::TextRange;
use datafusion::arrow::datatypes::{DataType, Field};
use datafusion::common::ExprSchema;
use datafusion::logical_expr::ExprSchemable;

/// The sides of a plot where a component in `controls => [...]` draws, as its `orient` names them.
const SIDES: [&str; 4] = ["bottom", "top", "left", "right"];

/// The error of an `orient` that names no side.
const ORIENT_SIDES: &str = "the `orient` of a component is 'bottom', 'top', 'left', or 'right'";

/// How a component's parameter passes its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A value of the call, the parameter without a mode or with `IN`.
    In,
    /// A target that the body writes, which starts as `NULL`, and which a call can leave out,
    /// giving the instance a variable of its own.
    Out,
    /// A target that the body reads and writes.
    InOut,
}

/// One column declared on a component `IN` or `OUT` `STREAM (...)` parameter.
#[derive(Clone, Debug)]
pub(crate) struct StreamColumnParam {
    pub name: String,
    /// Concrete field if non-generic, or `None` when `pattern` contains a type variable.
    pub ty: Option<Field>,
    pub pattern: Option<Ty>,
}

/// Stream parameter schema on `IN name STREAM (...)` or `OUT name STREAM (...)`.
#[derive(Clone, Debug)]
pub(crate) struct StreamParam {
    pub columns: Vec<StreamColumnParam>,
    /// True when declared with `DEFAULT NULL`.
    pub optional: bool,
}

/// Bound `IN` stream argument for a component instance.
#[derive(Clone, Debug)]
pub(crate) struct InStreamBinding {
    pub param: String,
    pub source: std::sync::Arc<avenger_streaming::declaration::Stream>,
    pub columns: Vec<(String, DataType)>,
    pub raw_events: bool,
}

/// Bound `OUT` stream argument for a component instance.
#[derive(Clone, Debug)]
pub(crate) struct OutStreamBinding {
    pub param: String,
    pub target: Option<std::sync::Arc<avenger_streaming::declaration::Stream>>,
    pub columns: Vec<(String, DataType)>,
}

/// Schema for a `COLUMNS` / `COLUMNS<T>` parameter over `GROUP ROWS`.
#[derive(Clone, Debug)]
pub(crate) struct ColumnsParam {
    /// Concrete element type for non-generic `COLUMNS<T>`, or `None` for untyped `COLUMNS` /
    /// generic `COLUMNS<T>` (stored in `pattern`).
    pub ty: Option<Ty>,
    /// Generic pattern for `COLUMNS<T>` containing a type variable.
    pub pattern: Option<Ty>,
    /// Default column names (`DEFAULT []` or `DEFAULT [a, b]`).
    pub default: Option<Vec<String>>,
}

/// A forwarded `select(...)` or `navigate(selection => ...)` call bound on a `TOOLS` parameter,
/// carrying the caller's already-resolved selection name so `mark_selections` attributes writes
/// accurately.
#[derive(Clone, Debug)]
pub(crate) struct ForwardedSelect {
    pub call: ast::CallExpr,
    pub selection: Option<String>,
    pub is_navigate: bool,
}

/// Bound tools for a `TOOLS` parameter on a `CREATE MARK` or `CREATE COMPONENT`.
#[derive(Clone, Debug, Default)]
pub(crate) struct BoundTools {
    /// Plot-level built-in tool fragments (`navigate(...)`, coordinate-based `select(...)`).
    pub plot_builtin: Vec<datafusion::logical_expr::Expr>,
    /// Layer-level built-in tool fragments (`tooltip(...)`, instance-based `select(...)`).
    pub layer_builtin: Vec<datafusion::logical_expr::Expr>,
    /// Scalar SQL `CREATE TOOL` overlay chart expressions evaluated in caller scope.
    pub attached: Vec<(datafusion::logical_expr::Expr, TextRange)>,
    /// Forwarded coordinate-based `select(...)` calls (`interval`, default, unkeyed `lasso`).
    pub plot_select_calls: Vec<ForwardedSelect>,
    /// Forwarded instance-based `select(...)` calls (`point`, keyed `lasso`, channel `lasso`).
    pub layer_select_calls: Vec<ForwardedSelect>,
}

impl BoundTools {
    pub(crate) fn plot_only(&self) -> Self {
        Self {
            plot_builtin: self.plot_builtin.clone(),
            layer_builtin: Vec::new(),
            attached: self.attached.clone(),
            plot_select_calls: self.plot_select_calls.clone(),
            layer_select_calls: Vec::new(),
        }
    }

    pub(crate) fn layer_only(&self) -> Self {
        Self {
            plot_builtin: Vec::new(),
            layer_builtin: self.layer_builtin.clone(),
            attached: Vec::new(),
            plot_select_calls: Vec::new(),
            layer_select_calls: self.layer_select_calls.clone(),
        }
    }

    pub(crate) fn all_select_calls(&self) -> Vec<ForwardedSelect> {
        let mut out =
            Vec::with_capacity(self.plot_select_calls.len() + self.layer_select_calls.len());
        out.extend(self.plot_select_calls.iter().cloned());
        out.extend(self.layer_select_calls.iter().cloned());
        out
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.plot_builtin.extend(other.plot_builtin);
        self.layer_builtin.extend(other.layer_builtin);
        self.attached.extend(other.attached);
        self.plot_select_calls.extend(other.plot_select_calls);
        self.layer_select_calls.extend(other.layer_select_calls);
    }

    pub(crate) fn all_builtin(&self) -> Vec<datafusion::logical_expr::Expr> {
        let mut out = Vec::with_capacity(self.plot_builtin.len() + self.layer_builtin.len());
        out.extend(self.plot_builtin.iter().cloned());
        out.extend(self.layer_builtin.iter().cloned());
        out
    }
}

/// Whether a `select(...)` call operates purely on plot coordinates (`interval`, default omitted
/// `type`, or unkeyed `lasso` without `channels`) and should therefore route to `plot_tools`.
fn is_plot_select(call: &ast::CallExpr) -> bool {
    let Some(ty) = super::selection::named(call.arg_list().as_ref(), "type") else {
        return true;
    };
    let ast::Expr::CallExpr(ty_call) = ty else {
        return false;
    };
    let Some(name) = ty_call
        .path()
        .and_then(|p| p.names())
        .and_then(|names| names.last().cloned())
    else {
        return false;
    };
    if name.eq_ignore_ascii_case("interval") {
        return true;
    }
    if name.eq_ignore_ascii_case("lasso") {
        let list = ty_call.arg_list();
        let has_channels = super::selection::named(list.as_ref(), "channels").is_some();
        let is_keyed = super::selection::named(list.as_ref(), "keyed").is_some_and(|expr| {
            expr.syntax()
                .text()
                .to_string()
                .eq_ignore_ascii_case("true")
        });
        return !has_channels && !is_keyed;
    }
    false
}

/// A parameter of a component or tool.
#[derive(Clone, Debug)]
pub(crate) struct ComponentParam {
    excludes: Vec<(String, TextRange)>,
    pub(super) pattern: Option<Ty>,
    /// Open-struct bound on an `IN` parameter (`STRUCT<field TYPE, ...>`), enforced on field
    /// reads/updates without truncating the caller's struct type.
    pub open_bound: Option<Ty>,
    pub definition: TextRange,
    pub name: String,
    pub mode: Mode,
    /// Whether the parameter is a column of the rows of the call, an `IN` parameter without
    /// `NOT AGGREGATE`, which the view reads through `GROUP ROWS`.
    pub row: bool,
    /// Whether the parameter is a `MEASURE<T>` parameter.
    pub measure: bool,
    /// Default for a `MEASURE<T>` parameter (`NULL` or closed aggregate expression).
    pub measure_default: Option<super::measure_params::MeasureDefault>,
    /// `COLUMNS` / `COLUMNS<T>` selector parameter over `GROUP ROWS`.
    pub columns: Option<ColumnsParam>,
    /// Whether the parameter is a `TOOLS` forwarding parameter.
    pub tools: bool,
    /// Constant default for a `TOOLS` parameter (`DEFAULT []` or built-in tool array).
    pub tools_default: Option<BoundTools>,
    /// A `COLUMN` row parameter keeps the caller's field name and type.
    pub column: bool,
    /// Whether the parameter is a selection target, `INOUT name SELECTION`, which names a
    /// selection of the caller that the body's tools and SET statements write and its view reads.
    pub selection: bool,
    /// Stream schema for `IN name STREAM (...)` or `OUT name STREAM (...)`.
    pub stream: Option<StreamParam>,
    /// The declared type, or `None` for `ANY TYPE`, which takes the type of each instance's
    /// argument, or of the caller's variable for a target: a field without a name, which has the
    /// extension of a geometry.
    pub ty: Option<Field>,
    /// Compile-time struct field defaults attached to the parameter's declared type.
    pub struct_defaults: crate::aliases::StructDefaults,
    /// The value of a call that leaves out an `IN` parameter, which its `DEFAULT` gives.
    pub default: Option<datafusion::logical_expr::Expr>,
}

impl ComponentParam {
    pub(super) fn is_row_like(&self) -> bool {
        self.row || self.measure || self.columns.is_some()
    }

    fn has_default(&self) -> bool {
        self.default.is_some()
            || self.measure_default.is_some()
            || self.columns.as_ref().is_some_and(|c| c.default.is_some())
            || self.tools_default.is_some()
    }

    fn slot(&self) -> crate::library::binding::Slot<'_> {
        use crate::library::binding::{Role, Slot};
        if let Some(stream) = &self.stream {
            let role = if self.mode == Mode::Out {
                Role::Target
            } else {
                Role::Value
            };
            return Slot::declared(&self.name, role, stream.optional);
        }
        let role = if self.mode != Mode::In {
            Role::Target
        } else if self.columns.is_some() {
            Role::Columns
        } else if self.column {
            Role::Column
        } else if self.row || self.measure {
            Role::Value
        } else {
            Role::Constant
        };
        Slot::declared(
            &self.name,
            role,
            self.has_default() || self.mode == Mode::Out,
        )
    }
}

/// A target of an instance, which the checks of one writer read after the pass.
#[derive(Clone, Debug)]
pub(super) struct Target {
    /// The name of the script's variable that the target binds.
    pub variable: String,
    /// The name that the call writes, in the scope of the caller: the script's, or the view of
    /// the parent of a part.
    pub written: String,
    /// The index of the instance, an instance of the script or a part of one.
    pub instance: usize,
}

/// A component or a tool of the script, by its `CREATE COMPONENT` or `CREATE TOOL`.
#[derive(Clone, Debug)]
pub(crate) struct Component {
    generics: Generics,
    pub(super) types: Types,
    /// The name as its `CREATE` writes it.
    pub name: String,
    /// Whether this definition is a component (`CREATE ... COMPONENT`), a tool (`CREATE ... TOOL`),
    /// or a mark (`CREATE ... MARK`).
    pub kind: ast::ComponentKind,
    /// An explicit default side from OPTIONS. If absent, CSS chooses the side.
    pub orient: Option<String>,
    pub inherit_scales: Vec<avenger_chart::proto::Channel>,
    /// Keyboard focus and who draws the ring for each instance.
    pub focus: Focus,
    pub activation_keys: Vec<String>,
    pub params: Vec<ComponentParam>,
    /// Indices of optional inputs of which the caller must supply at least one.
    at_least_one_of: Vec<usize>,
    pub body: ast::ComponentBody,
    reads_rows: bool,
    nested_rows: bool,
    pub(super) state_rows: bool,
    /// Lexical ARGUMENT_TITLE calls and the formal each names.
    pub(super) title_params: Vec<(TextRange, usize)>,
    /// The range of the name that its `CREATE` writes.
    pub definition: TextRange,
    /// The key of the import of its module, or `None` for a component or tool of the script.
    pub module: Option<String>,
    /// Whether the importers of its module call it, by `CREATE PUBLIC COMPONENT` or
    /// `CREATE PUBLIC TOOL`.
    pub public: bool,
    /// The `description` of its `OPTIONS`.
    pub description: Option<String>,
    /// Optional default stylesheet path and literal range from `OPTIONS (stylesheet = '...')`.
    pub stylesheet: Option<(String, TextRange)>,
}

impl super::script::ScopeItem for Component {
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

impl Component {
    pub(super) fn waits_for_arguments(&self) -> bool {
        !self.generics.complete(&self.types) || self.row_titles().next().is_some()
    }

    pub(super) fn row_titles(&self) -> impl Iterator<Item = TextRange> + '_ {
        self.title_params
            .iter()
            .filter_map(|(at, i)| self.params[*i].row.then_some(*at))
    }

    pub(super) fn child_waits_for_arguments(&self, call: &ast::CallExpr) -> bool {
        self.generics.needs_binding(&self.types, call)
            || self.row_titles().any(|at| call.range().contains_range(at))
    }

    fn conditional_types(&self) -> bool {
        !self.generics.is_empty()
            && self.body.syntax().descendants().any(|n| {
                ast::TypeTestExpr::can_cast(n.kind())
                    || ast::CastExpr::can_cast(n.kind())
                        && n.ancestors()
                            .skip(1)
                            .find(|n| !ast::Expr::can_cast(n.kind()))
                            .is_some_and(|p| {
                                ast::PipeIf::can_cast(p.kind()) || ast::IfElseIf::can_cast(p.kind())
                            })
            })
    }

    /// The view of the body: its last statement, a query.
    pub fn view(&self) -> Option<ast::Query> {
        split_view(&self.body).1
    }

    pub(super) fn is_tool(&self) -> bool {
        self.kind == ast::ComponentKind::Tool
    }

    pub(super) fn is_mark(&self) -> bool {
        self.kind == ast::ComponentKind::Mark
    }

    pub(super) fn is_component(&self) -> bool {
        self.kind == ast::ComponentKind::Component
    }

    /// `"Component"`, `"Tool"`, or `"Mark"` for diagnostic messages.
    pub(super) fn title(&self) -> &'static str {
        self.kind.title()
    }

    /// `"component"`, `"tool"`, or `"mark"` for diagnostic messages.
    pub(super) fn noun(&self) -> &'static str {
        self.kind.noun()
    }
}

/// The statements of `body` before its view, and its view: its last statement, when that is a
/// query.
pub(super) fn split_view(body: &ast::ComponentBody) -> (Vec<ast::Stmt>, Option<ast::Query>) {
    let mut statements = body_statements(body);
    let view = match statements.pop() {
        Some(ast::Stmt::Query(query)) => Some(query),
        Some(last) => {
            statements.push(last);
            None
        }
        None => None,
    };
    (statements, view)
}

/// Whether `rows`, the rows of the view of a component, are one column of a chart.
fn gives_chart(rows: &super::rows::Rows) -> bool {
    rows.columns.len() == 1
        && (rows.plan.as_ref())
            .is_some_and(|plan| crate::functions::composition::is_chart(plan.schema().field(0)))
}

/// The statements of `body`, in order.
pub(crate) fn body_statements(body: &ast::ComponentBody) -> Vec<ast::Stmt> {
    body.syntax()
        .children()
        .filter_map(ast::Stmt::cast)
        .collect()
}

/// An instance of a component or tool: one id of its calls, in the script or in the view of
/// another instance, whose private part it is.
#[derive(Clone, Debug)]
pub(crate) struct Instance {
    pub(super) schedules: Vec<super::TableSchedule>,
    /// The id of the instance in the chart: its local id, after the id of its parent and a dot
    /// for an instance of a call in the view of another, as `range.lo`.
    pub id: String,
    /// The id that its call gives, or that the calls of its parent's view generate.
    pub local: String,
    /// The instance whose view calls it, or `None` for an instance of the script.
    pub parent: Option<usize>,
    /// The name of the component or tool, as its `CREATE` writes it.
    pub component: String,
    /// The path of the defining call, as `brush` or `charts.brush`.
    pub path: Vec<String>,
    /// The defining call of the instance, whose arguments bind its parameters: in the script, or in
    /// the view of its parent.
    pub call: ast::CallExpr,
    /// Statement containing this call, once planned.
    pub statement: Option<usize>,
    /// The body of the component or tool that the path names, as the text of its `CREATE` reads
    /// before the pass.
    pub body: Option<ast::ComponentBody>,
    /// The component or tool that the head finds for the path, in the scope of the caller.
    pub definition: Option<Component>,
    /// Whether this instance's definition belongs to a standard-library module.
    pub standard: bool,
}

/// A component or tool that a call of the script names by `path`: one of the script, by its own
/// name, or one that an import of the script binds, which the texts of the catalog's modules give
/// before the pass plans the imports.
#[derive(Clone, Debug)]
pub(super) struct Callable {
    pub path: Vec<String>,
    pub create: ast::CreateComponentStmt,
    /// The path of the module whose text has the `CREATE`, or `None` for the script's.
    pub module: Option<Vec<String>>,
}

/// The `CREATE ... COMPONENT` or `CREATE ... TOOL` named `name` of the text of a module.
fn module_component(text: &str, name: &str) -> Option<ast::CreateComponentStmt> {
    let module = avenger_sql_syntax::parse_module(text).module()?;
    module.stmts().find_map(|stmt| match stmt {
        ast::Stmt::CreateComponentStmt(create)
            if create_name(&create).is_some_and(|known| known.eq_ignore_ascii_case(name)) =>
        {
            Some(create)
        }
        _ => None,
    })
}

/// The name that the `CREATE` of a component or tool writes.
fn create_name(create: &ast::CreateComponentStmt) -> Option<String> {
    create.path()?.names()?.pop()
}

/// The components and tools that the calls of `stmts` name, in `in_scope` precedence order:
/// 1. the script's own definitions,
/// 2. single-item imports (`IMPORT MODULE m.item [AS alias]`),
/// 3. module-alias imports (`IMPORT MODULE m [AS alias]` -> `alias.item`),
/// 4. wildcard imports (`IMPORT MODULE m.*`).
pub(super) fn callables(
    stmts: &[ast::Stmt],
    modules: &dyn Fn(&[String]) -> Option<String>,
) -> Vec<Callable> {
    let mut found: Vec<Callable> = (stmts.iter())
        .filter_map(|stmt| match stmt {
            ast::Stmt::CreateComponentStmt(create) => Some(Callable {
                path: vec![create_name(create)?],
                create: create.clone(),
                module: None,
            }),
            _ => None,
        })
        .collect();
    let component = |export: &crate::catalog::Export| {
        module_component(&modules(&export.item.module)?, &export.item.name)
    };
    let mut items = Vec::new();
    let mut qualified = Vec::new();
    let mut wildcards = Vec::new();
    for stmt in stmts {
        let ast::Stmt::ImportStmt(import) = stmt else {
            continue;
        };
        let Some(names) = import.path().and_then(|path| path.names()) else {
            continue;
        };
        if import.star().is_none() && modules(&names).is_some() {
            let alias = super::script::import_alias(import, &names);
            for export in crate::catalog::module_exports(&names, modules) {
                if let Some(create) = component(&export) {
                    qualified.push(Callable {
                        path: vec![alias.clone(), export.name],
                        create,
                        module: Some(export.item.module.clone()),
                    });
                }
            }
            continue;
        }
        let target = match import.star().is_some() {
            true => &mut wildcards,
            false => &mut items,
        };
        for export in crate::catalog::import_exports(import, modules) {
            if let Some(create) = component(&export) {
                target.push(Callable {
                    path: vec![export.name],
                    create,
                    module: Some(export.item.module.clone()),
                });
            }
        }
    }
    found.extend(items);
    found.extend(qualified);
    found.extend(wildcards);
    found
}

impl Instance {
    /// The range of the defining call, where the errors of the body go.
    pub fn range(&self) -> TextRange {
        self.call.syntax().text_range()
    }
}

/// What the statement loop of a round plans, in order: the statements of the script, and, above
/// the first statement that calls an instance, the instance's head, which checks the call and
/// declares the targets that it leaves out, and the statements of its body before the view.
#[derive(Clone, Debug)]
pub(super) enum Entry {
    Script(ast::Stmt),
    Head(usize),
    Body(usize, ast::Stmt),
}

impl Entry {
    /// The statement of the script or of a body, or `None` for an instance's head.
    pub fn statement(&self) -> Option<&ast::Stmt> {
        match self {
            Entry::Script(stmt) | Entry::Body(_, stmt) => Some(stmt),
            Entry::Head(_) => None,
        }
    }

    /// The instance whose names the entry reads.
    pub fn instance(&self) -> Option<usize> {
        match self {
            Entry::Script(_) => None,
            Entry::Head(instance) | Entry::Body(instance, _) => Some(*instance),
        }
    }
}

/// Whether `call` is an element of the array argument `param` (such as `"tools"` or `"controls"`)
/// of a call to a mark function or `layer`.
pub(super) fn in_host_array(
    call: &ast::CallExpr,
    param: &str,
    library: &crate::library::Library,
) -> bool {
    // A single item() is transparent only around its direct child.
    let mut parent = call.syntax().parent();
    if param == crate::library::avenger::CONTROLS {
        if let Some(wrapper) = parent
            .clone()
            .and_then(ast::Arg::cast)
            .and_then(|arg| arg.syntax().parent()?.parent())
            .and_then(ast::CallExpr::cast)
            .filter(|c| {
                c.path()
                    .and_then(|p| p.names())
                    .is_some_and(|n| n.len() == 1 && n[0].eq_ignore_ascii_case("item"))
            })
        {
            parent = wrapper.syntax().parent();
        }
    }
    let Some(array) = parent.and_then(ast::ArrayExpr::cast) else {
        return false;
    };
    let Some(named) = array.syntax().parent().and_then(ast::NamedArg::cast) else {
        return false;
    };
    if !named
        .name_ref()
        .and_then(|name| name.text())
        .is_some_and(|name| name.eq_ignore_ascii_case(param))
    {
        return false;
    }
    let Some(outer) = named
        .syntax()
        .parent()
        .and_then(|list| list.parent())
        .and_then(ast::CallExpr::cast)
    else {
        return false;
    };
    let Some(names) = outer.path().and_then(|path| path.names()) else {
        return false;
    };
    let [fname] = names.as_slice() else {
        return false;
    };
    library.get(fname).is_some_and(|function| {
        function.family == crate::library::Family::Mark
            || (function.family == crate::library::Family::Composition && function.name == "layer")
    })
}

/// Whether `call` is a positional argument of a call of `layer`.
fn in_layer_positional(call: &ast::CallExpr) -> bool {
    let Some(arg) = call.syntax().parent().and_then(ast::Arg::cast) else {
        return false;
    };
    let outer = arg
        .syntax()
        .parent()
        .and_then(|list| list.parent())
        .and_then(ast::CallExpr::cast);
    outer.is_some_and(|outer| called(&outer, &["layer".to_string()]).is_some())
}

/// The `GROUP BY` of a pipe `AGGREGATE` that holds `call` in its items, or in a subquery of
/// them, with more than the one group of `()`.
pub(super) fn grouped_by(call: &ast::CallExpr) -> Option<ast::GroupBy> {
    let range = call.syntax().text_range();
    (call.syntax().ancestors())
        .filter_map(ast::PipeAggregate::cast)
        .find_map(|op| {
            let groups = op.group_by()?;
            let one = (groups.grouping_items())
                .all(|item| matches!(item, ast::GroupingItem::GroupingEmpty(_)));
            (!one && !groups.syntax().text_range().contains_range(range)).then_some(groups)
        })
}

/// The name of the component that `call` calls, when it calls one of `names`.
pub(super) fn called<'n>(call: &ast::CallExpr, names: &'n [String]) -> Option<&'n String> {
    let path = call.path()?.names()?;
    let [name] = path.as_slice() else {
        return None;
    };
    names.iter().find(|known| known.eq_ignore_ascii_case(name))
}

// Recognize orient even on tools so we can diagnose it at the call.
fn option_name(name: &str) -> Option<&'static str> {
    component_options(ast::ComponentKind::Component)
        .iter()
        .find(|o| name.eq_ignore_ascii_case(o.name))
        .map(|o| o.name)
}

fn call_options(call: &ast::CallExpr) -> impl Iterator<Item = (&'static str, ast::NamedArg)> {
    call.arg_list()
        .into_iter()
        .flat_map(|list| list.arguments())
        .filter_map(|arg| {
            let ast::Argument::NamedArg(arg) = arg else {
                return None;
            };
            Some((option_name(&arg.name_ref()?.text()?)?, arg))
        })
}

/// Reserve an explicit ID during discovery. A duplicate option needs its own
/// instance so an earlier call with the same ID cannot hide the diagnostic.
fn call_id(call: &ast::CallExpr) -> Option<String> {
    let mut ids = call_options(call).filter(|(name, _)| *name == "id");
    let first = ids.next()?.1;
    if ids.next().is_some() {
        return None;
    }
    super::expr::literal_string(&first.expr()?).filter(|id| avenger_chart::valid_scope_id(id))
}

#[derive(Clone, Debug, Default)]
pub(super) struct CallOptions {
    pub classes: Vec<String>,
    pub orient: Option<String>,
}

fn class_names(expr: &datafusion::logical_expr::Expr) -> Option<Vec<String>> {
    use datafusion::scalar::ScalarValue;
    if !super::script::one_value(expr) {
        return None;
    }
    let value = avenger_datafusion_transforms::table_function::constant(expr).ok()?;
    // Check the declared element type even if the array has no values.
    // observed_type distinguishes an untyped [] from ARRAY<INT64>[].
    match crate::library::observed_type(expr, &value.data_type())? {
        Ty::Null => return Some(Vec::new()),
        Ty::Array(element) if matches!(*element, Ty::String | Ty::Null) => (),
        _ => return None,
    }
    if value.is_null() {
        return Some(Vec::new());
    }
    let names = match value {
        ScalarValue::List(list) => list.value(0),
        ScalarValue::LargeList(list) => list.value(0),
        ScalarValue::FixedSizeList(list) => list.value(0),
        _ => return None,
    };
    (0..names.len())
        .map(|i| {
            let value = ScalarValue::try_from_array(&names, i).ok()?;
            let name = value.try_as_str()??;
            avenger_chart::valid_class(name).then(|| name.to_owned())
        })
        .collect()
}

/// The callables of `stmts` that no function of `stmts` or `library` shadows.
pub(super) fn reached(
    callables: Vec<Callable>,
    stmts: &[ast::Stmt],
    library: &crate::library::Library,
) -> Vec<Callable> {
    let functions: Vec<String> = (stmts.iter())
        .filter_map(|stmt| match stmt {
            ast::Stmt::CreateFunctionStmt(create) => create.name_path()?.names()?.pop(),
            _ => None,
        })
        .collect();
    callables
        .into_iter()
        .filter(|callable| match callable.path.as_slice() {
            [name] => {
                library.get(name).is_none()
                    && !(functions.iter()).any(|function| function.eq_ignore_ascii_case(name))
            }
            _ => true,
        })
        .collect()
}

/// The components and tools that the calls in the body of a component of a module name: the
/// module's own, its private ones too, and those that its imports bind, from the texts that
/// `modules` gives.
pub(super) fn module_callables(
    module: &[String],
    modules: &dyn Fn(&[String]) -> Option<String>,
    library: &crate::library::Library,
) -> Vec<Callable> {
    let Some(text) = modules(module) else {
        return Vec::new();
    };
    let Some(parsed) = avenger_sql_syntax::parse_module(&text).module() else {
        return Vec::new();
    };
    let stmts: Vec<ast::Stmt> = parsed.stmts().collect();
    let mut found = callables(&stmts, modules);
    for callable in &mut found {
        callable.module.get_or_insert_with(|| module.to_vec());
    }
    reached(found, &stmts, library)
}

/// The callable in `callables` that `call` invokes, if any.
fn called_component<'c>(call: &ast::CallExpr, callables: &'c [Callable]) -> Option<&'c Callable> {
    let path = call.path()?.names()?;
    callables.iter().find(|callable| {
        callable.path.len() == path.len()
            && (callable.path.iter().zip(&path)).all(|(a, b)| a.eq_ignore_ascii_case(b))
    })
}

/// The calls of `callables` in `node`, each with the callable that it calls, in the order of the
/// text.
fn calls_in<'c>(
    node: &avenger_sql_syntax::SyntaxNode,
    callables: &'c [Callable],
    active: &super::pipe_if::Active,
) -> Vec<(&'c Callable, ast::CallExpr)> {
    if callables.is_empty() {
        return Vec::new();
    }
    (node.descendants().filter_map(ast::CallExpr::cast))
        .filter(|call| active.contains(call.syntax()))
        .filter(|call| !super::tooltip::in_tooltip_content_lambda(call.syntax()))
        .filter_map(|call| Some((called_component(&call, callables)?, call)))
        .collect()
}

/// The id of `call` of `component`: its own `id`, or `{component}_{n}` for the n-th call of the
/// component without one, which none of `explicit`, the ids that the calls of its scope write,
/// takes.
fn local_id(
    call: &ast::CallExpr,
    component: &str,
    explicit: &[String],
    generated: &mut Vec<(String, usize)>,
) -> String {
    call_id(call).unwrap_or_else(|| {
        let count = match generated
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(component))
        {
            Some((_, count)) => count,
            None => {
                generated.push((component.to_string(), 0));
                &mut generated.last_mut().expect("pushed").1
            }
        };
        loop {
            *count += 1;
            let id = format!("{component}_{count}");
            if !(explicit.iter()).any(|known| known.eq_ignore_ascii_case(&id)) {
                break id;
            }
        }
    })
}

/// The instances and the entries of the statement loop that [`instances`] collects.
#[derive(Default)]
struct Collected {
    active: super::pipe_if::Active,
    instances: Vec<Instance>,
    entries: Vec<Entry>,
    /// The components whose views the collection is in, by their modules and their names, so
    /// that a cycle, which the definition reports, ends the collection.
    chain: Vec<(Option<Vec<String>>, String)>,
}

impl Collected {
    /// Collects the instances of `calls` under `parent`, using `explicit` and `generated` for
    /// local id assignment.
    fn add_calls(
        &mut self,
        parent: Option<usize>,
        calls: Vec<(&Callable, ast::CallExpr)>,
        explicit: &[String],
        generated: &mut Vec<(String, usize)>,
        scope: &dyn Fn(&Callable) -> Vec<Callable>,
    ) {
        for (callable, call) in calls {
            let Some(component) = create_name(&callable.create) else {
                continue;
            };
            let local = local_id(&call, &component, explicit, generated);
            // Only the defining call owns a body. A duplicate has no instance
            // and receives a diagnostic at its own location.
            let known = (self.instances.iter()).any(|instance| {
                instance.parent == parent && instance.local.eq_ignore_ascii_case(&local)
            });
            if !known {
                self.instance(parent, local, component, callable, call, scope);
            }
        }
    }

    /// The instances of `calls` in the view of `parent`, each with the instances of its own view.
    fn calls(
        &mut self,
        parent: Option<usize>,
        calls: Vec<(&Callable, ast::CallExpr)>,
        scope: &dyn Fn(&Callable) -> Vec<Callable>,
    ) {
        let explicit: Vec<String> = calls.iter().filter_map(|(_, call)| call_id(call)).collect();
        let mut generated: Vec<(String, usize)> = Vec::new();
        self.add_calls(parent, calls, &explicit, &mut generated, scope);
    }

    /// The instance `local` of `component` at `call`, with its head, its body, and the
    /// instances of its view.
    fn instance(
        &mut self,
        parent: Option<usize>,
        local: String,
        component: String,
        callable: &Callable,
        call: ast::CallExpr,
        scope: &dyn Fn(&Callable) -> Vec<Callable>,
    ) {
        let id = match parent {
            Some(parent) => format!("{}.{local}", self.instances[parent].id),
            None => local.clone(),
        };
        let index = self.instances.len();
        let body = callable.create.component_body();
        self.instances.push(Instance {
            schedules: Vec::new(),
            id,
            local,
            parent,
            component: component.clone(),
            path: (call.path().and_then(|path| path.names())).unwrap_or_default(),
            call,
            statement: None,
            body: body.clone(),
            definition: None,
            standard: callable
                .module
                .as_deref()
                .is_some_and(|m| crate::library::standard::module(m).is_some()),
        });
        self.entries.push(Entry::Head(index));
        let (statements, view) = body.as_ref().map(split_view).unwrap_or_default();
        (self.entries).extend(statements.into_iter().map(|stmt| Entry::Body(index, stmt)));
        // The instances of the calls of the view run after the body, above the view.
        let key = (callable.module.clone(), component.to_ascii_lowercase());
        let (Some(view), false) = (view, self.chain.contains(&key)) else {
            return;
        };
        let inner = scope(callable);
        self.chain.push(key);
        self.calls(
            Some(index),
            calls_in(
                view.syntax(),
                &inner,
                &self.active.scoped(&self.instances, Some(index)),
            ),
            scope,
        );
        self.chain.pop();
    }
}

/// The instances of the calls of `callables` in `stmts`, in the order of their first calls, and
/// the entries of the statement loop, which put each instance's head and body above the first
/// statement that calls it. The calls in the view of an instance are its private instances,
/// whose heads and bodies follow its body, and which `scope` gives the components of: those of
/// the script for a component of the script, and those of its module for a module's.
pub(super) fn instances(
    stmts: &[ast::Stmt],
    callables: &[Callable],
    scope: &dyn Fn(&Callable) -> Vec<Callable>,
    active: &super::pipe_if::Active,
) -> (Vec<Instance>, Vec<Entry>) {
    let mut collected = Collected {
        active: active.clone(),
        ..Default::default()
    };
    let root = active.scoped(&[], None);
    let calls = |stmt: &ast::Stmt| match stmt {
        ast::Stmt::CreateComponentStmt(_) => Vec::new(),
        _ => calls_in(stmt.syntax(), callables, &root),
    };
    // The ids of the script's calls, of all of its statements, which no generated id takes.
    let explicit: Vec<String> = (stmts.iter().flat_map(calls))
        .filter_map(|(_, call)| call_id(&call))
        .collect();
    let mut generated: Vec<(String, usize)> = Vec::new();
    for stmt in stmts {
        collected.add_calls(None, calls(stmt), &explicit, &mut generated, scope);
        collected.entries.push(Entry::Script(stmt.clone()));
    }
    (collected.instances, collected.entries)
}

/// An argument of a component's call, with its marker `&`.
type Argument = (ast::Expr, Option<avenger_sql_syntax::SyntaxToken>);

/// What the head of an instance binds: each target to the script variable that it names, the
/// caller's or the instance's own for an `OUT` target that the call leaves out, the variables
/// that the body declares to the instance's own, and the temporary tables that the body creates.
#[derive(Clone, Debug, Default)]
pub(crate) struct Bindings {
    options: CallOptions,
    args: Vec<Option<Argument>>,
    /// In parameter order. Row titles are filled when the caller's rows bind.
    pub(super) titles: Vec<Option<datafusion::logical_expr::Expr>>,
    // The final view can add row types before deferred state is planned.
    pub(super) early_types: generic::TypeScope,
    /// Each variable name that the body reads, a target's or a declared variable's, with the
    /// script variable that it binds.
    pub names: Vec<(String, String)>,
    /// Each temporary table that the body creates, with the instance-private table name that it
    /// binds. Kept separate from `names` so table names never collide with variables or leak into
    /// `avenger.events.variable` filters.
    pub tables: Vec<(String, String)>,
    /// The value of each `NOT AGGREGATE` parameter, by its name, which the body and the view
    /// read: the argument of the instance's call, or the parameter's `DEFAULT`.
    pub params: Vec<(String, datafusion::logical_expr::Expr)>,
    /// Whether the call supplies at least one row parameter argument.
    pub(super) uses_rows: bool,
    /// Open-struct bounds for `IN` parameters (both `NOT AGGREGATE` and row parameters).
    pub param_bounds: Vec<(String, Ty)>,
    /// Start-of-tick (`avenger.previous.<param>`) expression for each `NOT AGGREGATE` parameter.
    pub param_previous: Vec<(String, datafusion::logical_expr::Expr)>,
    /// Bound `IN` stream parameters of this instance.
    pub in_streams: Vec<InStreamBinding>,
    /// Bound `OUT` stream parameters of this instance.
    pub out_streams: Vec<OutStreamBinding>,
    /// Bound `MEASURE<T>` parameters of this instance.
    pub(super) measure_params: Vec<super::measure_params::BoundMeasureParam>,
    /// Bound `COLUMNS` / `COLUMNS<T>` parameters over `GROUP ROWS` of this instance.
    pub(super) group_columns: super::script::table::Columns,
    /// Bound `TOOLS` forwarding parameters of this instance.
    pub(super) bound_tools: Vec<(String, BoundTools)>,
    /// Bound selection-restyle `NOT AGGREGATE` parameters of this instance.
    pub(super) restyle_params: Vec<(String, BoundRestyle)>,
    /// Row arguments before coercion. A forwarded argument keeps the original
    /// column through its record. Ordinary row parameters carry no source field.
    pub fields: Vec<RowField>,
}

#[derive(Clone, Debug)]
pub(super) struct RowField {
    pub param: String,
    pub record: usize,
    pub source: Option<(String, DataType)>,
}

/// A `NOT AGGREGATE` parameter whose argument is a selection-based `CASE` / `IF` restyle,
/// forwarded into a mark channel inside the component body without triggering SQL re-queries.
#[derive(Clone, Debug)]
pub(super) struct BoundRestyle {
    pub expr: datafusion::logical_expr::Expr,
    pub caller_range: TextRange,
    pub caller_instance: Option<usize>,
}

/// Whether a component or tool call requires an aggregate row context.
fn uses_rows(definition: &Component, args: &[Option<Argument>]) -> bool {
    definition
        .params
        .iter()
        .zip(args)
        .any(|(param, arg)| match arg {
            Some(_) => param.is_row_like(),
            None => {
                (param.row && param.default.is_none())
                    || (param.measure
                        && !matches!(
                            param.measure_default,
                            Some(super::measure_params::MeasureDefault::Null)
                        ))
                    || param
                        .columns
                        .as_ref()
                        .is_some_and(|c| !matches!(&c.default, Some(cols) if cols.is_empty()))
            }
        })
}

/// The name of the instance's own variable or table for the name `local` of its body.
pub(super) fn own_name(id: &str, local: &str) -> String {
    format!("{id}.{local}")
}

/// The ids that the mark calls and the facet calls of the script write, each with the index of
/// its entry: those of the script's statements, and those of the view of each instance, at the
/// entry of the statement that calls it first. A component's definition writes none itself.
pub(super) fn written_ids(
    stmts: &[ast::Stmt],
    instances: &[Instance],
    entries: &[Entry],
    library: &crate::library::Library,
    active: &super::pipe_if::Active,
) -> Vec<(String, usize, super::events::Part)> {
    let script: Vec<usize> = (entries.iter().enumerate())
        .filter(|(_, entry)| matches!(entry, Entry::Script(_)))
        .map(|(index, _)| index)
        .collect();
    let mut found: Vec<(String, usize, super::events::Part)> =
        (super::events::written_ids(stmts, library, &active.scoped(&[], None), false).into_iter())
            .filter(|(_, at, _)| !matches!(stmts[*at], ast::Stmt::CreateComponentStmt(_)))
            .map(|(id, at, part)| (id, script[at], part))
            .collect();
    for (index, entry) in entries.iter().enumerate() {
        let Entry::Head(instance) = entry else {
            continue;
        };
        let caller = (entries[index..]
            .iter()
            .position(|e| matches!(e, Entry::Script(_))))
        .map(|offset| index + offset);
        let view = (instances[*instance].body.as_ref()).and_then(|body| split_view(body).1);
        let (Some(caller), Some(view)) = (caller, view) else {
            continue;
        };
        // The marks of the view have ids qualified by the instance.
        let wrapped = vec![ast::Stmt::Query(view)];
        let qualifier = &instances[*instance].id;
        let standard = instances[*instance].standard;
        found.extend(
            (super::events::written_ids(
                &wrapped,
                library,
                &active.scoped(instances, Some(*instance)),
                standard,
            )
            .into_iter())
            .map(|(id, _, part)| (format!("{qualifier}.{id}"), caller, part)),
        );
    }
    found
}

impl super::Pass<'_> {
    /// Records the component or tool that `create` defines. A form that avenger-sql does not run
    /// yet is an error at its place.
    pub(super) fn component(&mut self, create: &ast::CreateComponentStmt) {
        use super::script::ParamTy;
        use crate::library::Ty;
        let Some(name_path) = create.path() else {
            return;
        };
        let Some(names) = name_path.names() else {
            return;
        };
        let name = names.join(".");
        let Some(mut generics) = Generics::declare(self, create.generic_list()) else {
            return;
        };
        let kind = create.kind();
        let (title, noun) = (kind.title(), kind.noun());
        let definition = name_path.syntax().text_range();
        let module = self.module_context.last().cloned();
        let public = create.scope_kind() == Some(ast::Scope::Public);
        if (self.components.iter())
            .any(|known| known.module == module && known.name.eq_ignore_ascii_case(&name))
        {
            self.error(definition, format!("{title} {name} is already defined"));
            return;
        }
        // A call calls a function of its name first, the scope's and then the library's.
        let function = (self.functions.iter())
            .any(|known| known.module == module && known.name.eq_ignore_ascii_case(&name))
            || self.library.get(&name).is_some();
        if function {
            self.report(
                definition,
                format!("{title} {name} has the name of a function, which its calls would call"),
            )
            .help(format!("give the {noun} a name of its own"));
            return;
        }
        // Check conflict with a single-item import of the same name in this scope.
        let imported = (self.imports.iter()).find(|import| {
            import.scope == module
                && matches!(
                    &import.binds,
                    super::script::Binds::Item { name: bound, item }
                        if bound.eq_ignore_ascii_case(&name) && !self.aliases.type_only(&import.names,item)
                )
        });
        if let Some(range) = imported.map(|import| import.range) {
            self.import_conflict(
                range,
                &name.to_ascii_lowercase(),
                super::script::Item::Function,
            );
        }
        let mut orient = None;
        let mut inherit_scales = Vec::new();
        let mut seen_inherit = false;
        let mut focusable = false;
        let mut activation_keys = Vec::new();
        let mut activation_at = None;
        let mut alternatives = None;
        let mut focus_ring: Option<(bool, TextRange)> = None;
        let mut stylesheet: Option<(String, TextRange)> = None;
        if let Some(options) = create.options() {
            let entries = (options.syntax().children()).filter_map(ast::OptionEntry::cast);
            for entry in entries {
                let Some(option) = entry.name().and_then(|name| name.text()) else {
                    continue;
                };
                if option.eq_ignore_ascii_case("placement") {
                    let value = (entry.expr().as_ref()).and_then(super::expr::literal_string);
                    let help = match value.as_deref() {
                        Some("plot") => {
                            "define a plot overlay with `CREATE TOOL` and call it in `tools => [...]`"
                        }
                        _ => {
                            "use `CREATE COMPONENT` for controls and standalone views, and `CREATE TOOL` for plot overlays in `tools => [...]`"
                        }
                    };
                    self.report(
                        entry.syntax().text_range(),
                        format!("a {noun} takes no `placement` option"),
                    )
                    .help(help);
                    return;
                }
                if option.eq_ignore_ascii_case("focusable")
                    || option.eq_ignore_ascii_case("focus_ring")
                {
                    if kind == ast::ComponentKind::Mark {
                        self.error(
                            entry.syntax().text_range(),
                            format!(
                                "a mark draws as a layer of a plot, so it takes no `{}`",
                                option.to_ascii_lowercase()
                            ),
                        );
                        return;
                    }
                    let value = entry.expr().map(|expr| expr.syntax().text().to_string());
                    let value = match value.as_deref().map(str::trim) {
                        Some(value) if value.eq_ignore_ascii_case("TRUE") => true,
                        Some(value) if value.eq_ignore_ascii_case("FALSE") => false,
                        _ => {
                            let option = option.to_ascii_lowercase();
                            self.error(
                                entry.syntax().text_range(),
                                format!("the `{option}` of a {noun} is TRUE or FALSE"),
                            );
                            return;
                        }
                    };
                    match option.eq_ignore_ascii_case("focusable") {
                        true => focusable = value,
                        false => focus_ring = Some((value, entry.syntax().text_range())),
                    }
                    continue;
                }
                if option.eq_ignore_ascii_case("at_least_one_of") {
                    let range = entry.syntax().text_range();
                    let Some(ast::Expr::ArrayExpr(array)) = entry.expr() else {
                        self.error(range, "`at_least_one_of` takes an array of parameter names");
                        return;
                    };
                    if alternatives.replace(array).is_some() {
                        self.error(range, "duplicate option `at_least_one_of`");
                        return;
                    }
                    continue;
                }
                if option.eq_ignore_ascii_case("activation_keys") {
                    let range = entry.syntax().text_range();
                    if kind == ast::ComponentKind::Mark {
                        self.error(
                            range,
                            "a mark draws as a layer of a plot, so it takes no `activation_keys`",
                        );
                        return;
                    }
                    if activation_at.replace(range).is_some() {
                        self.error(range, "duplicate option `activation_keys`");
                        return;
                    }
                    let Some(ast::Expr::ArrayExpr(array)) = entry.expr() else {
                        self.error(
                            range,
                            "`activation_keys` takes an array of key names such as ['Space']",
                        );
                        return;
                    };
                    for expr in array.exprs() {
                        let Some(key) = super::expr::literal_string(&expr)
                            .filter(|key| avenger_chart::events::activation_key(key))
                        else {
                            self.error(expr.syntax().text_range(),"expected a key name such as 'Space' or 'Enter' in `activation_keys`");
                            return;
                        };
                        if activation_keys.contains(&key) {
                            self.error(
                                expr.syntax().text_range(),
                                "duplicate key in `activation_keys`",
                            );
                            return;
                        }
                        activation_keys.push(key);
                    }
                    continue;
                }
                if option.eq_ignore_ascii_case("inherit_scales") {
                    let range = entry.syntax().text_range();
                    if seen_inherit {
                        self.error(range, "duplicate option `inherit_scales`");
                        continue;
                    }
                    seen_inherit = true;
                    if kind != ast::ComponentKind::Component {
                        self.error(range, "only a component can request `inherit_scales`");
                        continue;
                    }
                    let Some(ast::Expr::ArrayExpr(array)) = entry.expr() else {
                        self.error(
                            range,
                            "`inherit_scales` takes an array of channel names such as ['color']",
                        );
                        continue;
                    };
                    for expr in array.exprs() {
                        let name = super::expr::literal_string(&expr);
                        let Some(channel) = avenger_chart::resolve::inheritable_channels()
                            .find(|c| Some(c.field_name()) == name.as_deref())
                        else {
                            self.error(expr.syntax().text_range(),"`inherit_scales` needs a non-position channel with its own scale, such as 'color' or 'size'");
                            continue;
                        };
                        if inherit_scales.contains(&channel) {
                            self.error(
                                expr.syntax().text_range(),
                                "duplicate channel in `inherit_scales`",
                            );
                            continue;
                        }
                        inherit_scales.push(channel);
                    }
                    continue;
                }
                if option.eq_ignore_ascii_case("orient") {
                    match kind {
                        ast::ComponentKind::Tool => {
                            self.report(entry.syntax().text_range(), "a tool draws over the plot, so it takes no `orient`")
                                .help("remove the `orient`, or define a component with `CREATE COMPONENT` to draw in `controls => [...]`");
                            return;
                        }
                        ast::ComponentKind::Mark => {
                            self.report(entry.syntax().text_range(), "a mark draws as a layer of a plot, so it takes no `orient`")
                                .help("remove the `orient`, or define a component with `CREATE COMPONENT` to draw in `controls => [...]`");
                            return;
                        }
                        ast::ComponentKind::Component => {}
                    }
                    if orient.is_some() {
                        self.error(
                            entry.syntax().text_range(),
                            "The definition gives `orient` twice",
                        );
                        continue;
                    }
                    let value = (entry.expr().as_ref()).and_then(super::expr::literal_string);
                    match value.filter(|side| SIDES.contains(&side.as_str())) {
                        Some(side) => orient = Some(side),
                        None => {
                            self.error(entry.syntax().text_range(), ORIENT_SIDES);
                            return;
                        }
                    }
                    continue;
                }
                if option.eq_ignore_ascii_case("stylesheet") {
                    if stylesheet.is_some() {
                        self.error(
                            entry.syntax().text_range(),
                            "The definition gives `stylesheet` twice",
                        );
                        continue;
                    }
                    let expr = entry.expr();
                    let value = expr.as_ref().and_then(super::expr::literal_string);
                    match value.filter(|path| !path.is_empty()) {
                        Some(path) => {
                            let range = expr
                                .map(|e| e.syntax().text_range())
                                .unwrap_or_else(|| entry.syntax().text_range());
                            stylesheet = Some((path, range));
                        }
                        None => {
                            self.error(
                                entry.syntax().text_range(),
                                format!(
                                    "the `stylesheet` of a {noun} is a non-empty string literal"
                                ),
                            );
                            return;
                        }
                    }
                    continue;
                }
                if !option.eq_ignore_ascii_case("description") {
                    self.report(
                        entry.syntax().text_range(),
                        format!("avenger-sql takes no `{option}` option of a {noun} yet"),
                    );
                    return;
                }
            }
        }
        if let Some((_, at)) = focus_ring.filter(|_| !focusable) {
            self.report(
                at,
                format!(
                    "a {noun} without `focusable = TRUE` never has the focus, so it takes no \
                     `focus_ring`"
                ),
            )
            .help("add `focusable = TRUE`, or remove the `focus_ring`");
            return;
        }
        if let Some(at) = activation_at.filter(|_| !focusable) {
            self.error(at, "`activation_keys` requires `focusable = TRUE`");
            return;
        }
        let focus = match (focusable, focus_ring) {
            (false, _) => Focus::None,
            (true, Some((false, _))) => Focus::OwnRing,
            (true, _) => Focus::Ring,
        };

        let Some(body) = create.component_body() else {
            return;
        };
        if !focusable {
            if let Some((value, at)) = key_type_test(&body) {
                self.report(
                    at,
                    format!(
                        "{title} {name} does not take the keyboard focus, so its body reads no \
                         row of the keys or of the focus, and `type` is never '{value}'"
                    ),
                )
                .help(format!(
                    "add `focusable = TRUE` to the OPTIONS of the {noun}"
                ));
                return;
            }
        }
        let mut params = Vec::new();
        let mut valid = true;
        for parameter in (create.param_list().iter()).flat_map(|list| list.parameters()) {
            let Some(param_name) = parameter.name().and_then(|n| n.text()) else {
                return;
            };
            let at = parameter.syntax().text_range();
            if option_name(&param_name).is_some() {
                self.report(
                    at,
                    format!(
                        "`{param_name}` names an option of a {noun}'s call, so a parameter takes \
                         another name"
                    ),
                )
                .help("give the parameter a name of its own");
                valid = false;
                continue;
            }
            let mode = match parameter.mode().map(|token| token.kind()) {
                Some(avenger_sql_syntax::SyntaxKind::OUT_KW) => Mode::Out,
                Some(avenger_sql_syntax::SyntaxKind::INOUT_KW) => Mode::InOut,
                _ => Mode::In,
            };
            let mut pattern = None;
            let mut open_bound = None;
            let mut stream_param = None;
            let mut measure = false;
            let mut measure_default = None;
            let mut columns_param = None;
            let mut tools = false;
            let mut tools_default = None;
            let selection = parameter.param_type().is_some_and(|ty| ty.is_selection());
            let mut param_defaults = crate::aliases::StructDefaults::None;
            let ty = match parameter.param_type() {
                Some(ty) if ty.is_legacy_tool_type() => {
                    valid = false;
                    continue;
                }
                Some(ty) if ty.is_tools() => {
                    tools = true;
                    tools_default = match parameter.expr() {
                        Some(default_expr) => match self.parse_tools_default(&default_expr) {
                            Some(def) => Some(def),
                            None => {
                                valid = false;
                                continue;
                            }
                        },
                        None => None,
                    };
                    None
                }
                Some(ast::ParamType::SelectorType(selector)) => {
                    if selector.columns_kw().is_none() || selector.of_kw().is_some() {
                        valid = false;
                        continue;
                    }
                    let (col_ty, col_pattern) = match selector.ty() {
                        Some(ty) => {
                            let Some(resolved) = generics.open_pattern(self, &ty) else {
                                valid = false;
                                continue;
                            };
                            if generic::has_chart(&resolved) {
                                self.error(
                                    ty.range(),
                                    "a COLUMNS<T> parameter cannot hold a chart",
                                );
                                valid = false;
                                continue;
                            }
                            if generic::symbolic(&resolved) {
                                (None, Some(resolved))
                            } else {
                                (Some(resolved), None)
                            }
                        }
                        None => (None, None),
                    };
                    let col_default = match parameter.expr() {
                        Some(default_expr) => match self.parse_columns_default(&default_expr) {
                            Some(names) => Some(names),
                            None => {
                                valid = false;
                                continue;
                            }
                        },
                        None => None,
                    };
                    columns_param = Some(ColumnsParam {
                        ty: col_ty,
                        pattern: col_pattern,
                        default: col_default,
                    });
                    None
                }
                Some(ast::ParamType::MeasureType(measure_ty)) => {
                    measure = true;
                    match measure_ty.ty() {
                        Some(ty) => {
                            let Some(resolved) = generics.pattern(self, &ty) else {
                                valid = false;
                                continue;
                            };
                            if generic::has_chart(&resolved) || resolved.contains_open_struct() {
                                self.error(
                                    ty.range(),
                                    "a MEASURE<T> parameter cannot hold a chart or open struct",
                                );
                                valid = false;
                                continue;
                            }
                            if generic::symbolic(&resolved) {
                                pattern = Some(resolved);
                                None
                            } else {
                                Some(resolved.field(""))
                            }
                        }
                        None => None,
                    }
                }
                // The validation reports an `OUT` selection, and a selection without a mode is a
                // target too, which the caller's selection holds.
                Some(ast::ParamType::Type(_)) if selection && mode == Mode::In => {
                    self.report(
                        at,
                        "a selection target is INOUT, since the caller's selection holds its clauses",
                    )
                    .help(format!("write `INOUT {param_name} SELECTION`"));
                    valid = false;
                    continue;
                }
                Some(ast::ParamType::Type(_)) if selection => {
                    Some(crate::types::plain(DataType::Boolean))
                }
                Some(ast::ParamType::StreamType(st)) => {
                    if mode == Mode::InOut {
                        self.error(at, "Stream parameters must be IN or OUT, not INOUT");
                        valid = false;
                        continue;
                    }
                    let Some(list) = st.column_list() else {
                        valid = false;
                        continue;
                    };
                    let mut cols = Vec::new();
                    let mut seen_cols = std::collections::HashSet::new();
                    let mut ok_cols = true;
                    for def in list.column_defs() {
                        let (Some(col_name), Some(col_ty)) = (def.name(), def.ty()) else {
                            ok_cols = false;
                            continue;
                        };
                        let Some(col_text) = col_name.text() else {
                            ok_cols = false;
                            continue;
                        };
                        if col_text.eq_ignore_ascii_case("seq") {
                            self.error(
                                col_name.range(),
                                "Stream column cannot be named `seq`; streams assign `seq` automatically",
                            );
                            ok_cols = false;
                            continue;
                        }
                        if def.not_kw().is_some() {
                            self.error(
                                def.range(),
                                "Stream columns are always nullable; remove NOT NULL",
                            );
                            ok_cols = false;
                            continue;
                        }
                        if !seen_cols.insert(col_text.to_ascii_lowercase()) {
                            self.error(
                                col_name.range(),
                                format!("Column {col_text} is named twice"),
                            );
                            ok_cols = false;
                            continue;
                        }
                        let Some(t) = generics.pattern(self, &col_ty) else {
                            ok_cols = false;
                            continue;
                        };
                        if generic::has_chart(&t) {
                            self.error(col_ty.range(), "A chart cannot be a stream column type");
                            ok_cols = false;
                            continue;
                        }
                        if generic::symbolic(&t) {
                            cols.push(StreamColumnParam {
                                name: col_text,
                                ty: None,
                                pattern: Some(t),
                            });
                        } else {
                            cols.push(StreamColumnParam {
                                name: col_text,
                                ty: Some(t.field("").with_nullable(true)),
                                pattern: None,
                            });
                        }
                    }
                    if cols.is_empty() && ok_cols {
                        self.error(at, "STREAM parameter requires at least one column");
                        ok_cols = false;
                    }
                    let optional = match parameter.expr() {
                        Some(ast::Expr::Literal(lit))
                            if lit.kind() == Some(ast::LiteralKind::Null) =>
                        {
                            true
                        }
                        Some(other) => {
                            self.error(other.range(), "Stream parameters only accept DEFAULT NULL");
                            ok_cols = false;
                            false
                        }
                        None => false,
                    };
                    if !ok_cols {
                        valid = false;
                        continue;
                    }
                    stream_param = Some(StreamParam {
                        columns: cols,
                        optional,
                    });
                    None
                }
                Some(ast::ParamType::Type(ty)) => {
                    let resolved = if mode == Mode::In {
                        generics.open_pattern_with_defaults(self, &ty)
                    } else {
                        generics.pattern_with_defaults(self, &ty)
                    };
                    let Some((t, defs)) = resolved else {
                        valid = false;
                        continue;
                    };
                    self.validate_struct_defaults(&t, &defs);
                    param_defaults = defs;
                    if generic::symbolic(&t) {
                        pattern = Some(t);
                        None
                    } else if t.contains_open_struct() {
                        open_bound = Some(t);
                        None
                    } else {
                        Some(t.field(""))
                    }
                }
                Some(ast::ParamType::AnyType(_)) => None,
                // A table parameter is an error of the validation pass.
                _ => return,
            };
            // An `IN` parameter without `NOT AGGREGATE` is a column of the rows of the call,
            // which the view reads through `GROUP ROWS`. Stream, `MEASURE<T>`, and `COLUMNS`
            // parameters are never plain row params.
            let row = stream_param.is_none()
                && !measure
                && columns_param.is_none()
                && !tools
                && parameter.reads_rows();
            if let Some(default) = parameter.expr().filter(|expr| {
                row && (parameter.column_kw().is_some()
                    || !matches!(expr, ast::Expr::Literal(lit) if lit.kind() == Some(ast::LiteralKind::Null)))
            }) {
                self.report(
                    default.syntax().text_range(),
                    format!(
                        "`{param_name}` is a row parameter of the {noun}, a column of the rows \
                         of the call. Only a non-COLUMN row parameter can use DEFAULT NULL"
                    ),
                )
                .help(format!(
                    "remove the DEFAULT, or write `{param_name} {} DEFAULT ... NOT AGGREGATE` \
                     for a value of the call",
                    parameter
                        .param_type()
                        .map(|ty| ty.syntax().text().to_string())
                        .unwrap_or_default()
                ));
                valid = false;
                continue;
            }
            let default = if stream_param.is_some() || columns_param.is_some() || tools {
                None
            } else if measure {
                if let Some(default_expr) = parameter.expr() {
                    let want_ty = match &ty {
                        Some(f) => Ty::of_field(f),
                        None => pattern.clone(),
                    };
                    match self.check_measure_default(&param_name, &default_expr, want_ty.as_ref()) {
                        Some(def) => {
                            measure_default = Some(def);
                            None
                        }
                        None => {
                            valid = false;
                            continue;
                        }
                    }
                } else {
                    None
                }
            } else if selection {
                match parameter.expr() {
                    Some(ast::Expr::Literal(lit)) if lit.kind() == Some(ast::LiteralKind::Null) => {
                        Some(datafusion::logical_expr::Expr::Literal(
                            datafusion::scalar::ScalarValue::Null,
                            None,
                        ))
                    }
                    Some(other) => {
                        self.error(
                            other.range(),
                            "Selection parameters only accept DEFAULT NULL",
                        );
                        valid = false;
                        continue;
                    }
                    None => None,
                }
            } else {
                match parameter.expr() {
                    Some(default) => {
                        let want = match (&ty, &open_bound, &pattern) {
                            (_, Some(bound), _) => ParamTy::Value(bound.clone()),
                            (_, None, Some(p)) if p.contains_open_struct() => {
                                ParamTy::Value(p.clone())
                            }
                            (Some(ty), _, _) => match Ty::of_field(ty) {
                                Some(want) => ParamTy::Value(want),
                                None => {
                                    valid = false;
                                    continue;
                                }
                            },
                            (None, None, _) => ParamTy::Any,
                        };
                        match self.param_default(&default, &want, &param_defaults) {
                            Some(default) => Some(default),
                            None => {
                                valid = false;
                                continue;
                            }
                        }
                    }
                    None => None,
                }
            };
            let options =
                crate::data::parameter_options(parameter.options().as_ref(), &mut self.diagnostics);
            params.push(ComponentParam {
                excludes: options.excludes,
                pattern,
                open_bound,
                definition: parameter
                    .name()
                    .expect("named parameter")
                    .syntax()
                    .text_range(),
                name: param_name,
                mode,
                row,
                measure,
                measure_default,
                columns: columns_param,
                tools,
                tools_default,
                column: parameter.column_kw().is_some(),
                selection,
                stream: stream_param,
                ty,
                struct_defaults: param_defaults,
                default,
            });
        }
        for param in &params {
            for (name, range) in &param.excludes {
                if !params
                    .iter()
                    .any(|p| p.name.eq_ignore_ascii_case(name) && p.name != param.name)
                {
                    self.error(*range, "`excludes` must name another parameter");
                    valid = false;
                }
            }
        }
        if !valid {
            return;
        }
        let mut at_least_one_of = Vec::new();
        if let Some(array) = alternatives {
            for expr in array.exprs() {
                let Some(name) = super::expr::literal_string(&expr) else {
                    self.error(expr.range(), "`at_least_one_of` requires string literals");
                    return;
                };
                let Some(index) = params.iter().position(|p| {
                    p.name.eq_ignore_ascii_case(&name) && p.mode == Mode::In && p.has_default()
                }) else {
                    self.error(expr.range(), format!("`at_least_one_of` requires an optional input parameter, found `{name}`"));
                    return;
                };
                if at_least_one_of.contains(&index) {
                    self.error(
                        expr.range(),
                        format!("duplicate parameter `{name}` in `at_least_one_of`"),
                    );
                    return;
                }
                at_least_one_of.push(index);
            }
            if at_least_one_of.len() < 2 {
                self.error(
                    array.syntax().text_range(),
                    "`at_least_one_of` requires at least two parameter names",
                );
                return;
            }
        }
        if generics
            .check_inputs(
                self,
                params.iter().flat_map(|p| {
                    p.pattern
                        .iter()
                        .chain(p.columns.iter().filter_map(|c| c.pattern.as_ref()))
                        .chain(
                            p.stream
                                .iter()
                                .flat_map(|s| s.columns.iter().filter_map(|c| c.pattern.as_ref())),
                        )
                }),
            )
            .is_none()
        {
            return;
        }
        // A call names a component or tool of the scope, or this one, unless a function of the
        // scope has the name, which a call calls first. The view calls components, whose instances
        // are its private parts, and the statements before it call none.
        if generics
            .validate_body_types(self, create.syntax())
            .is_none()
        {
            return;
        }
        let (statements, view) = split_view(&body);
        if let Some((call, chain)) = view
            .as_ref()
            .and_then(|view| self.component_cycle(&name, view.syntax()))
        {
            self.error(
                call,
                format!("{title} {name} calls itself, as {}", chain.join(" calls ")),
            );
            return;
        }
        // The body reads a parameter by its name, so a variable or a table of the body takes
        // another.
        let local_names = (statements.iter()).flat_map(|stmt| match stmt {
            ast::Stmt::DeclareStmt(declare) => (declare.names())
                .filter_map(|name| Some((name.text()?, name.syntax().text_range())))
                .collect::<Vec<_>>(),
            ast::Stmt::CreateViewStmt(create) => (create.name_path())
                .and_then(|path| Some((path.names()?.join("."), path.syntax().text_range())))
                .into_iter()
                .collect(),
            ast::Stmt::CreateStreamStmt(create) => (create.path())
                .and_then(|path| Some((path.names()?.join("."), path.syntax().text_range())))
                .into_iter()
                .collect(),
            ast::Stmt::CreateTableStmt(create) => (create.name_path())
                .and_then(|path| Some((path.names()?.join("."), path.syntax().text_range())))
                .into_iter()
                .collect(),
            _ => Vec::new(),
        });
        for (local, at) in local_names {
            if (params.iter()).any(|param| param.name.eq_ignore_ascii_case(&local)) {
                self.report(
                    at,
                    format!(
                        "`{local}` is a parameter of {noun} {name}, which the body reads by its name"
                    ),
                )
                .help("give the variable or the table of the body a name of its own");
                return;
            }
        }
        let defined = (statements.iter()).find_map(|stmt| match stmt {
            ast::Stmt::CreateTableStmt(create)
                if create.column_list().is_none()
                    && create
                        .options()
                        .is_some_and(|o| super::script::names_every(o.syntax())) =>
            {
                self.error(
                    create.syntax().text_range(),
                    "A private table with a schedule needs a column list for its previous rows",
                );
                None
            }
            ast::Stmt::CreateFunctionStmt(create) => {
                Some((create.syntax().text_range(), "function"))
            }
            _ => None,
        });
        if let Some((at, kind)) = defined {
            self.report(
                at,
                format!("avenger-sql takes no temporary {kind} in the body of a {noun} yet"),
            )
            .help(format!(
                "create the {kind} in the script, above the {noun}, where its body reads it"
            ));
            return;
        }
        let mut component = Component {
            generics,
            types: Types::new(),
            reads_rows: false,
            nested_rows: false,
            state_rows: false,
            title_params: Vec::new(),
            name,
            kind,
            orient,
            inherit_scales,
            focus,
            activation_keys,
            at_least_one_of,
            params,
            body,
            definition,
            module,
            public,
            description: crate::data::description(
                create.options().as_ref(),
                "a component",
                &mut Vec::new(),
            ),
            stylesheet,
        };
        if !component.conditional_types() && self.component_inputs(&mut component, true).is_none() {
            return;
        }
        self.components.push(component);
    }

    fn component_inputs(&mut self, component: &mut Component, complete: bool) -> Option<()> {
        let (statements, view) = split_view(&component.body);
        let name = &component.name;
        let params = &component.params;
        let title = component.title();
        let definition = component.definition;
        use super::script::Found;
        let body = &component.body;
        let noun = component.noun();
        let is_component = |pass: &Self, call: &ast::CallExpr| {
            let Some(path) = call.path().and_then(|path| path.names()) else {
                return false;
            };
            if !matches!(pass.in_scope(&pass.functions, &path), Found::Missing) {
                return false;
            }
            matches!(path.as_slice(), [one] if one.eq_ignore_ascii_case(name))
                || !matches!(pass.in_scope(&pass.components, &path), Found::Missing)
        };
        component.title_params.clear();
        for call in body.syntax().descendants().filter_map(ast::CallExpr::cast) {
            let Some(names) = call.path().and_then(|p| p.names()) else {
                continue;
            };
            if matches!(names.as_slice(), [n] if n.eq_ignore_ascii_case("ARGUMENT_TITLE"))
                && self.selected(body.syntax(), call.syntax())
                && self.temp_function(&names).is_none()
            {
                let index = self.title_parameter(&call, component)?;
                component.title_params.push((call.range(), index));
            }
        }
        let early = (statements.iter())
            .flat_map(|stmt| stmt.syntax().descendants().filter_map(ast::CallExpr::cast))
            .find(|call| self.selected(body.syntax(), call.syntax()) && is_component(self, call));
        if let Some(call) = early {
            self.report(
                call.syntax().text_range(),
                format!(
                    "the view of {noun} {name}, the last query of its body, calls components, \
                     and its other statements call none"
                ),
            )
            .help("call the component in the view, where its instance draws as a part of this one");
            return None;
        }
        // A nested aggregate owns its own GROUP ROWS.
        let view_rows = view
            .as_ref()
            .and_then(|view| super::inputs::source(self, view.syntax()));
        let mut state_rows = None;
        for stmt in &statements {
            let Some(source) = super::inputs::source(self, stmt.syntax()) else {
                continue;
            };
            let selection = match stmt {
                ast::Stmt::SetStmt(set) => {
                    set.name_ref().and_then(|n| n.text()).is_some_and(|name| {
                        params
                            .iter()
                            .any(|p| p.selection && p.name.eq_ignore_ascii_case(&name))
                    })
                }
                _ => false,
            };
            if selection || !super::inputs::eligible(stmt) {
                self.report(source.text_range(), super::inputs::INVALID)
                    .help(super::inputs::HELP);
                return None;
            }
            state_rows = Some(source);
        }
        component.state_rows = state_rows.is_some();
        if !complete {
            return Some(());
        }
        component.reads_rows = view_rows.is_some();
        component.nested_rows = component.conditional_types()
            && view_rows
                .as_ref()
                .is_some_and(|source| source.ancestors().any(|n| ast::PipeIf::can_cast(n.kind())));
        let input = state_rows.as_ref().or(view_rows.as_ref());
        // Selection fields and argument titles can use a row formal without a scan.
        let row = params.iter().enumerate().find_map(|(i, p)| {
            let named = component.title_params.iter().any(|(_, index)| *index == i);
            ((p.row && (input.is_some() || (!p.column && !named)))
                || p.measure
                || p.columns.is_some())
            .then_some(p)
        });
        match (row, input) {
            (Some(param), None) => {
                let at = (view.as_ref()).map_or(definition, |view| view.syntax().text_range());
                self.report(
                    at,
                    format!(
                        "{title} {name} takes the row parameter `{}`, so read it with `FROM GROUP ROWS` in the body or view",
                        param.name
                    ),
                )
                .help("start a query with `FROM GROUP ROWS`, use `COLUMN` for a selection field, or use `NOT AGGREGATE` for a single value");
                return None;
            }
            (None, Some(source)) => {
                self.report(
                    source.text_range(),
                    format!(
                        "{title} {name} takes no row parameter, so it has no rows of the call to read"
                    ),
                )
                .help("add a parameter without `NOT AGGREGATE`, a column of the rows of the call, or read a table of the script");
                return None;
            }
            _ => {}
        }
        Some(())
    }

    fn specialized_inputs(
        &mut self,
        component: &mut Component,
        complete: bool,
        at: TextRange,
    ) -> Option<()> {
        if component.generics.is_empty() {
            return Some(());
        }
        let saved = std::mem::replace(
            &mut self.type_args,
            component.generics.scope(&component.types),
        );
        if let Some(module) = &component.module {
            self.module_context.push(module.clone());
        }
        let params = std::mem::take(&mut self.params);
        let param_bounds = std::mem::take(&mut self.param_bounds);
        let measure_params = std::mem::take(&mut self.measure_params);
        let bound_tools = std::mem::take(&mut self.bound_tools);
        let restyle_params = std::mem::take(&mut self.restyle_params);
        let origins = std::mem::take(&mut self.static_args);
        let result = self.inlined(&format!("In {}: ", component.name), at, |pass| {
            for stmt in split_view(&component.body).0 {
                pass.check_private_types(&stmt, &component.generics)?;
            }
            if component.conditional_types() {
                pass.component_inputs(component, complete)
            } else {
                Some(())
            }
        });
        self.params = params;
        self.param_bounds = param_bounds;
        self.measure_params = measure_params;
        self.restyle_params = restyle_params;
        self.bound_tools = bound_tools;
        self.static_args = origins;
        if component.module.is_some() {
            self.module_context.pop();
        }
        self.type_args = saved;
        result
    }

    /// The result of `plan`, which plans a statement of the body or the view of `instance`: for
    /// a component or tool of a module, in the scope of its module, as a function of the module
    /// plans, where the body reads the module's items and the names that the module's imports
    /// bind, with the instance's own tables and none of the script's.
    pub(super) fn in_component_scope<R>(
        &mut self,
        instance: usize,
        plan: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let types = self.instances[instance]
            .definition
            .as_ref()
            .map(|d| d.generics.scope(&d.types))
            .unwrap_or_default();
        self.scoped_component(instance, types, plan)
    }

    pub(super) fn in_state_scope<R>(
        &mut self,
        instance: usize,
        plan: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let types = self.bindings[instance]
            .as_ref()
            .map(|b| b.early_types.clone())
            .unwrap_or_default();
        self.scoped_component(instance, types, plan)
    }

    fn scoped_component<R>(
        &mut self,
        instance: usize,
        types: generic::TypeScope,
        plan: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let locals = std::mem::take(&mut self.locals);
        let saved = std::mem::replace(&mut self.type_args, types);
        let value = self.in_component_module(instance, plan);
        self.type_args = saved;
        self.locals = locals;
        value
    }

    fn in_component_module<R>(&mut self, instance: usize, plan: impl FnOnce(&mut Self) -> R) -> R {
        let Some(module) = (self.instances[instance].definition.as_ref())
            .and_then(|component| component.module.clone())
        else {
            return plan(self);
        };
        let own = format!("{}.", self.instances[instance].id).to_ascii_lowercase();
        let is_own = |name: &str| name.to_ascii_lowercase().starts_with(&own);
        let (mine, script): (Vec<_>, Vec<_>) = std::mem::take(&mut self.temp_tables)
            .into_iter()
            .partition(|table| is_own(&table.name));
        let saved = (
            std::mem::take(&mut self.with_names),
            script,
            std::mem::take(&mut self.data_tables),
            std::mem::take(&mut self.later_tables),
        );
        self.temp_tables = mine;
        self.module_context.push(module);
        let result = plan(self);
        self.module_context.pop();
        // The tables that the statement creates are the instance's own.
        let mine = std::mem::take(&mut self.temp_tables);
        (
            self.with_names,
            self.temp_tables,
            self.data_tables,
            self.later_tables,
        ) = saved;
        self.temp_tables.extend(mine);
        result
    }

    /// The model's definition of `component`, which the name of a call reads.
    pub(super) fn component_definition(&self, component: &Component) -> super::Definition {
        super::Definition::Component {
            name: component.name.clone(),
            kind: component.kind,
            definition: component.module.is_none().then_some(component.definition),
            description: component.description.clone(),
            item: self.module_item(component.module.as_deref(), &component.name),
        }
    }

    /// The component or tool definition that `call` resolves to in scope (if not shadowed by a
    /// function in scope or a library function).
    pub(super) fn resolved_component(&self, call: &ast::CallExpr) -> Option<&Component> {
        let names = call.path()?.names()?;
        if !matches!(
            self.in_scope(&self.functions, &names),
            super::script::Found::Missing
        ) {
            return None;
        }
        if let [name] = names.as_slice() {
            if self.library.get(name).is_some() {
                return None;
            }
        }
        self.in_scope(&self.components, &names).one()
    }

    pub(super) fn is_aggregate_component(&self, call: &ast::CallExpr) -> bool {
        if let Some(instance) = self.call_instance(call) {
            if let Some(bindings) = self.bindings[instance].as_ref() {
                return bindings.uses_rows;
            }
        }
        self.resolved_component(call)
            .is_some_and(|component| component.params.iter().any(ComponentParam::is_row_like))
    }

    /// Whether `call` calls a component or tool (including a forward call to one defined or
    /// imported below, whose error is reported when its instance head runs).
    pub(super) fn is_component_call(&self, call: &ast::CallExpr) -> bool {
        if self.resolved_component(call).is_some() {
            return true;
        }
        let Some(names) = call.path().and_then(|path| path.names()) else {
            return false;
        };
        if !matches!(
            self.in_scope(&self.functions, &names),
            super::script::Found::Missing
        ) {
            return false;
        }
        if let [name] = names.as_slice() {
            if self.library.get(name).is_some() {
                return false;
            }
        }
        (self.instances.iter()).any(|instance| {
            instance.path.len() == names.len()
                && (instance.path.iter().zip(&names)).all(|(a, b)| a.eq_ignore_ascii_case(b))
        })
    }

    /// Warns at a pipe `WHERE` above `call`, in its own pipe pipeline, whose condition reads a
    /// variable that a target of the call writes, when the view reads the rows of the call and the
    /// call gives no `domain`: the filter keeps the rows that the target lets through, so a scale
    /// that the view fits to them shrinks as the target moves.
    fn check_self_filter(
        &mut self,
        definition: &Component,
        args: &[Option<Argument>],
        call: &ast::CallExpr,
    ) {
        if !definition.reads_rows && !definition.state_rows {
            return;
        }
        let params = || definition.params.iter().zip(args);
        // A domain that the call gives does not follow the rows.
        let domain = params().any(|(param, arg)| {
            param.name.eq_ignore_ascii_case("domain")
                && arg.as_ref().is_some_and(|(expr, _)| {
                    !matches!(
                        expr,
                        ast::Expr::Literal(lit) if lit.kind() == Some(ast::LiteralKind::Null)
                    )
                })
        });
        if domain {
            return;
        }
        let targets: Vec<String> = params()
            .filter(|(param, _)| param.mode != Mode::In && !param.selection)
            .filter_map(|(_, arg)| arg.as_ref())
            .filter_map(|(expr, _)| super::selection::single_name(expr).map(|(name, _)| name))
            .collect();
        if targets.is_empty() {
            return;
        }
        // Stay within the enclosing query's direct pipe operators so filters from sibling
        // `UNION ALL` branches or unrelated subqueries are never blamed.
        let Some(query) = call.syntax().ancestors().find_map(ast::Query::cast) else {
            return;
        };
        let start = call.syntax().text_range().start();
        let filters = query
            .pipe_operators()
            .filter_map(|op| match op {
                ast::PipeOperator::PipeWhere(where_op) => Some(where_op),
                _ => None,
            })
            .filter(|op| op.syntax().text_range().end() <= start);
        for op in filters {
            let Some(condition) = op.condition() else {
                continue;
            };
            let read = (condition.syntax().descendants())
                .filter_map(ast::PathExpr::cast)
                .filter_map(|path| path.path()?.names())
                .find_map(|names| match names.as_slice() {
                    [name] => (targets.iter()).find(|target| target.eq_ignore_ascii_case(name)),
                    _ => None,
                });
            let Some(target) = read else {
                continue;
            };
            let message = format!(
                "this filter keeps the rows of the call of {} by `{target}`, which the call \
                 writes, so the scale that its view fits to the rows follows the filter as \
                 `{target}` moves",
                definition.name
            );
            let mut warning = super::Diagnostic::new(condition.syntax().text_range(), message);
            warning.help(format!(
                "filter the rows after the call, test `{target}` in a channel of the marks, or \
                 give the call a `domain`, which does not follow its rows"
            ));
            self.warnings.push(warning);
        }
    }

    /// The instance of `call`: a call of the script calls an instance of the script, and a call
    /// of a view calls an instance of the instance whose view it is.
    pub(super) fn call_instance(&self, call: &ast::CallExpr) -> Option<usize> {
        let range = call.syntax().text_range();
        self.instances
            .iter()
            .position(|instance| instance.parent == self.instance && instance.range() == range)
    }

    /// The call in `view`, the view of the component `name` that the pass defines, that leads
    /// back to `name`, with the chain of the components that it calls, as `["a", "b", "a"]`.
    /// A cycle stays in one scope, the script's or one module's, since a module reads no
    /// component of its importers, and it reaches `name` through the components of the scope
    /// defined above it, so the definition of its last component reports it.
    fn component_cycle(
        &self,
        name: &str,
        view: &avenger_sql_syntax::SyntaxNode,
    ) -> Option<(TextRange, Vec<String>)> {
        use super::script::Found;
        let module = self.module_context.last().cloned();
        let is_function = |called: &str| {
            self.library.get(called).is_some()
                || (self.functions.iter())
                    .any(|f| f.module == module && f.name.eq_ignore_ascii_case(called))
                || !matches!(
                    self.in_scope(&self.functions, &[called.to_string()]),
                    Found::Missing
                )
        };
        let calls = |node: &avenger_sql_syntax::SyntaxNode| -> Vec<(String, TextRange)> {
            (node.descendants().filter_map(ast::CallExpr::cast))
                .filter(|call| self.selected(node, call.syntax()))
                .filter_map(|call| {
                    let path = call.path()?.names()?;
                    let [one] = path.as_slice() else {
                        return None;
                    };
                    (!is_function(one)).then(|| (one.clone(), call.syntax().text_range()))
                })
                .collect()
        };
        let component = |called: &str| {
            (self.components.iter())
                .find(|known| known.module == module && known.name.eq_ignore_ascii_case(called))
        };
        // A search of the components that the view reaches, each with the chain to it.
        let mut seen: Vec<String> = Vec::new();
        for (first, at) in calls(view) {
            let mut stack = vec![(first, vec![name.to_string()])];
            while let Some((called, mut chain)) = stack.pop() {
                if called.eq_ignore_ascii_case(name) {
                    chain.push(name.to_string());
                    return Some((at, chain));
                }
                let Some(known) = component(&called) else {
                    continue;
                };
                if seen
                    .iter()
                    .any(|seen| seen.eq_ignore_ascii_case(&known.name))
                {
                    continue;
                }
                seen.push(known.name.clone());
                chain.push(known.name.clone());
                if let Some(view) = known.view() {
                    for (next, _) in calls(view.syntax()) {
                        stack.push((next, chain.clone()));
                    }
                }
            }
        }
        None
    }

    /// The prefix of the errors of the body of `instance`, and the range where they go: the
    /// first call of the instance of the script that it is part of, after the components of the
    /// views that lead to it, as `In range: In knob: `.
    pub(super) fn instance_errors(&self, instance: usize) -> (String, TextRange) {
        let mut prefix = String::new();
        let mut at = instance;
        loop {
            prefix = format!("In {}: {prefix}", self.instances[at].component);
            match self.instances[at].parent {
                Some(parent) => at = parent,
                None => return (prefix, self.instances[at].range()),
            }
        }
    }

    /// The instance of the script that `instance` is part of: itself, or the instance of the
    /// script whose view leads to it.
    pub(super) fn root_instance(&self, instance: usize) -> usize {
        let mut at = instance;
        while let Some(parent) = self.instances[at].parent {
            at = parent;
        }
        at
    }

    /// A row parameter of the current component or tool.
    pub(super) fn row_param(&self, name: &str) -> Option<(&Component, &ComponentParam)> {
        let component = self.instances[self.instance?].definition.as_ref()?;
        let param = component
            .params
            .iter()
            .find(|p| p.row && p.name.eq_ignore_ascii_case(name))?;
        Some((component, param))
    }

    /// The component or tool of `instance`, which its head finds: one that the script defines
    /// above its defining call, or one of an imported module.
    pub(super) fn instance_component(&self, instance: usize) -> Option<Component> {
        self.instances[instance].definition.clone()
    }

    /// Finds the component or tool that the path of the defining call of `instance` names, in the
    /// scope of the script, and keeps it for the instance, or `None` with an error.
    fn find_component(&mut self, instance: usize) -> Option<Component> {
        use super::script::Found;
        let range = self.instances[instance].range();
        let path = self.instances[instance].path.clone();
        let found = match self.in_scope(&self.components, &path) {
            Found::One(component) => Ok(component.clone()),
            Found::Missing => Err(None),
            Found::Ambiguous(modules) => Err(Some(modules)),
        };
        match found {
            Ok(component) => {
                self.instances[instance].definition = Some(component.clone());
                Some(component)
            }
            Err(None) => {
                let name = path.join(".");
                match path.len() {
                    1 => self.error(
                        range,
                        format!(
                            "Component {name} is created below this call, or its definition has \
                             an error: a call follows the CREATE COMPONENT (or CREATE \
                             TOOL) of its definition"
                        ),
                    ),
                    _ => self.error(
                        range,
                        format!(
                            "Component {name} is imported below this call, or its definition has \
                             an error: a call follows the IMPORT MODULE of its component"
                        ),
                    ),
                }
                None
            }
            Err(Some(modules)) => {
                let name = path.join(".");
                let listed = (modules.iter())
                    .map(|module| format!("`{module}`"))
                    .collect::<Vec<_>>()
                    .join(" and ");
                self.report(
                    range,
                    format!(
                        "Component name {name} is ambiguous: the imports of all of the items of {listed} bind it"
                    ),
                )
                .help(format!(
                    "import the one to call by its name, as `IMPORT MODULE {}.{name}`",
                    modules[0]
                ));
                None
            }
        }
    }

    /// Validate built-ins before binding positional arguments or targets.
    pub(super) fn bind_options(
        &mut self,
        kind: ast::ComponentKind,
        component_name: &str,
        call: &ast::CallExpr,
    ) -> Option<CallOptions> {
        let mut options = CallOptions::default();
        let mut seen = Vec::new();
        let mut complete = true;
        let start = self.diagnostics.len();
        for (name, arg) in call_options(call) {
            if seen.contains(&name) {
                self.error(arg.range(), format!("The call gives `{name}` twice"));
                continue;
            }
            seen.push(name);
            if name == "orient" && kind != ast::ComponentKind::Component {
                let message = match kind {
                    ast::ComponentKind::Tool => {
                        format!(
                            "Tool {} draws over the plot, so its call takes no `orient`",
                            component_name
                        )
                    }
                    ast::ComponentKind::Mark => {
                        format!(
                            "Mark {} draws as a layer of a plot, so its call takes no `orient`",
                            component_name
                        )
                    }
                    ast::ComponentKind::Component => unreachable!(),
                };
                self.report(arg.range(), message)
                    .help("remove the `orient`");
                continue;
            }
            let Some(expr) = arg.expr() else {
                complete = false;
                continue;
            };
            let at = expr.syntax().text_range();
            match name {
                "orient" => {
                    options.orient = super::expr::literal_string(&expr)
                        .filter(|side| SIDES.contains(&side.as_str()));
                    if options.orient.is_none() {
                        self.error(at, ORIENT_SIDES);
                    }
                }
                "id" => {
                    let noun = kind.noun();
                    let reason = match super::expr::literal_string(&expr) {
                        None => "is a string literal",
                        Some(id) if avenger_chart::valid_scope_id(&id) => continue,
                        Some(id) if id.is_empty() => "is not empty",
                        Some(id) if id.contains('.') => "has no dot, because the ids of its instance's marks and widgets are qualified by the `id` and a dot",
                        Some(_) => "contains no whitespace",
                    };
                    self.error(at, format!("the `id` of a {noun}'s call {reason}"));
                }
                "classes" => {
                    let empty = datafusion::common::DFSchema::empty();
                    let scope = super::expr::Scope::constant(&empty, "component classes");
                    let Some(value) = self.expr(&expr, scope) else {
                        complete = false;
                        continue;
                    };
                    match class_names(&value) {
                        Some(classes) => options.classes = classes,
                        None => self.error(at, "`classes` takes a constant array of nonempty strings without whitespace"),
                    }
                }
                _ => unreachable!(),
            }
        }
        (complete && self.diagnostics.len() == start).then_some(options)
    }

    /// The arguments of `call` by the parameters of `component`, in order, each with its
    /// marker, or `None` for a parameter that the call leaves out, or `None` with an error.
    fn component_args(
        &mut self,
        component: &Component,
        call: &ast::CallExpr,
    ) -> Option<Vec<Option<Argument>>> {
        if let Some(receiver) = call.receiver() {
            if !component.params.first().is_some_and(|p| {
                p.mode == Mode::In && !p.column && !p.selection && p.stream.is_none()
            }) {
                self.error(
                    receiver.range(),
                    "A chained call needs an ordinary IN value as its first parameter",
                );
                return None;
            }
        }
        let mut args = vec![None; component.params.len()];
        let mut named = false;
        let slots = component
            .params
            .iter()
            .map(ComponentParam::slot)
            .collect::<Vec<_>>();
        let mut position = 0;
        let mut ok = true;
        for argument in call.arg_list().iter().flat_map(|list| list.arguments()) {
            match argument {
                ast::Argument::LambdaArg(arg) => {
                    self.unexpected_lambda(&arg);
                    return None;
                }
                ast::Argument::Arg(arg) => {
                    let expr = arg.expr()?;
                    if named {
                        self.error(
                            arg.range(),
                            "A positional argument cannot follow a named argument",
                        );
                        return None;
                    }
                    if position >= slots.len() {
                        self.error(
                            arg.syntax().text_range(),
                            format!(
                                "{} {} takes {} arguments",
                                component.title(),
                                component.name,
                                component.params.len()
                            ),
                        );
                        return None;
                    }
                    args[position] = Some((expr, arg.amp()));
                    position += 1;
                }
                ast::Argument::NamedArg(arg) => {
                    named = true;
                    let (Some(name), Some(expr)) =
                        (arg.name_ref().and_then(|name| name.text()), arg.expr())
                    else {
                        return None;
                    };
                    if option_name(&name).is_some() {
                        continue;
                    }
                    let at = slots
                        .iter()
                        .position(|param| param.name.eq_ignore_ascii_case(&name));
                    match at {
                        Some(at) if args[at].is_none() => args[at] = Some((expr, arg.amp())),
                        Some(_) => {
                            self.error(
                                arg.syntax().text_range(),
                                format!("The call gives `{name}` twice"),
                            );
                            ok = false;
                        }
                        None => {
                            self.error(
                                arg.syntax().text_range(),
                                format!(
                                    "{} {} has no parameter `{name}`",
                                    component.title(),
                                    component.name
                                ),
                            );
                            ok = false;
                        }
                    }
                }
                _ => {
                    self.error(
                        argument.syntax().text_range(),
                        format!("a {} takes no table argument", component.noun()),
                    );
                    ok = false;
                }
            }
        }
        let alternatives = &component.at_least_one_of;
        if ok && !alternatives.is_empty() && alternatives.iter().all(|&i| args[i].is_none()) {
            let names = alternatives
                .iter()
                .map(|&i| format!("`{}`", component.params[i].name))
                .collect::<Vec<_>>()
                .join(", ");
            self.error(
                call.syntax().text_range(),
                format!(
                    "{} {} requires at least one of {names}",
                    component.title(),
                    component.name
                ),
            );
            return None;
        }
        ok.then_some(args)
    }

    fn specialize_head(
        &mut self,
        component: &mut Component,
        args: &[Option<Argument>],
        values: &mut [(String, datafusion::logical_expr::Expr)],
        at: TextRange,
    ) -> Option<()> {
        let uses_rows = uses_rows(component, args);
        let empty = datafusion::common::DFSchema::empty();
        let scope = super::expr::Scope::constant(&empty, "a component argument");
        let mut early = component.generics.needed(
            component
                .params
                .iter()
                .filter(|p| !uses_rows || !p.is_row_like())
                .flat_map(|p| {
                    p.pattern.iter().chain(
                        p.stream
                            .iter()
                            .flat_map(|s| s.columns.iter().filter_map(|c| c.pattern.as_ref())),
                    )
                }),
        );
        let mut evidence = Evidence::default();
        // Track IN evidence first so OUT stream parameters unify from value/IN arguments first,
        // and fall back to OUT target column types only for type variables not seen in IN params.
        let in_patterns: Vec<Ty> = component
            .params
            .iter()
            .zip(args.iter())
            .filter(|(p, arg)| p.mode == Mode::In && !p.is_row_like() && !p.tools && arg.is_some())
            .flat_map(|(p, _)| {
                p.pattern.iter().cloned().chain(
                    p.stream
                        .iter()
                        .flat_map(|s| s.columns.iter().filter_map(|c| c.pattern.clone())),
                )
            })
            .collect();
        let in_vars = component.generics.needed(in_patterns.iter());
        for (p, arg) in component.params.iter_mut().zip(args) {
            if p.is_row_like() || p.tools {
                continue;
            }
            if let Some(stream) = &mut p.stream {
                let Some((arg_expr, _)) = arg else {
                    continue;
                };
                if p.mode == Mode::In {
                    let resolved = self.resolve_stream_source_expr(arg_expr)?;
                    let src_cols = self.resolved_stream_columns(&resolved);
                    for col in &stream.columns {
                        let Some(pattern) = &col.pattern else {
                            continue;
                        };
                        if let Some((_, src_ty)) = src_cols
                            .iter()
                            .find(|(n, _)| n.eq_ignore_ascii_case(&col.name))
                        {
                            if let Some(actual) = Ty::of_arrow(src_ty) {
                                evidence.observe(
                                    self,
                                    pattern,
                                    &actual,
                                    None,
                                    false,
                                    arg_expr.range(),
                                )?;
                            }
                        }
                    }
                } else if p.mode == Mode::Out {
                    let Some((target_name, span)) = super::selection::single_name(arg_expr) else {
                        continue;
                    };
                    let target_cols = self.writable_stream_columns(&target_name);
                    if let Some(cols) = target_cols {
                        for col in &stream.columns {
                            let Some(pattern) = &col.pattern else {
                                continue;
                            };
                            // Only observe OUT column type if this pattern introduces a type var
                            // not already constrained by IN arguments.
                            let col_vars = component.generics.needed(std::iter::once(pattern));
                            let all_in = col_vars.is_subset_of(&in_vars);
                            if !all_in {
                                if let Some((_, tgt_ty)) =
                                    cols.iter().find(|(n, _)| n.eq_ignore_ascii_case(&col.name))
                                {
                                    if let Some(actual) = Ty::of_arrow(tgt_ty) {
                                        evidence
                                            .observe(self, pattern, &actual, None, true, span)?;
                                    }
                                }
                            }
                        }
                    }
                }
                continue;
            }
            let (Some(pattern), Some((arg, _))) = (&p.pattern, arg) else {
                continue;
            };
            if p.mode == Mode::In {
                let (_, expr) = values.iter().find(|(n, _)| n == &p.name)?;
                let input = self.call_input(expr, Some(arg), scope)?;
                evidence.add(self, pattern, input, arg.range())?;
            } else {
                let Some((target, span)) = super::selection::single_name(arg) else {
                    self.error(arg.range(), format!("Expected a variable for {}", p.name));
                    return None;
                };
                // The normal target check records the use after inference.
                let Some(var) = self
                    .declared_variable(&target)
                    .and_then(|name| self.variables.iter().find(|v| v.name == name))
                else {
                    self.error(span, format!("Unrecognized name: {target}"));
                    return None;
                };
                let actual = Ty::of_field(&var.ty)?;
                p.ty = Some(var.ty.clone());
                evidence.observe(self, pattern, &actual, None, true, span)?;
            }
        }
        let rows = component.generics.needed(
            component
                .params
                .iter()
                .zip(args.iter())
                .filter(|(p, arg)| p.is_row_like() && arg.is_some())
                .flat_map(|(p, _)| {
                    p.pattern
                        .iter()
                        .chain(p.columns.iter().filter_map(|c| c.pattern.as_ref()))
                }),
        );
        let mut chart_mismatch = false;
        for (p, arg) in component.params.iter().zip(args.iter()) {
            if p.is_row_like() || p.mode != Mode::In || p.stream.is_some() || p.ty.is_none() {
                continue;
            }
            let Some((arg_expr, _)) = arg else {
                continue;
            };
            if let Some((_, planned)) = values.iter().find(|(n, _)| n == &p.name) {
                chart_mismatch |= self.report_chart_for_non_chart_param(
                    component,
                    p,
                    planned,
                    scope.schema,
                    arg_expr.range(),
                );
            }
        }
        if chart_mismatch {
            return None;
        }
        early.defer(&rows, &evidence);
        component.types = early.resolve(self, &evidence, at)?;
        for (p, arg) in component
            .params
            .iter_mut()
            .zip(args)
            .filter(|(p, _)| !p.is_row_like())
        {
            if let Some(stream) = &mut p.stream {
                for col in &mut stream.columns {
                    let Some(pattern) = &col.pattern else {
                        continue;
                    };
                    if generic::has_unbound(pattern, &component.types) {
                        continue;
                    }
                    let t = generic::concrete(self, pattern, &component.types, at)?;
                    if generic::has_chart(&t) {
                        self.error(at, "A chart cannot be a stream column type");
                        return None;
                    }
                    col.ty = Some(t.field("").with_nullable(true));
                }
                continue;
            }
            let Some(pattern) = &p.pattern else {
                continue;
            };
            if generic::has_unbound(pattern, &component.types) {
                continue;
            }
            let t = generic::concrete(self, pattern, &component.types, at)?;
            if p.mode != Mode::In && generic::has_chart(&t) {
                self.error(at, "A chart cannot be a private state type");
                return None;
            }
            if t.contains_open_struct() {
                p.open_bound = Some(t.clone());
            } else if let Some(actual) = &p.ty {
                if !generic::same_type(&Ty::of_field(actual)?, &t) {
                    self.error(at, format!("Target {} must have type {t}", p.name));
                    return None;
                }
            } else {
                p.ty = Some(t.field(""));
            }
            if p.mode == Mode::In {
                let (_, value) = values.iter_mut().find(|(n, _)| n == &p.name)?;
                *value =
                    self.generic_value(value.clone(), &t, at, scope, arg.as_ref().map(|(s, _)| s))?;
            }
        }
        Some(())
    }

    /// The plans of the head of `instance`: the checks of its defining call, the bindings of its
    /// targets, and the instance's own variable of each `OUT` target that the call leaves out,
    /// which starts `NULL`.
    pub(super) fn instance_head(&mut self, instance: usize) -> Vec<super::StatementPlan> {
        let errors = self.diagnostics.len();
        let range = self.instances[instance].range();
        let call = self.instances[instance].call.clone();
        let id = self.instances[instance].id.clone();
        let Some(mut component) = self.find_component(instance) else {
            return Vec::new();
        };
        if let Some(parent) = self.instances[instance].parent {
            let mut cursor = Some(parent);
            while let Some(i) = cursor {
                if self.instances[i].definition.as_ref().is_some_and(|d| {
                    d.module == component.module && d.name.eq_ignore_ascii_case(&component.name)
                }) {
                    self.error(
                        range,
                        format!("{} {} calls itself", component.title(), component.name),
                    );
                    return Vec::new();
                }
                cursor = self.instances[i].parent;
            }
            if self.child_errors(instance, parent, &component) {
                return Vec::new();
            }
        }
        let (Some(options), Some(args)) = (
            self.bind_options(component.kind, &component.name, &call),
            self.component_args(&component, &call),
        ) else {
            return Vec::new();
        };
        for (param, arg) in component.params.iter().zip(&args) {
            if arg.is_none() {
                continue;
            }
            for (name, _) in &param.excludes {
                if component
                    .params
                    .iter()
                    .zip(&args)
                    .any(|(p, v)| p.name.eq_ignore_ascii_case(name) && v.is_some())
                {
                    self.error(
                        call.syntax().text_range(),
                        format!(
                            "Arguments `{}` and `{name}` cannot be supplied together",
                            param.name
                        ),
                    );
                    return Vec::new();
                }
            }
        }
        // Account for all target markers even if another argument cannot be typed.
        for (param, arg) in component.params.iter().zip(&args) {
            if param.mode != Mode::In {
                if let Some((value, marker)) = arg {
                    self.target_marker(
                        marker.as_ref(),
                        value,
                        &format!("{} {}", component.noun(), component.name),
                    );
                }
            }
        }
        let uses_rows = uses_rows(&component, &args);
        let early = if component.generics.is_empty() {
            None
        } else {
            let Some((mut params, restyle_params)) = self.instance_params(&component, &args) else {
                if self.diagnostics.len() == errors {
                    if let Some((param, _)) = component.params.iter().zip(&args).find(|(p, a)| {
                        p.mode == Mode::In && p.stream.is_none() && a.is_none() && !p.has_default()
                    }) {
                        self.error(
                            range,
                            format!(
                                "{} {} takes `{}`, a parameter without a DEFAULT",
                                component.title(),
                                component.name,
                                param.name
                            ),
                        );
                    } else {
                        self.error(range, "Missing a component input");
                    }
                }
                return Vec::new();
            };
            if self
                .specialize_head(&mut component, &args, &mut params, range)
                .is_none()
            {
                return Vec::new();
            }
            let complete = !uses_rows;
            if self
                .specialized_inputs(&mut component, complete, range)
                .is_none()
            {
                return Vec::new();
            }
            self.instances[instance].definition = Some(component.clone());
            Some((params, restyle_params))
        };

        let mut names = Vec::new();
        let mut plans = Vec::new();
        let mut in_streams = Vec::new();
        let mut out_streams = Vec::new();
        for (param, arg) in component.params.iter().zip(&args) {
            if let Some(stream_param) = &param.stream {
                let concrete_cols: Option<Vec<(String, DataType)>> = stream_param
                    .columns
                    .iter()
                    .map(|c| Some((c.name.clone(), c.ty.as_ref()?.data_type().clone())))
                    .collect();
                let Some(declared_cols) = concrete_cols else {
                    self.error(
                        range,
                        format!(
                            "Could not determine column types for stream parameter `{}` of {} {}",
                            param.name,
                            component.noun(),
                            component.name
                        ),
                    );
                    continue;
                };
                if param.mode == Mode::In {
                    match arg {
                        None if stream_param.optional => {
                            let mut fields = vec![Field::new("seq", DataType::Int64, false)];
                            for (n, t) in &declared_cols {
                                fields.push(Field::new(n, t.clone(), true));
                            }
                            let empty_name = self.fresh_stream_name("$__empty_in");
                            let empty_stream = std::sync::Arc::new(
                                avenger_streaming::declaration::Stream::writable(
                                    empty_name,
                                    std::sync::Arc::new(datafusion::arrow::datatypes::Schema::new(
                                        fields,
                                    )),
                                ),
                            );
                            self.streams.register(empty_stream.clone());
                            in_streams.push(InStreamBinding {
                                param: param.name.clone(),
                                source: empty_stream,
                                columns: declared_cols,
                                raw_events: false,
                            });
                        }
                        None => {
                            self.error(
                                range,
                                format!(
                                    "{} {} requires IN stream argument `{}`",
                                    component.title(),
                                    component.name,
                                    param.name
                                ),
                            );
                        }
                        Some((value, marker)) => {
                            if let Some(m) = marker {
                                self.error(
                                    m.text_range(),
                                    format!(
                                        "IN stream `{}` is read-only; pass it without &",
                                        param.name
                                    ),
                                );
                                continue;
                            }
                            if let Some(resolved) = self.resolve_stream_source_expr(value) {
                                let src_cols = self.resolved_stream_columns(&resolved);
                                let mut ok = true;
                                for (col_name, param_ty) in &declared_cols {
                                    let Some((_, src_ty)) = src_cols
                                        .iter()
                                        .find(|(n, _)| n.eq_ignore_ascii_case(col_name))
                                    else {
                                        self.error(
                                            value.range(),
                                            format!(
                                                "Stream passed to `{}` is missing required column `{col_name}`",
                                                param.name
                                            ),
                                        );
                                        ok = false;
                                        continue;
                                    };
                                    let valid_coercion =
                                        match (Ty::of_arrow(src_ty), Ty::of_arrow(param_ty)) {
                                            (Some(s), Some(p)) => {
                                                crate::library::form::coercion(&s, false, &p)
                                                    .is_some()
                                            }
                                            _ => src_ty == param_ty,
                                        };
                                    if !valid_coercion {
                                        self.error(
                                            value.range(),
                                            format!(
                                                "Column `{col_name}` of stream passed to `{}` has type {}, which cannot widen losslessly to {}",
                                                param.name,
                                                crate::types::googlesql_name(src_ty),
                                                crate::types::googlesql_name(param_ty),
                                            ),
                                        );
                                        ok = false;
                                    }
                                }
                                if ok {
                                    let binding = match resolved {
                                        super::streams::ResolvedStream::RawEvents(_) => {
                                            let dummy = std::sync::Arc::new(
                                                avenger_streaming::declaration::Stream::writable(
                                                    "avenger.events".to_owned(),
                                                    avenger_chart::events::schema(),
                                                ),
                                            );
                                            InStreamBinding {
                                                param: param.name.clone(),
                                                source: dummy,
                                                columns: declared_cols,
                                                raw_events: true,
                                            }
                                        }
                                        super::streams::ResolvedStream::Stream(s) => {
                                            InStreamBinding {
                                                param: param.name.clone(),
                                                source: s,
                                                columns: declared_cols,
                                                raw_events: false,
                                            }
                                        }
                                        super::streams::ResolvedStream::InParam(parent_b) => {
                                            InStreamBinding {
                                                param: param.name.clone(),
                                                source: parent_b.source,
                                                columns: declared_cols,
                                                raw_events: parent_b.raw_events,
                                            }
                                        }
                                    };
                                    in_streams.push(binding);
                                }
                            }
                        }
                    }
                } else {
                    // OUT stream parameter.
                    match arg {
                        None if stream_param.optional => {
                            out_streams.push(OutStreamBinding {
                                param: param.name.clone(),
                                target: None,
                                columns: declared_cols,
                            });
                        }
                        None => {
                            self.error(
                                range,
                                format!(
                                    "{} {} requires OUT stream argument `{}`, as `&stream_name`",
                                    component.title(),
                                    component.name,
                                    param.name
                                ),
                            );
                        }
                        Some((value, _)) => {
                            let Some((target_name, at)) = super::selection::single_name(value)
                            else {
                                self.error(
                                    value.range(),
                                    format!(
                                        "OUT stream `{}` of {} {} expects a writable stream name, as `&name`",
                                        param.name,
                                        component.noun(),
                                        component.name
                                    ),
                                );
                                continue;
                            };
                            // Forwarding parent's OUT stream parameter?
                            if let Some(parent_out) = self.out_stream_param(&target_name) {
                                let mut ok = true;
                                for (col_name, param_ty) in &declared_cols {
                                    let Some((_, parent_ty)) = parent_out
                                        .columns
                                        .iter()
                                        .find(|(n, _)| n.eq_ignore_ascii_case(col_name))
                                    else {
                                        self.error(
                                            at,
                                            format!(
                                                "OUT stream `{target_name}` is missing column `{col_name}` required by `{}`",
                                                param.name
                                            ),
                                        );
                                        ok = false;
                                        continue;
                                    };
                                    let valid_coercion =
                                        match (Ty::of_arrow(param_ty), Ty::of_arrow(parent_ty)) {
                                            (Some(p), Some(c)) => {
                                                crate::library::form::coercion(&p, false, &c)
                                                    .is_some()
                                            }
                                            _ => param_ty == parent_ty,
                                        };
                                    if !valid_coercion {
                                        self.error(
                                            at,
                                            format!(
                                                "OUT stream `{}` writes {} to `{col_name}`, which cannot widen losslessly to {}",
                                                param.name,
                                                crate::types::googlesql_name(param_ty),
                                                crate::types::googlesql_name(parent_ty),
                                            ),
                                        );
                                        ok = false;
                                    }
                                }
                                if ok {
                                    out_streams.push(OutStreamBinding {
                                        param: param.name.clone(),
                                        target: parent_out.target,
                                        columns: declared_cols,
                                    });
                                }
                                continue;
                            }
                            let key = self.read_table(&target_name);
                            let found = key.and_then(|k| self.stream_named(&k));
                            let Some((def_range, stream)) = found else {
                                if self.declared_variable(&target_name).is_some() {
                                    self.report(
                                        at,
                                        format!("Variable `{target_name}` is not a writable stream"),
                                    )
                                    .help(format!(
                                        "add `WITH STREAM` to `DECLARE {target_name}` or declare `CREATE STREAM {target_name} (...)`"
                                    ));
                                } else {
                                    self.error(
                                        at,
                                        format!(
                                            "No writable stream named `{target_name}` exists in this scope"
                                        ),
                                    );
                                }
                                continue;
                            };
                            self.use_name(
                                at,
                                super::Definition::Query {
                                    name: stream.name.clone(),
                                    definition: Some(def_range),
                                },
                            );
                            if stream.source
                                != avenger_streaming::declaration::StreamSource::Writable
                            {
                                self.error(
                                    at,
                                    format!(
                                        "Stream `{target_name}` is read-only; OUT stream `{}` requires a writable stream",
                                        param.name
                                    ),
                                );
                                continue;
                            }
                            let mut ok = true;
                            for (col_name, param_ty) in &declared_cols {
                                let Some(target_field) = stream
                                    .schema
                                    .fields()
                                    .iter()
                                    .skip(1)
                                    .find(|f| f.name().eq_ignore_ascii_case(col_name))
                                else {
                                    self.error(
                                        at,
                                        format!(
                                            "Target stream `{target_name}` is missing column `{col_name}` required by OUT stream `{}`",
                                            param.name
                                        ),
                                    );
                                    ok = false;
                                    continue;
                                };
                                let target_ty = target_field.data_type();
                                let valid_coercion =
                                    match (Ty::of_arrow(param_ty), Ty::of_arrow(target_ty)) {
                                        (Some(p), Some(c)) => {
                                            crate::library::form::coercion(&p, false, &c).is_some()
                                        }
                                        _ => param_ty == target_ty,
                                    };
                                if !valid_coercion {
                                    self.error(
                                        at,
                                        format!(
                                            "OUT stream `{}` writes {} to column `{col_name}`, which cannot widen losslessly to {}",
                                            param.name,
                                            crate::types::googlesql_name(param_ty),
                                            crate::types::googlesql_name(target_ty),
                                        ),
                                    );
                                    ok = false;
                                }
                            }
                            if ok {
                                out_streams.push(OutStreamBinding {
                                    param: param.name.clone(),
                                    target: Some(stream),
                                    columns: declared_cols,
                                });
                            }
                        }
                    }
                }
                continue;
            }
            if param.mode == Mode::In {
                if param.tools {
                    continue;
                }
                // Reject computed arguments before planning a body that may read the
                // view's event keys. A failed view cannot supply those keys.
                if let Some((value, _)) = arg.as_ref().filter(|_| param.column) {
                    if !matches!(
                        super::selection_set::unparen(value.clone()),
                        Some(ast::Expr::PathExpr(_))
                    ) {
                        self.column_argument_error(&param.name, value.syntax().text_range());
                    }
                }
                if arg.is_none() && !param.has_default() {
                    self.error(
                        range,
                        format!(
                            "{} {} takes `{}`, a parameter without a DEFAULT",
                            component.title(),
                            component.name,
                            param.name
                        ),
                    );
                }
                continue;
            }
            let Some((value, _)) = arg else {
                if param.mode == Mode::InOut {
                    if param.selection && param.default.is_some() {
                        let own = own_name(&id, &param.name);
                        if self.declared(&own) {
                            self.own_name_taken(&id, &param.name, &own, range);
                            continue;
                        }
                        self.selections.push(super::selection::Selection {
                            name: own.clone(),
                            resolution: avenger_selection::Resolution::Intersect,
                            description: None,
                            definition: match component.module {
                                Some(_) => self.instance_errors(instance).1,
                                None => component.definition,
                            },
                            fields: Some(Vec::new()),
                        });
                        names.push((param.name.clone(), own));
                        continue;
                    }
                    self.error(
                        range,
                        format!(
                            "{} {} reads and writes its target `{}`, so the call gives a \
                             variable of it, as `&{}`",
                            component.title(),
                            component.name,
                            param.name,
                            param.name
                        ),
                    );
                    continue;
                }
                // The instance's own variable of an `OUT` target that the call leaves out, which
                // takes the declared type of the target.
                let Some(ty) = param.ty.clone() else {
                    self.report(
                        range,
                        format!(
                            "{} {} writes its target `{}` of ANY TYPE, which takes the \
                             type of the caller's variable, so the call gives a variable of it, \
                             as `&{}`",
                            component.title(),
                            component.name,
                            param.name,
                            param.name
                        ),
                    )
                    .help("declare the variable in the script, with the type to write");
                    continue;
                };
                let own = own_name(&id, &param.name);
                if self.declared(&own) {
                    self.own_name_taken(&id, &param.name, &own, range);
                    continue;
                }
                let value = crate::library::form::null_of_field(&ty);
                let Some(plan) = self.value_plan(value, range) else {
                    continue;
                };
                let placeholder = format!("${}", super::script::variable_placeholder(&own));
                self.variables.push(super::script::Variable {
                    name: own.clone(),
                    id: placeholder.clone(),
                    ty,
                    struct_defaults: crate::aliases::StructDefaults::None,
                    // The definition of a module's component is in the module's text, and so
                    // is the call of a part of an instance of one, so the variable stands at the
                    // call of the instance of the script.
                    definition: match component.module {
                        Some(_) => self.instance_errors(instance).1,
                        None => component.definition,
                    },
                    description: None,
                });
                plans.push(super::StatementPlan::Variable {
                    name: own.clone(),
                    id: placeholder,
                    plan,
                    every: None,
                    immediate: false,
                    enabled: None,
                    default: true,
                    skip_initial_if_empty: false,
                });
                names.push((param.name.clone(), own));
                continue;
            };
            let Some((target, at)) = super::selection::single_name(value) else {
                self.error(
                    value.syntax().text_range(),
                    format!(
                        "the target `{}` of {} {} is a variable, as `&name`",
                        param.name,
                        component.noun(),
                        component.name
                    ),
                );
                continue;
            };
            // A selection has several writers by design, so its target takes no check of one
            // writer.
            if param.selection {
                let Some(selection) = self.use_selection(&target, at) else {
                    self.error(
                        at,
                        format!(
                            "the target `{}` of {} {} is a selection, as `&name` after \
                             `DECLARE name SELECTION`",
                            param.name,
                            component.noun(),
                            component.name
                        ),
                    );
                    continue;
                };
                names.push((param.name.clone(), selection.name));
                continue;
            }
            let Some(variable) = self.use_variable(&target, at) else {
                self.error(at, format!("Unrecognized name: {target}"));
                continue;
            };
            // A target of ANY TYPE takes the type of the caller's variable, which the `SET`s of
            // the body coerce to, as a `SET` of the script does.
            if let Some(ty) = param.ty.as_ref().filter(|ty| {
                Self::refine_interval(ty.data_type().clone(), variable.ty.data_type())
                    != *variable.ty.data_type()
                    || ty.metadata() != variable.ty.metadata()
            }) {
                // A part's call names the variable by the name of its parent's scope.
                let named = match self.instances[instance].parent {
                    Some(_) => target.clone(),
                    None => variable.name.clone(),
                };
                self.error(
                    at,
                    format!(
                        "The target `{}` of {} {} is {}, and `{named}` is {}",
                        param.name,
                        component.noun(),
                        component.name,
                        crate::types::field_name(ty),
                        crate::types::field_name(&variable.ty)
                    ),
                );
                continue;
            }
            if param.mode == Mode::Out {
                let default = (self.defaults.iter()).find_map(|(name, at, owner)| {
                    let qualified = match owner {
                        Some(owner) => format!("{}.{name}", self.instances[*owner].id),
                        None => name.clone(),
                    };
                    qualified.eq_ignore_ascii_case(&variable.name).then_some((
                        name.clone(),
                        *at,
                        *owner,
                    ))
                });
                if let Some((declared_name, default, owner)) = default {
                    let parent = self.instances[instance].parent;
                    let is_parent_local = parent.is_some() && owner == parent;
                    // The view of a parent names the part by its local id and the target by the
                    // name of the parent's scope, avoiding leaking mangled private variable names.
                    let (message, help) = match parent {
                        None => (
                            format!(
                                "`{}` is the OUT target `{}` of the {} `{id}`, which writes \
                                 its value, so its DECLARE takes no DEFAULT",
                                variable.name,
                                param.name,
                                component.noun()
                            ),
                            "remove the DEFAULT, or make the target INOUT, which starts from it"
                                .to_string(),
                        ),
                        Some(_) if is_parent_local => (
                            format!(
                                "`{target}` is the OUT target `{}` of the instance `{}`, which \
                                 writes its value, so its DECLARE takes no DEFAULT",
                                param.name, self.instances[instance].local
                            ),
                            format!(
                                "remove the DEFAULT of `{target}`, or make `{}` of {} {} \
                                 INOUT, which starts from it",
                                param.name,
                                component.noun(),
                                component.name
                            ),
                        ),
                        Some(_) => (
                            format!(
                                "`{target}` is the OUT target `{}` of the instance `{}`, which \
                                 writes its value, and the DECLARE of `{declared_name}`, which \
                                 `{target}` binds, has a DEFAULT",
                                param.name, self.instances[instance].local
                            ),
                            format!(
                                "remove the DEFAULT of `{declared_name}`, or make `{}` of {} {} \
                                 INOUT, which starts from it",
                                param.name,
                                component.noun(),
                                component.name
                            ),
                        ),
                    };
                    self.report(default, message).help(help);
                    continue;
                }
            }
            self.component_targets.push(Target {
                variable: variable.name.clone(),
                written: target.clone(),
                instance,
            });
            names.push((param.name.clone(), variable.name.clone()));
        }
        let Some((mut params, restyle_params)) =
            early.or_else(|| self.instance_params(&component, &args))
        else {
            return plans;
        };
        // Drain any synthetic `STREAM_CHANGES` plans produced while resolving `IN` stream arguments.
        for (_, plan) in self.streams.changes_plans.drain(..) {
            plans.push(plan);
        }
        // Build `avenger.previous.<param>` bindings for `NOT AGGREGATE` parameters that the body reads.
        let mut param_previous = Vec::new();
        for (param_name, expr) in &mut params {
            if let Some(prev) =
                self.build_param_previous(&id, &component, param_name, expr, range, &mut plans)
            {
                param_previous.push((param_name.clone(), prev));
            }
        }
        // A call with an error binds nothing, so its body reports no errors of names it lacks.
        if self.diagnostics.len() != errors {
            return plans;
        }
        let titles = component
            .params
            .iter()
            .zip(&args)
            .map(|(param, arg)| {
                if param.is_row_like() || param.tools {
                    return None;
                }
                let (value, _) = arg.as_ref()?;
                self.scalar_title(instance, value)
            })
            .collect();
        let mut param_bounds = Vec::new();
        {
            let empty = datafusion::common::DFSchema::empty();
            let arg_scope = super::expr::Scope::constant(&empty, "a NOT AGGREGATE argument");
            for (param, arg) in component.params.iter().zip(&args) {
                if param.mode != Mode::In || param.is_row_like() || param.tools {
                    continue;
                }
                if let Some(bound) = &param.open_bound {
                    param_bounds.push((param.name.clone(), bound.clone()));
                } else if param.ty.is_none() && param.pattern.is_none() {
                    if let Some(bound) = arg
                        .as_ref()
                        .and_then(|(s, _)| self.expr_open_bound(s, arg_scope))
                    {
                        param_bounds.push((param.name.clone(), bound));
                    }
                }
            }
        }
        let early_aggs = component
            .params
            .iter()
            .zip(&args)
            .filter(|(param, _)| param.measure)
            .map(|(param, arg)| {
                let is_present = match arg {
                    Some((expr, _)) if super::measure_params::is_null_literal(expr) => false,
                    Some(_) => true,
                    None => matches!(
                        param.measure_default,
                        Some(super::measure_params::MeasureDefault::Expr(_))
                    ),
                };
                super::measure_params::BoundMeasureParam {
                    name: param.name.clone(),
                    expr: is_present.then(|| super::measure_params::placeholder_measure_expr(None)),
                    hidden_cols: Vec::new(),
                }
            })
            .collect();
        self.bindings[instance] = Some(Bindings {
            titles,
            options,
            args,
            early_types: component.generics.scope(&component.types),
            names,
            tables: Vec::new(),
            fields: Vec::new(),
            params,
            uses_rows,
            param_bounds,
            param_previous,
            in_streams,
            out_streams,
            measure_params: early_aggs,
            group_columns: super::script::table::Columns::default(),
            bound_tools: Vec::new(),
            restyle_params,
        });
        plans
    }

    /// A part and a mark in the same view must have distinct event names.
    fn child_errors(&mut self, instance: usize, parent: usize, component: &Component) -> bool {
        let range = self.instances[instance].range();
        let Some(outer) = self.instances[parent].definition.clone() else {
            return false;
        };
        let local = self.instances[instance].local.clone();
        let Some(view) = outer.view() else {
            return false;
        };
        let marks = super::events::written_ids(
            &[ast::Stmt::Query(view)],
            self.library,
            &self.active.scoped(&self.instances, Some(parent)),
            self.instances[parent].standard,
        );
        if (marks.iter()).any(|(id, _, _)| id.eq_ignore_ascii_case(&local)) {
            self.report(
                range,
                format!(
                    "the id `{local}` names a mark of the view of {} {} and this instance of \
                     {} {}, which its events would not tell apart",
                    outer.noun(),
                    outer.name,
                    component.noun(),
                    component.name
                ),
            )
            .help("give the instance an `id` of its own");
            return true;
        }
        false
    }

    /// The values of the `NOT AGGREGATE` parameters of `component` in a call whose arguments
    /// are `args`: any general scalar expression (without row columns, aggregates, windows,
    /// `STREAM_NEW`, or `STREAM_REDUCE`), cast to the parameter's type, or the parameter's
    /// `DEFAULT`. `None` after an error.
    fn report_chart_for_non_chart_param(
        &mut self,
        component: &Component,
        param: &ComponentParam,
        planned: &datafusion::logical_expr::Expr,
        schema: Option<&datafusion::common::DFSchema>,
        at: TextRange,
    ) -> bool {
        let Some(ty) = &param.ty else {
            return false;
        };
        if !super::expr::is_chart_expr(planned, schema) {
            return false;
        }
        let expected = crate::library::Ty::of_field(ty)
            .map_or_else(|| ty.data_type().to_string(), |t| t.to_string());
        let diag = self.report(
            at,
            format!(
                "The parameter `{}` of {} {} expects {expected}, not a chart",
                param.name,
                component.noun(),
                component.name,
            ),
        );
        if component.params.iter().any(|p| {
            p.mode == Mode::In
                && !p.row
                && p.stream.is_none()
                && p.ty.is_none()
                && p.pattern.is_none()
                && p.open_bound.is_none()
                && p.name.eq_ignore_ascii_case("content")
        }) {
            diag.help("pass the chart as `content => ...`");
        }
        true
    }

    #[allow(clippy::type_complexity)]
    fn instance_params(
        &mut self,
        component: &Component,
        args: &[Option<Argument>],
    ) -> Option<(
        Vec<(String, datafusion::logical_expr::Expr)>,
        Vec<(String, BoundRestyle)>,
    )> {
        use datafusion::common::tree_node::TreeNode;
        let empty = datafusion::common::DFSchema::empty();
        let mut params = Vec::new();
        let mut restyle_params = Vec::new();
        let mut ok = true;
        for (param, arg) in component.params.iter().zip(args) {
            if param.mode != Mode::In
                || param.is_row_like()
                || param.tools
                || param.stream.is_some()
            {
                continue;
            }
            let value = match arg {
                Some((value, _)) => {
                    let at = value.syntax().text_range();
                    let scope = super::expr::Scope::constant(&empty, "a NOT AGGREGATE argument")
                        .restyle_allowed();
                    let reads_before = self.statement_new_events.len();
                    let target_ty = param.ty.as_ref().and_then(Ty::of_field);
                    let expected = target_ty
                        .as_ref()
                        .map(|t| super::expr::Expected::new(t, &param.struct_defaults));
                    let Some(planned) = self.typed_child(value, expected, scope) else {
                        ok = false;
                        continue;
                    };
                    if self.statement_new_events.len() > reads_before {
                        let extra: Vec<_> =
                            self.statement_new_events.drain(reads_before..).collect();
                        for r in extra {
                            self.error(
                                r,
                                format!(
                                    "`{}` of {} {} is NOT AGGREGATE and cannot contain STREAM_NEW or STREAM_REDUCE",
                                    param.name,
                                    component.noun(),
                                    component.name
                                ),
                            );
                        }
                        ok = false;
                        continue;
                    }
                    let has_disallowed = planned.any_column_refs()
                        || planned
                            .exists(|e| {
                                Ok(matches!(
                                    e,
                                    datafusion::logical_expr::Expr::AggregateFunction(_)
                                        | datafusion::logical_expr::Expr::WindowFunction(_)
                                ))
                            })
                            .unwrap_or(false);
                    if has_disallowed {
                        self.error(
                            at,
                            format!(
                                "`{}` of {} {} is NOT AGGREGATE and takes a scalar expression without row columns, aggregates, or window functions",
                                param.name,
                                component.noun(),
                                component.name
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    if super::selection::reads_selection(&planned) {
                        match self.restyle(planned, at) {
                            Some(restyled) => {
                                restyle_params.push((
                                    param.name.clone(),
                                    BoundRestyle {
                                        expr: restyled,
                                        caller_range: at,
                                        caller_instance: self.instance,
                                    },
                                ));
                            }
                            None => ok = false,
                        }
                        continue;
                    }
                    let planned = match (crate::functions::kind::marker(&planned), &planned) {
                        (
                            Some(avenger_chart::functions::Kind::Direct),
                            datafusion::logical_expr::Expr::ScalarFunction(call),
                        ) if call.args.len() == 1 => call.args[0].clone(),
                        _ => planned,
                    };
                    // An argument of ANY TYPE keeps its own type.
                    if let Some(bound) = &param.open_bound {
                        let Some(input) = self.call_input(&planned, Some(value), scope) else {
                            ok = false;
                            continue;
                        };
                        if input.cost(bound).is_none() {
                            self.error(
                                at,
                                format!(
                                    "The parameter `{}` of {} {} is {bound}, and the call gives {}",
                                    param.name,
                                    component.noun(),
                                    component.name,
                                    input.ty
                                ),
                            );
                            ok = false;
                            continue;
                        }
                        if input.ty == Ty::Null {
                            datafusion::logical_expr::cast(planned, bound.open_null_arrow())
                        } else {
                            planned
                        }
                    } else {
                        if self.report_chart_for_non_chart_param(
                            component,
                            param,
                            &planned,
                            scope.schema,
                            at,
                        ) {
                            ok = false;
                            continue;
                        }
                        match &param.ty {
                            Some(ty)
                                if matches!(ty.data_type(), DataType::List(_))
                                    || crate::types::has_extension(ty)
                                    || crate::library::Ty::of_field(ty)
                                        .is_some_and(|t| t.has_general()) =>
                            {
                                let value = crate::library::Ty::of_field(ty)
                                    .and_then(|want| self.value_of(planned, &want, at, scope));
                                let Some(value) = value else {
                                    ok = false;
                                    continue;
                                };
                                value
                            }
                            Some(ty) => {
                                datafusion::logical_expr::cast(planned, ty.data_type().clone())
                            }
                            None => planned,
                        }
                    }
                }
                None => match param.default.clone() {
                    Some(default) => {
                        if let Some(bound) = &param.open_bound {
                            datafusion::logical_expr::cast(default, bound.open_null_arrow())
                        } else {
                            default
                        }
                    }
                    None => {
                        ok = false;
                        continue;
                    }
                },
            };
            params.push((param.name.clone(), value));
        }
        ok.then_some((params, restyle_params))
    }

    /// Look up a bound `IN` stream parameter in the current component instance.
    pub(super) fn in_stream_param(&self, name: &str) -> Option<InStreamBinding> {
        let instance = self.instance?;
        let bindings = self.bindings[instance].as_ref()?;
        bindings
            .in_streams
            .iter()
            .find(|b| b.param.eq_ignore_ascii_case(name))
            .cloned()
    }

    /// Look up a bound `OUT` stream parameter in the current component instance.
    pub(super) fn out_stream_param(&self, name: &str) -> Option<OutStreamBinding> {
        let instance = self.instance?;
        let bindings = self.bindings[instance].as_ref()?;
        bindings
            .out_streams
            .iter()
            .find(|b| b.param.eq_ignore_ascii_case(name))
            .cloned()
    }

    /// Look up `avenger.previous.<param>` for a `NOT AGGREGATE` parameter of the current component.
    pub(super) fn previous_component_param(
        &mut self,
        name: &str,
        range: TextRange,
    ) -> Option<datafusion::logical_expr::Expr> {
        let instance = self.instance?;
        let expr = self.bindings[instance]
            .as_ref()?
            .param_previous
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(name))
            .map(|(_, e)| e.clone())?;
        // Record any underlying variable previous read so schedule inference sees it.
        if let datafusion::logical_expr::Expr::Placeholder(p) = &expr {
            if let Some(var) = p.id.strip_prefix("$__prev_") {
                self.previous_reads
                    .push((var.to_owned(), range, self.instance));
            }
        }
        Some(expr)
    }

    /// Columns (excluding `seq`) of a resolved stream source, for covariant `IN` stream matching.
    fn resolved_stream_columns(
        &self,
        resolved: &super::streams::ResolvedStream,
    ) -> Vec<(String, DataType)> {
        match resolved {
            super::streams::ResolvedStream::RawEvents(_) => super::events::user_schema_columns(),
            super::streams::ResolvedStream::Stream(s) => s
                .schema
                .fields()
                .iter()
                .skip(1)
                .map(|f| (f.name().clone(), f.data_type().clone()))
                .collect(),
            super::streams::ResolvedStream::InParam(b) => b.columns.clone(),
        }
    }

    /// Columns (excluding `seq`) of a writable stream target by name (or forwarded `OUT` param),
    /// for generic fallback inference in `specialize_head`.
    fn writable_stream_columns(&self, name: &str) -> Option<Vec<(String, DataType)>> {
        if let Some(parent_out) = self.out_stream_param(name) {
            return Some(parent_out.columns);
        }
        let key = self.read_table(name)?;
        let (_, stream) = self.stream_named(&key)?;
        if stream.source != avenger_streaming::declaration::StreamSource::Writable {
            return None;
        }
        Some(
            stream
                .schema
                .fields()
                .iter()
                .skip(1)
                .map(|f| (f.name().clone(), f.data_type().clone()))
                .collect(),
        )
    }

    /// Build the `avenger.previous.<param>` expression for a `NOT AGGREGATE` input parameter.
    /// - Bare variable placeholder -> replace `$__var_` with `$__prev_` directly.
    /// - Pure constant -> reuse the expression directly.
    /// - Computed reactive expression read via `avenger.previous.<param>` in `component.body` ->
    ///   synthesize a hidden derived variable so both current and previous values participate cleanly in the DAG.
    fn build_param_previous(
        &mut self,
        instance_id: &str,
        component: &Component,
        param_name: &str,
        expr: &mut datafusion::logical_expr::Expr,
        range: TextRange,
        plans: &mut Vec<super::StatementPlan>,
    ) -> Option<datafusion::logical_expr::Expr> {
        use datafusion::common::tree_node::{Transformed, TreeNode};
        use datafusion::logical_expr::Expr;

        // Check whether `expr` contains any variable placeholder, table scan, or subquery.
        let mut var_placeholders = Vec::new();
        let mut has_subquery_or_volatile = false;
        let _ = expr.apply(|e| {
            match e {
                Expr::Placeholder(p) => var_placeholders.push(p.id.clone()),
                Expr::ScalarSubquery(_) | Expr::Exists(_) | Expr::InSubquery(_) => {
                    has_subquery_or_volatile = true;
                }
                _ => {
                    if e.is_volatile() {
                        has_subquery_or_volatile = true;
                    }
                }
            }
            Ok(datafusion::common::tree_node::TreeNodeRecursion::Continue)
        });

        // Case 1: Pure constant expression (no variables, no subqueries, no volatile calls).
        if var_placeholders.is_empty() && !has_subquery_or_volatile {
            return Some(expr.clone());
        }

        // Case 2: Simple variable reference (possibly wrapped in casts/geometry), no subqueries.
        let is_simple_var = !has_subquery_or_volatile
            && var_placeholders.len() == 1
            && var_placeholders[0].starts_with("$__var_")
            && matches!(
                expr,
                Expr::Placeholder(_) | Expr::Cast(_) | Expr::ScalarFunction(_)
            )
            && {
                let mut only_var_and_cast = true;
                let _ = expr.apply(|e| {
                    match e {
                        Expr::Placeholder(_) | Expr::Cast(_) => {}
                        Expr::ScalarFunction(f) if f.args.len() == 1 => {}
                        _ => only_var_and_cast = false,
                    }
                    Ok(datafusion::common::tree_node::TreeNodeRecursion::Continue)
                });
                only_var_and_cast
            };
        if is_simple_var {
            let prev = expr
                .clone()
                .transform_up(|e| match e {
                    Expr::Placeholder(mut p) if p.id.starts_with("$__var_") => {
                        p.id = format!("$__prev_{}", &p.id["$__var_".len()..]);
                        Ok(Transformed::yes(Expr::Placeholder(p)))
                    }
                    other => Ok(Transformed::no(other)),
                })
                .ok()?
                .data;
            return Some(prev);
        }

        // Case 3: Computed reactive scalar expression. Only materialize a synthetic variable if
        // the component body actually references `avenger.previous.<param_name>`.
        let body_reads_prev = component
            .body
            .syntax()
            .descendants()
            .filter_map(ast::Path::cast)
            .any(|p| {
                p.names().is_some_and(|n| {
                    n.len() >= 3
                        && n[0].eq_ignore_ascii_case("avenger")
                        && n[1].eq_ignore_ascii_case("previous")
                        && n[2].eq_ignore_ascii_case(param_name)
                })
            });
        if !body_reads_prev {
            return None;
        }

        let empty = datafusion::common::DFSchema::empty();
        let scope = super::expr::Scope::constant(&empty, "a NOT AGGREGATE argument");
        let ty = self.field_of(expr, scope)?;
        let syn_name = own_name(instance_id, &format!("$arg_{param_name}"));
        let syn_id = format!("${}", super::script::variable_placeholder(&syn_name));
        let prev_id = format!("${}", super::script::previous_placeholder(&syn_name));
        let null_val = crate::library::form::null_of_field(&ty);
        let default_plan = self.value_plan(null_val, range)?;
        let value_plan = self.value_plan(expr.clone(), range)?;
        self.variables.push(super::script::Variable {
            name: syn_name.clone(),
            id: syn_id.clone(),
            ty: ty.clone(),
            struct_defaults: crate::aliases::StructDefaults::None,
            definition: range,
            description: None,
        });
        plans.push(super::StatementPlan::Variable {
            name: syn_name.clone(),
            id: syn_id.clone(),
            plan: default_plan,
            every: None,
            immediate: false,
            enabled: None,
            default: true,
            skip_initial_if_empty: false,
        });
        plans.push(super::StatementPlan::Variable {
            name: syn_name,
            id: syn_id.clone(),
            plan: value_plan,
            every: Some(super::Every::Input),
            immediate: false,
            enabled: None,
            default: false,
            skip_initial_if_empty: false,
        });
        // Bind the parameter itself to the synthetic variable's current placeholder so both
        // `<param>` and `avenger.previous.<param>` share one evaluation per tick.
        *expr = Self::variable_read(syn_id, &ty);
        Some(Self::variable_read(prev_id, &ty))
    }

    /// Whether `local`, a name that a `SET` of the body of the instance that the pass plans
    /// writes, is a target that names the caller's variable `bound`, and not the instance's own
    /// variable of an `OUT` target that the call leaves out.
    pub(super) fn writes_caller(&self, local: &str, bound: &str) -> bool {
        let Some(instance) = self.instance else {
            return false;
        };
        let target = self.instance_component(instance).is_some_and(|component| {
            (component.params.iter()).any(|param| {
                param.mode != Mode::In && !param.selection && param.name.eq_ignore_ascii_case(local)
            })
        });
        target
            && (self.component_targets.iter()).any(|target| {
                target.instance == instance && target.variable.eq_ignore_ascii_case(bound)
            })
    }

    /// `id` qualified by the instance that the pass plans, as the marks of its view are, or `id`
    /// outside an instance.
    pub(super) fn instance_qualified(&self, id: &str) -> String {
        match self.instance {
            Some(instance) => format!("{}.{id}", self.instances[instance].id),
            None => id.to_string(),
        }
    }

    /// The owner id that `exclude` names by `id` in the instance that the pass plans or in
    /// the script: `id` qualified by the instance (e.g. `one.bars` for `bars`, or `range.lo` for
    /// a private part `lo`), resolved to the canonical id of any matching instance
    /// (case-insensitively). Runtime selection evaluation matches both exact owner ids and
    /// `{instance_id}.{rest}` prefixes, so marks, assignments, and private parts of the instance are
    /// excluded automatically.
    pub(super) fn excluded_id(&self, id: &str) -> String {
        let qualified = self.instance_qualified(id);
        if let Some(instance) =
            (self.instances.iter()).find(|i| i.id.eq_ignore_ascii_case(&qualified))
        {
            return instance.id.clone();
        }
        self.selection_set_ids
            .canonical(&qualified)
            .map(str::to_owned)
            .unwrap_or(qualified)
    }

    /// Whether the clauses of `owner`, the id of a writer of a selection, are the clauses that
    /// `exclude` skips by `id`: the writer's own id, or, when `id` names an instance, any writer
    /// qualified under that instance's id (`"{instance_id}.{rest}"`).
    pub(super) fn excludes(&self, id: &str, owner: &str) -> bool {
        if owner.eq_ignore_ascii_case(id) {
            return true;
        }
        let instance = (self.instances.iter()).any(|instance| instance.id.eq_ignore_ascii_case(id));
        instance
            && owner.len() > id.len()
            && owner.is_char_boundary(id.len())
            && owner[..id.len()].eq_ignore_ascii_case(id)
            && owner.as_bytes()[id.len()] == b'.'
    }

    /// The script variable that `name` names in the body or the view of `instance`: a target's
    /// variable, or the instance's own variable of a name that its body declares. `None` for
    /// another name, since a body reads its own names and its parameters alone.
    pub(super) fn instance_variable(&self, instance: usize, name: &str) -> Option<String> {
        let bindings = self.bindings[instance].as_ref()?;
        (bindings.names.iter())
            .find(|(local, _)| local.eq_ignore_ascii_case(name))
            .map(|(_, bound)| bound.clone())
    }

    /// The name of the variable that a `DECLARE` of the name `name` defines: the instance's own,
    /// in a body, which the instance's names then bind.
    pub(super) fn declared_name(&mut self, name: String) -> String {
        let Some(instance) = self.instance else {
            return name;
        };
        let own = own_name(&self.instances[instance].id, &name);
        if let Some(bindings) = self.bindings[instance].as_mut() {
            bindings.names.push((name, own.clone()));
        }
        own
    }

    /// The definitions of the script that the bodies and the views of the instances of the
    /// script's components read, each at the range of the read and of each call of its
    /// instance, since a view is part of the statement of its call.
    pub(super) fn instance_reads(&self) -> Vec<(TextRange, TextRange)> {
        let mut reads = Vec::new();
        for (instance, name) in &self.instance_names {
            let Some(definition) = name.definition.range() else {
                continue;
            };
            reads.push((name.range, definition));
            reads.push((self.instances[*instance].range(), definition));
        }
        reads
    }

    /// The error of the own name `own` of the instance `id` for its body's name `local`, which a
    /// name of the script takes.
    pub(super) fn own_name_taken(&mut self, id: &str, local: &str, own: &str, at: TextRange) {
        self.report(
            at,
            format!(
                "the instance `{id}` keeps its `{local}` as `{own}`, which a name of the script takes"
            ),
        )
        .help(format!(
            "give the script's `{own}` another name, or the instance another id"
        ));
    }

    /// The name of the temporary table that a `CREATE` of the name `name` defines: the
    /// instance's own, in a body, which the instance's tables then bind, and which no other
    /// instance and not the script reads.
    pub(super) fn created_table(&mut self, name: String) -> String {
        let Some(instance) = self.instance else {
            return name;
        };
        let own = own_name(&self.instances[instance].id, &name);
        if let Some(bindings) = self.bindings[instance].as_mut() {
            bindings.tables.push((name, own.clone()));
        }
        if !self.private_tables.contains(&own) {
            self.private_tables.push(own.clone());
        }
        own
    }

    /// A previous table can be read before the body reaches its declaration.
    pub(super) fn scheduled_name(&self, local: &str) -> String {
        if let Some(i) = self.instance {
            let own = own_name(&self.instances[i].id, local);
            if self
                .scheduled
                .iter()
                .any(|t| t.name.eq_ignore_ascii_case(&own))
            {
                return own;
            }
        }
        local.to_owned()
    }

    /// The local name of an accessible temporary table.
    pub(super) fn read_table(&self, name: &str) -> Option<String> {
        if let Some(own) = self
            .instance
            .and_then(|instance| self.bindings[instance].as_ref())
            .and_then(|bindings| {
                (bindings.tables.iter())
                    .find(|(local, _)| local.eq_ignore_ascii_case(name))
                    .map(|(_, bound)| bound.clone())
            })
        {
            return Some(own);
        }
        let private = (self.private_tables.iter()).any(|own| own.eq_ignore_ascii_case(name));
        (!private).then(|| name.to_string())
    }

    /// The value of the call `call` of the component or tool `component`: the view of its
    /// instance, as a scalar subquery of one chart, with its `NOT AGGREGATE` parameters bound to
    /// the arguments of the call, and its names to those of the instance.
    pub(super) fn component_call(
        &mut self,
        component: &str,
        call: &ast::CallExpr,
        scope: super::expr::Scope,
    ) -> Option<datafusion::logical_expr::Expr> {
        let range = call.syntax().text_range();
        let Some(instance) = self.call_instance(call) else {
            if let Some(first) = call_id(call).and_then(|id| {
                self.instances.iter().find(|first| {
                    first.parent == self.instance && first.local.eq_ignore_ascii_case(&id)
                })
            }) {
                let id = first.local.clone();
                let originally = first.range();
                let args = call
                    .arg_list()
                    .into_iter()
                    .flat_map(|list| list.syntax().children());
                self.target_markers
                    .extend(args.filter_map(|arg| super::selection::marker(&arg)));
                self.report(range, format!("The instance ID `{id}` is already declared in this scope"))
                    .help(format!("The first call starts at byte {}. Read its output here or give this call a distinct ID and its own scalar target.", usize::from(originally.start())));
                return None;
            }
            // A call of a component that the statements before the view of a body make, which
            // the definition reports, or that a body calls before its definition.
            self.error(
                range,
                format!("avenger-sql runs no call of the component {component} here yet"),
            );
            return None;
        };
        // Completion and signature help need the resolved name even while arguments are missing.
        if let (Some(path), Some(definition)) =
            (call.path(), self.instances[instance].definition.as_ref())
        {
            let used = self.component_definition(definition);
            self.use_name(path.syntax().text_range(), used);
        }
        // The head reported the errors of the instance, whose calls then take no check, nor do
        // the markers of their arguments.
        if self.bindings[instance].is_none() {
            let args = call
                .arg_list()
                .into_iter()
                .flat_map(|list| list.syntax().children());
            (self.target_markers).extend(args.filter_map(|arg| super::selection::marker(&arg)));
            return None;
        }
        let definition = self.instance_component(instance)?;
        let panel_columns = self
            .panels
            .iter()
            .find(|p| p.roots.contains(&instance))
            .map(|p| p.keys.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>())
            .unwrap_or_default();
        if grouped_by(call).is_some() && panel_columns.is_empty() {
            self.error(
                range,
                "A grouped component needs a stable set of named panel columns",
            );
            return None;
        }
        definition.view()?;
        let in_tools = in_host_array(call, crate::library::avenger::TOOLS, self.library)
            || self.in_tools_array_element(call);
        let in_controls = in_host_array(call, crate::library::avenger::CONTROLS, self.library);
        if definition.is_tool() && !in_tools {
            self.report(
                range,
                format!(
                    "Tool {} draws over a plot, so a call goes in `tools => [...]` of a mark or a `layer`",
                    definition.name
                ),
            )
            .help(format!(
                "write the call in `tools => [...]`, as `mark_image(..., tools => [{}(...)])`",
                definition.name
            ));
            return None;
        }
        if definition.is_component() && in_layer_positional(call) {
            self.report(
                range,
                format!(
                    "Component {} draws in a cell of its own or in `controls => [...]` of a mark \
                     or a `layer`, not as a positional argument of `layer`",
                    definition.name
                ),
            )
            .help(format!(
                "pass it in `controls => [{name}(...)]` to draw it beside the plot, or define it \
                 with `CREATE TOOL` and pass it in `tools => [{name}(...)]` to draw it over the plot",
                name = definition.name
            ));
            return None;
        }
        if definition.is_mark() && in_tools {
            self.report(
                range,
                format!(
                    "Mark {} is a mark, not a tool, so it does not go in `tools => [...]`",
                    definition.name
                ),
            )
            .help(format!(
                "call it directly or pass it in `layer({name}(...), ...)`",
                name = definition.name
            ));
            return None;
        }
        if definition.is_mark() && in_controls {
            self.report(
                range,
                format!(
                    "Mark {} is a mark, not a component, so it does not go in `controls => [...]`",
                    definition.name
                ),
            )
            .help(format!(
                "call it directly or pass it in `layer({name}(...), ...)`",
                name = definition.name
            ));
            return None;
        }
        if definition.is_component() && in_tools {
            self.report(
                range,
                format!(
                    "Component {} is a component, not a tool, so it does not go in `tools => [...]`",
                    definition.name
                ),
            )
            .help(format!(
                "pass it in `controls => [{name}(...)]` to draw it beside the plot, or define it \
                 with `CREATE TOOL` to draw it over the plot",
                name = definition.name
            ));
            return None;
        }
        let guide = definition.is_component() && in_controls;
        if guide && self.in_guide {
            self.report(
                range,
                format!(
                    "Component {} draws in `controls => [...]` of a view that draws as a control \
                     itself, and a control holds no controls",
                    definition.name
                ),
            )
            .help(format!(
                "call {} outside `controls => [...]`, where its view draws in a cell of its own",
                definition.name
            ));
            return None;
        }
        let bindings = self.bindings[instance].as_ref()?;
        let uses_rows = bindings.uses_rows;
        let options = bindings.options.clone();
        let args = bindings.args.clone();
        let placement = guide.then(|| {
            options
                .orient
                .or_else(|| definition.orient.clone())
                .unwrap_or_else(|| "auto".into())
        });
        self.instances[instance].statement = Some(self.statement);
        if !panel_columns.is_empty() {
            for (param, arg) in definition.params.iter().zip(&args) {
                if param.selection || param.mode == Mode::In || param.stream.is_some() {
                    continue;
                }
                if let Some((value, Some(marker))) = arg {
                    let at = marker.text_range().cover(value.syntax().text_range());
                    self.report(at,format!("Grouping by {} gives each panel a writer for `{}`, but this scalar target is shared",panel_columns.join(", "),param.name))
                        .help("Use private state in the component or move the shared control outside the grouping");
                    return None;
                }
            }
        }
        if uses_rows
            && (!definition.conditional_types()
                || !definition.params.iter().any(ComponentParam::is_row_like))
        {
            self.check_self_filter(&definition, &args, call);
        }
        let bound = self.bindings[instance].as_ref()?.params.clone();
        if definition.module.is_none() {
            self.planned_bodies.push(definition.definition);
        }
        let local = self.instances[instance].local.clone();
        use super::selection_checks::Owner;
        let owner = if definition.is_tool() {
            Owner::Tool
        } else {
            Owner::Component
        };
        self.owner_id(call.arg_list().as_ref(), Some(&local), owner, range);
        let saved_guide = self.in_guide;
        self.in_guide |= guide;
        let value = if uses_rows {
            self.row_view(&definition, &args, instance, bound, scope, range)
        } else {
            if scope.aggregates
                && scope.clause == super::expr::AGGREGATE_ITEMS
                && !definition.is_tool()
            {
                if let Some(frame) = self.group_rows.last_mut() {
                    frame.field_only_calls.push(range);
                }
            }
            let mut bound_tools = Vec::new();
            for (param, arg) in definition.params.iter().zip(&args) {
                if param.tools {
                    let bt = self.bind_tools_param(
                        &definition,
                        param,
                        arg.as_ref().map(|(e, _)| e),
                        Vec::new(),
                        false,
                        scope,
                        None,
                        range,
                    )?;
                    bound_tools.push((param.name.clone(), bt));
                }
            }
            if !bound_tools.is_empty() {
                self.bindings[instance].as_mut()?.bound_tools = bound_tools;
            }
            self.scalar_view(&definition, instance, bound, range)
        };
        self.in_guide = saved_guide;
        // Read the declaration itself. An import key, alias or re-export
        // does not identify the defining module.
        let module_node = definition
            .body
            .syntax()
            .ancestors()
            .find_map(ast::Module::cast);
        let module = module_node
            .as_ref()
            .and_then(|module| module.module_stmt()?.path()?.names())
            .map(|path| path.join(".").to_ascii_lowercase());
        let type_name = definition.name.to_ascii_lowercase();
        if let (Some(module_name), Some(mod_node)) = (&module, &module_node) {
            if let Some((path, _)) = super::module_stylesheet(mod_node.syntax()) {
                if !(self.module_stylesheets.iter())
                    .any(|entry| entry.module.as_deref() == Some(module_name.as_str()))
                {
                    self.module_stylesheets.push(super::ComponentStylesheet {
                        module: Some(module_name.clone()),
                        component: None,
                        is_tool: false,
                        path,
                        range: None,
                    });
                }
            }
        }
        if let Some((path, opt_range)) = &definition.stylesheet {
            let is_tool = definition.is_tool() || definition.is_mark();
            let exists = (self.component_stylesheets.iter()).any(|entry| {
                entry.module == module
                    && entry.component.as_deref() == Some(type_name.as_str())
                    && entry.is_tool == is_tool
            });
            if !exists {
                self.component_stylesheets.push(super::ComponentStylesheet {
                    module: module.clone(),
                    component: Some(type_name.clone()),
                    is_tool,
                    path: path.clone(),
                    range: module.is_none().then_some(*opt_range),
                });
            }
        }
        use avenger_chart::proto::{Scope, ScopeKind};
        let kind = match definition.kind {
            ast::ComponentKind::Component => ScopeKind::Component,
            ast::ComponentKind::Tool => ScopeKind::Tool,
            ast::ComponentKind::Mark => ScopeKind::Mark,
        };
        Some(crate::library::subquery::component(
            value?,
            Scope {
                id: local,
                focus: definition.focus as i32,
                activation_keys: definition.activation_keys.clone(),
                type_name,
                module,
                classes: options.classes,
                panel_columns,
            },
            kind,
            placement.as_deref(),
            &definition.inherit_scales,
        ))
    }

    fn scalar_view(
        &mut self,
        definition: &Component,
        instance: usize,
        bound: Vec<(String, datafusion::logical_expr::Expr)>,
        range: TextRange,
    ) -> Option<datafusion::logical_expr::Expr> {
        use datafusion::logical_expr::Expr;
        let view = definition.view()?;
        let (prefix, at) = (format!("In {}: ", definition.name), range);
        let param_bounds = self.bindings[instance]
            .as_ref()
            .map(|b| b.param_bounds.clone())
            .unwrap_or_default();
        let bound_aggs = self.bindings[instance]
            .as_ref()
            .map(|b| b.measure_params.clone())
            .unwrap_or_default();
        let bound_group_cols = self.bindings[instance]
            .as_ref()
            .map(|b| b.group_columns.clone())
            .unwrap_or_default();
        let bound_tools = self.bindings[instance]
            .as_ref()
            .map(|b| b.bound_tools.clone())
            .unwrap_or_default();
        let restyle_params = self.bindings[instance]
            .as_ref()
            .map(|b| b.restyle_params.clone())
            .unwrap_or_default();
        let origins = self.bindings[instance]
            .as_ref()
            .map(|b| b.args.clone())
            .map(|args| self.component_origins(instance, definition, &args))
            .unwrap_or_default();
        let saved_instance = self.instance.replace(instance);
        let saved_origins = std::mem::replace(&mut self.static_args, origins);
        let saved_params = std::mem::replace(&mut self.params, bound);
        let saved_bounds = std::mem::replace(&mut self.param_bounds, param_bounds);
        let saved_aggs = std::mem::replace(&mut self.measure_params, bound_aggs);
        let saved_cols = std::mem::replace(&mut self.table_columns, bound_group_cols);
        let saved_tools = std::mem::replace(&mut self.bound_tools, bound_tools);
        let saved_restyles = std::mem::replace(&mut self.restyle_params, restyle_params);
        let saved_outers = std::mem::take(&mut self.outers);
        let saved_with = std::mem::take(&mut self.with_names);
        let saved_groups = std::mem::take(&mut self.group_rows);
        let saved_narrowing = std::mem::take(&mut self.narrowing_stack);
        let rows = self.in_component_scope(instance, |pass| {
            pass.inlined(&prefix, at, |pass| {
                pass.subqueries += 1;
                let rows = pass.query(&view);
                pass.subqueries -= 1;
                rows
            })
        });
        self.narrowing_stack = saved_narrowing;
        self.group_rows = saved_groups;
        self.with_names = saved_with;
        self.outers = saved_outers;
        self.restyle_params = saved_restyles;
        self.bound_tools = saved_tools;
        self.table_columns = saved_cols;
        self.measure_params = saved_aggs;
        self.param_bounds = saved_bounds;
        self.params = saved_params;
        self.static_args = saved_origins;
        self.instance = saved_instance;
        if rows.plan.is_some() && !gives_chart(&rows) {
            self.error(
                range,
                format!(
                    "The view of {} {} gives one column of a chart, its last query's",
                    definition.noun(),
                    definition.name
                ),
            );
            return None;
        }
        let subquery = self.subquery_of(rows, range, super::expr::SubqueryKind::Scalar)?;
        Some(crate::library::subquery::chart(Expr::ScalarSubquery(
            subquery,
        )))
    }

    fn column_argument_error(&mut self, param: &str, at: TextRange) {
        self.report(
            at,
            format!("COLUMN parameter `{param}` needs a named column"),
        )
        .help("Project the expression as a named column before AGGREGATE and pass that name");
    }

    /// Resolve a COLUMN argument before coercion. A nested call sees the parent's
    /// local name in GROUP ROWS but must write the original name and type.
    fn column_source(
        &mut self,
        param: &str,
        value: &ast::Expr,
        planned: &datafusion::logical_expr::Expr,
        scope: super::expr::Scope,
    ) -> Option<(String, DataType)> {
        let at = value.syntax().text_range();
        let datafusion::logical_expr::Expr::Column(col) = planned else {
            self.column_argument_error(param, at);
            return None;
        };
        let forwarded = self.instance.and_then(|parent| {
            let record = self.record_of(value, scope)?;
            self.bindings[parent]
                .as_ref()?
                .fields
                .iter()
                .find(|f| f.record == record)
        });
        let source = if let Some(field) = forwarded {
            let Some(source) = field.source.clone() else {
                let name = field.param.clone();
                self.report(
                    at,
                    format!("Forwarding `{name}` to COLUMN parameter `{param}` requires COLUMN"),
                )
                .help(format!(
                    "Add COLUMN after the type of `{name}` in the enclosing definition"
                ));
                return None;
            };
            source
        } else {
            (col.name.clone(), self.type_of(planned, scope)?)
        };
        Some(source)
    }

    /// The view of `instance` of `definition`, a component or tool with row parameters, at the
    /// call `range` in `scope`, the items of a pipe `AGGREGATE`: a subquery over the rows of the
    /// group of the call, with a column for each row parameter, the argument of the call, as the
    /// body of a SQL aggregate function reads its `GROUP ROWS`. `bound` holds the values of the
    /// `NOT AGGREGATE` parameters.
    fn row_view(
        &mut self,
        definition: &Component,
        args: &[Option<Argument>],
        instance: usize,
        mut bound: Vec<(String, datafusion::logical_expr::Expr)>,
        scope: super::expr::Scope,
        range: TextRange,
    ) -> Option<datafusion::logical_expr::Expr> {
        let view = definition.view()?;
        if scope.clause != super::expr::AGGREGATE_ITEMS || !scope.aggregates {
            self.report(
                range,
                format!(
                    "{} {} reads the rows of its call, so a call goes in the items of a pipe AGGREGATE, not in {}",
                    definition.title(),
                    definition.name,
                    scope.clause
                ),
            )
            .help(format!(
                "write the call in `|> AGGREGATE`, as `FROM t |> AGGREGATE {}(...) AS chart`",
                definition.name
            ));
            return None;
        }
        // The arguments of the row parameters, over the rows of the caller, before the pass
        // leaves the caller's scope.
        let arg_scope = scope.arguments();
        let agg_scope = super::measure_params::call_measure_scope(scope);
        let mut columns = Vec::new();
        let mut hidden_columns: Vec<(String, datafusion::logical_expr::Expr)> = Vec::new();
        let mut bound_aggs: Vec<(usize, super::measure_params::BoundMeasureParam, Option<Ty>)> =
            Vec::new();
        let mut bound_group_cols = super::script::table::Columns::default();
        // The record of each row argument, which carries its title, its options, and its field
        // to the marks of the view, as the arguments of a SQL function's call do.
        let mut records = Vec::new();
        let mut agg_records = Vec::new();
        let mut made = Vec::new();
        let mut fields = Vec::new();
        let mut row_bounds: Vec<(String, Ty)> = Vec::new();
        let mut evidence = Evidence::fixed(&definition.types);
        for (index, (param, arg)) in definition.params.iter().zip(args).enumerate() {
            if let Some(cols_param) = &param.columns {
                let want = cols_param.pattern.as_ref().or(cols_param.ty.as_ref());
                let (binding, extracted) = self.bind_group_columns_param(
                    &param.name,
                    index,
                    want,
                    cols_param.default.as_deref(),
                    arg.as_ref().map(|(e, _)| e),
                    arg_scope,
                    &mut evidence,
                    true,
                    range,
                )?;
                hidden_columns.extend(extracted);
                bound_group_cols
                    .0
                    .push((index, param.name.clone(), binding));
                continue;
            }
            if param.measure {
                let want_ty = match &param.ty {
                    Some(f) => Ty::of_field(f),
                    None => param.pattern.clone(),
                };
                let (bound_agg, extracted, found_ty, arg_record) = self.bind_measure_param(
                    &definition.name,
                    &param.name,
                    index,
                    arg.as_ref().map(|(e, _)| e),
                    param.measure_default.as_ref(),
                    agg_scope,
                    want_ty.as_ref(),
                    param.pattern.is_some(),
                    true,
                )?;
                if let Some((record, is_new)) = arg_record {
                    if is_new {
                        made.push(record);
                    }
                    agg_records.push((param.name.clone(), record));
                    self.bindings[instance].as_mut()?.titles[index] =
                        self.records[record].argument_title();
                }
                let ev_at = arg.as_ref().map_or(range, |(v, _)| v.range());
                if let (Some(pattern), Some(found)) = (&param.pattern, &found_ty) {
                    evidence.observe(self, pattern, found, None, false, ev_at)?;
                }
                hidden_columns.extend(extracted);
                bound_aggs.push((index, bound_agg, found_ty));
                continue;
            }
            if !param.row {
                if let (Some(pattern), Some((syntax, _))) = (&param.pattern, arg) {
                    if param.mode == Mode::In && param.ty.is_none() {
                        let (_, value) = bound.iter().find(|(n, _)| n == &param.name)?;
                        let input = self.call_input(value, Some(syntax), arg_scope)?;
                        evidence.add(self, pattern, input, syntax.range())?;
                    }
                }
                continue;
            }
            let (planned, record, source) = if let Some((value, _)) = arg {
                let target_ty = param.ty.as_ref().and_then(Ty::of_field);
                let expected = target_ty
                    .as_ref()
                    .map(|t| super::expr::Expected::new(t, &param.struct_defaults));
                let planned = self.typed_child(value, expected, arg_scope)?;
                let has_declared_struct = target_ty
                    .as_ref()
                    .is_some_and(super::expr::contains_declared_struct)
                    || param
                        .open_bound
                        .as_ref()
                        .is_some_and(super::expr::contains_declared_struct);
                let planned = if definition.kind == ast::ComponentKind::Mark && !has_declared_struct
                {
                    self.name_channel_tuple(value, None, planned)
                } else {
                    planned
                };
                let source = if param.column {
                    Some(self.column_source(&param.name, value, &planned, arg_scope)?)
                } else {
                    None
                };
                let first = self.records.len();
                let (planned, record) =
                    self.argument_record(&definition.name, value, planned, arg_scope)?;
                made.extend((record >= first).then_some(record));
                self.bindings[instance].as_mut()?.titles[index] =
                    self.records[record].argument_title();
                (planned, record, source)
            } else {
                let record = self.null_record(&definition.name, range);
                made.push(record);
                (param.default.clone()?, record, None)
            };
            fields.push(RowField {
                param: param.name.clone(),
                record,
                source,
            });
            records.push((param.name.clone(), record));
            // Defaults are already typed. Only supplied arguments contribute type evidence.
            let Some((value, _)) = arg else {
                let planned = if let Some(bound) = &param.open_bound {
                    row_bounds.push((param.name.clone(), bound.clone()));
                    datafusion::logical_expr::cast(planned, bound.open_null_arrow())
                } else {
                    planned
                };
                columns.push((param.name.clone(), planned));
                continue;
            };
            if let Some(t) = &param.pattern {
                if param.column {
                    let actual = if let Some(bound) = self.expr_open_bound(value, arg_scope) {
                        bound
                    } else if super::expr::is_chart_expr(&planned, arg_scope.schema) {
                        Ty::Chart
                    } else {
                        Ty::of_field(&self.field_of(&planned, arg_scope)?)?
                    };
                    evidence.observe(self, t, &actual, None, true, value.range())?;
                } else {
                    let input = self.call_input(&planned, Some(value), arg_scope)?;
                    evidence.add(self, t, input, value.range())?;
                }
                columns.push((param.name.clone(), planned));
                continue;
            }
            if let Some(bound) = &param.open_bound {
                let input = self.call_input(&planned, Some(value), arg_scope)?;
                if input.cost(bound).is_none() {
                    self.error(
                        value.syntax().text_range(),
                        format!(
                            "The row parameter `{}` of {} {} is {bound}, and the call gives {}",
                            param.name,
                            definition.noun(),
                            definition.name,
                            input.ty
                        ),
                    );
                    return None;
                }
                row_bounds.push((param.name.clone(), bound.clone()));
                let planned = if input.ty == Ty::Null {
                    datafusion::logical_expr::cast(planned, bound.open_null_arrow())
                } else {
                    planned
                };
                columns.push((param.name.clone(), planned));
                continue;
            }
            // A row argument of ANY TYPE keeps its own type.
            let Some(ty) = &param.ty else {
                if let Some(bound) = self.expr_open_bound(value, arg_scope) {
                    row_bounds.push((param.name.clone(), bound));
                }
                columns.push((param.name.clone(), planned));
                continue;
            };
            use crate::library::Ty;
            let want = Ty::of_field(ty)?;
            let found = self.observed_ty(&planned, arg_scope)?;
            if crate::library::form::coercion(
                &found,
                matches!(planned, datafusion::logical_expr::Expr::Literal(..)),
                &want,
            )
            .is_none()
            {
                self.error(
                    value.syntax().text_range(),
                    format!(
                        "The row parameter `{}` of {} {} is {want}, and the call gives {found}",
                        param.name,
                        definition.noun(),
                        definition.name
                    ),
                );
                return None;
            }
            let planned = self.coerce_to(planned, &want, arg_scope)?;
            columns.push((param.name.clone(), planned));
        }
        if !definition.generics.is_empty() {
            let types = definition.generics.resolve(self, &evidence, range)?;
            let mut row_values = columns.iter_mut();
            for (p, arg) in definition.params.iter().zip(args) {
                let (_, value) = if p.row {
                    row_values.next()?
                } else if p.mode == Mode::In
                    && !p.measure
                    && p.columns.is_none()
                    && p.ty.is_none()
                    && p.pattern.is_some()
                {
                    bound.iter_mut().find(|(n, _)| n == &p.name)?
                } else {
                    continue;
                };
                let Some(pattern) = &p.pattern else { continue };
                let target = generic::concrete(self, pattern, &types, range)?;
                if p.column {
                    let actual = if let Some(bound) = arg
                        .as_ref()
                        .and_then(|(s, _)| self.expr_open_bound(s, arg_scope))
                    {
                        bound
                    } else if super::expr::is_chart_expr(value, arg_scope.schema) {
                        Ty::Chart
                    } else {
                        Ty::of_field(&self.field_of(value, arg_scope)?)?
                    };
                    let ok = if target.contains_open_struct() {
                        crate::library::form::coercion(&actual, false, &target).is_some()
                    } else {
                        generic::same_type(&actual, &target)
                    };
                    if !ok {
                        self.error(range, format!("Column {} must have type {target}", p.name));
                        return None;
                    }
                } else {
                    *value = self.generic_value(
                        value.clone(),
                        &target,
                        range,
                        arg_scope,
                        arg.as_ref().map(|(s, _)| s),
                    )?;
                }
                if target.contains_open_struct() {
                    row_bounds.push((p.name.clone(), target));
                }
            }
            for (p_index, bound_agg, found_ty) in &mut bound_aggs {
                let p = &definition.params[*p_index];
                let Some(pattern) = &p.pattern else {
                    continue;
                };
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
            for p in &definition.params {
                if let Some(pattern) = p.columns.as_ref().and_then(|c| c.pattern.as_ref()) {
                    generic::concrete(self, pattern, &types, range)?;
                }
            }
            self.specialize_group_columns(&mut bound_group_cols, &types, range)?;
            let mut specialized = definition.clone();
            specialized.types = types;
            self.specialized_inputs(&mut specialized, true, range)?;
            if specialized.conditional_types() {
                self.check_self_filter(&specialized, args, &self.instances[instance].call.clone());
            }
            self.instances[instance].definition = Some(specialized);
        }
        let current = self.instances[instance].definition.clone();
        let definition = current.as_ref().unwrap_or(definition);
        let binding = self.bindings[instance].as_mut()?;
        let bound_aggs: Vec<super::measure_params::BoundMeasureParam> =
            bound_aggs.into_iter().map(|(_, b, _)| b).collect();
        binding.measure_params = bound_aggs.clone();
        binding.group_columns = bound_group_cols.clone();
        binding.fields = fields.clone();
        for (name, bound) in row_bounds {
            if let Some(existing) = binding
                .param_bounds
                .iter_mut()
                .find(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                existing.1 = bound;
            } else {
                binding.param_bounds.push((name, bound));
            }
        }
        let all_bounds = binding.param_bounds.clone();
        if !definition.generics.is_empty() {
            binding.params.clone_from(&bound);
        }
        let mut bound_tools = Vec::new();
        if definition.params.iter().any(|p| p.tools) {
            let (grouped, allowed_columns) =
                self.mark_tooltip_columns(&bound_group_cols, &fields, &columns, arg_scope);
            let detail_param = definition
                .params
                .iter()
                .find(|p| p.columns.is_some())
                .map(|p| p.name.clone());
            for (param, arg) in definition.params.iter().zip(args) {
                if !param.tools {
                    continue;
                }
                let bt = self.bind_tools_param(
                    definition,
                    param,
                    arg.as_ref().map(|(e, _)| e),
                    allowed_columns.clone(),
                    grouped,
                    arg_scope,
                    detail_param.as_deref(),
                    range,
                )?;
                bound_tools.push((param.name.clone(), bt));
            }
            self.bindings[instance].as_mut()?.bound_tools = bound_tools.clone();
        }
        // A nested query in a selected arm cannot consume the top-level
        // group frame. Give it a private projection of this call's rows.
        if definition.nested_rows && self.group_rows.last()?.has_keys() {
            self.report(
                range,
                "A conditional subquery over GROUP ROWS requires an ungrouped component call",
            )
            .help("Start the view with FROM GROUP ROWS to read each group separately");
            return None;
        }
        if !definition.state_rows {
            self.resume_deferred(instance);
        }
        if columns.is_empty()
            && hidden_columns.is_empty()
            && (!bound_aggs.is_empty() || !bound_group_cols.0.is_empty())
        {
            hidden_columns.push((
                "__agg_dummy".to_string(),
                datafusion::logical_expr::lit(1i64),
            ));
        }
        if definition.nested_rows || self.projects_input(instance) {
            let mut all_columns = columns;
            all_columns.extend(hidden_columns);
            self.project_input(instance, all_columns, &records, range)?;
            if !definition.is_tool() {
                self.group_rows.last_mut()?.field_only_calls.push(range);
            }
            let mut param_recs = records;
            param_recs.extend(agg_records);
            let saved = std::mem::replace(&mut self.param_records, param_recs);
            let value = self.scalar_view(definition, instance, bound, range);
            self.param_records = saved;
            self.check_records(&made);
            return value;
        }
        if !definition.reads_rows {
            // A field-only component still supplies one chart per group. A tool
            // belongs to its host mark, which supplies the aggregate itself.
            if !definition.is_tool() {
                self.group_rows.last_mut()?.field_only_calls.push(range);
            }
            let value = self.scalar_view(definition, instance, bound, range);
            self.check_records(&made);
            return value;
        }
        let rows =
            self.begin_body_rows(definition.reads_rows, columns, hidden_columns, scope, None)?;
        let (prefix, at) = (format!("In {}: ", definition.name), range);
        let origins = self.component_origins(instance, definition, args);
        let restyle_params = self.bindings[instance]
            .as_ref()
            .map(|b| b.restyle_params.clone())
            .unwrap_or_default();
        let saved_instance = self.instance.replace(instance);
        let saved_origins = std::mem::replace(&mut self.static_args, origins);
        let saved_params = std::mem::replace(&mut self.params, bound);
        let saved_bounds = std::mem::replace(&mut self.param_bounds, all_bounds);
        let saved_aggs = std::mem::replace(&mut self.measure_params, bound_aggs);
        let saved_cols = std::mem::replace(&mut self.table_columns, bound_group_cols);
        let saved_tools = std::mem::replace(&mut self.bound_tools, bound_tools);
        let saved_restyles = std::mem::replace(&mut self.restyle_params, restyle_params);
        records.extend(agg_records);
        let saved_records = std::mem::replace(&mut self.param_records, records);
        let saved_outers = std::mem::take(&mut self.outers);
        let saved_with = std::mem::take(&mut self.with_names);
        let saved_narrowing = std::mem::take(&mut self.narrowing_stack);
        // The arguments plan in the caller's scope, above, and the view in its component's.
        let value = self.in_component_scope(instance, |pass| {
            pass.with_body_rows(Some(rows), |pass| {
                pass.inlined(&prefix, at, |pass| {
                    // The view is a subquery of the call, over the rows of its group, and reads no
                    // column of the caller.
                    pass.outers.push(super::expr::Outer {
                        columns: Vec::new(),
                        vars: Vec::new(),
                        schema: None,
                        match_recognize: None,
                        clause: scope.clause,
                        group_rows: None,
                    });
                    pass.subqueries += 1;
                    let rows = pass.query(&view);
                    pass.subqueries -= 1;
                    let read = pass.outers.pop().and_then(|outer| outer.group_rows);
                    if rows.plan.is_some() && !gives_chart(&rows) {
                        pass.error(
                            view.syntax().text_range(),
                            format!(
                                "The view of {} {} gives one column of a chart, its last query's",
                                definition.noun(),
                                definition.name
                            ),
                        );
                        return None;
                    }
                    // The view's `GROUP ROWS` is its first source, by the check of the definition.
                    pass.group_rows_value(rows, read?, range)
                })
            })
        });
        self.narrowing_stack = saved_narrowing;
        self.with_names = saved_with;
        self.outers = saved_outers;
        self.param_records = saved_records;
        self.restyle_params = saved_restyles;
        self.bound_tools = saved_tools;
        self.table_columns = saved_cols;
        self.measure_params = saved_aggs;
        self.param_bounds = saved_bounds;
        self.params = saved_params;
        self.static_args = saved_origins;
        self.instance = saved_instance;
        self.check_records(&made);
        value
    }

    /// Computes `Pipe IF` static origins for `NOT AGGREGATE` `IN` parameters of a component.
    fn component_origins(
        &mut self,
        instance: usize,
        definition: &Component,
        args: &[Option<Argument>],
    ) -> Vec<(String, super::pipe_if::Origin)> {
        let bound_restyles: Vec<String> = self.bindings[instance]
            .as_ref()
            .map(|b| b.restyle_params.iter().map(|(n, _)| n.clone()).collect())
            .unwrap_or_default();
        definition
            .params
            .iter()
            .zip(args)
            .filter(|(p, _)| {
                !p.is_row_like()
                    && !p.tools
                    && p.mode == Mode::In
                    && p.stream.is_none()
                    && !bound_restyles
                        .iter()
                        .any(|n| n.eq_ignore_ascii_case(&p.name))
            })
            .map(|(p, arg)| {
                let origin = match arg {
                    Some((expr, _)) => self.argument_origin(expr, expr.range()),
                    None if p
                        .default
                        .as_ref()
                        .is_some_and(super::expr::is_literal_default) =>
                    {
                        super::pipe_if::Origin::Static
                    }
                    None => super::pipe_if::Origin::Runtime(None),
                };
                (p.name.clone(), origin)
            })
            .collect()
    }

    /// Statically evaluates `<row_param> IS [NOT] NULL` in a `Pipe IF` condition when
    /// `<row_param>` is a row parameter of the current component (whether the caller supplied
    /// a non-null expression vs omitted it / passed bare `NULL`).
    pub(super) fn row_param_presence(&self, is: &ast::IsExpr) -> Option<bool> {
        is.null_kw()?;
        let ast::Expr::PathExpr(path) = is.expr()? else {
            return None;
        };
        let names = path.path()?.names()?;
        let [name] = names.as_slice() else {
            return None;
        };
        let instance = self.instance?;
        let definition = self.instances[instance].definition.as_ref()?;
        let param = definition
            .params
            .iter()
            .find(|p| p.row && p.name.eq_ignore_ascii_case(name))?;
        let binding = self.bindings[instance].as_ref()?;
        let field = binding
            .fields
            .iter()
            .find(|f| f.param.eq_ignore_ascii_case(&param.name))?;
        let present = !self.records[field.record].null;
        Some(present == is.not_kw().is_some())
    }
}

/// The `type` values of rows of the keyboard and of the focus in `avenger.events`.
pub(super) const KEYBOARD_TYPES: [&str; 4] = {
    use avenger_chart::events::types;
    [
        types::KEY_PRESS,
        types::KEY_RELEASE,
        types::FOCUS,
        types::BLUR,
    ]
};

/// Whether `node` mentions `avenger.events`, including inside `NEW_EVENTS`.
fn mentions_events(node: &avenger_sql_syntax::SyntaxNode) -> bool {
    (node.descendants().filter_map(ast::Path::cast))
        .filter_map(|path| path.names())
        .any(|names| {
            matches!(
                names.as_slice(),
                [schema, table]
                    if schema.eq_ignore_ascii_case("avenger")
                        && table.eq_ignore_ascii_case("events")
            )
        })
}

/// Whether `node` mentions any single-segment table name in `tables`.
fn mentions_any(node: &avenger_sql_syntax::SyntaxNode, tables: &[String]) -> bool {
    if tables.is_empty() {
        return false;
    }
    (node.descendants().filter_map(ast::Path::cast))
        .filter_map(|path| path.names())
        .any(|names| {
            matches!(
                names.as_slice(),
                [name] if tables.iter().any(|known| known.eq_ignore_ascii_case(name))
            )
        })
}

impl super::Pass<'_> {
    /// Whether `call` sits directly inside the `ArrayExpr` of a `TOOLS` parameter
    /// argument currently being bound (so script-local `CREATE MARK` / `CREATE COMPONENT` tool
    /// elements behave identically to `tools => [...]` on built-in marks and `layer`).
    pub(super) fn in_tools_array_element(&self, call: &ast::CallExpr) -> bool {
        let Some(range) = self.in_tools_array else {
            return false;
        };
        call.syntax()
            .parent()
            .and_then(ast::ArrayExpr::cast)
            .is_some_and(|array| array.syntax().text_range() == range)
    }

    /// Parses the `DEFAULT` expression of a `TOOLS` parameter (`DEFAULT []` or a constant
    /// array of built-in plot/layer tools).
    fn parse_tools_default(&mut self, default_expr: &ast::Expr) -> Option<BoundTools> {
        let ast::Expr::ArrayExpr(array) = default_expr else {
            self.error(
                default_expr.syntax().text_range(),
                "a TOOLS DEFAULT must be an array, such as `DEFAULT []`",
            );
            return None;
        };
        let mut bound = BoundTools::default();
        let empty = datafusion::common::DFSchema::empty();
        let scope = super::expr::Scope::constant(&empty, "a TOOLS DEFAULT");
        let saved = self.in_tools_array.replace(array.syntax().text_range());
        let mut ok = true;
        for elem in array.exprs() {
            let elem_range = elem.syntax().text_range();
            let Some(elem_call) = (match &elem {
                ast::Expr::CallExpr(call) => Some(call),
                _ => None,
            }) else {
                self.error(
                    elem_range,
                    "a TOOLS DEFAULT can only hold built-in tool calls such as `navigate()`",
                );
                ok = false;
                continue;
            };
            if super::tooltip::is_tooltip_call_syntax(elem_call)
                && super::tooltip::has_content_arg(elem_call)
            {
                self.error(
                    elem_range,
                    "`tooltip(content => ...)` cannot be used in a TOOLS DEFAULT",
                );
                ok = false;
                continue;
            }
            let names = elem_call.path().and_then(|p| p.names()).unwrap_or_default();
            let Some(builtin) = self.imported_builtin(&names) else {
                self.error(
                    elem_range,
                    "a TOOLS DEFAULT can only hold built-in tool calls such as `navigate()` or `tooltip()`",
                );
                ok = false;
                continue;
            };
            if !builtin.is_tool() {
                self.error(
                    elem_range,
                    format!("`{}` is not a plot tool", names.join(".")),
                );
                ok = false;
                continue;
            }
            if builtin.name == "select" {
                self.error(
                    elem_range,
                    "`select(...)` cannot be used in a TOOLS DEFAULT",
                );
                ok = false;
                continue;
            }
            if builtin.name == "navigate"
                && super::selection::named(elem_call.arg_list().as_ref(), "selection").is_some()
            {
                self.error(
                    elem_range,
                    "`navigate(selection => ...)` cannot be used in a TOOLS DEFAULT",
                );
                ok = false;
                continue;
            }
            match self.expr(&elem, scope) {
                Some(expr) if builtin.name == "navigate" => bound.plot_builtin.push(expr),
                Some(expr) => bound.layer_builtin.push(expr),
                None => ok = false,
            }
        }
        self.in_tools_array = saved;
        ok.then_some(bound)
    }

    /// Computes `(grouped, allowed_columns)` for deferred `tooltip(content => hit -> ...)` calls
    /// passed to a `CREATE MARK`'s `TOOLS` parameter. Only columns explicitly passed to the
    /// mark call (through `COLUMNS`, row channel arguments, or outer `GROUP BY` keys) may be
    /// captured.
    fn mark_tooltip_columns(
        &self,
        group_cols: &super::script::table::Columns,
        fields: &[RowField],
        columns: &[(String, datafusion::logical_expr::Expr)],
        arg_scope: super::expr::Scope,
    ) -> (bool, Vec<(String, DataType)>) {
        let grouped = arg_scope.groups.is_some_and(|g| !g.is_empty());
        let mut allowed: Vec<(String, DataType)> = Vec::new();
        let mut push = |name: &str, dt: DataType| {
            if matches!(dt, DataType::Null)
                || allowed
                    .iter()
                    .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
            {
                return;
            }
            allowed.push((name.to_string(), dt));
        };
        if let Some(groups) = arg_scope.groups {
            if let Some(schema) = arg_scope.schema {
                for group in groups {
                    if let datafusion::logical_expr::Expr::Column(col) = group {
                        if let Ok(field) = schema.field_from_column(col) {
                            if !crate::functions::composition::is_chart(field) {
                                push(field.name(), field.data_type().clone());
                            }
                        }
                    }
                }
            }
        }
        for (_, _, binding) in &group_cols.0 {
            if let super::script::table::Binding::GroupColumns { fields: items } = binding {
                for item in items {
                    if let Some(ty) = &item.actual_ty {
                        push(&item.name, ty.arrow());
                    } else if let Some(schema) = arg_scope.schema {
                        if let Ok((_, field)) =
                            schema.qualified_field_with_unqualified_name(&item.name)
                        {
                            if !crate::functions::composition::is_chart(field) {
                                push(&item.name, field.data_type().clone());
                            }
                        }
                    }
                }
            }
        }
        for field in fields {
            if let Some((source_name, source_dt)) = &field.source {
                push(source_name, source_dt.clone());
                continue;
            }
            let record = &self.records[field.record];
            if record.null {
                continue;
            }
            if let Some(ext_name) = record.field() {
                if let Some((_, planned)) = columns.iter().find(|(n, _)| n == &field.param) {
                    if let Some(dt) = arg_scope.schema.and_then(|s| planned.get_type(s).ok()) {
                        push(ext_name, dt);
                    }
                }
            } else if let Some((_, datafusion::logical_expr::Expr::Column(col))) =
                columns.iter().find(|(n, _)| n == &field.param)
            {
                if let Some(schema) = arg_scope.schema {
                    if let Ok(f) = schema.field_from_column(col) {
                        if !crate::functions::composition::is_chart(f) {
                            push(f.name(), f.data_type().clone());
                        }
                    }
                }
            }
        }
        (grouped, allowed)
    }

    /// Resolves a forwarding expression (`tools`, `plot_tools(tools)`, or `layer_tools(tools)`)
    /// referencing an active `TOOLS` parameter in `self.bound_tools`.
    pub(super) fn resolve_bound_tools_expr(
        &mut self,
        expr: &ast::Expr,
    ) -> Option<Option<BoundTools>> {
        let expr = super::selection_set::unparen(expr.clone())?;
        match expr {
            ast::Expr::PathExpr(path) => {
                let names = path.path()?.names()?;
                let [name] = names.as_slice() else {
                    return None;
                };
                let (_, bt) = self
                    .bound_tools
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(name))?;
                Some(Some(bt.clone()))
            }
            ast::Expr::CallExpr(call) => {
                let names = call.path()?.names()?;
                let [fname] = names.as_slice() else {
                    return None;
                };
                let plot = fname.eq_ignore_ascii_case("plot_tools");
                let layer = fname.eq_ignore_ascii_case("layer_tools");
                if !plot && !layer {
                    return None;
                }
                let call_range = call.syntax().text_range();
                let mut args = call
                    .arg_list()
                    .into_iter()
                    .flat_map(|l| l.arguments())
                    .collect::<Vec<_>>();
                if args.len() != 1 {
                    self.error(
                        call_range,
                        format!("`{fname}` takes exactly one `TOOLS` parameter"),
                    );
                    return Some(None);
                }
                let arg_expr = match args.pop()? {
                    ast::Argument::Arg(a) => a.expr()?,
                    other => {
                        self.error(
                            other.syntax().text_range(),
                            format!("`{fname}` takes a positional `TOOLS` parameter"),
                        );
                        return Some(None);
                    }
                };
                let Some(param_name) =
                    super::selection_set::unparen(arg_expr).and_then(|expr| match expr {
                        ast::Expr::PathExpr(p) => p
                            .path()
                            .and_then(|p| p.names())
                            .filter(|ns| ns.len() == 1)
                            .map(|mut ns| ns.pop().unwrap()),
                        _ => None,
                    })
                else {
                    self.error(
                        call_range,
                        format!("`{fname}` takes a `TOOLS` parameter name"),
                    );
                    return Some(None);
                };
                let Some((_, bt)) = self
                    .bound_tools
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&param_name))
                else {
                    self.error(
                        call_range,
                        format!("`{param_name}` is not a `TOOLS` parameter in scope"),
                    );
                    return Some(None);
                };
                Some(Some(if plot {
                    bt.plot_only()
                } else {
                    bt.layer_only()
                }))
            }
            _ => None,
        }
    }

    /// Binds one `TOOLS` parameter at a `CREATE MARK` or `CREATE COMPONENT` call site,
    /// compiling `tooltip(content => hit -> ...)` lambdas once in caller scope.
    #[allow(clippy::too_many_arguments)]
    fn bind_tools_param(
        &mut self,
        definition: &Component,
        param: &ComponentParam,
        arg: Option<&ast::Expr>,
        allowed_columns: Vec<(String, DataType)>,
        grouped: bool,
        arg_scope: super::expr::Scope,
        detail_param: Option<&str>,
        call_range: TextRange,
    ) -> Option<BoundTools> {
        let Some(value) = arg else {
            return match &param.tools_default {
                Some(def) => Some(def.clone()),
                None => {
                    self.error(
                        call_range,
                        format!(
                            "{} {} takes `{}`, a parameter without a DEFAULT",
                            definition.title(),
                            definition.name,
                            param.name
                        ),
                    );
                    None
                }
            };
        };
        let value_range = value.syntax().text_range();
        if let ast::Expr::Literal(lit) = value {
            if lit.kind() == Some(ast::LiteralKind::Null) {
                return Some(BoundTools::default());
            }
        }
        if let Some(forwarded) = self.resolve_bound_tools_expr(value) {
            return forwarded;
        }
        let ast::Expr::ArrayExpr(array) = value else {
            self.error(
                value_range,
                format!(
                    "`{}` takes an array of tools, as `{} => [...]`",
                    param.name, param.name
                ),
            );
            return None;
        };
        let table_cols: Vec<String> = arg_scope
            .schema
            .map(|s| s.fields().iter().map(|f| f.name().clone()).collect())
            .unwrap_or_default();
        let missing_hint = Some((
            table_cols,
            detail_param.map(str::to_string),
            definition.name.clone(),
        ));
        let saved_in_tools = self.in_tools_array.replace(array.syntax().text_range());
        let mut bound = BoundTools::default();
        let mut ok = true;
        for elem in array.exprs() {
            let elem_range = elem.syntax().text_range();
            if let Some(forwarded) = self.resolve_bound_tools_expr(&elem) {
                match forwarded {
                    Some(other) => bound.extend(other),
                    None => ok = false,
                }
                continue;
            }
            if let ast::Expr::CallExpr(elem_call) = &elem {
                if self.is_component_call(elem_call) {
                    let comp_def = self
                        .call_instance(elem_call)
                        .and_then(|i| self.instances[i].definition.clone());
                    if let Some(def) = comp_def {
                        if !def.is_tool() {
                            self.error(
                                elem_range,
                                format!(
                                    "{} `{}` is not a tool, so it cannot be passed in `{} => [...]`",
                                    def.title(),
                                    def.name,
                                    param.name
                                ),
                            );
                            ok = false;
                            continue;
                        }
                        if def.params.iter().any(ComponentParam::is_row_like) {
                            self.report(
                                elem_range,
                                format!(
                                    "Row-reading tool `{}` cannot be forwarded through `{}`; attach it via `layer(...)` instead",
                                    def.name, param.name
                                ),
                            )
                            .help(format!(
                                "write `layer({}(...), tools => [{}(...)])`",
                                definition.name, def.name
                            ));
                            ok = false;
                            continue;
                        }
                    }
                    match self.expr(&elem, arg_scope) {
                        Some(expr) => bound.attached.push((expr, elem_range)),
                        None => ok = false,
                    }
                    continue;
                }
                if super::tooltip::is_tooltip_call_syntax(elem_call)
                    && super::tooltip::has_content_arg(elem_call)
                {
                    let is_builtin_tooltip = elem_call
                        .path()
                        .and_then(|p| p.names())
                        .and_then(|ns| self.imported_builtin(&ns))
                        .is_some_and(|b| b.is_tool() && b.name == "tooltip");
                    if is_builtin_tooltip {
                        match self.tooltip_content_call_with_columns(
                            elem_call,
                            elem_range,
                            grouped,
                            allowed_columns.clone(),
                            arg_scope,
                            missing_hint.clone(),
                        ) {
                            Some(expr) => bound.layer_builtin.push(expr),
                            None => ok = false,
                        }
                        continue;
                    }
                }
                let names = elem_call.path().and_then(|p| p.names()).unwrap_or_default();
                if let Some(builtin) = self.imported_builtin(&names) {
                    if builtin.is_widget() {
                        self.report(
                            elem_range,
                            format!(
                                "`{}` is a control, not a tool, so it does not go in `{} => [...]`",
                                names.join("."),
                                param.name
                            ),
                        )
                        .help(format!(
                            "pass it in `controls => [{}(...)]` to draw it beside the plot",
                            names.join(".")
                        ));
                        ok = false;
                        continue;
                    }
                    if builtin.is_tool() {
                        match self.expr(&elem, arg_scope) {
                            Some(expr) => match builtin.name {
                                "navigate" => {
                                    bound.plot_builtin.push(expr);
                                    if let Some(sel_expr) = super::selection::named(
                                        elem_call.arg_list().as_ref(),
                                        "selection",
                                    ) {
                                        let selection = super::selection::single_name(&sel_expr)
                                            .and_then(|(sel_name, _)| match self.instance {
                                                Some(inst) => {
                                                    self.instance_variable(inst, &sel_name)
                                                }
                                                None => Some(sel_name),
                                            });
                                        bound.plot_select_calls.push(ForwardedSelect {
                                            call: elem_call.clone(),
                                            selection,
                                            is_navigate: true,
                                        });
                                    }
                                }
                                "select" => {
                                    let selection = elem_call
                                        .arg_list()
                                        .and_then(|list| list.arguments().next())
                                        .and_then(|arg| match arg {
                                            ast::Argument::Arg(a) => {
                                                super::selection::single_name(&a.expr()?)
                                            }
                                            _ => None,
                                        })
                                        .or_else(|| {
                                            super::selection::named(
                                                elem_call.arg_list().as_ref(),
                                                "selection",
                                            )
                                            .and_then(
                                                |sel_expr| super::selection::single_name(&sel_expr),
                                            )
                                        })
                                        .and_then(|(sel_name, _)| match self.instance {
                                            Some(inst) => self.instance_variable(inst, &sel_name),
                                            None => Some(sel_name),
                                        });
                                    let forwarded = ForwardedSelect {
                                        call: elem_call.clone(),
                                        selection,
                                        is_navigate: false,
                                    };
                                    if is_plot_select(elem_call) {
                                        bound.plot_builtin.push(expr);
                                        bound.plot_select_calls.push(forwarded);
                                    } else {
                                        bound.layer_builtin.push(expr);
                                        bound.layer_select_calls.push(forwarded);
                                    }
                                }
                                _ => bound.layer_builtin.push(expr),
                            },
                            None => ok = false,
                        }
                        continue;
                    }
                }
                if let [single] = names.as_slice() {
                    if let Some(func) = self.library.get(single) {
                        if matches!(
                            func.family,
                            crate::library::Family::Mark | crate::library::Family::Composition
                        ) {
                            self.error(
                                elem_range,
                                format!(
                                    "`{}` is a mark or composition, not a tool, so it does not go in `{} => [...]`",
                                    func.name, param.name
                                ),
                            );
                            ok = false;
                            continue;
                        }
                    }
                }
            }
            self.error(
                elem_range,
                format!(
                    "`{}` takes built-in tools (such as `navigate`, `tooltip`, or `select`) and scalar `CREATE TOOL` calls",
                    param.name
                ),
            );
            ok = false;
        }
        self.in_tools_array = saved_in_tools;
        ok.then_some(bound)
    }
}

/// The value and the range of the first comparison of `type` with the type of a row of the
/// keys or of the focus in a statement of `body` that reads `avenger.events` (directly or
/// through a local temporary table), as `type = 'key_press'` or `type IN ('focus', 'blur')`.
fn key_type_test(body: &ast::ComponentBody) -> Option<(String, TextRange)> {
    let reads_type = |node: &avenger_sql_syntax::SyntaxNode| {
        (node.descendants().filter_map(ast::PathExpr::cast))
            .filter_map(|path| path.path()?.names())
            .any(|names| {
                names
                    .last()
                    .is_some_and(|name| name.eq_ignore_ascii_case("type"))
            })
    };
    let mut event_tables: Vec<String> = Vec::new();
    for stmt in body.stmts() {
        let syntax = stmt.syntax();
        let reads = mentions_events(syntax) || mentions_any(syntax, &event_tables);
        if !reads {
            continue;
        }
        let path = match &stmt {
            ast::Stmt::CreateStreamStmt(create) => create.path(),
            ast::Stmt::CreateTableStmt(create) => create.name_path(),
            ast::Stmt::CreateViewStmt(create) => create.name_path(),
            _ => None,
        };
        {
            if let Some(name) = path.and_then(|p| p.names()).and_then(|n| n.last().cloned()) {
                event_tables.push(name);
            }
        }
        let is_keyboard_type_name = |node: &avenger_sql_syntax::SyntaxNode| -> Option<String> {
            super::events::named_type_leaf_names(node)
                .into_iter()
                .find_map(|name| {
                    if name.eq_ignore_ascii_case("KeyEvent") {
                        Some("key_press".to_string())
                    } else if name.eq_ignore_ascii_case("FocusEvent") {
                        Some("focus".to_string())
                    } else {
                        None
                    }
                })
        };
        let found = (syntax.descendants().filter_map(ast::Expr::cast)).find_map(|expr| {
            if matches!(expr, ast::Expr::TypeTestExpr(_)) {
                if let Some(kind) = is_keyboard_type_name(expr.syntax()) {
                    return Some((kind, expr.syntax().text_range()));
                }
            }
            let value = super::expr::literal_string(&expr)?;
            let kind = KEYBOARD_TYPES
                .iter()
                .find(|kind| value.eq_ignore_ascii_case(kind))?;
            let test = expr.syntax().ancestors().find(|node| {
                ast::BinExpr::can_cast(node.kind()) || ast::InExpr::can_cast(node.kind())
            })?;
            reads_type(&test).then(|| (kind.to_string(), test.text_range()))
        });
        let found = found.or_else(|| {
            (syntax.descendants().filter_map(ast::Pattern::cast)).find_map(|pat| match pat {
                ast::Pattern::TypePattern(tp) => {
                    is_keyboard_type_name(tp.syntax()).map(|kind| (kind, tp.syntax().text_range()))
                }
                ast::Pattern::StructPattern(sp) => {
                    if let Some(nt) = sp.syntax().children().find_map(ast::NamedType::cast) {
                        if let Some(kind) = is_keyboard_type_name(nt.syntax()) {
                            return Some((kind, nt.syntax().text_range()));
                        }
                    }
                    sp.struct_pattern_entries().find_map(|entry| {
                        let ast::StructPatternEntry::StructPatternField(fe) = entry else {
                            return None;
                        };
                        let field_name = fe.name()?.text()?;
                        if !field_name.eq_ignore_ascii_case("type") {
                            return None;
                        }
                        let mut lits = Vec::new();
                        super::events::pattern_string_literals(&fe.pattern()?, &mut lits);
                        lits.into_iter().find_map(|(unquoted, range)| {
                            KEYBOARD_TYPES
                                .iter()
                                .find(|kind| unquoted.eq_ignore_ascii_case(kind))
                                .map(|kind| (kind.to_string(), range))
                        })
                    })
                }
                _ => None,
            })
        });
        if found.is_some() {
            return found;
        }
    }
    None
}
