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

impl Pass<'_> {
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
        let definition = self.in_module(|pass| {
            let mut data = DataScript::default();
            data.module = true;
            data.statement(pass, &r.statement);
            for option in &r.options {
                data.statement(pass, option);
            }
            data.definitions.pop()
        });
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
        let scope = self.module_context.last();
        let mut candidates = vec![];
        let mut mounted = vec![];
        if let Some(i) = self
            .relations
            .iter()
            .position(|r| Some(&r.key) == scope && same_path(&r.names, names))
        {
            candidates.push((0, i));
        }
        for import in self.imports.iter().filter(|m| m.scope.as_ref() == scope) {
            let (rank, path) = match (&import.binds, names) {
                (Binds::Module(alias), [first, rest @ ..]) if first.eq_ignore_ascii_case(alias) => {
                    (1, rest.to_vec())
                }
                (Binds::Item { name: alias, item }, [first, rest @ ..])
                    if first.eq_ignore_ascii_case(alias) =>
                {
                    let mut path = item.clone();
                    path.extend_from_slice(rest);
                    (1, path)
                }
                (Binds::All, _) => (2, [import.schema.as_slice(), names].concat()),
                _ => continue,
            };
            for mount in self
                .catalog
                .mounts()
                .iter()
                .filter(|m| same_path(m.names(), &import.names))
            {
                if let Some(t) = mount.tables().iter().find(|t| same_path(&t.names, &path)) {
                    let mut table = t.clone();
                    table.names = [import.names.clone(), path.clone()].concat();
                    mounted.push((rank, table));
                }
            }
            if let Some(i) = self
                .relations
                .iter()
                .position(|r| r.key == import.key && r.public && same_path(&r.names, &path))
            {
                candidates.push((rank, i));
            }
        }
        // Ad hoc queries can name a public relation by its full path. Keep the
        // import private to this resolution and report errors at the original path.
        if scope.is_none()
            && candidates.is_empty()
            && mounted.is_empty()
            && self.catalog.allows_qualified_reads()
        {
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
                    if relation_visibility(&parse, item, false) != Some(true) {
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
                if let Some(i) = self.relations.iter().position(|r| {
                    Some(&r.key) == key.as_ref() && r.public && same_path(&r.names, item)
                }) {
                    candidates.push((3, i));
                }
            }
        }
        candidates.sort();
        candidates.dedup();
        mounted.sort_by_key(|(priority, _)| *priority);
        if let Some((best, table)) = mounted.first() {
            let other = candidates.first().map(|(rank, _)| rank);
            if other == Some(best)
                || (other.is_none_or(|r| r > best)
                    && mounted.get(1).is_some_and(|(rank, _)| rank == best))
            {
                self.error(at, format!("Ambiguous table {}", names.join(".")));
                return Some(Rows::failed(vec![], vec![]));
            }
            if other.is_none_or(|r| r > best) {
                return Some(self.scan_table(table.clone(), &[], at, name, definition));
            }
        }
        let &(rank, i) = candidates.first()?;
        if candidates.get(1).is_some_and(|c| c.0 == rank) {
            self.error(at, format!("Ambiguous table {}", names.join(".")));
            return Some(Rows::failed(vec![], vec![]));
        }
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
