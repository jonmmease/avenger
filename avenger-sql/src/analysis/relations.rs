//! Module relations resolve in their defining scope. Register every name
//! before visiting a query so declaration order cannot affect resolution.

use super::{data::DataScript, rows::Rows, script::Binds, Pass};
use crate::{
    catalog::{same_path, Table},
    data::{Definition, DefinitionKind},
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt, Scope},
    TextRange,
};
use datafusion::datasource::ViewTable;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Relation {
    pub key: String,
    pub names: Vec<String>,
    pub public: bool,
    schema: bool,
    at: TextRange,
    statement: ast::Stmt,
    options: Vec<ast::Stmt>,
    pub(super) visiting: bool,
    done: bool,
    pub definition: Option<Definition>,
    table: Option<Table>,
}

fn declaration(stmt: &ast::Stmt) -> Option<(ast::Path, bool, bool)> {
    fn object(t: &impl CreateStmt, schema: bool) -> Option<(ast::Path, bool, bool)> {
        Some((
            t.name_path()?,
            t.scope_kind() == Some(Scope::Public),
            schema,
        ))
    }
    match stmt {
        ast::Stmt::CreateTableStmt(t) => object(t, false),
        ast::Stmt::CreateExternalTableStmt(t) => object(t, false),
        ast::Stmt::CreateSchemaStmt(t) => object(t, true),
        ast::Stmt::CreateViewStmt(t) => object(t, false),
        _ => None,
    }
}

/// Return the visibility of an exact path without flattening quoted identifiers.
pub(super) fn relation_visibility(
    parse: &avenger_sql_syntax::Parse,
    names: &[String],
    schema_only: bool,
) -> Option<bool> {
    let module = parse.module()?;
    module.stmts().find_map(|stmt| {
        let (path, public, schema) = declaration(&stmt)?;
        ((!schema_only || schema) && same_path(&path.names()?, names)).then_some(public)
    })
}

enum Source {
    Declared(usize),
    Mounted(Table),
}

impl Binds {
    /// Translate a reference in the importing scope to a path in the
    /// defining scope. Keep quoted identifiers intact throughout the walk.
    fn relation_path(&self, schema: &[String], names: &[String]) -> Option<Vec<String>> {
        match (self, names) {
            (Binds::Module(alias), [first, rest @ ..]) if first.eq_ignore_ascii_case(alias) => {
                Some(rest.to_vec())
            }
            (Binds::Item { name, item }, [first, rest @ ..])
                if first.eq_ignore_ascii_case(name) =>
            {
                Some([item.as_slice(), rest].concat())
            }
            (Binds::All, _) => Some([schema, names].concat()),
            _ => None,
        }
    }
}

impl Pass<'_> {
    /// Before planning an import, determine which module prefix exposes the
    /// requested path. The planner reports cycles and ambiguous splits.
    pub(super) fn exports_relation(
        &self,
        module: &[String],
        parse: &avenger_sql_syntax::Parse,
        item: &[String],
        schema: bool,
    ) -> bool {
        self.exports_through(module, parse, item, schema, &mut Vec::new())
    }

    fn exports_through(
        &self,
        module: &[String],
        parse: &avenger_sql_syntax::Parse,
        item: &[String],
        schema: bool,
        stack: &mut Vec<Vec<String>>,
    ) -> bool {
        if self.has_mounted_item(module, item, schema) {
            return true;
        }
        if let Some(public) = relation_visibility(parse, item, schema) {
            return public;
        }
        if stack.iter().any(|path| same_path(path, module)) {
            return false;
        }
        let Some(root) = parse.module() else {
            return false;
        };
        stack.push(module.to_vec());
        let found = root.stmts().any(|stmt| {
            let ast::Stmt::ImportStmt(import) = stmt else {
                return false;
            };
            if import.public_kw().is_none() {
                return false;
            }
            let Some(path) = import.path().and_then(|p| p.names()) else {
                return false;
            };
            let star = import.star().is_some();
            let alias = super::script::import_alias(&import, &path);
            (1..=path.len()).rev().any(|split| {
                let (origin, member) = path.split_at(split);
                let binding = if star {
                    Binds::All
                } else if !member.is_empty() {
                    Binds::Item {
                        name: alias.clone(),
                        item: member.to_vec(),
                    }
                } else {
                    return false;
                };
                let Some(next) = binding.relation_path(member, item) else {
                    return false;
                };
                self.parsed_module(origin).is_some_and(|source| {
                    self.exports_through(origin, &source, &next, schema, stack)
                })
            })
        });
        stack.pop();
        found
    }

    fn same_source(&self, a: &Source, b: &Source) -> bool {
        match (a, b) {
            (Source::Mounted(a), Source::Mounted(b)) => same_path(&a.names, &b.names),
            (Source::Declared(i), Source::Declared(j)) => {
                let (a, b) = (&self.relations[*i], &self.relations[*j]);
                same_path(&a.names, &b.names)
                    && self
                        .module_of_key(Some(&a.key))
                        .zip(self.module_of_key(Some(&b.key)))
                        .is_some_and(|(a, b)| same_path(a, b))
            }
            _ => false,
        }
    }

    /// Follow planned imports in precedence order. Outside a module we
    /// follow only public edges. Distinct paths to one definition agree.
    fn relation_sources(
        &self,
        scope: Option<&str>,
        names: &[String],
        outside: bool,
    ) -> Vec<Source> {
        if let Some((index, relation)) = self
            .relations
            .iter()
            .enumerate()
            .find(|(_, r)| Some(r.key.as_str()) == scope && same_path(&r.names, names))
        {
            return if !outside || relation.public {
                vec![Source::Declared(index)]
            } else {
                vec![]
            };
        }
        if let Some(module) = self.module_of_key(scope) {
            if let Some(t) = self
                .catalog
                .mounts()
                .iter()
                .find(|m| same_path(m.names(), module))
                .and_then(|m| m.tables().iter().find(|t| same_path(&t.names, names)))
            {
                return vec![Source::Mounted(Table {
                    names: [module, names].concat(),
                    provider: t.provider.clone(),
                })];
            }
        }
        for wildcard in [false, true] {
            let mut found = Vec::new();
            for import in self.imports.iter().filter(|i| {
                i.scope.as_deref() == scope
                    && (!outside || i.public)
                    && matches!(i.binds, Binds::All) == wildcard
            }) {
                let Some(path) = import.binds.relation_path(&import.schema, names) else {
                    continue;
                };
                for source in self.relation_sources(Some(&import.key), &path, true) {
                    if !found.iter().any(|other| self.same_source(other, &source)) {
                        found.push(source);
                    }
                }
            }
            if !found.is_empty() {
                return found;
            }
        }
        Vec::new()
    }

    pub(super) fn has_mounted_item(
        &self,
        module: &[String],
        item: &[String],
        schema: bool,
    ) -> bool {
        self.catalog
            .mounts()
            .iter()
            .filter(|m| same_path(m.names(), module))
            .any(|m| {
                m.tables().iter().any(|t| {
                    (!schema || t.names.len() > item.len())
                        && t.names
                            .get(..item.len())
                            .is_some_and(|n| same_path(n, item))
                })
            })
    }
    pub(super) fn declare_relations(&mut self, key: &str, statements: &[ast::Stmt]) {
        let start = self.relations.len();
        for stmt in statements {
            let Some((path, public, schema)) = declaration(stmt) else {
                continue;
            };
            let Some(names) = path.names() else { continue };
            let at = path.syntax().text_range();
            if let Some(first) = self.relations[start..]
                .iter()
                .find(|r| same_path(&r.names, &names))
            {
                let prior = u32::from(first.at.start());
                self.report(
                    at,
                    format!("Duplicate module definition {}", names.join(".")),
                )
                .help(format!("The first definition starts at byte {prior}"));
                continue;
            }
            self.relations.push(Relation {
                key: key.into(),
                names,
                public,
                schema,
                at,
                statement: stmt.clone(),
                options: vec![],
                visiting: false,
                done: false,
                definition: None,
                table: None,
            });
        }
        for i in start..self.relations.len() {
            let r = &self.relations[i];
            let [parent @ .., _] = r.names.as_slice() else {
                continue;
            };
            if parent.is_empty() {
                continue;
            }
            match self.relations[start..]
                .iter()
                .find(|s| s.schema && same_path(&s.names, parent))
            {
                None => self.error(
                    r.at,
                    format!("Declare schema {} in this module", parent.join(".")),
                ),
                Some(s) if r.public && !s.public => self.error(
                    r.at,
                    format!(
                        "A public object requires public schema {}",
                        parent.join(".")
                    ),
                ),
                _ => {}
            }
        }
        for stmt in statements {
            let path = match stmt {
                ast::Stmt::AlterTableStmt(a) => a.path(),
                ast::Stmt::AlterViewStmt(a) => a.path(),
                _ => continue,
            };
            let Some(names) = path.and_then(|p| p.names()) else {
                continue;
            };
            if let Some(r) = self.relations[start..]
                .iter_mut()
                .find(|r| same_path(&r.names, &names) && !r.schema)
            {
                r.options.push(stmt.clone());
            } else {
                self.error(
                    stmt.syntax().text_range(),
                    "ALTER requires a table or view of this module",
                );
            }
        }
    }

    pub(super) fn plan_relation(&mut self, index: usize) {
        let r = &self.relations[index];
        if r.done {
            return;
        }
        if r.visiting {
            self.error(
                r.at,
                format!("Circular dependency through {}", r.names.join(".")),
            );
            return;
        }
        let r = r.clone();
        self.relations[index].visiting = true;
        self.module_context.push(r.key.clone());
        let types = std::mem::take(&mut self.type_args);
        let definition = self.in_module(|pass| {
            let mut data = DataScript::default();
            data.module = true;
            data.statement(pass, &r.statement);
            for option in &r.options {
                data.statement(pass, option);
            }
            data.definitions.pop()
        });
        self.type_args = types;
        self.module_context.pop();
        let module = self.module_of_key(Some(&r.key));
        let table = definition.as_ref().and_then(|d| {
            let provider: Arc<dyn datafusion::catalog::TableProvider> = match &d.kind {
                DefinitionKind::View { plan: Some(plan) } => {
                    Arc::new(ViewTable::new(plan.clone(), None))
                }
                DefinitionKind::TableAs { plan: Some(plan) } => {
                    // A standalone module has no import path. Its relation
                    // entry owns the provider for the lifetime of this pass.
                    match module {
                        Some(path) => self.module_tables.table(path, &r.names, plan),
                        None => crate::data::ModuleTables::uncached(plan),
                    }
                }
                DefinitionKind::ExternalTable { files: Some(files) } => {
                    self.catalog.files(files)?.ok()?
                }
                _ => return None,
            };
            Some(Table {
                names: [module.unwrap_or_default(), &r.names].concat(),
                provider,
            })
        });
        let entry = &mut self.relations[index];
        entry.definition = definition;
        entry.table = table;
        entry.visiting = false;
        entry.done = true;
    }

    pub(super) fn read_relation(
        &mut self,
        names: &[String],
        at: TextRange,
        name: String,
        definition: TextRange,
    ) -> Option<Rows> {
        let scope = self.module_context.last().map(String::as_str);
        let mut candidates = self.relation_sources(scope, names, false);
        // Ad hoc queries can name a public relation by its full path. Keep the
        // import private to this resolution and report errors at the original path.
        if scope.is_none() && candidates.is_empty() && self.catalog.allows_qualified_reads() {
            for split in 1..names.len() {
                let (module, item) = names.split_at(split);
                let existing = self
                    .imports
                    .iter()
                    .find(|i| same_path(&i.names, module))
                    .map(|i| i.key.clone());
                let key = existing.or_else(|| {
                    let text = self.catalog.module(module)?;
                    let parse = avenger_sql_syntax::parse_module(&text);
                    if !self.exports_relation(module, &parse, item, false) {
                        return None;
                    }
                    let import = super::script::ScopeImport {
                        schema: vec![],
                        scope: Some("#query".into()),
                        binds: Binds::All,
                        key: String::new(),
                        names: module.to_vec(),
                        public: false,
                        range: at,
                    };
                    self.plan_import(import, &parse, None).map(|(key, _)| key)
                });
                if let Some(key) = key {
                    candidates.extend(self.relation_sources(Some(&key), item, true));
                }
            }
        }
        let i = match candidates.as_slice() {
            [] => return None,
            [Source::Declared(i)] => *i,
            [Source::Mounted(table)] => {
                return Some(self.scan_table(table.clone(), &[], at, name, definition))
            }
            _ => {
                self.error(at, format!("Ambiguous table {}", names.join(".")));
                return Some(Rows::failed(vec![], vec![]));
            }
        };
        self.plan_relation(i);
        let r = &self.relations[i];
        let Some(table) = r.table.clone() else {
            if r.schema {
                self.error(at, format!("{} is a schema", names.join(".")));
            }
            return Some(Rows::failed(vec![], vec![]));
        };
        let options = r.definition.as_ref()?.columns.clone();
        Some(self.scan_table(table, &options, at, name, definition))
    }
}
