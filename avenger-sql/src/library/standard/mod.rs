//! The standard library: modules of the library written in avenger-sql, at paths that start with
//! `avenger`, as `avenger.stack`. An import of a path that starts with `avenger` reads only these
//! modules, and a project's module can't take such a path. `avenger.prelude` gives the names that
//! every script, Quarto document, data script, and project module reads without an import, by
//! its public imports of other standard modules, and a standard module reads only what it
//! imports.
//!
//! A pass declares each standard module once, under a key of its path that every import of it
//! shares, and plans the body of one of its functions at the first read. The library holds a
//! reference entry of each function that the prelude binds, by the name that it binds, built from
//! its declaration, for the editor and the reference: its summary, its parameters, a form, its
//! window in a mark's channels, and its examples.

use avenger_sql_syntax::ast::{self, AstNode, CreateStmt, Scope};

use super::{
    form::Signature, CallError, DefaultWindow, Family, Function, Over, Planned, WindowOrder,
};
use crate::{
    analysis::ModuleAnalysis,
    catalog::{module_exports, same_path},
};

/// A module of the standard library.
pub struct StandardModule {
    /// The path of the module, which its `MODULE` statement writes.
    pub path: &'static [&'static str],
    /// The family of its public functions in the reference, for a module that has functions.
    pub family: Option<Family>,
    /// Whether only standard-library modules can import this module.
    pub internal: bool,
    /// The text of the module.
    pub text: &'static str,
    /// Embedded CSS files belonging to this module and its components, keyed by their path
    /// relative to the module directory (as written in `OPTIONS (stylesheet = '...')`).
    pub stylesheets: &'static [(&'static str, &'static str)],
}

impl StandardModule {
    /// The path of the module, as names.
    pub fn names(&self) -> Vec<String> {
        self.path.iter().map(|name| name.to_string()).collect()
    }

    /// The analysis of the module, its functions and constants with their types. A standard
    /// module reads no table and imports only standard modules, so the analysis takes no catalog,
    /// and its library is the built-in one.
    pub fn analysis(&self) -> ModuleAnalysis {
        let parse = avenger_sql_syntax::parse_module(self.text);
        crate::analysis::analyze_standard(&parse.syntax(), super::Library::shared())
    }
}

/// The path of the module whose names every scope but a standard module reads without an import.
pub const PRELUDE: &[&str] = &["avenger", "prelude"];

/// The modules of the standard library, whose files follow their paths.
pub const MODULES: &[StandardModule] = &[
    StandardModule {
        path: PRELUDE,
        family: None,
        internal: false,
        text: include_str!("avenger/prelude.av.sql"),
        stylesheets: &[],
    },
    StandardModule {
        path: &["avenger", "stack"],
        family: Some(Family::Transform),
        internal: false,
        text: include_str!("avenger/stack.av.sql"),
        stylesheets: &[],
    },
    StandardModule {
        path: &["avenger", "distribution"],
        family: Some(Family::Mark),
        internal: false,
        text: include_str!("avenger/distribution.av.sql"),
        stylesheets: &[],
    },
    StandardModule {
        path: &["avenger", "events"],
        family: None,
        internal: false,
        text: include_str!("avenger/events.av.sql"),
        stylesheets: &[],
    },
    StandardModule {
        path: &["avenger", "tools"],
        family: Some(Family::Tool),
        internal: false,
        text: include_str!("avenger/tools.av.sql"),
        stylesheets: &[(
            "tools/crosshair.css",
            include_str!("avenger/tools/crosshair.css"),
        )],
    },
    StandardModule {
        path: &["avenger", "controls"],
        family: Some(Family::Component),
        internal: false,
        text: include_str!("avenger/controls.av.sql"),
        stylesheets: &[
            (
                "controls/common.css",
                include_str!("avenger/controls/common.css"),
            ),
            (
                "controls/checkbox.css",
                include_str!("avenger/controls/checkbox.css"),
            ),
            (
                "controls/checkboxes.css",
                include_str!("avenger/controls/checkboxes.css"),
            ),
            (
                "controls/radio.css",
                include_str!("avenger/controls/radio.css"),
            ),
            (
                "controls/slider.css",
                include_str!("avenger/controls/slider.css"),
            ),
            (
                "controls/range_slider.css",
                include_str!("avenger/controls/range_slider.css"),
            ),
            (
                "controls/playback.css",
                include_str!("avenger/controls/playback.css"),
            ),
            (
                "controls/color_picker.css",
                include_str!("avenger/controls/color_picker.css"),
            ),
            (
                "controls/text_input.css",
                include_str!("avenger/controls/text_input.css"),
            ),
        ],
    },
    StandardModule {
        path: &["avenger", "raster"],
        family: None,
        internal: false,
        text: include_str!("avenger/raster.av.sql"),
        stylesheets: &[(
            "raster/mark_datashade.css",
            include_str!("avenger/raster/mark_datashade.css"),
        )],
    },
    StandardModule {
        path: &["avenger", "geo_raster"],
        family: None,
        internal: false,
        text: include_str!("avenger/geo_raster.av.sql"),
        stylesheets: &[(
            "raster/mark_datashade.css",
            include_str!("avenger/raster/mark_datashade.css"),
        )],
    },
    StandardModule {
        path: &["avenger", "internal", "widgets"],
        family: None,
        internal: true,
        text: include_str!("avenger/internal/widgets.av.sql"),
        stylesheets: &[],
    },
];

/// A Rust-implemented built-in function that belongs to a standard module rather than the
/// unimported global library namespace, so callers import it the same way as SQL-implemented
/// standard tools and components.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StandardBuiltin {
    /// The path of the standard module that exports the item, such as `&["avenger", "tools"]`.
    pub module: &'static [&'static str],
    /// The canonical standard-module import key, matching [`key`].
    pub key: &'static str,
    /// The item's name within its module, such as `"tooltip"` or `"slider"`.
    pub name: &'static str,
}

impl StandardBuiltin {
    /// Whether this built-in is a tool from `avenger.tools`.
    pub fn is_tool(&self) -> bool {
        self.module == ["avenger", "tools"]
    }

    /// Whether this built-in is a native widget.
    pub fn is_widget(&self) -> bool {
        !self.is_tool()
    }
}

/// Rust-implemented tools and widgets that live in standard modules and require an `IMPORT MODULE` to call.
pub const BUILTINS: &[StandardBuiltin] = &[
    StandardBuiltin {
        module: &["avenger", "tools"],
        key: "#avenger.tools",
        name: "tooltip",
    },
    StandardBuiltin {
        module: &["avenger", "tools"],
        key: "#avenger.tools",
        name: "navigate",
    },
    StandardBuiltin {
        module: &["avenger", "tools"],
        key: "#avenger.tools",
        name: "select",
    },
    StandardBuiltin {
        module: &["avenger", "internal", "widgets"],
        key: "#avenger.internal.widgets",
        name: "button",
    },
    StandardBuiltin {
        module: &["avenger", "internal", "widgets"],
        key: "#avenger.internal.widgets",
        name: "listbox",
    },
    StandardBuiltin {
        module: &["avenger", "internal", "widgets"],
        key: "#avenger.internal.widgets",
        name: "text_field",
    },
];

/// The standard module that exports the Rust-implemented built-in `name`, if any.
pub fn builtin_module(name: &str) -> Option<&'static [&'static str]> {
    (BUILTINS.iter())
        .find(|entry| entry.name.eq_ignore_ascii_case(name))
        .map(|entry| entry.module)
}

/// The canonical name of a Rust-implemented built-in exported by the standard module `module`.
pub fn builtin_in_module(module: &[String], name: &str) -> Option<&'static StandardBuiltin> {
    (BUILTINS.iter()).find(|entry| {
        let path: Vec<String> = entry.module.iter().map(|s| s.to_string()).collect();
        same_path(&path, module) && entry.name.eq_ignore_ascii_case(name)
    })
}

/// The names of the Rust-implemented built-ins exported by the standard module `names`, in
/// declaration order.
pub fn module_builtins(names: &[String]) -> Vec<&'static str> {
    (BUILTINS.iter())
        .filter(|entry| {
            let path: Vec<String> = entry.module.iter().map(|s| s.to_string()).collect();
            same_path(&path, names)
        })
        .map(|entry| entry.name)
        .collect()
}

/// Whether the path `names` of an import is in the standard library: whether its first name is
/// `avenger`, without regard to case.
pub fn is_standard(names: &[String]) -> bool {
    names
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case("avenger"))
}

/// Whether the path `names` is an internal standard module that only standard modules may import.
pub fn is_internal(names: &[String]) -> bool {
    module(names).is_some_and(|m| m.internal)
}

/// The standard module at the path `names`.
pub fn module(names: &[String]) -> Option<&'static StandardModule> {
    (MODULES.iter()).find(|module| same_path(&module.names(), names))
}

/// The text of the standard module at the path `names`.
pub fn text(names: &[String]) -> Option<String> {
    module(names).map(|module| module.text.to_string())
}

/// The embedded CSS text of `path` within the standard module at `names`.
pub fn stylesheet(names: &[String], path: &str) -> Option<&'static str> {
    if path.starts_with('/') || path.contains('\\') || path.contains(':') {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    let normalized = parts.join("/");
    module(names)?
        .stylesheets
        .iter()
        .find(|(known, _)| *known == normalized)
        .map(|(_, text)| *text)
}

/// The start of the key of each standard module among the modules of a pass. No key of a
/// project's module, `#` and a number, starts with it.
const KEY: &str = "#avenger.";

/// The key of the standard module at `names` among the modules of a pass.
pub(crate) fn key(names: &[String]) -> String {
    format!("#{}", names.join(".").to_ascii_lowercase())
}

/// Whether `key`, the key of a module of a pass, is the key of a standard module.
pub(crate) fn is_key(key: &str) -> bool {
    key.starts_with(KEY)
}

/// The reference entries of the functions that the prelude binds, by the names that it binds.
pub(super) fn functions() -> Vec<Function> {
    let prelude: Vec<String> = PRELUDE.iter().map(|name| name.to_string()).collect();
    let mut functions = Vec::new();
    for export in module_exports(&prelude, &text) {
        let Some(StandardModule {
            family: Some(family),
            text,
            ..
        }) = module(&export.item.module)
        else {
            continue;
        };
        let Some(root) = avenger_sql_syntax::parse_module(text).module() else {
            continue;
        };
        let entry = root.stmts().find_map(|stmt| match stmt {
            ast::Stmt::CreateFunctionStmt(create) => {
                let names = create.name_path()?.names()?;
                (names.len() == 1 && names[0].eq_ignore_ascii_case(&export.item.name))
                    .then(|| reference(&create, *family, &export.name))
                    .flatten()
            }
            ast::Stmt::CreateComponentStmt(create) => {
                let names = create.name_path()?.names()?;
                (names.len() == 1 && names[0].eq_ignore_ascii_case(&export.item.name))
                    .then(|| component_reference(&create, &export.name))
                    .flatten()
            }
            _ => None,
        });
        functions.extend(entry);
    }
    functions
}

/// The reference entry of a public type alias declared by a standard module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeReference {
    /// Qualified path of the type, as `avenger.controls.Action`.
    pub name: String,
    /// Unqualified name of the type, as `Action`.
    pub short_name: String,
    /// Generic parameter list, as `<T>`, or empty when non-generic.
    pub parameters: String,
    /// Description from `OPTIONS (description = '...')`, if any.
    pub description: String,
    /// Right-hand-side type text after `AS`.
    pub expansion: String,
    /// Resolved Arrow field for non-generic standalone types, if resolvable.
    pub field: Option<datafusion::arrow::datatypes::Field>,
}

/// The reference of a standard module other than the prelude, for `avenger docs` and the search
/// of the library: its path, its description, the names of its public items, and the
/// reference entries of those that the prelude does not bind, each under its path, as
/// `avenger.distribution.mark_boxplot`. A call reaches those only through an import of the
/// module, so the library keeps them apart from its names.
#[derive(Debug)]
pub struct ModuleReference {
    /// The path of the module, as `avenger.distribution`.
    pub path: String,
    pub description: String,
    /// The names of its public items, in the order of the module's text.
    pub names: Vec<String>,
    /// The entries of its public items that the prelude does not bind.
    pub functions: Vec<Function>,
    /// Public type aliases declared by the module.
    pub types: Vec<TypeReference>,
}

/// Extract a [`TypeReference`] from a `CREATE PUBLIC TYPE` statement.
fn type_reference(
    create: &ast::CreateTypeStmt,
    qualified_name: String,
    short_name: String,
) -> Option<TypeReference> {
    let parameters = create
        .alias_param_list()
        .map(|p| p.syntax().text().to_string())
        .unwrap_or_default();
    let description = create
        .options()
        .as_ref()
        .and_then(crate::data::options_description)
        .unwrap_or_default();
    let ty_node = create.ty()?;
    let expansion = ty_node.syntax().text().to_string();
    let field = if parameters.is_empty() {
        crate::types::field(&ty_node).ok()
    } else {
        None
    };
    Some(TypeReference {
        name: qualified_name,
        short_name,
        parameters,
        description,
        expansion,
        field,
    })
}

/// Collect `CREATE PUBLIC TYPE` aliases declared in a standard module source string.
pub fn module_types(path: &str, text: &str) -> Vec<TypeReference> {
    let Some(root) = avenger_sql_syntax::parse_module(text).module() else {
        return Vec::new();
    };
    module_types_in(path, &root)
}

fn module_types_in(path: &str, root: &ast::Module) -> Vec<TypeReference> {
    let mut types = Vec::new();
    for stmt in root.stmts() {
        let ast::Stmt::CreateTypeStmt(create) = stmt else {
            continue;
        };
        if create.scope_kind() != Some(Scope::Public) {
            continue;
        }
        let Some(mut declared) = create.name_path().and_then(|p| p.names()) else {
            continue;
        };
        let Some(short_name) = declared.pop().filter(|_| declared.is_empty()) else {
            continue;
        };
        let qualified = format!("{path}.{short_name}");
        if let Some(entry) = type_reference(&create, qualified, short_name) {
            types.push(entry);
        }
    }
    types
}

/// The reference entries of the public type aliases that the prelude binds.
pub(super) fn prelude_types() -> Vec<TypeReference> {
    let prelude: Vec<String> = PRELUDE.iter().map(|name| name.to_string()).collect();
    let mut types = Vec::new();
    for export in module_exports(&prelude, &text) {
        if !export.is_type {
            continue;
        }
        let Some(std_module) = module(&export.item.module) else {
            continue;
        };
        let Some(root) = avenger_sql_syntax::parse_module(std_module.text).module() else {
            continue;
        };
        let path = std_module.names().join(".");
        let entry = root.stmts().find_map(|stmt| {
            let ast::Stmt::CreateTypeStmt(create) = stmt else {
                return None;
            };
            if create.scope_kind() != Some(Scope::Public) {
                return None;
            }
            let names = create.name_path()?.names()?;
            (names.len() == 1 && names[0].eq_ignore_ascii_case(&export.item.name))
                .then(|| {
                    type_reference(
                        &create,
                        format!("{path}.{}", export.item.name),
                        export.name.clone(),
                    )
                })
                .flatten()
        });
        types.extend(entry);
    }
    types
}

/// The references of the standard modules other than the prelude.
pub(super) fn module_references(
    constructors: &std::collections::HashMap<String, Function>,
) -> Vec<ModuleReference> {
    let prelude: Vec<String> = PRELUDE.iter().map(|name| name.to_string()).collect();
    let bound = module_exports(&prelude, &text);
    let mut references = Vec::new();
    for module in MODULES
        .iter()
        .filter(|module| module.path != PRELUDE && !module.internal)
    {
        let names = module.names();
        let Some(root) = avenger_sql_syntax::parse_module(module.text).module() else {
            continue;
        };
        let description = (root.module_stmt().and_then(|stmt| stmt.options()))
            .and_then(|options| crate::data::options_description(&options))
            .unwrap_or_default();
        let path = names.join(".");
        let mut reference_names = Vec::new();
        let mut functions = Vec::new();
        // Rust-implemented built-ins that this standard module exports (tools).
        for builtin in module_builtins(&names) {
            let entry = constructors.get(builtin).cloned().map(|mut f| {
                if let Some(family) = module.family {
                    f.family = family;
                }
                f.name = format!("{path}.{builtin}");
                f
            });
            let bound_by_prelude = bound.iter().any(|bound| {
                same_path(&bound.item.module, &names)
                    && bound.item.name.eq_ignore_ascii_case(builtin)
            });
            if !bound_by_prelude {
                functions.extend(entry);
            }
            reference_names.push(builtin.to_string());
        }
        // The module's own public functions, components, and tools, in the order of its text.
        for stmt in root.stmts() {
            let (name, entry) = match stmt {
                ast::Stmt::CreateFunctionStmt(create)
                    if create.scope_kind() == Some(Scope::Public) =>
                {
                    let Some(mut declared) = create.name_path().and_then(|p| p.names()) else {
                        continue;
                    };
                    let Some(name) = declared.pop().filter(|_| declared.is_empty()) else {
                        continue;
                    };
                    let entry = module
                        .family
                        .and_then(|family| reference(&create, family, &format!("{path}.{name}")));
                    (name, entry)
                }
                ast::Stmt::CreateComponentStmt(create)
                    if create.scope_kind() == Some(Scope::Public) =>
                {
                    let Some(mut declared) = create.name_path().and_then(|p| p.names()) else {
                        continue;
                    };
                    let Some(name) = declared.pop().filter(|_| declared.is_empty()) else {
                        continue;
                    };
                    let entry = component_reference(&create, &format!("{path}.{name}"));
                    (name, entry)
                }
                _ => continue,
            };
            let bound_by_prelude = bound.iter().any(|bound| {
                same_path(&bound.item.module, &names) && bound.item.name.eq_ignore_ascii_case(&name)
            });
            if !bound_by_prelude {
                functions.extend(entry);
            }
            reference_names.push(name);
        }
        let types = module_types_in(&path, &root);
        references.push(ModuleReference {
            path,
            description,
            names: reference_names,
            functions,
            types,
        });
    }
    references
}

/// The reference entry of the public function that `create` declares, under the name `name`.
fn reference(create: &ast::CreateFunctionStmt, family: Family, name: &str) -> Option<Function> {
    let name = name.to_string();
    let options = crate::data::function_options(create.options().as_ref(), &mut Vec::new());
    let text = options.description.unwrap_or_default();
    let (summary, description) = match text.find(". ") {
        Some(end) => (&text[..=end], text[end + 2..].trim()),
        None => (text.trim_end(), ""),
    };
    let function = match create.function_kind() {
        ast::FunctionKind::Scalar => Function::scalar(&name, summary),
        // A call of an aggregate function of avenger-sql takes none of the clauses of an
        // aggregate's arguments, and no `OVER` when its body reads `GROUP ROWS`.
        ast::FunctionKind::Aggregate => {
            let mut function = Function::aggregate(&name, summary)
                .without_where()
                .without_group_by();
            function.clauses.having = false;
            let reads_group_rows = (create.syntax().descendants())
                .any(|node| node.kind() == avenger_sql_syntax::SyntaxKind::GROUP_ROWS_SOURCE);
            if reads_group_rows {
                function.clauses.over = Over::Forbidden;
            }
            function
        }
        // A call's `OVER` of a function of avenger-sql takes an `ORDER BY` as its `order_by` says
        // and no frame, and its body reads the order of the call's rows.
        ast::FunctionKind::Window => {
            Function::window(&name, summary, options.order_by, false).reads_order(WindowOrder::Rows)
        }
        ast::FunctionKind::Table => Function::table(&name, summary),
    };
    let mut function = function.family(family).description(description);
    if options.mark_window.as_deref() == Some("position") {
        function = function.in_marks(DefaultWindow::Position, options.mark_title.is_some());
    }
    let mut args = Vec::new();
    let aliases = crate::aliases::Resolver::new(|_| None);
    let generic_names: Vec<String> = create
        .generic_list()
        .iter()
        .flat_map(|list| list.generic_params())
        .filter_map(|param| param.name()?.text())
        .collect();
    let generic_refs: Vec<&String> = generic_names.iter().collect();
    for parameter in create
        .param_list()
        .iter()
        .flat_map(|list| list.parameters())
    {
        let param = parameter.name().and_then(|name| name.text())?;
        let parameter_options = parameter.options();
        let mut doc = (parameter_options.as_ref())
            .and_then(crate::data::options_description)
            .unwrap_or_default();
        let default = parameter
            .expr()
            .map(|expr| expr.syntax().text().to_string());
        if let Some(default) = &default {
            doc = format!("{doc} When omitted, `{default}`.")
                .trim()
                .to_string();
        }
        function = function.param(&param, &doc);
        let accept = param_type_text(&parameter.param_type()?, &aliases, &generic_refs);
        let arg = format!("{param}: {accept}");
        let comma = if args.is_empty() { "" } else { ", " };
        // An optional argument takes brackets of its own.
        args.push(match default {
            Some(_) => format!("[{comma}{arg}]"),
            None => format!("{comma}{arg}"),
        });
    }
    let result = (create.returns_clause())
        .and_then(|returns| returns.ty())
        .map_or("ANY".to_string(), |ty| type_text(ty.syntax()));
    let declaration = format!("({}) -> {result}", args.concat());
    let signature = Signature::parse(&declaration).ok()?;
    let unplanned = name.clone();
    function = function.with_signature(signature, move |_| -> Result<Planned, CallError> {
        Err(CallError::call(format!(
            "{unplanned} is a function of the standard library, which the analysis plans from its body"
        )))
    });
    for (query, result) in options.examples {
        function = function.example(&query, &result);
    }
    Some(function)
}

/// A named-only call option shared by SQL analysis and the editor.
#[derive(Debug)]
pub struct ComponentOption {
    pub name: &'static str,
    pub ty: &'static str,
    pub doc: &'static str,
}

/// Components have a guide side. Tools and marks draw directly on their plot.
pub fn component_options(kind: ast::ComponentKind) -> &'static [ComponentOption] {
    const OPTIONS: &[ComponentOption] = &[
        ComponentOption { name: "id", ty: "STRING", doc: "Local instance ID. Give a nonempty string literal without whitespace or dots." },
        ComponentOption { name: "classes", ty: "ARRAY<STRING>", doc: "CSS classes on this instance. Give a constant list of nonempty names without whitespace." },
        ComponentOption { name: "orient", ty: "STRING", doc: "Side of the host plot in controls. Use 'bottom', 'top', 'left' or 'right'." },
    ];
    match kind {
        ast::ComponentKind::Component => OPTIONS,
        ast::ComponentKind::Tool | ast::ComponentKind::Mark => &OPTIONS[..2],
    }
}

/// The reference entry of the public component or tool that `create` declares, under `name`.
fn component_reference(create: &ast::CreateComponentStmt, name: &str) -> Option<Function> {
    let name = name.to_string();
    let options = crate::data::function_options(create.options().as_ref(), &mut Vec::new());
    let text = options.description.unwrap_or_default();
    let (summary, description) = match text.find(". ") {
        Some(end) => (&text[..=end], text[end + 2..].trim()),
        None => (text.trim_end(), ""),
    };
    let requires_rows = create
        .param_list()
        .iter()
        .flat_map(|list| list.parameters())
        .any(|param| {
            (param.reads_rows() && param.expr().is_none())
                || (param.is_measure_param()
                    && !matches!(
                        param.expr(),
                        Some(ast::Expr::Literal(lit)) if lit.null_kw().is_some()
                    ))
                || (param.is_columns_param()
                    && !matches!(
                        param.expr(),
                        Some(ast::Expr::ArrayExpr(arr)) if arr.exprs().next().is_none()
                    ))
        });
    let family = match create.kind() {
        ast::ComponentKind::Tool => Family::Tool,
        ast::ComponentKind::Mark => Family::Mark,
        ast::ComponentKind::Component => Family::Component,
    };
    let function = match requires_rows {
        true => {
            let mut function = Function::aggregate(&name, summary)
                .without_where()
                .without_group_by();
            function.clauses.having = false;
            function.clauses.over = Over::Forbidden;
            function
        }
        false => Function::scalar(&name, summary),
    };
    let mut function = function.family(family).description(description);
    let mut args = Vec::new();
    let mut writes = Vec::new();
    let aliases = crate::aliases::Resolver::new(|_| None);
    let generic_names: Vec<String> = create
        .generic_list()
        .iter()
        .flat_map(|list| list.generic_params())
        .filter_map(|param| param.name()?.text())
        .collect();
    let generic_refs: Vec<&String> = generic_names.iter().collect();
    for parameter in create
        .param_list()
        .iter()
        .flat_map(|list| list.parameters())
    {
        let param = parameter.name().and_then(|name| name.text())?;
        let parameter_options = parameter.options();
        let mut doc = (parameter_options.as_ref())
            .and_then(crate::data::options_description)
            .unwrap_or_default();
        let default = parameter
            .expr()
            .map(|expr| expr.syntax().text().to_string());
        if let Some(default) = &default {
            doc = format!("{doc} When omitted, `{default}`.")
                .trim()
                .to_string();
        }
        if parameter.is_tools_param() {
            function = function.chart_param(&param, &doc, super::avenger::tools_takes());
        } else {
            function = function.param(&param, &doc);
        }
        let param_type = parameter.param_type()?;
        let is_any = matches!(param_type, ast::ParamType::AnyType(_));
        let accept = param_type_text(&param_type, &aliases, &generic_refs);
        let mode = parameter.mode().map(|token| token.kind());
        let is_target = matches!(
            mode,
            Some(avenger_sql_syntax::SyntaxKind::OUT_KW | avenger_sql_syntax::SyntaxKind::INOUT_KW)
        );
        let optional =
            default.is_some() || (mode == Some(avenger_sql_syntax::SyntaxKind::OUT_KW) && !is_any);
        writes.push(is_target);
        let arg = format!("{param}: {accept}");
        let comma = if args.is_empty() { "" } else { ", " };
        args.push(match optional {
            true => format!("[{comma}{arg}]"),
            false => format!("{comma}{arg}"),
        });
    }
    for option in component_options(create.kind()) {
        let comma = if args.is_empty() { "" } else { ", " };
        args.push(format!("[{comma}{} => {}]", option.name, option.ty));
        function = function.param(option.name, option.doc);
    }
    let mut declaration = format!("({}) -> CHART", args.concat());
    // A reference signature declares each SQL type parameter in its WHERE clause.
    for (i, param) in create
        .generic_list()
        .iter()
        .flat_map(|list| list.generic_params())
        .enumerate()
    {
        declaration.push_str(if i == 0 { " where " } else { ", " });
        declaration.push_str(&param.name()?.text()?);
        declaration.push_str(": ");
        let types: Vec<_> = param.types().map(|ty| type_text(ty.syntax())).collect();
        if types.is_empty() {
            declaration.push_str("ANY");
        } else {
            declaration.push_str(&types.join(" | "));
        }
    }
    let mut signature = Signature::parse(&declaration).ok()?;
    for (arg, is_target) in signature.args.iter_mut().zip(writes) {
        arg.writes = is_target;
    }
    let noun = create.kind().noun();
    let unplanned = name.clone();
    function = function.with_signature(signature, move |_| -> Result<Planned, CallError> {
        Err(CallError::call(format!(
            "{unplanned} is a {noun} of the standard library, which the analysis plans from its body"
        )))
    });
    for (query, result) in options.examples {
        function = function.example(&query, &result);
    }
    Some(function)
}

fn param_type_text(
    param_type: &ast::ParamType,
    aliases: &crate::aliases::Resolver<'_>,
    generics: &[&String],
) -> String {
    match param_type {
        ast::ParamType::Type(ty) => aliases
            .pattern(ty, generics)
            .ok()
            .map(|(t, _)| t.to_string())
            .unwrap_or_else(|| type_text(ty.syntax())),
        ast::ParamType::MeasureType(measure) => match measure.ty() {
            Some(ty) => format!("MEASURE<{}>", type_text(ty.syntax())),
            None => "MEASURE<ANY>".to_string(),
        },
        ast::ParamType::SelectorType(s) if s.columns_kw().is_some() => match s.ty() {
            Some(ty) => format!("COLUMNS<{}>", type_text(ty.syntax())),
            None => "COLUMNS".to_string(),
        },
        _ => "ANY".to_string(),
    }
}

/// The text of a type as a form writes it: on one line, without the backquotes of its names,
/// and omitting `DEFAULT ...` and `OPTIONS (...)` metadata inside `STRUCT_FIELD` nodes.
fn type_text(ty: &avenger_sql_syntax::SyntaxNode) -> String {
    let mut parts = Vec::new();
    collect_type_text(ty, &mut parts);
    let text = parts.join("").replace('`', "");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collect_type_text(node: &avenger_sql_syntax::SyntaxNode, out: &mut Vec<String>) {
    use avenger_sql_syntax::SyntaxKind::*;
    let is_field = node.kind() == STRUCT_FIELD;
    for el in node.children_with_tokens() {
        if let Some(tok) = el.as_token() {
            if is_field && tok.kind() == DEFAULT_KW {
                break;
            }
            out.push(tok.text().to_string());
        } else if let Some(child) = el.as_node() {
            if is_field && child.kind() == OPTIONS {
                continue;
            }
            collect_type_text(child, out);
        }
    }
}
