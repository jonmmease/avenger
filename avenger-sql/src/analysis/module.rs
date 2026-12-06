//! The analysis of a module's text on its own: the pass of an `IMPORT MODULE` of it, with the
//! model and the errors at their places in its text, and the type of each of its functions and
//! constants.

use avenger_sql_syntax::{ast, ast::AstNode, SyntaxNode};
use datafusion::arrow::datatypes::DataType;

use super::{
    model::Model,
    script::{InModule, Item},
    Diagnostic, Options, Pass,
};
use crate::{catalog::Catalog, library::Library};

/// The key under which the pass plans the module, which no import takes, since an import's key
/// starts with `#`.
const KEY: &str = "module";

/// The analysis of a module, which [`crate::analyze_module`] gives.
#[derive(Clone, Debug, Default)]
pub struct ModuleAnalysis {
    /// The functions and the constants of the module, functions first, each in the order of the
    /// text.
    pub members: Vec<Member>,
    /// The semantic model of the module's functions and constants.
    pub model: Model,
    pub diagnostics: Vec<Diagnostic>,
}

/// A function or a constant of a module.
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
    /// plans at each call, of a parameter of any type or a table, or a table function, and for
    /// a value or a body with errors.
    pub ty: Option<DataType>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Function,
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
        path: KEY.to_string(),
        import: None,
    };
    // A module that imports this one, by the path of its `MODULE` statement, imports itself.
    let path = (module.module_stmt().and_then(|stmt| stmt.path())).and_then(|path| path.names());
    pass.importing
        .extend(path.map(|names| names.join(".").to_ascii_lowercase()));
    pass.in_module(|pass| pass.module_body(&module, &context));
    let functions = (pass.functions.iter())
        .filter(|function| function.module.as_deref() == Some(KEY))
        .filter(|function| !pass.invalid(Item::Function, KEY, &function.name))
        .map(|function| Member {
            name: function.name.clone(),
            kind: MemberKind::Function,
            public: function.public,
            description: function.description.clone(),
            ty: function.result.clone(),
        });
    let empty = datafusion::common::DFSchema::empty();
    let scope = super::expr::Scope::constant(&empty, "a constant");
    // The constants in the order of the text, which is not the order in which they resolve.
    let mut constants: Vec<&super::script::Constant> = (pass.constants.iter())
        .filter(|constant| constant.module == KEY)
        .collect();
    constants.sort_by_key(|constant| pass.declared_at(Item::Constant, KEY, &constant.name));
    let constants = constants.into_iter().map(|constant| Member {
        name: constant.name.clone(),
        kind: MemberKind::Constant,
        public: constant.public,
        description: constant.description.clone(),
        ty: pass.type_of(&constant.expr, scope),
    });
    let members = functions.chain(constants).collect();
    ModuleAnalysis {
        members,
        model: pass.model,
        diagnostics: pass.diagnostics,
    }
}
