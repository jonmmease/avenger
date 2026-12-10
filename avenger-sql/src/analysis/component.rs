//! Components: the definitions of `CREATE TEMP COMPONENT`, and the instances of their calls.
//!
//! An instance is one id of a component's calls: the call's own `id`, or `{component}_{n}`
//! for the n-th call of the component without one. The statements of its body, apart from its
//! view, run as statements of the script above the first statement that calls it, with private
//! names: a variable that the body declares is the instance's own, and a target names the
//! caller's variable. The view takes the place of each call of the instance, as a scalar
//! subquery of one chart. The calls of components in a view are the private parts of the
//! instance that runs it, with ids under its own, as `range.lo`: their heads and bodies run after
//! its body, in its scope, and only its body sees them.

use avenger_sql_syntax::ast::{self, AstNode, CreateStmt};
use avenger_sql_syntax::TextRange;
use datafusion::arrow::datatypes::DataType;

/// The sides of a plot where a guide component draws, as its `orient` names them.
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

/// A parameter of a component.
#[derive(Clone, Debug)]
pub(crate) struct ComponentParam {
    pub name: String,
    pub mode: Mode,
    /// Whether the parameter is a column of the rows of the call, an `IN` parameter without
    /// `NOT AGGREGATE`, which only the view reads, through `GROUP ROWS`.
    pub row: bool,
    /// Whether the parameter is a selection target, `INOUT name SELECTION`, which names a
    /// selection of the caller that the body's tools and widgets write and its view reads.
    pub selection: bool,
    /// The declared type, or `None` for `ANY TYPE`, which takes the type of each instance's
    /// argument, or of the caller's variable for a target.
    pub ty: Option<DataType>,
    /// The value of a call that leaves out an `IN` parameter, which its `DEFAULT` gives.
    pub default: Option<datafusion::logical_expr::Expr>,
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

/// A component or a tool of the script, by its `CREATE TEMP COMPONENT` or `CREATE TEMP TOOL`.
#[derive(Clone, Debug)]
pub(crate) struct Component {
    /// The name as its `CREATE` writes it.
    pub name: String,
    /// Whether this definition is a tool (`CREATE ... TOOL`), which draws over a host plot in
    /// `tools => [...]` on its host's scales without fitting them, rather than a component
    /// (`CREATE ... COMPONENT`), which draws in a cell of its own or in `controls => [...]`.
    pub is_tool: bool,
    /// The side of the plot where a call of a component in `controls => [...]` draws, without an
    /// `orient` of its own: the `orient` of its `OPTIONS`, or `'bottom'`.
    pub orient: String,
    /// Whether an instance takes the keyboard focus, as `OPTIONS (focusable = TRUE)` writes,
    /// so its body reads the rows of the keys while it has the focus.
    pub focusable: bool,
    /// Whether the app draws a focus ring around the plots of the view of a focused instance,
    /// unless `OPTIONS (focus_ring = FALSE)` writes that the view draws its own.
    pub focus_ring: bool,
    pub params: Vec<ComponentParam>,
    pub body: ast::ComponentBody,
    /// The range of the name that its `CREATE` writes.
    pub definition: TextRange,
    /// The key of the import of its module, or `None` for a component of the script.
    pub module: Option<String>,
    /// Whether the importers of its module call it, by `CREATE PUBLIC COMPONENT` or
    /// `CREATE PUBLIC TOOL`.
    pub public: bool,
    /// The `description` of its `OPTIONS`.
    pub description: Option<String>,
}

impl Component {
    /// `"Tool"` or `"Component"` for diagnostic messages.
    pub(super) fn title(&self) -> &'static str {
        match self.is_tool {
            true => "Tool",
            false => "Component",
        }
    }

    /// `"tool"` or `"component"` for diagnostic messages.
    pub(super) fn noun(&self) -> &'static str {
        match self.is_tool {
            true => "tool",
            false => "component",
        }
    }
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
    /// The view of the body: its last statement, a query.
    pub fn view(&self) -> Option<ast::Query> {
        split_view(&self.body).1
    }
}

/// The statements of `body` before its view, and its view: its last statement, when that is a
/// query.
fn split_view(body: &ast::ComponentBody) -> (Vec<ast::Stmt>, Option<ast::Query>) {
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

/// An instance of a component: one id of its calls, in the script or in the view of another
/// instance, whose private part it is.
#[derive(Clone, Debug)]
pub(crate) struct Instance {
    /// The id of the instance in the chart: its local id, after the id of its parent and a dot
    /// for an instance of a call in the view of another, as `range.lo`.
    pub id: String,
    /// The id that its call gives, or that the calls of its parent's view generate.
    pub local: String,
    /// The instance whose view calls it, or `None` for an instance of the script.
    pub parent: Option<usize>,
    /// The name of the component, as its `CREATE` writes it.
    pub component: String,
    /// The path of the first call, as `brush` or `charts.brush`.
    pub path: Vec<String>,
    /// The first call of the instance, whose arguments bind its parameters: in the script, or in
    /// the view of its parent.
    pub call: ast::CallExpr,
    /// The body of the component that the path names, as the text of its `CREATE` reads before
    /// the pass.
    pub body: Option<ast::ComponentBody>,
    /// The component that the head finds for the path, in the scope of the caller.
    pub definition: Option<Component>,
}

/// A component that a call of the script names by `path`: one of the script, by its own name,
/// or one that an import of the script binds, which the texts of the catalog's modules give
/// before the pass plans the imports.
#[derive(Clone, Debug)]
pub(super) struct Callable {
    pub path: Vec<String>,
    pub create: ast::CreateComponentStmt,
    /// The path of the module whose text has the `CREATE`, or `None` for the script's.
    pub module: Option<Vec<String>>,
}

/// The `CREATE ... COMPONENT` named `name` of the text of a module.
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

/// The name that the `CREATE` of a component writes.
fn create_name(create: &ast::CreateComponentStmt) -> Option<String> {
    create.name_path()?.names()?.pop()
}

/// The components that the calls of `stmts` name: the script's own, then those that its imports
/// bind, from the texts that `modules` gives: with `.*` or for one item, by the names that the
/// import binds, and for an import of a module, by its alias and the name that the module gives
/// its importers.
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
                    found.push(Callable {
                        path: vec![alias.clone(), export.name],
                        create,
                        module: Some(export.item.module.clone()),
                    });
                }
            }
            continue;
        }
        for export in crate::catalog::import_exports(import, modules) {
            if let Some(create) = component(&export) {
                found.push(Callable {
                    path: vec![export.name],
                    create,
                    module: Some(export.item.module.clone()),
                });
            }
        }
    }
    found
}

/// `callables` without those that a call of one name does not reach, since it calls a function
/// of the script or of the library of the name first. The definition of such a component is an
/// error.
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
    (callables.into_iter())
        .filter(|callable| match callable.path.as_slice() {
            [name] => {
                library.get(name).is_none()
                    && !(functions.iter()).any(|function| function.eq_ignore_ascii_case(name))
            }
            _ => true,
        })
        .collect()
}

impl Instance {
    /// The range of the first call, where the errors of the body go.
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
    let Some(array) = call.syntax().parent().and_then(ast::ArrayExpr::cast) else {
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

/// The types of the rows of the keys and of the focus, which the body of a focusable component
/// reads while its instance has the focus.
pub(super) const KEYBOARD_TYPES: [&str; 4] = {
    use avenger_chart::events::types;
    [
        types::KEY_PRESS,
        types::KEY_RELEASE,
        types::FOCUS,
        types::BLUR,
    ]
};

/// The value and the range of the first comparison of `type` with the type of a row of the
/// keys or of the focus in `body`, as `type = 'key_press'` or `type IN ('focus', 'blur')`.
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
    (body.syntax().descendants().filter_map(ast::Expr::cast)).find_map(|expr| {
        let value = super::expr::literal_string(&expr)?;
        let kind = (KEYBOARD_TYPES.iter()).find(|kind| value.eq_ignore_ascii_case(kind))?;
        let test = expr.syntax().ancestors().find(|node| {
            ast::BinExpr::can_cast(node.kind()) || ast::InExpr::can_cast(node.kind())
        })?;
        reads_type(&test).then(|| (kind.to_string(), test.text_range()))
    })
}

/// The position channels of a view, where a guide's view takes no `axis`.
const POSITIONS: [&str; 8] = [
    "x",
    "y",
    "x2",
    "y2",
    "theta",
    "radius",
    "longitude",
    "latitude",
];

/// The channel and the range of the first `axis` option of a call of a position channel in
/// `view`, as `x(v, axis => TRUE)`.
fn guide_axis(view: &ast::Query) -> Option<(String, TextRange)> {
    let positions = POSITIONS.map(String::from);
    (view.syntax().descendants())
        .filter_map(ast::CallExpr::cast)
        .find_map(|call| {
            let channel = called(&call, &positions)?;
            let list = call.arg_list()?;
            list.arguments().find_map(|argument| match argument {
                ast::Argument::NamedArg(arg)
                    if (arg.name_ref().and_then(|name| name.text()))
                        .is_some_and(|name| name.eq_ignore_ascii_case("axis")) =>
                {
                    Some((channel.clone(), arg.syntax().text_range()))
                }
                _ => None,
            })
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

/// The `id` that `call` writes, a string literal.
fn call_id(call: &ast::CallExpr) -> Option<String> {
    super::selection::named(call.arg_list().as_ref(), "id")
        .as_ref()
        .and_then(super::expr::literal_string)
}

/// The callable of `callables` that `call` calls, the first of its path.
fn called_component<'c>(call: &ast::CallExpr, callables: &'c [Callable]) -> Option<&'c Callable> {
    let path = call.path()?.names()?;
    callables.iter().find(|callable| {
        callable.path.len() == path.len()
            && (callable.path.iter().zip(&path)).all(|(a, b)| a.eq_ignore_ascii_case(b))
    })
}

/// The components that the calls in the body of a component of a module name: the module's own,
/// its private ones too, and those that its imports bind, from the texts that `modules` gives.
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

/// The calls of `callables` in `node`, each with the callable that it calls, in the order of the
/// text.
fn calls_in<'c>(
    node: &avenger_sql_syntax::SyntaxNode,
    callables: &'c [Callable],
) -> Vec<(&'c Callable, ast::CallExpr)> {
    (node.descendants().filter_map(ast::CallExpr::cast))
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
        let count = match generated.iter_mut().find(|(name, _)| name == component) {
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
    instances: Vec<Instance>,
    entries: Vec<Entry>,
    /// The components whose views the collection is in, by their modules and their names, so
    /// that a cycle, which the definition reports, ends the collection.
    chain: Vec<(Option<Vec<String>>, String)>,
}

impl Collected {
    /// The instances of `calls`, in the script for a `parent` of `None`, or in the view of the
    /// instance `parent`, each with the instances of its own view.
    fn calls(
        &mut self,
        parent: Option<usize>,
        calls: Vec<(&Callable, ast::CallExpr)>,
        scope: &dyn Fn(&Callable) -> Vec<Callable>,
    ) {
        // The ids that the calls write, which no generated id takes.
        let explicit: Vec<String> = calls.iter().filter_map(|(_, call)| call_id(call)).collect();
        let mut generated: Vec<(String, usize)> = Vec::new();
        for (callable, call) in calls {
            let Some(component) = create_name(&callable.create) else {
                continue;
            };
            let local = local_id(&call, &component, &explicit, &mut generated);
            // The names of an instance ignore case, as the script's names do, so a call whose id
            // differs from an instance's only in case, which the call reports, shows no other.
            let known = (self.instances.iter()).any(|instance| {
                instance.parent == parent && instance.local.eq_ignore_ascii_case(&local)
            });
            if !known {
                self.instance(parent, local, component, callable, call, scope);
            }
        }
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
            id,
            local,
            parent,
            component: component.clone(),
            path: (call.path().and_then(|path| path.names())).unwrap_or_default(),
            call,
            body: body.clone(),
            definition: None,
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
        self.calls(Some(index), calls_in(view.syntax(), &inner), scope);
        self.chain.pop();
    }
}

/// The `GROUP BY` of a pipe `AGGREGATE` that holds `call` in its items, or in a subquery of
/// them, with more than the one group of `()`.
fn grouped_by(call: &ast::CallExpr) -> Option<ast::GroupBy> {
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

/// The instances of the calls of `callables` in `stmts`, in the order of their first calls, and
/// the entries of the statement loop, which put each instance's head and body above the first
/// statement that calls it. The calls in the view of an instance are its private instances,
/// whose heads and bodies follow its body, and which `scope` gives the components of: those of
/// the script for a component of the script, and those of its module for a module's.
pub(super) fn instances(
    stmts: &[ast::Stmt],
    callables: &[Callable],
    scope: &dyn Fn(&Callable) -> Vec<Callable>,
) -> (Vec<Instance>, Vec<Entry>) {
    let mut collected = Collected::default();
    let calls = |stmt: &ast::Stmt| match stmt {
        ast::Stmt::CreateComponentStmt(_) => Vec::new(),
        _ => calls_in(stmt.syntax(), callables),
    };
    // The ids of the script's calls, of all of its statements, which no generated id takes.
    let all: Vec<(&Callable, ast::CallExpr)> = stmts.iter().flat_map(calls).collect();
    let explicit: Vec<String> = all.iter().filter_map(|(_, call)| call_id(call)).collect();
    let mut generated: Vec<(String, usize)> = Vec::new();
    for stmt in stmts {
        for (callable, call) in calls(stmt) {
            let Some(component) = create_name(&callable.create) else {
                continue;
            };
            let local = local_id(&call, &component, &explicit, &mut generated);
            let known = (collected.instances.iter()).any(|instance| {
                instance.parent.is_none() && instance.local.eq_ignore_ascii_case(&local)
            });
            if !known {
                collected.instance(None, local, component, callable, call, scope);
            }
        }
        collected.entries.push(Entry::Script(stmt.clone()));
    }
    (collected.instances, collected.entries)
}

/// An argument of a component's call, with its marker `&`.
type Argument = (ast::Expr, Option<avenger_sql_syntax::SyntaxToken>);

/// What the head of an instance binds: each target to the script variable that it names, the
/// caller's or the instance's own for an `OUT` target that the call leaves out, and the
/// variables that the body declares to the instance's own.
#[derive(Clone, Debug, Default)]
pub(crate) struct Bindings {
    /// Each name that the body reads, a target's or a variable's, with the script variable that
    /// it binds.
    pub names: Vec<(String, String)>,
    /// The value of each `NOT AGGREGATE` parameter, by its name, which the body and the view
    /// read: the argument of the instance's first call, or the parameter's `DEFAULT`.
    pub params: Vec<(String, datafusion::logical_expr::Expr)>,
}

/// The name of the instance's own variable for the name `local` of its body.
fn own_name(id: &str, local: &str) -> String {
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
) -> Vec<(String, usize, super::events::Part)> {
    let script: Vec<usize> = (entries.iter().enumerate())
        .filter(|(_, entry)| matches!(entry, Entry::Script(_)))
        .map(|(index, _)| index)
        .collect();
    let mut found: Vec<(String, usize, super::events::Part)> =
        (super::events::written_ids(stmts, library).into_iter())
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
        found.extend(
            (super::events::written_ids(&wrapped, library).into_iter())
                .map(|(id, _, part)| (format!("{qualifier}.{id}"), caller, part)),
        );
    }
    found
}

impl super::Pass<'_> {
    /// Records the component that `create` defines. A form that avenger-sql does not run yet is
    /// an error at its place.
    pub(super) fn component(&mut self, create: &ast::CreateComponentStmt) {
        use super::script::{Found, ParamTy};
        use crate::library::Ty;
        let Some(name_path) = create.path() else {
            return;
        };
        let Some(names) = name_path.names() else {
            return;
        };
        let name = names.join(".");
        let is_tool = create.is_tool();
        let (title, noun) = match is_tool {
            true => ("Tool", "tool"),
            false => ("Component", "component"),
        };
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
        let mut orient: Option<(String, TextRange)> = None;
        let mut focusable = false;
        let mut focus_ring: Option<(bool, TextRange)> = None;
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
                            "define a plot overlay with `CREATE TEMP TOOL` (or `CREATE PUBLIC TOOL` in a module) and call it in `tools => [...]`"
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
                if option.eq_ignore_ascii_case("orient") {
                    let value = (entry.expr().as_ref()).and_then(super::expr::literal_string);
                    match value.filter(|side| SIDES.contains(&side.as_str())) {
                        Some(side) => orient = Some((side, entry.syntax().text_range())),
                        None => {
                            self.error(entry.syntax().text_range(), ORIENT_SIDES);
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
        if let Some((_, at)) = orient.as_ref().filter(|_| is_tool) {
            self.report(
                *at,
                "a tool draws over the plot, so it takes no `orient`",
            )
            .help("remove the `orient`, or define a component with `CREATE COMPONENT` to draw in `controls => [...]`");
            return;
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
        let focus_ring = focus_ring.is_none_or(|(ring, _)| ring);
        let orient = orient.map_or_else(|| "bottom".to_string(), |(side, _)| side);
        let Some(body) = create.component_body() else {
            return;
        };
        if !focusable {
            if let Some((value, at)) = key_type_test(&body) {
                self.report(
                    at,
                    format!(
                        "Component {name} does not take the keyboard focus, so its body reads no \
                         row of the keys or of the focus, and `type` is never '{value}'"
                    ),
                )
                .help("add `focusable = TRUE` to the OPTIONS of the component");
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
            // A call gives its `id` and its `orient` by these names.
            if ["id", "orient"]
                .iter()
                .any(|option| param_name.eq_ignore_ascii_case(option))
            {
                self.report(
                    at,
                    format!(
                        "`{param_name}` names an option of a component's call, so a parameter takes \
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
            let selection = parameter.param_type().is_some_and(|ty| ty.is_selection());
            let ty = match parameter.param_type() {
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
                Some(ast::ParamType::Type(_)) if selection => Some(DataType::Boolean),
                Some(ast::ParamType::Type(ty)) => match crate::types::arrow_type(&ty) {
                    Ok(ty) => Some(ty),
                    Err(error) => {
                        self.error(error.range, error.message);
                        valid = false;
                        continue;
                    }
                },
                Some(ast::ParamType::AnyType(_)) => None,
                // A table parameter is an error of the validation pass.
                _ => return,
            };
            // An `IN` parameter without `NOT AGGREGATE` is a column of the rows of the call,
            // which the view reads through `GROUP ROWS`.
            let row = mode == Mode::In && parameter.aggregate_kw().is_none() && !selection;
            if let Some(default) = parameter.expr().filter(|_| row) {
                self.report(
                    default.syntax().text_range(),
                    format!(
                        "`{param_name}` is a row parameter of the component, a column of the rows \
                         of the call, so it takes no DEFAULT"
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
            let default = match parameter.expr() {
                Some(default) => {
                    let want = match &ty {
                        Some(ty) => match Ty::of_arrow(ty) {
                            Some(want) => ParamTy::Value(want),
                            None => {
                                valid = false;
                                continue;
                            }
                        },
                        None => ParamTy::Any,
                    };
                    match self.param_default(&default, &want) {
                        Some(default) => Some(default),
                        None => {
                            valid = false;
                            continue;
                        }
                    }
                }
                None => None,
            };
            params.push(ComponentParam {
                name: param_name,
                mode,
                row,
                selection,
                ty,
                default,
            });
        }
        if !valid {
            return;
        }
        // A call names a component of the scope, or this one, unless a function of the scope
        // has the name, which a call calls first. The view calls components, whose instances
        // are its private parts, and the statements before it call none.
        let is_component = |pass: &Self, call: &ast::CallExpr| {
            let Some(path) = call.path().and_then(|path| path.names()) else {
                return false;
            };
            if !matches!(pass.in_scope(&pass.functions, &path), Found::Missing) {
                return false;
            }
            matches!(path.as_slice(), [one] if one.eq_ignore_ascii_case(&name))
                || !matches!(pass.in_scope(&pass.components, &path), Found::Missing)
        };
        let (statements, view) = split_view(&body);
        let early = (statements.iter())
            .flat_map(|stmt| stmt.syntax().descendants().filter_map(ast::CallExpr::cast))
            .find(|call| is_component(self, call));
        if let Some(call) = early {
            self.report(
                call.syntax().text_range(),
                format!(
                    "the view of component {name}, the last query of its body, calls components, \
                     and its other statements call none"
                ),
            )
            .help("call the component in the view, where its instance draws as a part of this one");
            return;
        }
        if let Some((call, chain)) = view
            .as_ref()
            .and_then(|view| self.component_cycle(&name, view.syntax()))
        {
            self.error(
                call,
                format!(
                    "Component {name} calls itself, as {}",
                    chain.join(" calls ")
                ),
            );
            return;
        }
        // The body reads a parameter by its name, so a variable or a table of the body takes
        // another.
        let local_names = (statements.iter()).flat_map(|stmt| match stmt {
            ast::Stmt::DeclareStmt(declare) => (declare.names())
                .filter_map(|name| Some((name.text()?, name.syntax().text_range())))
                .collect::<Vec<_>>(),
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
                        "`{local}` is a parameter of component {name}, which the body reads by its name"
                    ),
                )
                .help("give the variable or the table of the body a name of its own");
                return;
            }
        }
        // The view reads the rows of the call through `GROUP ROWS`, which a component without
        // row parameters has no columns of.
        let reads_rows = |node: &avenger_sql_syntax::SyntaxNode| {
            (node.descendants())
                .find(|node| node.kind() == avenger_sql_syntax::SyntaxKind::GROUP_ROWS_SOURCE)
        };
        let row = params.iter().find(|param| param.row);
        let view_rows = view.as_ref().and_then(|view| reads_rows(view.syntax()));
        match (row, &view_rows) {
            (Some(param), None) => {
                let at = (view.as_ref()).map_or(definition, |view| view.syntax().text_range());
                self.report(
                    at,
                    format!(
                        "Component {name} takes the row parameter `{}`, so its view reads the rows of the call, as `FROM GROUP ROWS`",
                        param.name
                    ),
                )
                .help("start the view with `FROM GROUP ROWS`, or make each parameter `NOT AGGREGATE`, a value of the call");
                return;
            }
            (None, Some(source)) => {
                self.report(
                    source.text_range(),
                    format!(
                        "Component {name} takes no row parameter, so its view has no rows of the call to read"
                    ),
                )
                .help("add a parameter without `NOT AGGREGATE`, a column of the rows of the call, or read a table of the script");
                return;
            }
            _ => {}
        }
        // Only the view reads the rows of the call.
        let early = (statements.iter().rev()).find_map(|stmt| reads_rows(stmt.syntax()));
        if let Some(source) = early {
            self.report(
                source.text_range(),
                format!("only the view of component {name}, the last query of its body, reads GROUP ROWS"),
            )
            .help("the other statements of a body run once for each instance, above the statement of the call, where no rows of the call exist");
            return;
        }
        // A table of a body belongs to its instance, with a name of its own. A table with a
        // schedule and a function of a body would too.
        let defined = (statements.iter()).find_map(|stmt| match stmt {
            ast::Stmt::CreateTableStmt(create)
                if (create.options())
                    .is_some_and(|options| super::script::names_every(options.syntax())) =>
            {
                Some((create.syntax().text_range(), "table with a schedule"))
            }
            ast::Stmt::CreateFunctionStmt(create) => {
                Some((create.syntax().text_range(), "function"))
            }
            _ => None,
        });
        if let Some((at, kind)) = defined {
            self.report(
                at,
                format!("avenger-sql takes no temporary {kind} in the body of a component yet"),
            )
            .help(format!(
                "create the {kind} in the script, above the component, where its body reads it"
            ));
            return;
        }
        self.components.push(Component {
            name,
            is_tool,
            orient,
            focusable,
            focus_ring,
            params,
            body,
            definition,
            module,
            public,
            description: crate::data::description(
                create.options().as_ref(),
                if is_tool { "a tool" } else { "a component" },
                &mut Vec::new(),
            ),
        });
    }

    /// The result of `plan`, which plans a statement of the body or the view of `instance`: for
    /// a component of a module, in the scope of its module, as a function of the module plans,
    /// where the body reads the module's items and the names that the module's imports bind,
    /// with the instance's own tables and none of the script's.
    pub(super) fn in_component_scope<R>(
        &mut self,
        instance: usize,
        plan: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let Some(module) = (self.instances[instance].definition.as_ref())
            .and_then(|component| component.module.clone())
        else {
            // A script's component reads the script's tables and functions, and not the pipe
            // `WITH` names of the query that calls it.
            let saved = std::mem::take(&mut self.with_names);
            let result = plan(self);
            self.with_names = saved;
            return result;
        };
        let own = format!("{}.", self.instances[instance].id).to_ascii_lowercase();
        let is_own = |name: &str| name.to_ascii_lowercase().starts_with(&own);
        let (mine, script): (Vec<_>, Vec<_>) = std::mem::take(&mut self.temp_tables)
            .into_iter()
            .partition(|table| is_own(&table.name));
        self.temp_tables = script;
        let (result, mine) = self.in_module(|pass| {
            pass.temp_tables = mine;
            pass.module_context.push(module);
            let result = plan(pass);
            pass.module_context.pop();
            // The tables that the statement creates are the instance's own.
            (result, std::mem::take(&mut pass.temp_tables))
        });
        self.temp_tables.extend(mine);
        result
    }

    /// The model's definition of `component`, which the name of a call reads.
    pub(super) fn component_definition(&self, component: &Component) -> super::Definition {
        super::Definition::Component {
            name: component.name.clone(),
            is_tool: component.is_tool,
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
        if names.len() == 1 && self.library.get(&names[0]).is_some() {
            return None;
        }
        match self.in_scope(&self.components, &names) {
            super::script::Found::One(component) => Some(component),
            _ => None,
        }
    }

    /// Warns at a pipe `WHERE` above `call`, in its own query, whose condition reads a variable
    /// that a target of the call writes, when the view reads the rows of the call and the call
    /// gives no `domain`: the filter keeps the rows that the target lets through, so a scale that
    /// the view fits to them shrinks as the target moves.
    fn check_self_filter(
        &mut self,
        definition: &Component,
        args: &[Option<(ast::Expr, Option<avenger_sql_syntax::SyntaxToken>)>],
        call: &ast::CallExpr,
    ) {
        if !definition.params.iter().any(|param| param.row) {
            return;
        }
        let params = || definition.params.iter().zip(args);
        // A domain that the call gives does not follow the rows.
        let domain = params().any(|(param, arg)| {
            param.name.eq_ignore_ascii_case("domain")
                && arg.as_ref().is_some_and(|(expr, _)| {
                    !expr
                        .syntax()
                        .text()
                        .to_string()
                        .trim()
                        .eq_ignore_ascii_case("NULL")
                })
        });
        if domain {
            return;
        }
        let targets: Vec<String> = params()
            .filter(|(param, _)| param.mode != Mode::In && !param.selection)
            .filter_map(|(_, arg)| arg.as_ref())
            .map(|(expr, _)| expr.syntax().text().to_string().trim().to_string())
            .collect();
        if targets.is_empty() {
            return;
        }
        let Some(query) = call.syntax().ancestors().find_map(ast::Query::cast) else {
            return;
        };
        let start = call.syntax().text_range().start();
        let filters = (query.syntax().descendants())
            .filter_map(ast::PipeWhere::cast)
            .filter(|op| op.syntax().text_range().end() <= start)
            .filter(|op| {
                (op.syntax().ancestors().find_map(ast::Query::cast)).as_ref() == Some(&query)
            });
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
    fn call_instance(&self, call: &ast::CallExpr) -> Option<usize> {
        let range = call.syntax().text_range();
        let id = call_id(call);
        (self.instances.iter()).position(|instance| {
            instance.parent == self.instance
                && match &id {
                    Some(id) => instance.local.eq_ignore_ascii_case(id),
                    None => instance.range() == range,
                }
        })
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
        let module = self.module_context.last().cloned();
        let calls = |node: &avenger_sql_syntax::SyntaxNode| -> Vec<(String, TextRange)> {
            (node.descendants().filter_map(ast::CallExpr::cast))
                .filter_map(|call| {
                    let path = call.path()?.names()?;
                    let [one] = path.as_slice() else {
                        return None;
                    };
                    Some((one.clone(), call.syntax().text_range()))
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

    /// The component whose row parameter is `name`, when the pass plans the body of an instance
    /// of it: a name that only the view reads, through `GROUP ROWS`.
    pub(super) fn row_param_component(&self, name: &str) -> Option<String> {
        let component = self.instance_component(self.instance?)?;
        (component.params.iter())
            .any(|param| param.row && param.name.eq_ignore_ascii_case(name))
            .then(|| component.name.clone())
    }

    /// The component of `instance`, which its head finds: one that the script defines above its
    /// first call, or one of an imported module.
    pub(super) fn instance_component(&self, instance: usize) -> Option<Component> {
        self.instances[instance].definition.clone()
    }

    /// Finds the component that the path of the first call of `instance` names, in the scope of
    /// the script, and keeps it for the instance, or `None` with an error.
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
                             an error: a call follows the CREATE TEMP COMPONENT of its component"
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

    /// The arguments of `call` by the parameters of `component`, in order, each with its
    /// marker, or `None` for a parameter that the call leaves out, or `None` with an error.
    fn component_args(
        &mut self,
        component: &Component,
        call: &ast::CallExpr,
    ) -> Option<Vec<Option<Argument>>> {
        let mut args = vec![None; component.params.len()];
        let mut position = 0;
        let mut ok = true;
        for argument in call.arg_list().iter().flat_map(|list| list.arguments()) {
            match argument {
                ast::Argument::Arg(arg) => {
                    let expr = arg.expr()?;
                    if position >= component.params.len() {
                        self.error(
                            arg.syntax().text_range(),
                            format!(
                                "Component {} takes {} arguments",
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
                    let (Some(name), Some(expr)) =
                        (arg.name_ref().and_then(|name| name.text()), arg.expr())
                    else {
                        return None;
                    };
                    if name.eq_ignore_ascii_case("orient") {
                        let side = super::expr::literal_string(&expr);
                        if component.is_tool {
                            self.report(
                                arg.syntax().text_range(),
                                format!(
                                    "Tool {} draws over the plot, so its call takes no `orient`",
                                    component.name
                                ),
                            )
                            .help("remove the `orient`");
                            ok = false;
                        } else if !side.is_some_and(|side| SIDES.contains(&side.as_str())) {
                            self.error(expr.syntax().text_range(), ORIENT_SIDES);
                            ok = false;
                        }
                        continue;
                    }
                    if name.eq_ignore_ascii_case("id") {
                        match super::expr::literal_string(&expr) {
                            None => {
                                self.error(
                                    expr.syntax().text_range(),
                                    "the `id` of a component's call is a string literal",
                                );
                                ok = false;
                            }
                            // The names of an instance's marks, widgets, and variables are
                            // qualified by its id and a dot.
                            Some(id) if id.is_empty() || id.contains('.') => {
                                self.error(
                                    expr.syntax().text_range(),
                                    if id.is_empty() {
                                        "the `id` of a component's call is not empty"
                                    } else {
                                        "the `id` of a component's call has no dot, because the ids of its instance's marks and widgets are qualified by the `id` and a dot"
                                    },
                                );
                                ok = false;
                            }
                            Some(_) => {}
                        }
                        continue;
                    }
                    let at = (component.params.iter())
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
                                format!("Component {} has no parameter `{name}`", component.name),
                            );
                            ok = false;
                        }
                    }
                }
                _ => {
                    self.error(
                        argument.syntax().text_range(),
                        "a component takes no table argument",
                    );
                    ok = false;
                }
            }
        }
        ok.then_some(args)
    }

    /// The plans of the head of `instance`: the checks of its first call, the bindings of its
    /// targets, and the instance's own variable of each `OUT` target that the call leaves out,
    /// which starts `NULL`.
    pub(super) fn instance_head(&mut self, instance: usize) -> Vec<super::StatementPlan> {
        let errors = self.diagnostics.len();
        let range = self.instances[instance].range();
        let call = self.instances[instance].call.clone();
        let id = self.instances[instance].id.clone();
        let Some(component) = self.find_component(instance) else {
            return Vec::new();
        };
        if let Some(parent) = self.instances[instance].parent {
            self.child_errors(instance, parent, &component);
        }
        let Some(args) = self.component_args(&component, &call) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        let mut plans = Vec::new();
        for (param, arg) in component.params.iter().zip(&args) {
            if param.mode == Mode::In {
                if arg.is_none() && param.default.is_none() {
                    self.error(
                        range,
                        format!(
                            "Component {} takes `{}`, a parameter without a DEFAULT",
                            component.name, param.name
                        ),
                    );
                }
                continue;
            }
            let Some((value, marker)) = arg else {
                if param.mode == Mode::InOut {
                    self.error(
                        range,
                        format!(
                            "Component {} reads and writes its target `{}`, so the call gives a \
                             variable of it, as `&{}`",
                            component.name, param.name, param.name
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
                            "Component {} writes its target `{}` of ANY TYPE, which takes the \
                             type of the caller's variable, so the call gives a variable of it, \
                             as `&{}`",
                            component.name, param.name, param.name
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
                let value = datafusion::logical_expr::cast(
                    datafusion::logical_expr::Expr::Literal(
                        datafusion::scalar::ScalarValue::Null,
                        None,
                    ),
                    ty.clone(),
                );
                let Some(plan) = self.value_plan(value, range) else {
                    continue;
                };
                let placeholder = format!("${}", super::script::variable_placeholder(&own));
                self.variables.push(super::script::Variable {
                    name: own.clone(),
                    id: placeholder.clone(),
                    ty,
                    // The definition of a module's component is in the module's text, and so
                    // is the call of a part of an instance of one, so the variable stands at the
                    // call of the instance of the script.
                    definition: match component.module {
                        Some(_) => self.instance_errors(instance).1,
                        None => component.definition,
                    },
                    default: false,
                    description: None,
                });
                plans.push(super::StatementPlan::Variable {
                    name: own.clone(),
                    id: placeholder,
                    plan,
                    every: None,
                    immediate: false,
                    events: false,
                    enabled: None,
                    default: true,
                });
                names.push((param.name.clone(), own));
                continue;
            };
            self.target_marker(
                marker.as_ref(),
                value,
                &format!("component {}", component.name),
            );
            let Some((target, at)) = super::selection::single_name(value) else {
                self.error(
                    value.syntax().text_range(),
                    format!(
                        "the target `{}` of component {} is a variable, as `&name`",
                        param.name, component.name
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
                            "the target `{}` of component {} is a selection, as `&name` after \
                             `DECLARE name SELECTION`",
                            param.name, component.name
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
            if let Some(ty) = param.ty.as_ref().filter(|ty| **ty != variable.ty) {
                // A part's call names the variable by the name of its parent's scope.
                let named = match self.instances[instance].parent {
                    Some(_) => target.clone(),
                    None => variable.name.clone(),
                };
                self.error(
                    at,
                    format!(
                        "The target `{}` of component {} is {}, and `{named}` is {}",
                        param.name,
                        component.name,
                        crate::types::googlesql_name(ty),
                        crate::types::googlesql_name(&variable.ty)
                    ),
                );
                continue;
            }
            if param.mode == Mode::Out {
                let default = (self.defaults.iter())
                    .find(|(name, _, _)| name == &variable.name)
                    .map(|(_, at, _)| *at);
                if let Some(default) = default {
                    // The view of a parent names the part by its local id and the target by the
                    // name of the parent's scope, which binds the script's variable.
                    let (message, help) = match self.instances[instance].parent {
                        None => (
                            format!(
                                "`{}` is the OUT target `{}` of the component `{id}`, which \
                                 writes its value, so its DECLARE takes no DEFAULT",
                                variable.name, param.name
                            ),
                            "remove the DEFAULT, or make the target INOUT, which starts from it"
                                .to_string(),
                        ),
                        Some(_) => (
                            format!(
                                "`{target}` is the OUT target `{}` of the instance `{}`, which \
                                 writes its value, and the DECLARE of `{}`, which `{target}` \
                                 binds, has a DEFAULT",
                                param.name, self.instances[instance].local, variable.name
                            ),
                            format!(
                                "remove the DEFAULT of `{}`, or make `{}` of component {} \
                                 INOUT, which starts from it",
                                variable.name, param.name, component.name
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
        let Some(params) = self.instance_params(&component, &args) else {
            return plans;
        };
        // A call with an error binds nothing, so its body reports no errors of names it lacks.
        if self.diagnostics.len() != errors {
            return plans;
        }
        self.bindings[instance] = Some(Bindings { names, params });
        plans
    }

    /// The errors of `instance`, an instance of `component` in the view of the instance
    /// `parent`: a focusable part of an instance that takes no focus, which would never read a
    /// key, and an id that a mark of the view writes too, which the body of `parent` could not
    /// tell apart in the `mark_id` of its events.
    fn child_errors(&mut self, instance: usize, parent: usize, component: &Component) {
        let range = self.instances[instance].range();
        let Some(outer) = self.instances[parent].definition.clone() else {
            return;
        };
        if component.focusable && !outer.focusable {
            self.report(
                range,
                format!(
                    "Component {} takes the keyboard focus, and reads the keys while component \
                     {} has it, which takes no focus",
                    component.name, outer.name
                ),
            )
            .help(format!(
                "add `focusable = TRUE` to the OPTIONS of component {}",
                outer.name
            ));
        }
        let local = self.instances[instance].local.clone();
        let Some(view) = outer.view() else {
            return;
        };
        let marks = super::events::written_ids(&[ast::Stmt::Query(view)], self.library);
        if (marks.iter()).any(|(id, _, _)| id.eq_ignore_ascii_case(&local)) {
            self.report(
                range,
                format!(
                    "the id `{local}` names a mark of the view of component {} and this \
                     instance of component {}, which its events would not tell apart",
                    outer.name, component.name
                ),
            )
            .help("give the instance an `id` of its own");
        }
    }

    /// The values of the `NOT AGGREGATE` parameters of `component` in a call whose arguments
    /// are `args`: each a constant, which reads no column, cast to the parameter's type, or the
    /// parameter's `DEFAULT`. `None` after an error.
    fn instance_params(
        &mut self,
        component: &Component,
        args: &[Option<Argument>],
    ) -> Option<Vec<(String, datafusion::logical_expr::Expr)>> {
        let empty = datafusion::common::DFSchema::empty();
        let mut params = Vec::new();
        let mut ok = true;
        for (param, arg) in component.params.iter().zip(args) {
            if param.mode != Mode::In || param.row {
                continue;
            }
            let value = match arg {
                Some((value, _)) => {
                    let at = value.syntax().text_range();
                    let scope = super::expr::Scope::constant(&empty, "a NOT AGGREGATE argument");
                    let Some(planned) = self.expr(value, scope) else {
                        ok = false;
                        continue;
                    };
                    if !super::script::one_value(&planned) {
                        self.error(
                            at,
                            format!(
                                "`{}` of component {} is NOT AGGREGATE, so the call gives it a \
                                 literal, an array of literals, a variable, or a query parameter",
                                param.name, component.name
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    // An argument of ANY TYPE keeps its own type.
                    match &param.ty {
                        Some(ty) => datafusion::logical_expr::cast(planned, ty.clone()),
                        None => planned,
                    }
                }
                None => match param.default.clone() {
                    Some(default) => default,
                    None => {
                        ok = false;
                        continue;
                    }
                },
            };
            params.push((param.name.clone(), value));
        }
        ok.then_some(params)
    }

    /// The variables of the body of `instance` whose `SET`s with a schedule ask for their rows of
    /// the events, by the names that they bind: a target's variable, or the instance's own.
    pub(super) fn instance_row_variables(&self, instance: usize) -> Vec<String> {
        let Some(component) = self.instance_component(instance) else {
            return Vec::new();
        };
        let id = &self.instances[instance].id;
        let statements = body_statements(&component.body);
        (super::events::row_variables(&statements).into_iter())
            .map(|local| {
                (self.instance_variable(instance, &local)).unwrap_or_else(|| own_name(id, &local))
            })
            .collect()
    }

    /// The name that `name` binds in the instance that the pass plans: a target's variable, or
    /// a variable that the body declares, or `name` outside an instance.
    pub(super) fn instance_bound(&self, name: &str) -> String {
        (self.instance)
            .and_then(|instance| self.instance_variable(instance, name))
            .unwrap_or_else(|| name.to_string())
    }

    /// The checks of the targets of a call of `instance` after its first: the calls of one id
    /// show one instance, so each target names the variable that the first call bound, and a
    /// target that the first call left out is left out.
    fn later_call_targets(
        &mut self,
        instance: usize,
        component: &Component,
        args: &[Option<Argument>],
        range: TextRange,
    ) -> Option<()> {
        let id = self.instances[instance].id.clone();
        let own = |param: &str| own_name(&id, param);
        let mut ok = true;
        for (param, arg) in component.params.iter().zip(args) {
            if param.mode == Mode::In {
                continue;
            }
            let bound = self.instance_variable(instance, &param.name)?;
            let (given, at) = match arg {
                Some((value, marker)) => {
                    self.target_marker(
                        marker.as_ref(),
                        value,
                        &format!("component {}", component.name),
                    );
                    match super::selection::single_name(value) {
                        Some((name, _)) => (name, value.syntax().text_range()),
                        None => (String::new(), value.syntax().text_range()),
                    }
                }
                None => (own(&param.name), range),
            };
            if given.eq_ignore_ascii_case(&bound) {
                continue;
            }
            let first = match bound == own(&param.name) {
                true => "leaves it out".to_string(),
                false => format!("gives `&{bound}`"),
            };
            self.error(
                at,
                format!(
                    "the calls of the id `{id}` show one instance, and its first call {first} \
                     at the target `{}`: give this call the target of the first, or an `id` of \
                     its own",
                    param.name
                ),
            );
            ok = false;
        }
        ok.then_some(())
    }

    /// Whether `local`, a name that a `SET` of the body of the instance that the pass plans
    /// writes, is a target that names the caller's variable `bound`, and not the instance's
    /// own variable of an `OUT` target that the call leaves out.
    pub(super) fn writes_caller(&self, local: &str, bound: &str) -> bool {
        let Some(instance) = self.instance else {
            return false;
        };
        let own = own_name(&self.instances[instance].id, local);
        let target = (self.instances[instance].definition.as_ref()).is_some_and(|component| {
            (component.params.iter()).any(|param| {
                param.mode != Mode::In && !param.selection && param.name.eq_ignore_ascii_case(local)
            })
        });
        target && !bound.eq_ignore_ascii_case(&own)
    }

    /// `id` qualified by the instance that the pass plans, as the marks of its view are, or `id`
    /// outside an instance.
    pub(super) fn instance_qualified(&self, id: &str) -> String {
        match self.instance {
            Some(instance) => format!("{}.{id}", self.instances[instance].id),
            None => id.to_string(),
        }
    }

    /// The ids that `exclude` names by `id` in the instance that the pass plans, or in the
    /// script: `id` qualified by the instance, as `one.bars` for `bars`, or, when that names an
    /// instance, the ids of the marks and the widgets that the body of the instance and the
    /// bodies of its private parts name, each qualified by its own instance, so `exclude =>
    /// 'one'` skips the clauses of every tool and widget of the instance and of its parts.
    pub(super) fn excluded_ids(&self, id: &str) -> Vec<String> {
        let qualified = self.instance_qualified(id);
        let Some(instance) = (self.instances.iter()).position(|instance| instance.id == qualified)
        else {
            return vec![qualified];
        };
        let mut ids = Vec::new();
        let mut pending = vec![instance];
        while let Some(at) = pending.pop() {
            let instance = &self.instances[at];
            // The body as the text reads before the pass, also above the instance's head.
            let literals = (instance.body.iter())
                .flat_map(|body| body.syntax().descendants())
                .filter_map(ast::NamedArg::cast)
                .filter(|arg| {
                    (arg.name_ref().and_then(|name| name.text()))
                        .is_some_and(|name| name.eq_ignore_ascii_case("id"))
                })
                .filter_map(|arg| match arg.expr()? {
                    ast::Expr::Literal(literal) => literal.string_value(),
                    _ => None,
                });
            for local in literals {
                let id = format!("{}.{local}", instance.id);
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            pending.extend(
                (self.instances.iter().enumerate())
                    .filter(|(_, part)| part.parent == Some(at))
                    .map(|(index, _)| index),
            );
        }
        match ids.is_empty() {
            true => vec![qualified],
            false => ids,
        }
    }

    /// Whether the clauses of `owner`, the id of a writer of a selection, are the clauses that
    /// `exclude` skips by `id`: the writer's own id, or, when `id` names an instance, the id of
    /// its instance.
    pub(super) fn excludes(&self, id: &str, owner: &str) -> bool {
        let instance = (self.instances.iter()).any(|instance| instance.id == id);
        owner == id
            || instance
                && owner
                    .strip_prefix(id)
                    .is_some_and(|rest| rest.starts_with('.'))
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
    /// instance, since a view is part of the statement of its call. A body of a module's
    /// component reads no definition of the script.
    pub(super) fn instance_reads(&self) -> Vec<(TextRange, TextRange)> {
        let mut reads = Vec::new();
        for (instance, name) in &self.instance_names {
            let script = (self.instances[*instance].definition.as_ref())
                .is_some_and(|component| component.module.is_none());
            let Some(definition) = name.definition.range().filter(|_| script) else {
                continue;
            };
            reads.push((name.range, definition));
            let calls = (self.instance_calls.iter()).filter(|(of, _, _)| of == instance);
            reads.extend(calls.map(|(_, _, call)| (*call, definition)));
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
        .help(format!("give the script's `{own}` another name, or the instance another id"));
    }

    /// The name of the temporary table that a `CREATE` of the name `name` defines: the
    /// instance's own, in a body, which the instance's names then bind, and which no other
    /// instance and not the script reads.
    pub(super) fn created_table(&mut self, name: String) -> String {
        let own = self.declared_name(name.clone());
        if own != name && !self.private_tables.contains(&own) {
            self.private_tables.push(own.clone());
        }
        own
    }

    /// The name of the temporary table that the name `name` reads: the instance's own table of
    /// the name, in a body, or `None` for a table of another instance.
    pub(super) fn read_table(&self, name: &str) -> Option<String> {
        let bound = self.instance_bound(name);
        let private = (self.private_tables.iter()).any(|own| own.eq_ignore_ascii_case(&bound));
        (bound != name || !private).then_some(bound)
    }

    /// The value of the call `call` of the component `component`: the view of its instance, as
    /// a scalar subquery of one chart, with its `NOT AGGREGATE` parameters bound to the
    /// arguments of the call, and its names to those of the instance.
    pub(super) fn component_call(
        &mut self,
        component: &str,
        call: &ast::CallExpr,
        scope: super::expr::Scope,
    ) -> Option<datafusion::logical_expr::Expr> {
        use datafusion::logical_expr::Expr;
        let range = call.syntax().text_range();
        let id = call_id(call);
        let Some(instance) = self.call_instance(call) else {
            // A call of a component that the statements before the view of a body make, which
            // the definition reports, or that a body calls before its definition.
            self.error(
                range,
                format!("avenger-sql runs no call of the component {component} here yet"),
            );
            return None;
        };
        let known = self.instances[instance].local.clone();
        if let Some(id) = id.as_ref().filter(|id| **id != known) {
            self.report(
                range,
                format!(
                    "the ids `{known}` and `{id}` differ only in case, and the names of an \
                     instance ignore case"
                ),
            )
            .help("give the calls the same id, for one instance, or ids that differ in more than case");
            return None;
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
        // The calls of one id call one component.
        let path = (call.path().and_then(|path| path.names())).unwrap_or_default();
        let same = match self.in_scope(&self.components, &path) {
            super::script::Found::One(called) => {
                called.module == definition.module
                    && called.name.eq_ignore_ascii_case(&definition.name)
            }
            _ => true,
        };
        if !same {
            self.report(
                range,
                format!(
                    "the id `{known}` names an instance of component {}, and this call calls \
                     component {component}",
                    self.instances[instance].path.join(".")
                ),
            )
            .help(
                "give this call an `id` of its own, since the calls of a script, and of all the \
                 cells of a file, share their instances",
            );
            return None;
        }
        if let Some(path) = call.path() {
            let used = self.component_definition(&definition);
            self.use_name(path.syntax().text_range(), used);
        }
        if grouped_by(call).is_some() {
            self.report(
                range,
                format!(
                    "{} {} has one instance with one state, so a call in an `AGGREGATE` \
                     with `GROUP BY` would show that one instance in the chart of each group",
                    definition.title(),
                    definition.name
                ),
            )
            .help(format!(
                "call the {} in an `AGGREGATE` without `GROUP BY`, where its view reads \
                 all of the rows",
                definition.noun()
            ));
            return None;
        }
        let view = definition.view()?;
        let in_tools = in_host_array(call, crate::library::avenger::TOOLS, self.library);
        let in_controls = in_host_array(call, crate::library::avenger::CONTROLS, self.library);
        if definition.is_tool && !in_tools {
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
        if !definition.is_tool && in_layer_positional(call) {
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
        if !definition.is_tool && in_tools {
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
        let guide = !definition.is_tool && in_controls;
        if guide && self.in_guide {
            self.report(
                range,
                format!(
                    "Component {} draws as a control of a plot of a view that draws as a control \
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
        if guide {
            if let Some((channel, option)) = guide_axis(&view) {
                // The range of a module's component is in the module's text.
                let at = match definition.module {
                    None => option,
                    Some(_) => range,
                };
                self.report(
                    at,
                    format!(
                        "In {}: a control in `controls => [...]` draws in the guide area of its \
                         plot without axes, so the position `{channel}` of its view takes no `axis`",
                        definition.name
                    ),
                )
                .help(format!(
                    "remove the `axis`, or call {} outside `controls => [...]`, where its view \
                     draws in a cell of its own with its axes",
                    definition.name
                ));
                return None;
            }
        }
        let placement = match definition.is_tool {
            true => None,
            // The side of a control, which draws in the guide area of the plot of its host.
            false => Some(
                (super::selection::named(call.arg_list().as_ref(), "orient").as_ref())
                    .and_then(super::expr::literal_string)
                    .unwrap_or_else(|| definition.orient.clone()),
            ),
        };
        // An instance draws in one place of its chart, so a statement calls it once.
        let statement = self.statement;
        let twice = (self.instance_calls.iter())
            .any(|(known, at, call)| *known == instance && *at == statement && *call != range);
        if twice {
            let id = &self.instances[instance].id;
            self.error(
                range,
                format!(
                    "the calls of the id `{id}` show one instance, which draws in one place of \
                     its chart, and this chart calls it twice: give this call an `id` of its own"
                ),
            );
            return None;
        }
        if !(self.instance_calls.iter()).any(|(_, _, call)| *call == range) {
            self.instance_calls.push((instance, statement, range));
        }
        let args = self.component_args(&definition, call)?;
        self.check_self_filter(&definition, &args, call);
        if range != self.instances[instance].range() {
            self.later_call_targets(instance, &definition, &args, range)?;
        }
        let first = self.bindings[instance].as_ref()?.params.clone();
        let bound = match range == self.instances[instance].range() {
            true => first,
            false => {
                let params = self.instance_params(&definition, &args)?;
                let id = &self.instances[instance].id;
                // A literal and the same value in another form, as the DEFAULT's cast, are one.
                let same = |a: &Expr, b: &Expr| match (
                    super::script::literal_value(a),
                    super::script::literal_value(b),
                ) {
                    (Some(a), Some(b)) => a == b,
                    _ => a == b,
                };
                let differ =
                    (params.iter().zip(&first)).find(|((_, this), (_, first))| !same(this, first));
                if let Some(((name, _), _)) = differ {
                    self.error(
                        range,
                        format!(
                            "the calls of the id `{id}` show one instance, and its first call \
                             gives `{name}` another value: give this call the value of the \
                             first, or an `id` of its own"
                        ),
                    );
                    return None;
                }
                params
            }
        };
        let (prefix, at) = (format!("In {}: ", definition.name), range);
        // The range of a module's component is in the module's text.
        if definition.module.is_none() {
            self.planned_bodies.push(definition.definition);
        }
        // The view of a part of an instance takes its local id, and the view of the instance
        // that holds it qualifies it by its own.
        let local = self.instances[instance].local.clone();
        let saved_guide = std::mem::replace(&mut self.in_guide, guide);
        if definition.params.iter().any(|param| param.row) {
            let value = self.row_view(&definition, &args, instance, bound, scope, range);
            self.in_guide = saved_guide;
            return Some(crate::library::subquery::component(
                value?,
                &local,
                placement.as_deref(),
                focus(&definition),
            ));
        }
        let saved_instance = self.instance.replace(instance);
        let saved_params = std::mem::replace(&mut self.params, bound);
        let saved_outers = std::mem::take(&mut self.outers);
        let rows = self.in_component_scope(instance, |pass| {
            pass.inlined(&prefix, at, |pass| {
                pass.subqueries += 1;
                let rows = pass.query(&view);
                pass.subqueries -= 1;
                rows
            })
        });
        self.outers = saved_outers;
        self.params = saved_params;
        self.instance = saved_instance;
        self.in_guide = saved_guide;
        if rows.plan.is_some() && !gives_chart(&rows) {
            self.error(
                range,
                format!(
                    "The view of component {} gives one column of a chart, its last query's",
                    definition.name
                ),
            );
            return None;
        }
        let subquery = self.subquery_of(rows, range, false)?;
        let chart = crate::library::subquery::chart(Expr::ScalarSubquery(subquery));
        Some(crate::library::subquery::component(
            chart,
            &local,
            placement.as_deref(),
            focus(&definition),
        ))
    }

    /// The view of `instance` of `definition`, a component with row parameters, at the call
    /// `range` in `scope`, the items of a pipe `AGGREGATE`: a subquery over the rows of the
    /// group of the call, with a column for each row parameter, the argument of the call, as the
    /// body of a SQL aggregate function reads its `GROUP ROWS`. `bound` holds the values of the
    /// `NOT AGGREGATE` parameters.
    fn row_view(
        &mut self,
        definition: &Component,
        args: &[Option<Argument>],
        instance: usize,
        bound: Vec<(String, datafusion::logical_expr::Expr)>,
        scope: super::expr::Scope,
        range: TextRange,
    ) -> Option<datafusion::logical_expr::Expr> {
        let view = definition.view()?;
        if scope.clause != super::expr::AGGREGATE_ITEMS || !scope.aggregates {
            self.report(
                range,
                format!(
                    "Component {} reads the rows of its call, so a call goes in the items of a pipe AGGREGATE, not in {}",
                    definition.name, scope.clause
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
        let mut columns = Vec::new();
        // The record of each row argument, which carries its title, its options, and its field
        // to the marks of the view, as the arguments of a SQL function's call do.
        let mut records = Vec::new();
        let mut made = Vec::new();
        for (param, arg) in definition.params.iter().zip(args) {
            if !param.row {
                continue;
            }
            // The head reported a row parameter that the call leaves out.
            let (value, _) = arg.as_ref()?;
            let planned = self.expr(value, arg_scope)?;
            let first = self.records.len();
            let (planned, record) =
                self.argument_record(&definition.name, value, planned, arg_scope)?;
            made.extend((record >= first).then_some(record));
            records.push((param.name.clone(), record));
            // A row argument of ANY TYPE keeps its own type.
            let Some(ty) = &param.ty else {
                columns.push((param.name.clone(), planned));
                continue;
            };
            use crate::library::Ty;
            let want = Ty::of_arrow(ty)?;
            let found = self
                .type_of(&planned, arg_scope)
                .and_then(|ty| Ty::of_arrow(&ty))?;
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
                        "The row parameter `{}` of component {} is {want}, and the call gives {found}",
                        param.name, definition.name
                    ),
                );
                return None;
            }
            let planned = self.coerce_to(planned, &want, arg_scope)?;
            columns.push((param.name.clone(), planned));
        }
        let rows = self.begin_body_rows(view.syntax(), columns, scope, None)?;
        let (prefix, at) = (format!("In {}: ", definition.name), range);
        let saved_instance = self.instance.replace(instance);
        let saved_params = std::mem::replace(&mut self.params, bound);
        let saved_records = std::mem::replace(&mut self.param_records, records);
        let saved_outers = std::mem::take(&mut self.outers);
        // The arguments plan in the caller's scope, above, and the view in its component's.
        let value = self.in_component_scope(instance, |pass| pass.with_body_rows(Some(rows), |pass| {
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
                            "The view of component {} gives one column of a chart, its last query's",
                            definition.name
                        ),
                    );
                    return None;
                }
                // The view's `GROUP ROWS` is its first source, by the check of the definition.
                pass.group_rows_value(rows, read?, range)
            })
        }));
        self.outers = saved_outers;
        self.param_records = saved_records;
        self.params = saved_params;
        self.instance = saved_instance;
        self.check_records(&made);
        value
    }
}

/// The focus of the instances of `definition`, which the view of each instance carries.
fn focus(definition: &Component) -> crate::library::subquery::Focus {
    use crate::library::subquery::Focus;
    match (definition.focusable, definition.focus_ring) {
        (false, _) => Focus::None,
        (true, true) => Focus::Ring,
        (true, false) => Focus::OwnRing,
    }
}
