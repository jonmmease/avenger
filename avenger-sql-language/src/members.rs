//! The members of a project's modules: a module's `CREATE PUBLIC` functions and constants, which a
//! script, a cell, or another module reaches by a qualified name after it imports the module, as
//! `weather.warm` after `IMPORT MODULE weather`, or by a bare name that an import of the member or
//! of all of the module's members binds, as `warm` after `IMPORT MODULE weather.warm` or
//! `IMPORT MODULE weather.*`. The qualifier is the import's alias, or the last name of the
//! module's path without one, and the member is the public statement of its name in the file of
//! the module that defines it, which can be a module whose members a public import of the
//! imported module gives. Definition, hover, signature help, completion, references, and rename
//! read the one resolution here, so they agree. Completion, and signature help of a call, read
//! the members of a standard module from its text too, as `stack.stack` after
//! `IMPORT MODULE avenger.stack`.

use std::collections::BTreeMap;

use avenger_sql::{
    analysis::{Definition, ModuleItem},
    catalog::{import_exports, module_exports, same_path, Export},
    data::options_description,
    library::standard,
    types::googlesql_name,
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt, Scope},
    FunctionRole, SyntaxKind, SyntaxNode, TextEdit, TextRange,
};

use crate::{
    completion::{
        argument_list, component_detail, host_array_of, member_sort, merge, requires_rows,
        sql_parameters, AliasContext, CompletionItem, CompletionKind, Completions, HostArray,
    },
    hover::{component_header, create_header, describe, parameter_notes, typed, Hover},
    navigation::check_name,
    project::{FileRole, ProjectLink, ProjectReference},
    quote,
    signature::{call_at, function_help, Header, SignatureHelp},
    token_before, trimmed, Document, Offset, Project,
};

/// The statement of a member.
#[derive(Clone, Debug)]
pub(crate) enum Statement {
    Type(ast::CreateTypeStmt),
    Function(ast::CreateFunctionStmt),
    Component(ast::CreateComponentStmt),
    Constant(ast::CreateConstantStmt),
    Relation(SyntaxNode, &'static str, Option<ast::Options>),
}

/// A statement of a module that a qualified name can reach, or that only its module reads: its
/// name, the range of its name in the module's file, its statement, and whether it is public.
#[derive(Clone, Debug)]
pub(crate) struct Member {
    schema: Vec<String>,
    pub(crate) name: String,
    pub(crate) range: TextRange,
    pub(crate) statement: Statement,
    pub(crate) public: bool,
}

impl Member {
    fn matches(&self, schema: &[String], name: &str) -> bool {
        same_path(&self.schema, schema) && self.name.eq_ignore_ascii_case(name)
    }

    fn display_name(&self) -> String {
        self.schema
            .iter()
            .chain(std::iter::once(&self.name))
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(".")
    }
}

/// A name of a document that reaches a member of a module: a qualified name whose qualifier an
/// import of the document names, a bare name that an import binds, or the last name of the path
/// of an import of one member.
#[derive(Clone, Debug)]
pub(crate) struct Qualified {
    is_type: bool,
    /// The range of the qualifier and the import that it names, for a qualified name.
    pub(crate) qualifier: Option<(TextRange, ast::ImportStmt)>,
    /// The range of the member's name as the document writes it.
    pub(crate) member: TextRange,
    /// The member's name as the document writes it, which an import's alias can give.
    pub(crate) name: String,
    /// The path of the module that defines the member, and the member's name there.
    pub(crate) reaches: ModuleItem,
    /// Schema segments between the defining module and the member's own name.
    schema: Vec<String>,
}

impl Qualified {
    /// The start of the name: of its qualifier, or of the member's name.
    fn start(&self) -> Offset {
        match &self.qualifier {
            Some((qualifier, _)) => qualifier.start(),
            None => self.member.start(),
        }
    }

    /// Whether the document writes the member's own name, and no alias of an import.
    fn own_name(&self) -> bool {
        self.name.eq_ignore_ascii_case(&self.reaches.name)
    }
}

/// Which part of a qualified name holds an offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Qualifier,
    Member,
}

/// A member at an offset of a document: the module's path, the member, and the qualified name
/// and its part that hold the offset, or none at the member's own name in its module.
pub(crate) struct Found {
    pub(crate) module: String,
    pub(crate) member: Member,
    pub(crate) at: Option<(Qualified, Part)>,
}

/// The name that an import's qualified names start with: its alias, or the last name of its
/// module's path. An import of all of a module's members has none.
fn qualifier(import: &ast::ImportStmt) -> Option<String> {
    if import.star().is_some() {
        return None;
    }
    match import.alias().and_then(|alias| alias.name()) {
        Some(name) => name.text(),
        None => import.path()?.names()?.pop(),
    }
}

/// The `IMPORT MODULE` statements of `root`.
fn imports(root: &SyntaxNode) -> Vec<ast::ImportStmt> {
    root.descendants()
        .filter_map(ast::ImportStmt::cast)
        .collect()
}

/// The members of the module whose root is `root`, public and private, in the order of its text.
fn module_members(root: &SyntaxNode) -> Vec<Member> {
    let Some(module) = ast::Module::cast(root.clone()) else {
        return Vec::new();
    };
    let member = |path: Option<ast::Path>, statement: Statement, scope: Option<Scope>| {
        let path = path?;
        let mut schema = path.names()?;
        let last = path.name_refs().last()?;
        Some(Member {
            name: schema.pop()?,
            schema,
            range: trimmed(last.syntax()),
            statement,
            public: scope == Some(Scope::Public),
        })
    };
    (module.stmts())
        .filter_map(|stmt| match stmt {
            ast::Stmt::CreateTableStmt(create) => member(
                create.name_path(),
                Statement::Relation(create.syntax().clone(), "TABLE", create.options()),
                create.scope_kind(),
            ),
            ast::Stmt::CreateViewStmt(create) => member(
                create.name_path(),
                Statement::Relation(create.syntax().clone(), "VIEW", create.options()),
                create.scope_kind(),
            ),
            ast::Stmt::CreateExternalTableStmt(create) => member(
                create.name_path(),
                Statement::Relation(create.syntax().clone(), "EXTERNAL TABLE", create.options()),
                create.scope_kind(),
            ),
            ast::Stmt::CreateSchemaStmt(create) => member(
                create.name_path(),
                Statement::Relation(create.syntax().clone(), "SCHEMA", create.options()),
                create.scope_kind(),
            ),
            ast::Stmt::CreateFunctionStmt(create) => member(
                create.name_path(),
                Statement::Function(create.clone()),
                create.scope_kind(),
            ),
            ast::Stmt::CreateComponentStmt(create) => member(
                create.path(),
                Statement::Component(create.clone()),
                create.scope_kind(),
            ),
            ast::Stmt::CreateTypeStmt(create) => member(
                create.path(),
                Statement::Type(create.clone()),
                create.scope_kind(),
            ),
            ast::Stmt::CreateConstantStmt(create) => member(
                create.name_path(),
                Statement::Constant(create.clone()),
                create.scope_kind(),
            ),
            _ => None,
        })
        .collect()
}

/// The comment lines just before `node`, with no blank line between them and it, without their
/// `--`, `#`, or `/* */`.
fn leading_comment(node: &SyntaxNode) -> Option<String> {
    let first = (node.descendants_with_tokens())
        .filter_map(|element| element.into_token())
        .find(|token| !token.kind().is_trivia())?;
    let mut lines = Vec::new();
    let mut token = first.prev_token();
    while let Some(current) = token {
        match current.kind() {
            SyntaxKind::WHITESPACE if current.text().matches('\n').count() > 1 => break,
            SyntaxKind::WHITESPACE => {}
            SyntaxKind::COMMENT => {
                let text = current.text();
                let text = (text.strip_prefix("--").or_else(|| text.strip_prefix('#')))
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let inner = text.trim_start_matches("/*").trim_end_matches("*/");
                        inner.to_string()
                    });
                lines.push(text.trim().to_string());
            }
            _ => break,
        }
        token = current.prev_token();
    }
    lines.reverse();
    let comment = lines.join("\n");
    (!comment.trim().is_empty()).then_some(comment)
}

/// The names of `member` in its module `document` without a qualifier: a call of a function, or
/// a constant in an expression, whose name the analysis doesn't read as a column, a range
/// variable, or a variable.
fn local_uses(document: &Document, member: &Member) -> Vec<TextRange> {
    let model = document.model();
    let parents: &[SyntaxKind] = match member.statement {
        Statement::Type(_) => {
            return model
                .names
                .iter()
                .filter_map(|u| match &u.definition {
                    Definition::TypeAlias {
                        definition: Some(at),
                        ..
                    } if *at == member.range && u.range != member.range => Some(u.range),
                    _ => None,
                })
                .collect()
        }
        Statement::Function(_) => &[
            SyntaxKind::CALL_EXPR,
            SyntaxKind::TVF_SOURCE,
            SyntaxKind::PIPE_CALL,
        ],
        Statement::Component(_) => &[SyntaxKind::CALL_EXPR],
        Statement::Constant(_) => &[SyntaxKind::PATH_EXPR],
        Statement::Relation(..) => &[SyntaxKind::TABLE_SOURCE],
    };
    (document.root().descendants())
        .filter_map(ast::Path::cast)
        .filter(|path| {
            (path.syntax().parent()).is_some_and(|parent| parents.contains(&parent.kind()))
        })
        .filter_map(|path| {
            let refs: Vec<ast::NameRef> = path.name_refs().collect();
            if matches!(member.statement, Statement::Relation(..)) {
                let names = path.names()?;
                let (last, schema) = names.split_last()?;
                return member
                    .matches(schema, last)
                    .then(|| trimmed(refs.last().unwrap().syntax()));
            }
            let [name] = refs.as_slice() else {
                return None;
            };
            let range = name.syntax().text_range();
            let local = (model.name_at(range.start())).is_some_and(|name| {
                matches!(
                    name.definition,
                    Definition::RangeVariable { .. }
                        | Definition::Column(_)
                        | Definition::Variable { .. }
                )
            });
            (!local && name.text()?.eq_ignore_ascii_case(&member.name)).then_some(range)
        })
        .collect()
}

impl Project {
    /// The names that the module at `names` gives its importers, as the texts of the project's
    /// modules and of the standard modules read.
    pub(crate) fn exports(&self, names: &[String]) -> Vec<Export> {
        module_exports(names, &|names| self.module_text(names))
    }

    /// The names that `import` binds in its scope, as the texts of the project's modules and of
    /// the standard modules read.
    fn import_exports(&self, import: &ast::ImportStmt) -> Vec<Export> {
        import_exports(import, &|names| self.module_text(names))
    }

    /// The text of the module at `names`: of a standard module for a path that starts with
    /// `avenger`, and otherwise of the project's module.
    fn module_text(&self, names: &[String]) -> Option<String> {
        if standard::is_standard(names) {
            return standard::text(names);
        }
        (self.module_file(names)).map(|(_, document)| document.text().to_string())
    }

    /// The public member `item`, of a standard module or of the project's.
    fn exported_member(&self, item: &ModuleItem) -> Option<Member> {
        self.exported_item(item, false)
    }
    fn exported_item(&self, item: &ModuleItem, is_type: bool) -> Option<Member> {
        let root = match standard::module(&item.module) {
            Some(module) => avenger_sql_syntax::parse_module(module.text).syntax(),
            None => self.module_file(&item.module)?.1.root(),
        };
        (module_members(&root).into_iter()).find(|member| {
            member.public
                && matches!(member.statement, Statement::Type(_)) == is_type
                && member.matches(&[], &item.name)
        })
    }

    /// The header of the public function, component, or tool `item`, of a standard module or of
    /// the project's.
    fn member_header(&self, item: &ModuleItem) -> Option<Header> {
        match self.exported_member(item)?.statement {
            Statement::Function(create) => Some(Header::from(&create)),
            Statement::Component(create) => Some(Header::from(&create)),
            Statement::Type(_) | Statement::Constant(_) | Statement::Relation(..) => None,
        }
    }

    /// The header of the module's function, component, or tool that the call `call` names, by a
    /// qualified name or by a bare name that an import binds.
    fn called_member(&self, document: &Document, call: &SyntaxNode) -> Option<Header> {
        let path = call.children().find_map(ast::Path::cast)?;
        let start = path.syntax().text_range().start();
        let qualified = (self.qualified_names(document).into_iter())
            .find(|qualified| qualified.start() == start)?;
        let mut header = self.member_header(&qualified.reaches)?;
        let Some((_, module)) = self.module_file(&qualified.reaches.module) else {
            return Some(header);
        };
        let mut visible = Vec::new();
        if let Some((range, import)) = &qualified.qualifier {
            let prefix = document.slice(*range);
            for export in self
                .exports(&import.path()?.names()?)
                .into_iter()
                .filter(|e| e.is_type)
            {
                visible.push((export.item, format!("{prefix}.{}", quote(&export.name))));
            }
        }
        for import in imports(&document.root()) {
            if import.range().start() >= start {
                continue;
            }
            if let (Some(prefix), Some(names)) =
                (qualifier(&import), import.path().and_then(|p| p.names()))
            {
                for export in self.exports(&names).into_iter().filter(|e| e.is_type) {
                    visible.push((
                        export.item,
                        format!("{}.{}", quote(&prefix), quote(&export.name)),
                    ));
                }
            }
            for export in self
                .import_exports(&import)
                .into_iter()
                .filter(|e| e.is_type)
            {
                let hidden = document.model().names.iter().any(|usage| {
                    matches!(&usage.definition,
                    Definition::TypeAlias{name, definition:Some(range),..}
                    if range.end() < start && name.eq_ignore_ascii_case(&export.name))
                });
                if !hidden {
                    visible.push((export.item, quote(&export.name)));
                }
            }
        }
        let declaration = header.path.as_ref()?.syntax().parent()?;
        let mut replaced = None;
        for named in declaration.descendants().filter_map(ast::NamedType::cast) {
            if replaced.is_some_and(|r: TextRange| r.contains_range(named.range())) {
                continue;
            }
            let Some(last) = named.name_refs().last() else {
                continue;
            };
            let Some(usage) = module.model().name_at(last.range().start()) else {
                continue;
            };
            let Definition::TypeAlias {
                name,
                item,
                ty,
                expansion,
                ..
            } = &usage.definition
            else {
                continue;
            };
            let target = item.clone().unwrap_or_else(|| ModuleItem {
                module: qualified.reaches.module.clone(),
                name: name.clone(),
            });
            if let Some((_, label)) = visible.iter().find(|(id, _)| *id == target) {
                let head = named.name_refs().next()?.range().cover(last.range());
                header.aliases.push((head, label.clone()));
            } else if let Some(label) = expansion
                .as_ref()
                .map(|ty| ty.to_string())
                .or_else(|| ty.as_ref().map(crate::hover::alias_expansion))
            {
                replaced = Some(named.range());
                header.aliases.push((named.range(), label));
            }
        }
        Some(header)
    }

    /// The names of `document` that reach members of modules, in the order of its text: a call
    /// of a function, a table function, or a pipe `CALL`, and a constant in an expression, by a
    /// qualified name whose qualifier an import names or by a bare name that the analysis reads
    /// as a member of a module, and the last name of the path of an import of one member. A path
    /// whose first name the analysis reads as a range variable or a column is not one.
    pub(crate) fn qualified_names(&self, document: &Document) -> Vec<Qualified> {
        let root = document.root();
        let imports: Vec<(String, ast::ImportStmt)> = (imports(&root).into_iter())
            .filter_map(|import| Some((qualifier(&import)?.to_lowercase(), import)))
            .collect();
        let model = document.model();
        // The member that the analysis reads at a name.
        let item_at =
            |range: TextRange| match model.name_at(range.start()).map(|name| &name.definition) {
                Some(Definition::Function {
                    item: Some(item), ..
                })
                | Some(Definition::Component {
                    item: Some(item), ..
                })
                | Some(Definition::Constant {
                    item: Some(item), ..
                }) => Some(item.clone()),
                _ => None,
            };
        (root.descendants())
            .filter_map(ast::Path::cast)
            .filter_map(|path| {
                let parent = path.syntax().parent()?.kind();
                let refs: Vec<ast::NameRef> = path.name_refs().collect();
                if parent == SyntaxKind::TABLE_SOURCE {
                    let last = refs.last()?;
                    let range = path.syntax().text_range();
                    let Definition::Table { names } = &model.name_at(range.start())?.definition
                    else {
                        return None;
                    };
                    let (reaches, schema) = self.relation_item(names)?;
                    let qualifier = if refs.len() > 1 {
                        let first = refs.first()?;
                        let alias = first.text()?;
                        imports
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case(&alias))
                            .map(|(_, import)| (first.syntax().text_range(), import.clone()))
                    } else {
                        None
                    };
                    return Some(Qualified {
                        is_type: false,
                        qualifier,
                        member: last.syntax().text_range(),
                        name: last.text()?,
                        reaches,
                        schema,
                    });
                }
                if parent == SyntaxKind::IMPORT_STMT {
                    let last = refs.last()?;
                    let member = last.syntax().text_range();
                    let (reaches, schema) = match item_at(member) {
                        Some(item) => (item, vec![]),
                        None => self.relation_item(&path.names()?)?,
                    };
                    return Some(Qualified {
                        is_type: false,
                        qualifier: None,
                        member,
                        name: last.text()?,
                        reaches,
                        schema,
                    });
                }
                if !matches!(
                    parent,
                    SyntaxKind::CALL_EXPR
                        | SyntaxKind::PATH_EXPR
                        | SyntaxKind::TVF_SOURCE
                        | SyntaxKind::PIPE_CALL
                ) {
                    return None;
                }
                match refs.as_slice() {
                    [name] => {
                        let member = name.syntax().text_range();
                        Some(Qualified {
                            is_type: false,
                            qualifier: None,
                            member,
                            name: name.text()?,
                            reaches: item_at(member)?,
                            schema: vec![],
                        })
                    }
                    [first, second] => {
                        let qualifier = first.syntax().text_range();
                        let local = (model.name_at(qualifier.start())).is_some_and(|name| {
                            matches!(
                                name.definition,
                                Definition::RangeVariable { .. } | Definition::Column(_)
                            )
                        });
                        if local {
                            return None;
                        }
                        let text = first.text()?.to_lowercase();
                        let (_, import) = imports.iter().find(|(name, _)| *name == text)?;
                        let name = second.text()?;
                        let module = import.path()?.names()?;
                        let export = (self.exports(&module).into_iter()).find(|export| {
                            !export.is_type && export.name.eq_ignore_ascii_case(&name)
                        })?;
                        Some(Qualified {
                            is_type: false,
                            qualifier: Some((qualifier, import.clone())),
                            member: second.syntax().text_range(),
                            name,
                            reaches: export.item,
                            schema: vec![],
                        })
                    }
                    _ => None,
                }
            })
            .chain(model.names.iter().filter_map(|usage| {
                let Definition::TypeAlias {
                    item: Some(item), ..
                } = &usage.definition
                else {
                    return None;
                };
                let member = usage.range;
                let token = root.token_at_offset(member.start()).right_biased()?;
                let qualifier = token
                    .parent_ancestors()
                    .find_map(ast::NamedType::cast)
                    .and_then(|n| {
                        let first = n.name_refs().next()?;
                        if first.range() == member {
                            return None;
                        }
                        let text = first.text()?;
                        let (_, import) = imports
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case(&text))?;
                        Some((first.range(), import.clone()))
                    });
                Some(Qualified {
                    is_type: true,
                    qualifier,
                    member,
                    name: token
                        .parent_ancestors()
                        .find_map(ast::NameRef::cast)?
                        .text()?,
                    reaches: item.clone(),
                    schema: vec![],
                })
            }))
            .collect()
    }

    /// Keep a quoted dot in a name distinct from a schema boundary. The
    /// final component alone is edited when a table is renamed.
    fn relation_item(&self, names: &[String]) -> Option<(ModuleItem, Vec<String>)> {
        let (name, prefix) = names.split_last()?;
        (1..=prefix.len()).rev().find_map(|len| {
            let (module, schema) = prefix.split_at(len);
            let (_, doc) = self.module_file(module)?;
            module_members(&doc.root())
                .iter()
                .any(|m| {
                    m.public
                        && matches!(m.statement, Statement::Relation(..))
                        && m.matches(schema, name)
                })
                .then(|| {
                    (
                        ModuleItem {
                            module: module.to_vec(),
                            name: name.clone(),
                        },
                        schema.to_vec(),
                    )
                })
        })
    }

    fn public_member(&self, qualified: &Qualified) -> Option<(String, Member)> {
        let item = &qualified.reaches;
        let (module, document) = self.module_file(&item.module)?;
        let member = module_members(&document.root())
            .into_iter()
            .find(|member| {
                member.public
                    && matches!(member.statement, Statement::Type(_)) == qualified.is_type
                    && member.matches(&qualified.schema, &item.name)
            })?;
        Some((module.to_string(), member))
    }

    /// The member at `offset` in the file at `path`: of a qualified name that holds it, or a
    /// public member whose name holds it in its module's file.
    pub(crate) fn member_at(&self, path: &str, offset: Offset) -> Option<Found> {
        let document = self.document(path)?;
        let offset = document.clamp(offset);
        for qualified in self.qualified_names(document) {
            let in_qualifier = (qualified.qualifier.as_ref())
                .is_some_and(|(qualifier, _)| qualifier.contains_inclusive(offset));
            let part = match () {
                _ if qualified.member.contains_inclusive(offset) => Part::Member,
                _ if in_qualifier => Part::Qualifier,
                _ => continue,
            };
            let (module, member) = self.public_member(&qualified)?;
            return Some(Found {
                module,
                member,
                at: Some((qualified, part)),
            });
        }
        if !matches!(self.role(path), Some(FileRole::Module { .. })) {
            return None;
        }
        let local = document
            .model()
            .name_at(offset)
            .and_then(|usage| match usage.definition {
                Definition::TypeAlias {
                    definition: Some(range),
                    ..
                } => Some(range),
                _ => None,
            });
        let member = module_members(&document.root())
            .into_iter()
            .find(|m| m.public && (m.range.contains_inclusive(offset) || Some(m.range) == local))?;
        Some(Found {
            module: path.to_string(),
            member,
            at: None,
        })
    }

    /// The link of a qualified name at `offset` in the file at `path`: the member's name to its
    /// name in its module, and the qualifier to its import.
    pub(crate) fn member_definition(&self, path: &str, offset: Offset) -> Option<ProjectLink> {
        let found = self.member_at(path, offset)?;
        let (qualified, part) = found.at?;
        Some(match part {
            Part::Member => ProjectLink {
                origin: qualified.member,
                path: found.module,
                target: found.member.range,
            },
            Part::Qualifier => {
                let (qualifier, import) = qualified.qualifier?;
                let target = (import.alias().and_then(|alias| alias.name()))
                    .map(|name| trimmed(name.syntax()))
                    .or_else(|| import.path().map(|path| trimmed(path.syntax())))
                    .unwrap_or_else(|| trimmed(import.syntax()));
                ProjectLink {
                    origin: qualifier,
                    path: path.to_string(),
                    target,
                }
            }
        })
    }

    /// Markdown on the name at `offset` in the file at `path`: a qualified name's member, its
    /// header, its module, and its leading comment, or its qualifier's module, and otherwise
    /// what [`Document::hover`] gives.
    pub fn hover(&self, path: &str, offset: Offset) -> Option<Hover> {
        let document = self.document(path)?;
        if let Some((list, call)) = call_at(&document.root(), offset) {
            if let Some(range) = list
                .arguments()
                .filter_map(|a| a.label())
                .map(|n| n.range())
                .find(|r| r.contains_inclusive(offset))
            {
                if self.called_member(document, &call).is_some() {
                    let info = self
                        .signature_help(path, offset)?
                        .signatures
                        .into_iter()
                        .next()?;
                    return crate::hover::parameter_hover(info, range);
                }
            }
        }
        let Some(found) = self.member_at(path, offset) else {
            return document.hover(offset);
        };
        let Some((qualified, part)) = found.at else {
            return document.hover(offset);
        };
        let module = (self.module_names(&found.module)).unwrap_or_default();
        if let (Part::Qualifier, Some((qualifier, _))) = (part, &qualified.qualifier) {
            let description = (self.document(&found.module))
                .and_then(|module| ast::Module::cast(module.root()))
                .and_then(|module| module.module_stmt()?.options())
                .and_then(|options| options_description(&options));
            let mut markdown = format!("```googlesql\nMODULE {module}\n```");
            describe(&mut markdown, description.as_deref());
            markdown.push_str(&format!("\n\n`{}`", found.module));
            return Some(Hover {
                range: *qualifier,
                markdown,
            });
        }
        let member = &found.member;
        let header = match &member.statement {
            Statement::Function(create) => Some(Header::from(create)),
            Statement::Component(create) => Some(Header::from(create)),
            _ => None,
        };
        if let Some(header) = header {
            let name = TextRange::new(qualified.start(), qualified.member.end());
            let root = document.root();
            if let Some(call) = root
                .token_at_offset(offset)
                .flat_map(|t| t.parent_ancestors())
                .find(|node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::CALL_EXPR | SyntaxKind::TVF_SOURCE | SyntaxKind::PIPE_CALL
                    ) && node
                        .children()
                        .filter_map(ast::Path::cast)
                        .any(|p| p.range().contains_range(name))
                })
            {
                let header = self.called_member(document, &call).unwrap_or(header);
                let mut markdown = header.hover(
                    &crate::collapse(document.slice(name)),
                    document.model().call_at(call.text_range()),
                );
                if let Some(comment) = header
                    .path
                    .as_ref()
                    .and_then(|p| p.syntax().parent())
                    .as_ref()
                    .and_then(leading_comment)
                {
                    if !markdown.contains(&comment) {
                        markdown.push_str(&format!("\n\n{comment}"));
                    }
                }
                return Some(Hover {
                    range: qualified.member,
                    markdown,
                });
            }
        }
        let (header, node, options) = match &member.statement {
            Statement::Type(create) => {
                if create.alias_param_list().is_some() {
                    if let Some(hover) = document.hover(offset) {
                        return Some(hover);
                    }
                }
                let expansion = self
                    .document(&found.module)
                    .and_then(|doc| doc.module_analysis())
                    .and_then(|a| {
                        a.members.iter().find(|m| {
                            m.kind == avenger_sql::analysis::MemberKind::Type
                                && m.name.eq_ignore_ascii_case(&member.name)
                        })
                    })
                    .and_then(|m| m.ty.as_ref())
                    .map(crate::hover::alias_expansion)
                    .unwrap_or_else(|| {
                        create
                            .ty()
                            .map(|t| t.syntax().to_string())
                            .unwrap_or_default()
                    });
                (
                    format!("TYPE {} AS {expansion}", document.slice(qualified.member)),
                    create.syntax().clone(),
                    create.options(),
                )
            }
            Statement::Function(create) => (
                create_header(create),
                create.syntax().clone(),
                create.options(),
            ),
            Statement::Component(create) => (
                component_header(create).unwrap_or_else(|| member.name.clone()),
                create.syntax().clone(),
                create.options(),
            ),
            // A constant's path as the name writes it, with the type of its value, and not the
            // value, which can be long.
            Statement::Relation(node, what, options) => (
                format!("{what} {}", member.display_name()),
                node.clone(),
                options.clone(),
            ),
            Statement::Constant(create) => {
                let ty = match document
                    .model()
                    .name_at(offset)
                    .map(|name| &name.definition)
                {
                    Some(Definition::Constant { ty, .. }) => ty.as_ref().map(googlesql_name),
                    _ => None,
                };
                let range = TextRange::new(qualified.start(), qualified.member.end());
                let path = &document.text()[range];
                (typed(path, ty), create.syntax().clone(), create.options())
            }
        };
        let kind = match &member.statement {
            Statement::Function(_) => "A function",
            Statement::Component(create) if create.is_tool() => "A tool",
            Statement::Component(_) => "A component",
            Statement::Type(_) => "A type alias",
            Statement::Constant(_) => "A constant",
            Statement::Relation(..) => "A module relation",
        };
        let mut markdown = format!("```googlesql\n{header}\n```");
        describe(
            &mut markdown,
            options.as_ref().and_then(options_description).as_deref(),
        );
        if let Statement::Function(create) = &member.statement {
            parameter_notes(&mut markdown, create);
        }
        markdown.push_str(&format!(
            "\n\n{kind} of the module `{module}`, in `{}`.",
            found.module
        ));
        if let Some(comment) = leading_comment(&node) {
            markdown.push_str(&format!("\n\n{comment}"));
        }
        Some(Hover {
            range: qualified.member,
            markdown,
        })
    }

    /// The path of the module of the file at `path`, as its `MODULE` statement names it.
    fn module_names(&self, path: &str) -> Option<String> {
        match self.role(path)? {
            FileRole::Module { names } => Some(names.join(".")),
            _ => None,
        }
    }

    /// The forms of the function of the call whose arguments hold `offset` in the file at
    /// `path`: of a module's member, as its `CREATE` writes its parameters, and otherwise what
    /// [`Document::signature_help`] gives.
    pub fn signature_help(&self, path: &str, offset: Offset) -> Option<SignatureHelp> {
        let document = self.document(path)?;
        let offset = document.clamp(offset);
        let member = call_at(&document.root(), offset).and_then(|(list, call)| {
            let create = self.called_member(document, &call)?;
            let path = call.children().find_map(ast::Path::cast)?;
            let name = crate::collapse(&path.syntax().to_string());
            Some(function_help(
                &create,
                &name,
                &list,
                offset,
                document.model().call_at(call.text_range()),
            ))
        });
        member.or_else(|| document.signature_help(offset))
    }

    /// The items that the text takes at `offset` in the file at `path`: what
    /// [`Document::completions`] gives, and after a qualifier of an import and `.`, the public
    /// members of its module.
    pub fn completions(&self, path: &str, offset: Offset) -> Completions {
        let Some(document) = self.document(path) else {
            let empty = TextRange::empty(offset);
            return Completions {
                range: empty,
                replace: empty,
                items: Vec::new(),
            };
        };
        for import in document
            .root()
            .children()
            .filter_map(ast::ImportStylesheetStmt::cast)
        {
            let Some(literal) = import.literal() else {
                continue;
            };
            let span = literal.syntax().text_range();
            if !span.contains_inclusive(offset) {
                continue;
            }
            let text = &document.text()[span];
            let Some(quote) = text.chars().next().filter(|c| matches!(c, '\'' | '"')) else {
                continue;
            };
            let start = span.start() + Offset::from(1);
            let end = if text.len() > 1 && text.ends_with(quote) {
                span.end() - Offset::from(1)
            } else {
                span.end()
            };
            if offset < start || offset > end {
                continue;
            }
            let typed = &document.text()[TextRange::new(start, offset)];
            let items = self
                .styles
                .keys()
                .map(String::as_str)
                .chain(["std:base.css", "std:reset.css", "std:vegalite.css"])
                .filter(|name| name.starts_with(typed))
                .map(|name| CompletionItem {
                    label: name.into(),
                    insert: name
                        .replace('\\', "\\\\")
                        .replace(quote, &format!("\\{quote}")),
                    kind: CompletionKind::File,
                    filter: None,
                    sort: name.into(),
                    documentation: None,
                    detail: None,
                })
                .collect();
            return Completions {
                range: TextRange::new(start, offset),
                replace: TextRange::new(start, end),
                items,
            };
        }
        let mut completions = document.completions(offset);
        let root = document.root();
        let Some(dot) = token_before(&root, completions.range.start())
            .filter(|token| token.kind() == SyntaxKind::DOT)
        else {
            self.extend_bound(document, &mut completions);
            self.extend_parameters(document, &mut completions);
            return completions;
        };
        // After the path of a module in an `IMPORT MODULE`, the names that the module gives its
        // importers, and `*`, all of them.
        let import = token_before(&root, dot.text_range().start())
            .and_then(|word| word.parent_ancestors().find_map(ast::ImportStmt::cast));
        if let Some(path) = import.and_then(|import| import.path()) {
            if path.syntax().text_range().end() == dot.text_range().start() {
                let names = path.names().unwrap_or_default();
                let mut items: Vec<CompletionItem> = (self.exports(&names).iter())
                    .filter_map(|export| self.export_item(export))
                    .collect();
                if !items.is_empty() {
                    items.push(CompletionItem {
                        filter: None,
                        label: "*".to_string(),
                        kind: CompletionKind::Keyword,
                        detail: Some(format!("All of the members of {}", names.join("."))),
                        documentation: None,
                        insert: "*".to_string(),
                        sort: "~".to_string(),
                    });
                }
                completions.items = items;
                completions.items.sort_by(|a, b| a.sort.cmp(&b.sort));
                return completions;
            }
        }
        let Some(word) = token_before(&root, dot.text_range().start()) else {
            return completions;
        };
        // A qualifier stands alone before its `.`. A column or a range variable of its name keeps
        // its own items, since a call after the `.` reads a member.
        let alone = token_before(&root, word.text_range().start())
            .is_none_or(|before| before.kind() != SyntaxKind::DOT);
        if !alone {
            return completions;
        }
        let text = word.text().trim_matches('`').to_lowercase();
        let Some(import) = imports(&root)
            .into_iter()
            .find(|import| qualifier(import).is_some_and(|name| name.to_lowercase() == text))
        else {
            return completions;
        };
        let host_array = token_before(&root, completions.range.start())
            .and_then(|token| token.parent())
            .and_then(|node| host_array_of(&node, &document.library));
        let names = import
            .path()
            .and_then(|path| path.names())
            .unwrap_or_default();
        let guard = crate::completion::static_guard(&dot);
        let in_type = dot
            .parent_ancestors()
            .any(|n| ast::NamedType::can_cast(n.kind()));
        let context = AliasContext::at(Some(&dot));
        if in_type {
            completions.items.clear();
            if !crate::completion::accepts_type(document, &dot) {
                return completions;
            }
        }
        let members: Vec<CompletionItem> = (self.exports(&names).iter())
            .filter(|e| e.is_type == in_type && (!in_type || self.accepts_alias(context, e)))
            .filter(|export| match (host_array, self.export_is_tool(export)) {
                (Some(HostArray::Tools), Some(true)) => true,
                (Some(HostArray::Tools), _) => false,
                (Some(HostArray::Controls), Some(false)) => true,
                (Some(HostArray::Controls), _) => false,
                (None, Some(true)) => false,
                (None, _) => true,
            })
            .filter_map(|export| self.export_item(export))
            .filter(|item| in_type || !guard || item.kind == CompletionKind::Constant)
            .collect();
        let labels: Vec<String> = members
            .iter()
            .map(|item| item.label.to_lowercase())
            .collect();
        completions
            .items
            .retain(|item| !labels.contains(&item.label.to_lowercase()));
        merge(&mut completions, members);
        completions
    }

    fn accepts_alias(&self, context: AliasContext, export: &Export) -> bool {
        context.alias(self.export_type(export), self.export_template(export))
    }

    fn export_template(&self, export: &Export) -> Option<&avenger_sql::analysis::AliasTemplate> {
        self.module_file(&export.item.module).and_then(|(_, doc)| {
            doc.model().names.iter().find_map(|u| match &u.definition {
                Definition::TypeAlias {
                    name,
                    definition: Some(at),
                    template,
                    ..
                } if u.range == *at && name.eq_ignore_ascii_case(&export.item.name) => {
                    template.as_deref()
                }
                _ => None,
            })
        })
    }

    fn export_type(&self, export: &Export) -> Option<&datafusion::arrow::datatypes::DataType> {
        self.module_file(&export.item.module)?
            .1
            .module_analysis()?
            .members
            .iter()
            .find(|m| {
                m.kind == avenger_sql::analysis::MemberKind::Type
                    && m.name.eq_ignore_ascii_case(&export.item.name)
            })?
            .ty
            .as_ref()
    }

    /// The item of the name `export` that a module gives its importers, from the statement of
    /// its member in the file of the module that defines it, or from the built-in library for a
    /// Rust-implemented standard-module tool or widget.
    fn export_item(&self, export: &Export) -> Option<CompletionItem> {
        if let Some(function) = self
            .library
            .standard_builtin(&export.item.module, &export.item.name)
        {
            let kind = CompletionKind::Function(function.role());
            return Some(CompletionItem {
                filter: None,
                label: export.name.clone(),
                kind,
                detail: Some(function.summary.clone()),
                documentation: Some(avenger_sql::library::entry(function)),
                insert: export
                    .name
                    .split('.')
                    .map(quote)
                    .collect::<Vec<_>>()
                    .join("."),
                sort: member_sort(kind, &export.name),
            });
        }
        let member = self.exported_item(&export.item, export.is_type)?;
        let (kind, detail, options) = match &member.statement {
            Statement::Type(create) => (
                CompletionKind::Type,
                if let Some(template) = self.export_template(export) {
                    format!(
                        "TYPE {}{} AS {}",
                        export.name, template.parameters, template.body
                    )
                } else {
                    let ty = self
                        .export_type(export)
                        .map(crate::hover::alias_expansion)
                        .unwrap_or_else(|| "?".into());
                    format!("TYPE {} AS {ty}", export.name)
                },
                create.options(),
            ),
            Statement::Function(create) => {
                let role = FunctionRole::from(create.function_kind());
                let header = Header::from(create).signature(&export.name, None).label;
                (CompletionKind::Function(role), header, create.options())
            }
            Statement::Component(create) => (
                CompletionKind::Function(FunctionRole::Component),
                component_detail(&export.name, create),
                create.options(),
            ),
            Statement::Relation(_, what, options) => (
                CompletionKind::Table,
                format!("{what} {}", member.display_name()),
                options.clone(),
            ),
            Statement::Constant(constant) => (
                CompletionKind::Constant,
                format!("CONSTANT {}", member.name),
                constant.options(),
            ),
        };
        Some(CompletionItem {
            filter: None,
            label: export.name.clone(),
            kind,
            detail: Some(detail),
            documentation: options.as_ref().and_then(options_description),
            insert: export
                .name
                .split('.')
                .map(quote)
                .collect::<Vec<_>>()
                .join("."),
            sort: member_sort(kind, &export.name),
        })
    }

    /// Adds to `completions` of `document` the bare names that its imports of one member and of
    /// all of a module's members bind, where `completions` offers functions of the member's role,
    /// and a constant or a component where they offer scalar functions. A component with a row
    /// parameter is added only where an aggregate stands, as a script's own component is, and a
    /// tool is added only inside `tools => [...]`. A name that `completions` holds already keeps
    /// its item.
    fn extend_bound(&self, document: &Document, completions: &mut Completions) {
        let host_array = token_before(&document.root(), completions.range.start())
            .and_then(|token| token.parent())
            .and_then(|node| host_array_of(&node, &document.library));
        let in_tools = host_array == Some(HostArray::Tools);
        let in_controls = host_array == Some(HostArray::Controls);
        let before = token_before(&document.root(), completions.range.start());
        let guard = before.as_ref().is_some_and(crate::completion::static_guard);
        let context = AliasContext::at(before.as_ref());
        let constructor = context == AliasContext::Constructor;
        let offers = |kind: &CompletionKind| {
            if *kind == CompletionKind::Type {
                return constructor
                    || completions
                        .items
                        .iter()
                        .any(|i| i.kind == CompletionKind::Type);
            }
            if guard {
                // The document offers Boolean literals only at the start of a value.
                return *kind == CompletionKind::Constant
                    && completions
                        .items
                        .iter()
                        .any(|i| i.kind == CompletionKind::Keyword && i.label == "TRUE");
            }
            if *kind == CompletionKind::Table {
                return completions.items.iter().any(|i| {
                    matches!(i.kind, CompletionKind::Table | CompletionKind::Query)
                        || i.label == "UNNEST"
                });
            }
            let role = match kind {
                CompletionKind::Constant | CompletionKind::Function(FunctionRole::Component) => {
                    FunctionRole::Scalar
                }
                CompletionKind::Function(FunctionRole::Widget) => FunctionRole::Mark,
                CompletionKind::Function(role) => *role,
                _ => return false,
            };
            (completions.items.iter()).any(|item| item.kind == CompletionKind::Function(role))
        };
        let rows = token_before(&document.root(), completions.range.start())
            .and_then(|token| document.model().place_at(token.text_range().start()))
            .is_some_and(|place| place.aggregates);
        let mut bound: Vec<CompletionItem> = (imports(&document.root()).iter())
            .filter(|import| {
                document.module_analysis().is_some()
                    || import.range().end() <= completions.range.start()
            })
            .flat_map(|import| self.import_exports(import))
            .filter(|export| {
                if export.is_type {
                    !crate::completion::shadows_type(before.as_ref(), &export.name)
                        && self.accepts_alias(context, export)
                } else {
                    !constructor
                }
            })
            .filter(|export| rows || !self.export_requires_rows(export))
            .filter(|export| match self.export_is_tool(export) {
                Some(is_tool) => is_tool == in_tools,
                None => !in_tools && !in_controls,
            })
            .filter_map(|export| self.export_item(&export))
            .collect();
        bound.retain(|item| {
            ((in_tools || in_controls) && matches!(item.kind, CompletionKind::Function(_)))
                || offers(&item.kind)
        });
        let labels: Vec<String> = (completions.items.iter())
            .map(|item| item.label.to_lowercase())
            .collect();
        bound.retain(|item| !labels.contains(&item.label.to_lowercase()));
        merge(completions, bound);
    }

    /// Whether `export` names a component or widget (`Some(false)`) or a tool (`Some(true)`), or
    /// `None` for a function or constant.
    fn export_is_tool(&self, export: &Export) -> Option<bool> {
        if export.is_type {
            return None;
        }
        if let Some(builtin) = standard::builtin_in_module(&export.item.module, &export.item.name) {
            return Some(builtin.is_tool());
        }
        let member = self.exported_member(&export.item)?;
        match &member.statement {
            Statement::Component(create) => Some(create.is_tool()),
            _ => None,
        }
    }

    /// Whether `export` names a component or tool that requires an aggregate context.
    fn export_requires_rows(&self, export: &Export) -> bool {
        if export.is_type {
            return false;
        }
        if let Some(function) = self
            .library
            .standard_builtin(&export.item.module, &export.item.name)
        {
            return function.kind == avenger_sql::library::FunctionKind::Aggregate;
        }
        (self.exported_member(&export.item)).is_some_and(|member| {
            matches!(&member.statement, Statement::Component(create) if requires_rows(create))
        })
    }

    /// Adds to `completions` of `document`, at the start of an argument of a call of a module's
    /// function, where `completions` offers functions or parameters, `name => ` for each
    /// parameter that the call has not named.
    fn extend_parameters(&self, document: &Document, completions: &mut Completions) {
        let argument = (completions.items.iter()).any(|item| {
            matches!(
                item.kind,
                CompletionKind::Function(_) | CompletionKind::Parameter
            )
        });
        if !argument {
            return;
        }
        let root = document.root();
        let Some(before) = token_before(&root, completions.range.start())
            .filter(|token| matches!(token.kind(), SyntaxKind::L_PAREN | SyntaxKind::COMMA))
        else {
            return;
        };
        let Some(list) = argument_list(&before) else {
            return;
        };
        let Some(create) =
            (list.syntax().parent()).and_then(|call| self.called_member(document, &call))
        else {
            return;
        };
        let in_aggregate = document
            .model()
            .place_at(before.text_range().start())
            .is_some_and(|place| place.aggregates);
        let parameters = sql_parameters(&create, &list, before.text_range().end(), in_aggregate);
        let labels: Vec<(String, CompletionKind)> = (completions.items.iter())
            .map(|item| (item.label.to_lowercase(), item.kind))
            .collect();
        let parameters: Vec<CompletionItem> = (parameters.into_iter())
            .filter(|item| !labels.contains(&(item.label.to_lowercase(), item.kind)))
            .collect();
        merge(completions, parameters);
    }

    /// The names of the member `member` of the module at `module`, by file in the order of the
    /// paths: its name and its uses in its module, and each qualified name of it in the files
    /// that import the module.
    pub(crate) fn member_references(
        &self,
        module: &str,
        member: &Member,
    ) -> BTreeMap<String, Vec<ProjectReference>> {
        let mut found: BTreeMap<String, Vec<ProjectReference>> = BTreeMap::new();
        if let Some(document) = self.document(module) {
            let mut names = vec![ProjectReference {
                path: module.to_string(),
                range: member.range,
                definition: true,
            }];
            names.extend(
                local_uses(document, member)
                    .into_iter()
                    .map(|range| ProjectReference {
                        path: module.to_string(),
                        range,
                        definition: false,
                    }),
            );
            found.insert(module.to_string(), names);
        }
        for path in self.files().map(str::to_string).collect::<Vec<_>>() {
            let Some(document) = self.document(&path) else {
                continue;
            };
            // A name that an import's alias gives is a name of the alias, not of the member.
            let uses: Vec<ProjectReference> = (self.qualified_names(document).into_iter())
                .filter(|qualified| {
                    qualified.own_name()
                        && self
                            .public_member(qualified)
                            .is_some_and(|(reached, other)| {
                                reached == module && other.range == member.range
                            })
                })
                .map(|qualified| ProjectReference {
                    path: path.clone(),
                    range: qualified.member,
                    definition: false,
                })
                .collect();
            if !uses.is_empty() {
                found.entry(path).or_default().extend(uses);
            }
        }
        for references in found.values_mut() {
            references.sort_by_key(|reference| reference.range.start());
            references.dedup_by_key(|reference| reference.range);
        }
        found
    }

    /// The range of a member's name or of a qualifier at `offset` in the file at `path`, which a
    /// rename changes.
    pub(crate) fn member_rename_range(&self, path: &str, offset: Offset) -> Option<TextRange> {
        let found = self.member_at(path, offset)?;
        Some(match found.at {
            Some((qualified, Part::Member)) => qualified.member,
            Some((qualified, Part::Qualifier)) => qualified.qualifier?.0,
            None => found.member.range,
        })
    }

    /// The edits that rename the member or the qualifier at `offset` in the file at `path` to
    /// `name`, by file: a member's name in its module, its uses there, and each qualified name
    /// of it, or a qualifier's alias in its import, added after the module's path when the
    /// import has none, and its uses in its file. A name that another member of the module has
    /// is an error.
    pub(crate) fn member_edits(
        &self,
        path: &str,
        offset: Offset,
        name: &str,
    ) -> Option<Result<BTreeMap<String, Vec<TextEdit>>, String>> {
        let found = self.member_at(path, offset)?;
        Some(self.rename_found(path, found, name))
    }

    fn rename_found(
        &self,
        path: &str,
        found: Found,
        name: &str,
    ) -> Result<BTreeMap<String, Vec<TextEdit>>, String> {
        check_name(name)?;
        let replacement = quote(name);
        if let Some((Some((_, import)), Part::Qualifier)) =
            (found.at.as_ref()).map(|(qualified, part)| (&qualified.qualifier, *part))
        {
            let document = self.document(path).expect("the file of the qualifier");
            let mut edits = match import.alias().and_then(|alias| alias.name()) {
                Some(alias) => vec![TextEdit::new(trimmed(alias.syntax()), replacement.clone())],
                None => {
                    let path = import.path().ok_or("The import names no module")?;
                    let end = trimmed(path.syntax()).end();
                    vec![TextEdit::new(
                        TextRange::empty(end),
                        format!(" AS {replacement}"),
                    )]
                }
            };
            let start = import.syntax().text_range().start();
            edits.extend(
                (self.qualified_names(document).into_iter())
                    .filter_map(|other| other.qualifier)
                    .filter(|(_, other)| other.syntax().text_range().start() == start)
                    .map(|(qualifier, _)| TextEdit::new(qualifier, replacement.clone())),
            );
            edits.sort_by_key(|e| e.range.start());
            edits.dedup_by_key(|e| e.range);
            return Ok(BTreeMap::from([(path.to_string(), edits)]));
        }
        // A name that an import's alias gives: the alias and its names in its file.
        if let Some((qualified, Part::Member)) = found.at.as_ref().filter(|(q, _)| !q.own_name()) {
            let document = self.document(path).expect("the file of the name");
            if qualified.qualifier.is_some() {
                return Err("Rename the re-export in its defining module".into());
            }
            let (import, alias) = imports(&document.root())
                .into_iter()
                .filter(|import| import.star().is_none())
                .find_map(|import| {
                    let alias = import.alias()?.name()?;
                    if !self
                        .import_exports(&import)
                        .iter()
                        .any(|e| e.item == qualified.reaches && e.is_type == qualified.is_type)
                    {
                        return None;
                    }
                    alias
                        .text()?
                        .eq_ignore_ascii_case(&qualified.name)
                        .then_some((import, alias))
                })
                .ok_or("The import of the alias is not in the file")?;
            if self
                .import_exports(&import)
                .iter()
                .any(|e| e.is_type != qualified.is_type)
            {
                return Err("This import binds both a type and another member. Qualify the references before renaming.".into());
            }
            let mut edits = vec![TextEdit::new(trimmed(alias.syntax()), replacement.clone())];
            edits.extend(
                (self.qualified_names(document).into_iter())
                    .filter(|other| {
                        other.qualifier.is_none()
                            && other.is_type == qualified.is_type
                            && other.reaches == qualified.reaches
                            && same_path(&other.schema, &qualified.schema)
                            && other.name.eq_ignore_ascii_case(&qualified.name)
                    })
                    .map(|other| TextEdit::new(other.member, replacement.clone())),
            );
            return Ok(BTreeMap::from([(path.to_string(), edits)]));
        }
        let module = self.document(&found.module).expect("the module's file");
        let collision = (module_members(&module.root()).into_iter()).find(|other| {
            matches!(other.statement, Statement::Type(_))
                == matches!(found.member.statement, Statement::Type(_))
                && other.range != found.member.range
                && other.matches(&found.member.schema, name)
        });
        if let Some(other) = collision {
            let kind = match other.statement {
                Statement::Function(_) => "function",
                Statement::Component(create) if create.is_tool() => "tool",
                Statement::Component(_) => "component",
                Statement::Type(_) => "type",
                Statement::Constant(_) => "constant",
                Statement::Relation(..) => "relation",
            };
            return Err(format!(
                "The module `{}` has a {kind} `{}` already",
                self.module_names(&found.module).unwrap_or_default(),
                other.name
            ));
        }
        let references = self.member_references(&found.module, &found.member);
        for (file, uses) in &references {
            if let Some(document) = self.document(file) {
                let names = self.qualified_names(document);
                if uses.iter().any(|u| {
                    names.iter().any(|other| {
                        other.member == u.range
                            && other.is_type != matches!(found.member.statement, Statement::Type(_))
                    })
                }) {
                    return Err("This import binds both a type and another member. Qualify the references before renaming.".into());
                }
            }
        }
        Ok((references.into_iter())
            .map(|(path, references)| {
                let edits = (references.into_iter())
                    .map(|reference| TextEdit::new(reference.range, replacement.clone()))
                    .collect();
                (path, edits)
            })
            .collect())
    }
}
