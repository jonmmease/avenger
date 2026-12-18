//! Resolve structural type aliases against their declaration sites. This is independent
//! of query planning so discovery can form the same file keys and scheduled schemas.
use crate::{
    catalog,
    library::standard,
    types::{self, TypeError},
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxNode,
};
use datafusion::arrow::datatypes::DataType;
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
    )
}

fn reserved_alias(name: &str) -> bool {
    let key = name.to_ascii_uppercase();
    reserved(&key) || matches!(key.as_str(), "COLUMN" | "COLUMNS" | "FUNCTION")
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
    resolved: RefCell<HashMap<SyntaxNode, DataType>>,
}

fn module_key(path: &[String]) -> Vec<String> {
    path.iter().map(|part| part.to_ascii_lowercase()).collect()
}

impl<'a> Resolver<'a> {
    pub fn register_module(&self, path: &[String], root: &SyntaxNode) {
        self.roots
            .borrow_mut()
            .insert(module_key(path), root.clone());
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

    fn binding(&self, n: &ast::NamedType) -> Result<Binding> {
        let parts: Vec<_> = n.name_refs().filter_map(|r| r.text()).collect();
        let text = parts.join(".");
        let scope = self.scope(n.syntax());
        let at = n.range().start();
        if parts.len() == 1 {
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
                matches.extend(self.imported(import, &parts));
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

    pub fn resolve(&self, ty: &ast::Type) -> Result<DataType> {
        self.expand(ty, &mut vec![])
    }

    fn expand(&self, ty: &ast::Type, stack: &mut Vec<ast::CreateTypeStmt>) -> Result<DataType> {
        types::resolve(ty, &mut |named| {
            if named.type_args().is_some()
                || named.type_params().is_some()
                || named.interval_kw().is_some()
                || named.name_refs().count() == 1
                    && named
                        .name_ref()
                        .and_then(|r| r.text())
                        .is_some_and(|s| reserved(&s.to_ascii_uppercase()))
            {
                return types::named_type(named);
            }
            let binding = self.binding(named)?;
            let result = self.expand_declaration(&binding.decl, stack);
            result.map_err(|mut e| {
                if binding.module.is_some() || stack.contains(&binding.decl) {
                    e.range = named.range();
                }
                e
            })
        })
        .and_then(|data| {
            // Shared Arrow fields become owned subtrees in Ty. Bound that
            // expansion even when declarations form a small acyclic diamond.
            fn fits(data: &DataType, remaining: &mut usize, depth: usize) -> bool {
                if depth > MAX_TYPE_DEPTH || *remaining == 0 {
                    return false;
                }
                *remaining -= 1;
                match data {
                    DataType::List(f) => fits(f.data_type(), remaining, depth + 1),
                    DataType::Struct(fs) => {
                        fs.iter().all(|f| fits(f.data_type(), remaining, depth + 1))
                    }
                    _ => true,
                }
            }
            let mut left = MAX_TYPE_NODES;
            if fits(&data, &mut left, 0) {
                Ok(data)
            } else {
                Err(TypeError::new(
                    ty.range(),
                    "Expanded type alias is too large",
                ))
            }
        })
    }

    pub fn declaration(&self, decl: &ast::CreateTypeStmt) -> Result<DataType> {
        self.expand_declaration(decl, &mut Vec::new())
    }

    fn expand_declaration(
        &self,
        decl: &ast::CreateTypeStmt,
        stack: &mut Vec<ast::CreateTypeStmt>,
    ) -> Result<DataType> {
        if let Some(params) = decl.alias_param_list() {
            return Err(TypeError::new(
                params.range(),
                "Generic aliases require template resolution",
            ));
        }
        if let Some(result) = self.resolved.borrow().get(decl.syntax()) {
            return Ok(result.clone());
        }
        if let Some(start) = stack.iter().position(|item| item == decl) {
            let path = stack[start..]
                .iter()
                .chain([decl])
                .filter_map(|s| s.path()?.name_refs().next()?.text())
                .collect::<Vec<_>>()
                .join(" -> ");
            return Err(TypeError::new(
                decl.range(),
                format!("Circular type alias: {path}"),
            ));
        }
        if stack.len() >= 128 {
            return Err(TypeError::new(
                stack[0].range(),
                "Type alias chain is too deep",
            ));
        }
        let ty = decl
            .ty()
            .ok_or_else(|| TypeError::new(decl.range(), "A type alias requires a type"))?;
        stack.push(decl.clone());
        let result = self.expand(&ty, stack);
        stack.pop();
        // Depth and cycle errors depend on the path taken to this declaration.
        if let Ok(data) = &result {
            self.resolved
                .borrow_mut()
                .insert(decl.syntax().clone(), data.clone());
        }
        result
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

    pub fn validate(&self, decl: &ast::CreateTypeStmt) -> Result<DataType> {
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
        self.declaration(decl)
    }
}

impl Resolver<'_> {
    pub(crate) fn record_names(&self, root: &SyntaxNode, model: &mut crate::analysis::Model) {
        use crate::analysis::{Definition, ModuleItem, NameUse};
        let mut record = |range, b: Binding| {
            let Some(name) = b.name() else { return };
            let definition = if b.module.is_none() {
                b.decl.path().map(|p| p.range())
            } else {
                None
            };
            let description = b.description();
            let ty = self.declaration(&b.decl).ok();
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
                    ty,
                },
            });
        };
        for decl in root.children().filter_map(ast::CreateTypeStmt::cast) {
            if let Some(path) = decl.path() {
                record(path.range(), Binding { decl, module: None });
            }
        }
        for named in root.descendants().filter_map(ast::NamedType::cast) {
            let Some(last) = named.name_refs().last() else {
                continue;
            };
            if named.name_refs().count() == 1
                && named
                    .name_ref()
                    .and_then(|n| n.text())
                    .is_some_and(|s| reserved(&s.to_ascii_uppercase()))
            {
                continue;
            }
            if let Ok(binding) = self.binding(&named) {
                record(last.range(), binding);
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
                record(last.range(), b);
            }
        }
    }
}
