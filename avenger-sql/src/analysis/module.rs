//! The analysis of a module's text on its own: the pass of an `IMPORT MODULE` of it, with the
//! model and the errors at their places in its text, and the type of each of its functions,
//! components, and constants.

use avenger_sql_syntax::{ast, ast::AstNode, SyntaxNode};

use super::{
    model::Model,
    script::{InModule, Item},
    Diagnostic, Options, Pass,
};
use crate::{catalog::Catalog, library::Library};
use avenger_sql_syntax::ast::CreateStmt;

/// The key under which the pass plans the module, which no import takes, since an import's key
/// starts with `#`.
const KEY: &str = "module";

/// The key under which the pass plans a module of the standard library on its own, which reads
/// no prelude.
pub(super) const STANDARD_KEY: &str = "standard";

/// The analysis of a module, which [`crate::analyze_module`] gives.
#[derive(Clone, Debug, Default)]
pub struct ModuleAnalysis {
    /// Relations in this module, including private dependencies.
    pub relations: Vec<(bool, crate::data::Definition)>,
    /// The functions, the components, and the constants of the module, in that order, each in the
    /// order of the text.
    pub members: Vec<Member>,
    /// The semantic model of the module's functions, components, and constants.
    pub model: Model,
    pub diagnostics: Vec<Diagnostic>,
}

/// A function, a component, or a constant of a module.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// The name as its `CREATE` writes it.
    pub name: String,
    pub kind: MemberKind,
    /// Whether a script that imports the module reads it.
    pub public: bool,
    /// The `description` of its `OPTIONS`.
    pub description: Option<String>,
    /// The type of a constant's value, or of a function's result, as the pass plans its body
    /// once with a `NULL` of each parameter's type. `None` for a function whose body the pass
    /// plans at each call, of a parameter of any type or a table, or a table function, for a
    /// component or tool, whose value is a chart of each instance, and for a value or a body with
    /// errors.
    pub ty: Option<datafusion::arrow::datatypes::Field>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Type,
    Function,
    Component,
    Constant,
}

/// Plans the functions and the constants of the module `root`, a
/// [`avenger_sql_syntax::SyntaxKind::MODULE`] node, as an import of it does, and records its
/// model. The modules that it imports come from `catalog`, and its functions from `library`.
pub fn analyze_module(
    root: &SyntaxNode,
    catalog: &dyn Catalog,
    library: &Library,
    options: &Options,
) -> ModuleAnalysis {
    analyze(root, catalog, library, options, KEY)
}

/// The analysis of `root`, the text of a module of the standard library, as
/// [`analyze_module`] gives it, without the implicit import of the prelude, which the prelude
/// itself and the modules that it imports don't read.
pub(crate) fn analyze_standard(root: &SyntaxNode, library: &Library) -> ModuleAnalysis {
    let catalog = crate::catalog::MemoryCatalog::default();
    analyze(root, &catalog, library, &Options::default(), STANDARD_KEY)
}

/// The analysis of the module `root`, which the pass plans under `key`.
fn analyze(
    root: &SyntaxNode,
    catalog: &dyn Catalog,
    library: &Library,
    options: &Options,
    key: &str,
) -> ModuleAnalysis {
    let mut pass = Pass::new(root, catalog, library, options);
    let Some(module) = ast::Module::cast(root.clone()) else {
        pass.error(
            root.text_range(),
            "A module is a text of a module's statements",
        );
        return ModuleAnalysis {
            diagnostics: pass.diagnostics,
            ..ModuleAnalysis::default()
        };
    };
    let context = InModule {
        path: key.to_string(),
        import: None,
    };
    // A module that imports this one, by the path of its `MODULE` statement, imports itself.
    let path = (module.module_stmt().and_then(|stmt| stmt.path())).and_then(|path| path.names());
    if let Some(path) = path {
        pass.aliases.register_module(&path, root);
        pass.importing.push(path);
    }
    pass.in_module(|pass| pass.module_body(&module, &context));
    let functions = (pass.functions.iter())
        .filter(|function| function.module.as_deref() == Some(key))
        .filter(|function| !pass.invalid(Item::Function, key, &function.name))
        .map(|function| Member {
            name: function.name.clone(),
            kind: MemberKind::Function,
            public: function.public,
            description: function.description.clone(),
            ty: function
                .result
                .as_ref()
                .map(|dt| crate::types::plain(dt.clone())),
        });
    let empty = datafusion::common::DFSchema::empty();
    let scope = super::expr::Scope::constant(&empty, "a constant");
    // The constants in the order of the text, which is not the order in which they resolve.
    let mut constants: Vec<&super::script::Constant> = (pass.constants.iter())
        .filter(|constant| constant.module == key)
        .collect();
    constants.sort_by_key(|constant| pass.declared_at(Item::Constant, key, &constant.name));
    let constants = constants.into_iter().map(|constant| Member {
        name: constant.name.clone(),
        kind: MemberKind::Constant,
        public: constant.public,
        description: constant.description.clone(),
        ty: pass.field_of(&constant.expr, scope),
    });
    let components = (pass.components.iter())
        .filter(|component| component.module.as_deref() == Some(key))
        .map(|component| Member {
            name: component.name.clone(),
            kind: MemberKind::Component,
            public: component.public,
            description: component.description.clone(),
            ty: None,
        });
    let aliases = module.stmts().filter_map(|stmt| {
        let ast::Stmt::CreateTypeStmt(decl) = stmt else {
            return None;
        };
        let binding = crate::aliases::Binding { decl, module: None };
        Some(Member {
            name: binding.name()?,
            kind: MemberKind::Type,
            public: binding.decl.scope_kind() == Some(ast::Scope::Public),
            description: binding.description(),
            ty: pass.aliases.declaration(&binding.decl),
        })
    });
    let members = functions
        .chain(components)
        .chain(constants)
        .chain(aliases)
        .collect();
    pass.finish_aliases(root);
    super::generic::record_names(&mut pass.model, root);

    ModuleAnalysis {
        relations: pass
            .relations
            .into_iter()
            .filter(|r| r.key == key)
            .filter_map(|r| Some((r.public, r.definition?)))
            .collect(),
        members,
        model: pass.model,
        diagnostics: pass.diagnostics,
    }
}
