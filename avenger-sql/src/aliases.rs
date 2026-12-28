//! Resolve structural type aliases against their declaration sites. This is independent
//! of query planning so discovery can form the same file keys and scheduled schemas.
mod template;
pub use template::normalize_default_text;
pub(crate) use template::{FieldMeta, StructDefaults};
use crate::{
    catalog,
    library::standard,
    types::{self, TypeError},
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxNode,
};
use datafusion::arrow::datatypes::Field;
use std::{cell::RefCell, collections::HashMap};

pub(crate) const MAX_TYPE_NODES: usize = 65_536;
pub(crate) const MAX_TYPE_DEPTH: usize = 128;

type Result<T> = std::result::Result<T, TypeError>;
type Modules<'a> = dyn Fn(&[String]) -> Option<String> + 'a;

pub(crate) fn reserved(name: &str) -> bool {
    matches!(
        name,
        "BOOL"
            | "BYTES"
            | "STRING"
            | "INT64"
            | "FLOAT64"
            | "NUMERIC"
            | "BIGNUMERIC"
            | "DECIMAL"
            | "BIGDECIMAL"
            | "DATE"
            | "TIME"
            | "TIMESTAMP"
            | "DATETIME"
            | "INTERVAL"
            | "JSON"
            | "ARRAY"
            | "STRUCT"
            | "RANGE"
            | "SELECTION"
            | "ANY"
            | "TABLE"
            | "CHART"
            | "GEOMETRY"
    )
}

fn reserved_alias(name: &str) -> bool {
    let key = name.to_ascii_uppercase();
    reserved(&key) || matches!(key.as_str(), "COLUMN" | "COLUMNS" | "TOOLS" | "FUNCTION")
}

#[derive(Clone)]
pub(crate) struct Binding {
    pub decl: ast::CreateTypeStmt,
    pub module: Option<Vec<String>>,
}

impl Binding {
    pub fn name(&self) -> Option<String> {
        self.decl.path()?.name_refs().next()?.text()
    }
    pub fn description(&self) -> Option<String> {
        crate::data::description(self.decl.options().as_ref(), "a type", &mut Vec::new())
    }
}

#[derive(Default)]
struct Scope {
    local: Vec<ast::CreateTypeStmt>,
    imports: Vec<ast::ImportStmt>,
    module: bool,
    standard: bool,
}

/// Types belong to syntax in the defining file. Looking up from the syntax
/// also works before a Pass exists and when another module calls a lazy body.
pub(crate) struct Resolver<'a> {
    modules: Box<Modules<'a>>,
    roots: RefCell<HashMap<Vec<String>, SyntaxNode>>,
    scopes: RefCell<HashMap<SyntaxNode, std::rc::Rc<Scope>>>,
    exports: RefCell<HashMap<Vec<String>, Vec<catalog::Export>>>,
    resolved: RefCell<HashMap<SyntaxNode, std::rc::Rc<template::Template>>>,
}

fn module_key(path: &[String]) -> Vec<String> {
    path.iter().map(|part| part.to_ascii_lowercase()).collect()
}

pub(super) struct ResolvedNamed {
    pub(super) binding: Binding,
    pub(super) prefix_len: usize,
    pub(super) fields: Vec<(String, avenger_sql_syntax::TextRange)>,
}

impl<'a> Resolver<'a> {
    pub fn register_module(&self, path: &[String], root: &SyntaxNode) -> SyntaxNode {
        self.roots
            .borrow_mut()
            .entry(module_key(path))
            .or_insert_with(|| root.clone())
            .clone()
    }

    pub fn new(modules: impl Fn(&[String]) -> Option<String> + 'a) -> Self {
        Self {
            modules: Box::new(move |path| {
                if standard::is_standard(path) {
                    standard::text(path)
                } else {
                    modules(path)
                }
            }),
            roots: Default::default(),
            scopes: Default::default(),
            exports: Default::default(),
            resolved: Default::default(),
        }
    }

    fn scope(&self, node: &SyntaxNode) -> std::rc::Rc<Scope> {
        let root = node.ancestors().last().unwrap();
        self.scopes
            .borrow_mut()
            .entry(root)
            .or_insert_with_key(|root| {
                let mut scope = Scope {
                    module: ast::Module::can_cast(root.kind()),
                    standard: ast::Module::cast(root.clone())
                        .and_then(|m| m.module_stmt()?.path()?.names())
                        .is_some_and(|path| standard::is_standard(&path)),
                    ..Default::default()
                };
                for stmt in root.children().filter_map(ast::Stmt::cast) {
                    match stmt {
                        ast::Stmt::CreateTypeStmt(a) => scope.local.push(a),
                        ast::Stmt::ImportStmt(i) => scope.imports.push(i),
                        _ => {}
                    }
                }
                scope.into()
            })
            .clone()
    }

    pub fn type_only(&self, path: &[String], item: &[String]) -> bool {
        let [name] = item else { return false };
        let mut exports = self.exports.borrow_mut();
        let items = exports
            .entry(module_key(path))
            .or_insert_with(|| catalog::module_exports(path, &self.modules));
        let mut types = false;
        for e in items.iter().filter(|e| e.name.eq_ignore_ascii_case(name)) {
            if !e.is_type {
                return false;
            }
            types = true;
        }
        types
    }

    fn exported(&self, path: &[String], name: &str) -> Vec<Binding> {
        let mut exports = self.exports.borrow_mut();
        let items = exports
            .entry(module_key(path))
            .or_insert_with(|| catalog::module_exports(path, &self.modules));
        items
            .iter()
            .filter(|e| e.is_type && e.name.eq_ignore_ascii_case(name))
            .filter_map(|e| {
                let module = &e.item.module;
                let mut roots = self.roots.borrow_mut();
                let key = module_key(module);
                if !roots.contains_key(&key) {
                    roots.insert(
                        key.clone(),
                        avenger_sql_syntax::parse_module(&(self.modules)(module)?).syntax(),
                    );
                }
                let scope = self.scope(roots.get(&key)?);
                let decl = scope.local.iter().find(|a| {
                    a.scope_kind() == Some(ast::Scope::Public)
                        && a.path()
                            .and_then(|p| p.name_refs().next()?.text())
                            .is_some_and(|n| n.eq_ignore_ascii_case(&e.item.name))
                })?;
                Some(Binding {
                    decl: decl.clone(),
                    module: Some(module.clone()),
                })
            })
            .collect()
    }

    fn imported(&self, import: &ast::ImportStmt, parts: &[String]) -> Vec<Binding> {
        let Some(path) = import.path().and_then(|p| p.names()) else {
            return vec![];
        };
        let Some((last, prefix)) = path.split_last() else {
            return vec![];
        };
        let alias = import
            .alias()
            .and_then(|a| a.name()?.text())
            .unwrap_or_else(|| last.clone());
        match parts {
            [name] if import.star().is_some() => self.exported(&path, name),
            [name]
                if alias.eq_ignore_ascii_case(name)
                    && !prefix.is_empty()
                    && (self.modules)(&path).is_none() =>
            {
                self.exported(prefix, last)
            }
            [qualifier, name]
                if import.star().is_none() && alias.eq_ignore_ascii_case(qualifier) =>
            {
                self.exported(&path, name)
            }
            _ => vec![],
        }
    }

    /// Resolve a `NamedType` either as a full type alias (`physics.Vec2`) or as a struct type
    /// alias followed by projected field segments (`Body.x`, `physics.Body.x`, `Vec2<T>.x`).
    pub(super) fn resolve_named(&self, n: &ast::NamedType) -> Result<ResolvedNamed> {
        let refs: Vec<_> = n.name_refs().collect();
        let parts: Vec<_> = refs.iter().filter_map(|r| r.text()).collect();
        let trailing: Vec<_> = n
            .field_path()
            .into_iter()
            .flat_map(|fp| fp.name_refs())
            .filter_map(|r| Some((r.text()?, r.range())))
            .collect();
        if !trailing.is_empty() {
            let binding = self.binding_parts(n, &parts)?;
            return Ok(ResolvedNamed {
                binding,
                prefix_len: parts.len(),
                fields: trailing,
            });
        }
        let full = self.binding_parts(n, &parts);
        let mut prefixes = Vec::new();
        if parts.len() >= 2 && n.type_args().is_none() {
            for k in [1usize, 2usize] {
                if k < parts.len() {
                    if let Ok(binding) = self.binding_parts(n, &parts[..k]) {
                        prefixes.push((binding, k));
                    }
                }
            }
        }
        match (full, prefixes.as_slice()) {
            (Ok(binding), []) => Ok(ResolvedNamed {
                binding,
                prefix_len: parts.len(),
                fields: Vec::new(),
            }),
            (Ok(_), [..]) | (Err(_), [_, _, ..]) => Err(TypeError::new(
                n.range(),
                format!(
                    "Ambiguous type or struct field reference {}",
                    parts.join(".")
                ),
            )),
            (Err(_), [(binding, k)]) => {
                let fields = refs[*k..]
                    .iter()
                    .filter_map(|r| Some((r.text()?, r.range())))
                    .collect();
                Ok(ResolvedNamed {
                    binding: binding.clone(),
                    prefix_len: *k,
                    fields,
                })
            }
            (Err(err), []) => Err(err),
        }
    }

    fn binding_parts(&self, n: &ast::NamedType, parts: &[String]) -> Result<Binding> {
        let text = parts.join(".");
        let scope = self.scope(n.syntax());
        let at = n.range().start();
        if parts.len() == 1 {
            if n.syntax()
                .ancestors()
                .find_map(ast::CreateTypeStmt::cast)
                .and_then(|a| a.alias_param_list())
                .is_some_and(|list| {
                    list.alias_params().any(|p| {
                        p.name()
                            .and_then(|p| p.text())
                            .is_some_and(|s| s.eq_ignore_ascii_case(&text))
                    })
                })
            {
                return Err(TypeError::new(
                    n.range(),
                    format!("Type parameter {text} shadows this alias"),
                ));
            }
            for list in n
                .syntax()
                .ancestors()
                .filter_map(|node| node.children().find_map(ast::GenericList::cast))
            {
                if list.generic_params().any(|p| {
                    p.name()
                        .and_then(|p| p.text())
                        .is_some_and(|s| s.eq_ignore_ascii_case(&text))
                }) {
                    return Err(TypeError::new(
                        n.range(),
                        format!("Type parameter {text} cannot be used as a concrete type"),
                    ));
                }
            }
            for decl in &scope.local {
                if !scope.module && decl.range().start() > at {
                    continue;
                }
                let binding = Binding {
                    decl: decl.clone(),
                    module: None,
                };
                if binding
                    .name()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&text))
                {
                    return Ok(binding);
                }
            }
        }
        let mut matches = vec![];
        for wildcard in [false, true] {
            for import in &scope.imports {
                if import.star().is_some() != wildcard
                    || (!scope.module && import.range().end() > at)
                {
                    continue;
                }
                matches.extend(self.imported(import, parts));
            }
            if !matches.is_empty() {
                break;
            }
        }
        if matches.is_empty() && parts.len() == 1 && !scope.standard {
            let prelude = standard::PRELUDE
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>();
            matches = self.exported(&prelude, &text);
        }
        let Some(binding) = matches.first() else {
            return Err(TypeError::new(
                n.range(),
                format!("`{text}` is not a type of avenger-sql"),
            ));
        };
        if matches.iter().any(|b| b.decl != binding.decl) {
            return Err(TypeError::new(
                n.range(),
                format!("Ambiguous type {text} from multiple imports"),
            ));
        }
        Ok(binding.clone())
    }

    pub fn check_import(&self, import: &ast::ImportStmt) -> Result<()> {
        let Some(name) = import.alias().and_then(|a| a.name()) else {
            return Ok(());
        };
        let Some(text) = name.text() else {
            return Ok(());
        };
        if reserved_alias(&text)
            && !self
                .imported(import, std::slice::from_ref(&text))
                .is_empty()
        {
            return Err(TypeError::new(
                name.range(),
                format!("{text} is reserved as a type name"),
            ));
        }
        Ok(())
    }

    pub fn validate(&self, decl: &ast::CreateTypeStmt) -> Result<()> {
        let path = decl
            .path()
            .ok_or_else(|| TypeError::new(decl.range(), "Missing type name"))?;
        let name = path
            .name_refs()
            .next()
            .and_then(|r| r.text())
            .unwrap_or_default();
        if reserved_alias(&name) {
            return Err(TypeError::new(
                path.range(),
                format!("{name} is reserved as a type name"),
            ));
        }
        let scope = self.scope(decl.syntax());
        if scope.local.iter().take_while(|d| *d != decl).any(|d| {
            d.path()
                .and_then(|p| p.name_refs().next()?.text())
                .is_some_and(|s| s.eq_ignore_ascii_case(&name))
        }) {
            return Err(TypeError::new(
                path.range(),
                format!("Duplicate type {name}"),
            ));
        }
        for import in &scope.imports {
            if import.star().is_none()
                && !self
                    .imported(import, std::slice::from_ref(&name))
                    .is_empty()
            {
                return Err(TypeError::new(
                    if !scope.module && import.range().start() > path.range().start() {
                        import.range()
                    } else {
                        path.range()
                    },
                    format!("Type {name} conflicts with an explicit type import"),
                ));
            }
        }
        self.check_template(decl)
    }
}

impl Resolver<'_> {
    // A lexical use can outlive any one specialization. Recover names
    // from syntax so hover is independent of call order and branch selection.
    fn application(
        &self,
        n: &ast::NamedType,
    ) -> Option<(crate::library::Ty, crate::analysis::BracedDefaults)> {
        let args = n.type_args()?;
        args.gt()?;
        let commas = args
            .syntax()
            .children_with_tokens()
            .filter(|t| t.kind() == avenger_sql_syntax::SyntaxKind::COMMA)
            .count();
        if args.types().count() != commas + 1 {
            return None;
        }
        let vars = n
            .syntax()
            .ancestors()
            .find_map(|owner| {
                if ast::AliasParam::can_cast(owner.kind())
                    || ast::GenericParam::can_cast(owner.kind())
                {
                    return Some(Vec::new());
                }
                if let Some(list) = owner.children().find_map(ast::GenericList::cast) {
                    Some(
                        list.generic_params()
                            .filter_map(|p| p.name()?.text())
                            .collect::<Vec<_>>(),
                    )
                } else {
                    let list = owner.children().find_map(ast::AliasParamList::cast)?;
                    Some(
                        list.alias_params()
                            .filter_map(|p| p.name()?.text())
                            .collect(),
                    )
                }
            })
            .unwrap_or_default();
        let (ty, defaults, _) = self
            .pattern_with_defaults(
                &ast::Type::NamedType(n.clone()),
                &vars.iter().collect::<Vec<_>>(),
            )
            .ok()?;
        Some((ty, defaults.to_braced_defaults()))
    }

    pub(crate) fn record_names(&self, root: &SyntaxNode, model: &mut crate::analysis::Model) {
        use crate::analysis::{Definition, ModuleItem, NameUse};
        use std::sync::Arc;
        let mut templates = HashMap::new();
        let mut record = |range, b: Binding, application: Option<&ast::NamedType>| {
            let Some(name) = b.name() else { return };
            let definition = if b.module.is_none() {
                b.decl.path().map(|p| p.range())
            } else {
                None
            };
            let description = b.description();
            let (template, default, default_docs) = templates
                .entry(b.decl.syntax().clone())
                .or_insert_with(|| {
                    let (ty, docs) = match self.declaration_with_defaults(&b.decl) {
                        Some((f, defs)) => {
                            let bd = defs.to_braced_defaults();
                            (Some(f), (!bd.is_none()).then(|| Arc::new(bd)))
                        }
                        None => (None, None),
                    };
                    (self.description(&b.decl).map(Arc::new), ty, docs)
                })
                .clone();
            let app_info = application.and_then(|n| self.application(n));
            let (expansion, defaults) = match app_info {
                Some((t, bd)) => (
                    Some(Arc::new(t)),
                    (!bd.is_none()).then(|| Arc::new(bd)),
                ),
                None => (None, default_docs),
            };
            let ty = if application.is_some_and(|n| n.type_args().is_some()) {
                expansion
                    .as_ref()
                    .filter(|t| !crate::analysis::symbolic(t))
                    .map(|t| t.field(""))
            } else {
                default
            };
            let item = b.module.map(|module| ModuleItem {
                module,
                name: name.clone(),
            });
            model.names.push(NameUse {
                range,
                definition: Definition::TypeAlias {
                    name,
                    definition,
                    item,
                    description,
                    template,
                    expansion,
                    defaults,
                    ty,
                },
            });
        };
        for decl in root.children().filter_map(ast::CreateTypeStmt::cast) {
            if let Some(path) = decl.path() {
                record(path.range(), Binding { decl, module: None }, None);
            }
        }
        for named in root.descendants().filter_map(ast::NamedType::cast) {
            let refs: Vec<_> = named.name_refs().collect();
            if refs.is_empty() {
                continue;
            }
            if refs.len() == 1
                && refs[0]
                    .text()
                    .is_some_and(|s| reserved(&s.to_ascii_uppercase()))
            {
                continue;
            }
            if let Ok(resolved) = self.resolve_named(&named) {
                let target = refs
                    .get(resolved.prefix_len.saturating_sub(1))
                    .unwrap_or(&refs[0]);
                let app = resolved.fields.is_empty().then_some(&named);
                record(target.range(), resolved.binding, app);
            }
        }
        for import in root
            .children()
            .filter_map(ast::ImportStmt::cast)
            .filter(|i| i.star().is_none())
        {
            let Some(last) = import.path().and_then(|p| p.name_refs().last()) else {
                continue;
            };
            let Some(alias) = import
                .alias()
                .and_then(|a| a.name()?.text())
                .or_else(|| last.text())
            else {
                continue;
            };
            for b in self.imported(&import, &[alias]) {
                record(last.range(), b, None);
            }
        }
    }
}
