//! Hover: Markdown on the name, the call, or the value of a set at a cursor.

use avenger_sql::{
    analysis::{BracedDefaults, Column, Definition},
    data::options_description,
    library::{Function, FORM},
    types::field_name,
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxKind, SyntaxNode, TextRange,
};

use crate::{first_line, node_at, Document, Offset};

/// A short declaration can expand to many repeated copies of a child type.
pub(crate) fn alias_expansion(ty: &datafusion::arrow::datatypes::Field) -> String {
    first_line(&field_name(ty), 1024)
}

/// What an editor shows over a range of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hover {
    pub range: TextRange,
    pub markdown: String,
}

/// The longest text of a definition that a hover quotes, in characters.
const QUOTE: usize = 60;

/// The strings of a set that the hover of a parameter that takes constructors shows, before `…`.
/// Completion in the string lists them all.
pub(crate) const STRINGS: usize = 3;

impl Document {
    /// Markdown on what is at `offset`: a name that the analysis resolved, a string that a
    /// parameter takes as one value of a set, or in a module, an option, a schema, or a
    /// name that a statement defines.
    pub fn hover(&self, offset: Offset) -> Option<Hover> {
        let offset = self.clamp(offset);
        let model = &self.model();
        let root = self.root();
        if let Some(value) = (model.enum_values.iter()).find(|v| v.range.contains_inclusive(offset))
        {
            let function = call_node(&root, value.range)
                .and_then(|call| self.called(&call))
                .map(|called| called.function);
            let text = self.slice(value.range);
            let mut markdown = format!("```googlesql\n{text}\n```\n\nA value of `{}`", value.param);
            if let Some(function) = function {
                if let Some(param) = function.param_named(&value.param) {
                    markdown.push_str(&format!(": {}", param.doc));
                }
                let values: Vec<String> = (function.values_of(&value.param).into_iter())
                    .map(|value| format!("'{value}'"))
                    .collect();
                if !values.is_empty() {
                    markdown.push_str(&format!("\n\nValues: {}", values.join(", ")));
                }
            }
            return Some(Hover {
                range: value.range,
                markdown,
            });
        }
        if let Some(hover) = self.argument_name(&root, offset) {
            return Some(hover);
        }
        if let Some(hover) = self.lod_scope_hover(&root, offset) {
            return Some(hover);
        }
        if let Some(hover) = self.braced_field_hover(&root, model, offset) {
            return Some(hover);
        }
        if let Some((range, markdown)) = self.data_hover(&root, offset) {
            return Some(Hover { range, markdown });
        }
        let Some(name) = model.name_at(offset) else {
            // A read of a table that this script defines, which the analysis leaves unresolved
            // while the table has no schema, as a chart's own table before its files are read.
            let table = self.table_at(offset)?;
            let markdown = crate::data::table_hover(self.definitions(), table.own?, self.role);
            return Some(Hover {
                range: table.range,
                markdown,
            });
        };
        // A constructor of a chart's option, by the name that its place gives it.
        if let Some(constructor) = (model.constructors.iter()).rfind(|c| c.range == name.range) {
            let function = self.library.constructor(&constructor.constructor)?;
            let written = self.slice(name.range);
            return Some(Hover {
                range: name.range,
                markdown: constructor_hover(function, written, &constructor.place),
            });
        }
        let markdown = match &name.definition {
            Definition::Column(column) => self.column(column),
            Definition::RangeVariable { name: var, .. } => {
                let columns = (model.operator_at(offset).into_iter())
                    .flat_map(|scope| &scope.range_variables)
                    .find(|range_variable| range_variable.name.eq_ignore_ascii_case(var))
                    .map(|range_variable| columns(&range_variable.columns))
                    .unwrap_or_default();
                format!("```googlesql\n{var}\n```\n\nA range variable of the columns:\n\n{columns}")
            }
            Definition::Field { name, ty } => {
                format!(
                    "```googlesql\n{}\n```\n\nA field of a struct.",
                    typed(name, ty.as_ref().map(field_name))
                )
            }
            Definition::TypeAlias {
                ty,
                template,
                expansion,
                defaults,
                description,
                ..
            } => {
                let written = self.slice(name.range);
                if let Some(template) = template {
                    let mut text = format!(
                        "```googlesql\nTYPE {written}{} AS {}\n```",
                        template.parameters,
                        first_line(&template.body.to_string(), 1024)
                    );
                    if let Some(actual) = expansion
                        .as_ref()
                        .map(|t| first_line(&t.to_string(), 1024))
                        .or_else(|| ty.as_ref().map(alias_expansion))
                    {
                        text.push_str(&format!("\n\nExpands to `{actual}`."));
                    }
                    describe(&mut text, description.as_deref());
                    let docs = defaults.as_deref().unwrap_or(&template.defaults);
                    append_struct_default_notes(&mut text, docs);
                    return Some(Hover {
                        range: name.range,
                        markdown: text,
                    });
                }
                let expansion = ty
                    .as_ref()
                    .map(alias_expansion)
                    .unwrap_or_else(|| "?".into());
                let written = self.slice(name.range);
                let mut text = format!("```googlesql\nTYPE {written} AS {expansion}\n```");
                describe(&mut text, description.as_deref());
                if let Some(docs) = defaults.as_deref() {
                    append_struct_default_notes(&mut text, docs);
                }
                text
            }
            Definition::TypeParameter { declaration, .. } => {
                format!("```googlesql\n{declaration}\n```\n\nA type parameter of this declaration.")
            }
            Definition::Table { names } => self.table_read_hover(names, offset)?,
            Definition::Query { name, definition } => {
                if let Some(stream) = self
                    .analysis()
                    .and_then(|a| a.streams.iter().find(|s| s.name.eq_ignore_ascii_case(name)))
                {
                    let kind = match stream.source {
                        avenger_streaming::declaration::StreamSource::Writable => "writable stream",
                        avenger_streaming::declaration::StreamSource::Derived => "derived stream",
                        avenger_streaming::declaration::StreamSource::Changes => "change stream",
                    };
                    let cols: Vec<String> = stream
                        .schema
                        .fields()
                        .iter()
                        .map(|f| format!("- `{}`: `{}`", f.name(), field_name(f)))
                        .collect();
                    let body = if cols.is_empty() {
                        String::new()
                    } else {
                        format!("\n\nColumns:\n\n{}", cols.join("\n"))
                    };
                    format!("```googlesql\nSTREAM {name}\n```\n\nA {kind}.{body}")
                } else {
                    let columns = (definition.and_then(|range| self.query_columns(&root, range)))
                        .map(|output| format!("\n\nA query of the columns:\n\n{}", columns(output)))
                        .unwrap_or_default();
                    format!("```googlesql\n{name}\n```{columns}")
                }
            }
            Definition::Variable {
                name,
                ty,
                description,
                ..
            } => {
                let mut markdown = match ty {
                    Some(ty) => {
                        format!("```googlesql\nDECLARE {name} {}\n```", field_name(ty))
                    }
                    None => format!("```googlesql\nDECLARE {name}\n```"),
                };
                describe(&mut markdown, description.as_deref());
                markdown
            }
            Definition::Selection {
                name,
                resolution,
                description,
                ..
            } => {
                let resolution = avenger_sql::analysis::resolution_name(*resolution);
                let mut markdown = format!(
                    "```googlesql\nDECLARE {name} SELECTION OPTIONS (resolution = '{resolution}')\n```"
                );
                describe(&mut markdown, description.as_deref());
                markdown.push_str(&format!(
                    "\n\nTools and SQL `SET` statements write this selection. Use `WHERE {name}` to keep matching rows."
                ));
                markdown
            }
            Definition::Module { names, description } => {
                let mut markdown = format!("```googlesql\nMODULE {}\n```", names.join("."));
                describe(&mut markdown, description.as_deref());
                markdown
            }
            Definition::Constant {
                names,
                ty,
                description,
                ..
            } => {
                let path = names.join(".");
                let mut markdown = format!(
                    "```googlesql\n{}\n```",
                    typed(&path, ty.as_ref().map(field_name))
                );
                describe(&mut markdown, description.as_deref());
                markdown.push_str("\n\nA constant of a module.");
                markdown
            }
            Definition::Function {
                name: function_name,
                definition,
                description,
                mark_window,
                mark_title,
                item,
                ..
            } => {
                let library_function = self.library.get(function_name).or_else(|| {
                    item.as_ref()
                        .and_then(|item| self.library.standard_builtin(&item.module, &item.name))
                });
                match (definition, library_function) {
                    (Some(definition), _) => {
                        let create = node_at(&root, *definition, SyntaxKind::PATH)
                            .and_then(|path| path.parent())
                            .and_then(ast::CreateFunctionStmt::cast);
                        if let (Some(create), Some(range)) =
                            (&create, call_range(&root, name.range))
                        {
                            let mut markdown = crate::signature::Header::from(create)
                                .hover(self.slice(name.range), model.call_at(range));
                            if mark_window.is_some() || mark_title.is_some() {
                                markdown.push_str("\n\n");
                            }
                            mark_notes(
                                &mut markdown,
                                mark_window.as_deref(),
                                mark_title.as_deref(),
                            );
                            return Some(Hover {
                                range: name.range,
                                markdown,
                            });
                        }
                        let header = (create.as_ref())
                            .map(create_header)
                            .unwrap_or_else(|| function_name.clone());
                        let mut markdown = format!("```googlesql\n{header}\n```");
                        describe(&mut markdown, description.as_deref());
                        if let Some(create) = &create {
                            parameter_notes(&mut markdown, create);
                        }
                        markdown.push_str("\n\nA temporary function.");
                        mark_notes(&mut markdown, mark_window.as_deref(), mark_title.as_deref());
                        markdown
                    }
                    (None, Some(function)) => {
                        let written = self.slice(name.range);
                        let call = call_range(&root, name.range).and_then(|r| model.call_at(r));
                        let mut resolved = String::new();
                        if let Some(form) = call
                            .and_then(|c| c.index)
                            .and_then(|i| function.forms.get(i))
                        {
                            let params = form
                                .signature
                                .args
                                .iter()
                                .map(|a| a.param.clone())
                                .collect::<Vec<_>>();
                            if function.forms.len() > 1 || !form.signature.vars.is_empty() {
                                let label = form.signature.render(written);
                                resolved = crate::signature::resolved_label(
                                    written,
                                    call,
                                    &params,
                                    if function.forms.len() > 1 { "" } else { &label },
                                    false,
                                );
                            }
                        }
                        if let Some(avenger_sql::analysis::CallSignature::Specialized(label)) =
                            call.map(|c| &c.form)
                        {
                            resolved = format!("\n\nResolved as `{label}`");
                        }
                        if matches!(
                            function.family,
                            avenger_sql::library::Family::Mark
                                | avenger_sql::library::Family::Composition
                        ) {
                            resolved.clear();
                        }
                        brief(function, written, &resolved)
                    }
                    (None, None) => {
                        let mut markdown = format!("```googlesql\n{function_name}\n```");
                        describe(&mut markdown, description.as_deref());
                        markdown.push_str("\n\nA function of a module.");
                        mark_notes(&mut markdown, mark_window.as_deref(), mark_title.as_deref());
                        markdown
                    }
                }
            }
            Definition::Component {
                name: component_name,
                kind,
                definition,
                description,
                ..
            } => {
                let create = (definition.as_ref())
                    .and_then(|definition| node_at(&root, *definition, SyntaxKind::PATH))
                    .and_then(|path| path.parent())
                    .and_then(ast::CreateComponentStmt::cast);
                if let (Some(create), Some(range)) = (&create, call_range(&root, name.range)) {
                    return Some(Hover {
                        range: name.range,
                        markdown: crate::signature::Header::from(create)
                            .hover(self.slice(name.range), model.call_at(range)),
                    });
                }
                let header = (create.as_ref())
                    .and_then(component_header)
                    .unwrap_or_else(|| component_name.clone());
                let mut markdown = format!("```googlesql\n{header}\n```");
                describe(&mut markdown, description.as_deref());
                let kind = kind.noun();
                let where_from = if definition.is_some() {
                    "the script"
                } else {
                    "a module"
                };
                markdown.push_str(&format!(
                    "\n\nA {kind} of {where_from}, whose call shows an instance of it."
                ));
                markdown
            }
        };
        Some(Hover {
            range: name.range,
            markdown,
        })
    }

    /// The parameter of the named argument whose name is at `offset`, in a call of a function of
    /// the library: its form, as the function's form writes it, or the forms of a parameter that
    /// takes constructors in place of its type, its documentation, and the constructors of the
    /// parts of its target.
    fn argument_name(&self, root: &SyntaxNode, offset: Offset) -> Option<Hover> {
        // The named argument whose name holds the offset, not an argument whose value holds the
        // call of the name, as at the start of `title` in `x => x(a, title => ...)`.
        let holds = |named: &ast::Argument| {
            (named.label())
                .is_some_and(|name| name.syntax().text_range().contains_inclusive(offset))
        };
        let named = (root.token_at_offset(offset))
            .flat_map(|token| token.parent_ancestors())
            .filter_map(ast::Argument::cast)
            .find(holds)?;
        let name_ref = named.label()?;
        let range = name_ref.syntax().text_range();
        let param = name_ref.text()?;
        let call = named.syntax().parent()?.parent()?;
        if let Some(info) = self
            .signature_help(offset)
            .and_then(|help| help.signatures.into_iter().nth(help.active_signature))
        {
            let called = self.called(&call);
            if called.is_none()
                || (called.is_some_and(|c| c.fills.is_none())
                    && crate::signature::temporary_header(root, &callee(&call)?, offset).is_some())
            {
                return parameter_hover(info, range);
            }
        }
        let called = self.called(&call)?;
        let function = called.function;
        let resolved = (self.model().calls.iter())
            .rfind(|form| form.range == call.text_range())
            .and_then(|form| form.index);
        let takes = |form: &avenger_sql::library::Form| {
            (form.signature.args.iter()).position(|arg| arg.param.eq_ignore_ascii_case(&param))
        };
        let (index, arg) =
            match resolved.and_then(|index| Some((index, takes(&function.forms[index])?))) {
                Some(found) => found,
                None => (function.forms.iter())
                    .enumerate()
                    .find_map(|(index, form)| Some((index, takes(form)?)))?,
            };
        let label = function.signatures_named(&called.name).swap_remove(index);
        let named = function.param_named(&param);
        let forms = named.and_then(|param| param.forms(Some(STRINGS)));
        let lines = match &forms {
            Some(forms) => forms.lines.join("\n"),
            None => label.text[label.args[arg].clone()].to_string(),
        };
        let mut markdown = format!(
            "```googlesql\n{lines}\n```\n\nA parameter of `{}`",
            called.name
        );
        if let Some(param) = named {
            markdown.push_str(&format!(": {}", param.doc));
            if param.takes.markup {
                markdown.push_str("\n\nIts strings are Typst markup.");
            }
        }
        if let Some(groups) = forms.and_then(|forms| forms.groups()) {
            markdown.push_str(&format!("\n\n{groups}"));
        }
        Some(Hover { range, markdown })
    }

    /// Hover info for a field key inside a braced constructor (`{ size: 10.0 }`), reusing
    /// completion's recorded shape and union-narrowing logic so defaults, auto-filled literals,
    /// and `OPTIONS (description = '...')` match completion popups. Passes `None` for
    /// `exclude_offset` so hovering a union discriminant key still narrows to its active variant.
    fn braced_field_hover(
        &self,
        root: &SyntaxNode,
        model: &avenger_sql::analysis::Model,
        offset: Offset,
    ) -> Option<Hover> {
        let field = root
            .token_at_offset(offset)
            .flat_map(|token| token.parent_ancestors())
            .filter_map(ast::BracedField::cast)
            .find(|field| {
                field
                    .name()
                    .is_some_and(|name| name.range().contains_inclusive(offset))
            })?;
        let key = field.name()?;
        let key_range = key.range();
        let key_name = key.text()?;
        let fields = field.syntax().parent().and_then(ast::BracedFields::cast)?;
        let shape = crate::completion::constructor_shape(&fields, model, None)?;
        let info = shape
            .into_iter()
            .find(|f| f.name.eq_ignore_ascii_case(&key_name))?;
        let header = if info.auto_filled {
            format!("{}: {} (auto-filled)", info.name, info.ty)
        } else if let Some(default) = &info.default {
            format!("{}: {} DEFAULT {default}", info.name, info.ty)
        } else {
            format!("{}: {}", info.name, info.ty)
        };
        let mut markdown = format!("```googlesql\n{header}\n```");
        describe(&mut markdown, info.description.as_deref());
        markdown.push_str("\n\nA field of a struct.");
        Some(Hover {
            range: key_range,
            markdown,
        })
    }

    fn lod_scope_hover(&self, root: &SyntaxNode, offset: Offset) -> Option<Hover> {
        let token = root
            .token_at_offset(offset)
            .find(|t| t.kind() == SyntaxKind::WORD)?;
        let scope = token.text().to_ascii_lowercase();
        if !matches!(scope.as_str(), "panel" | "position" | "series") {
            return None;
        }
        let (call_group_by, except) = crate::lod::owning_group_by_key(&token.parent()?)?;
        let ctx = crate::lod::context_for(self, &call_group_by)?;
        if !ctx.in_mark_channel {
            return None;
        }
        let written = token.text();
        let markdown = if ctx.colliding_scopes.contains(&scope) {
            format!(
                "```googlesql\n{written}\n```\n\nAmbiguous between the column `{written}` and the `{scope}` mark scope. Quote it as `` `{written}` `` to refer to the column."
            )
        } else if except {
            let excluded = ctx.excluded_keys(&scope);
            let body = if excluded.is_empty() {
                format!("Removes no keys from the mark's grouping set (`{scope}` is empty).")
            } else {
                let list = excluded
                    .iter()
                    .map(|k| format!("`{k}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Excludes {scope} keys: {list}")
            };
            format!("```googlesql\n{written}\n```\n\nA mark scope in `GROUP BY ALL EXCEPT (...)`. {body}")
        } else {
            let grain = ctx.allowlist_keys(&scope);
            let body = if grain.is_empty() {
                "Evaluates at grand total `()`.".to_string()
            } else {
                let list = grain
                    .iter()
                    .map(|k| format!("`{k}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Evaluates at grain: {list}")
            };
            format!("```googlesql\n{written}\n```\n\nA mark scope in inline `GROUP BY`. {body}")
        };
        Some(Hover {
            range: token.text_range(),
            markdown,
        })
    }

    fn column(&self, column: &Column) -> String {
        let ty = column.ty.as_ref().map(field_name);
        let mut markdown = format!("```googlesql\n{}\n```", typed(&column.name, ty));
        describe(&mut markdown, column.description.as_deref());
        if let Some(definition) = column.definition {
            let text = first_line(self.slice(definition), QUOTE);
            markdown.push_str(&format!("\n\nDefined by `{text}`"));
        }
        markdown
    }

    /// The output columns of the query that the pipe `WITH` name or the temporary table at
    /// `definition` names: those of its last operator. The alias of a recursive union names the
    /// rows of a run, which have the columns of the operator's input.
    fn query_columns(&self, root: &SyntaxNode, definition: TextRange) -> Option<&[Column]> {
        let query = match node_at(root, definition, SyntaxKind::NAME) {
            Some(name) => {
                let parent = name.parent()?;
                let union = (parent.parent())
                    .filter(|_| ast::Alias::can_cast(parent.kind()))
                    .and_then(ast::PipeRecursiveUnion::cast);
                if let Some(union) = union {
                    let range = union.syntax().text_range();
                    return (self.model().operators.iter())
                        .rfind(|scope| scope.range == range)
                        .map(|scope| scope.input.as_slice());
                }
                ast::NamedQuery::cast(parent)?.paren_query()?.query()?
            }
            None => {
                let path = node_at(root, definition, SyntaxKind::PATH)?;
                ast::CreateTableStmt::cast(path.parent()?)
                    .and_then(|c| c.query())
                    .or_else(|| ast::CreateViewStmt::cast(path.parent()?)?.query())?
            }
        };
        let last = match query.pipe_operators().last() {
            Some(operator) => operator.syntax().text_range(),
            None => match (query.from_clause(), query.paren_query()) {
                (Some(from), _) => from.syntax().text_range(),
                (None, Some(paren)) => paren.syntax().text_range(),
                (None, None) => return None,
            },
        };
        (self.model().operators.iter())
            .rfind(|scope| scope.range == last)
            .map(|scope| scope.output.as_slice())
    }
}

/// Adds `description`, the description of what a hover shows, as the paragraph after its code
/// block.
pub(crate) fn describe(markdown: &mut String, description: Option<&str>) {
    if let Some(description) = description {
        markdown.push_str(&format!("\n\n{description}"));
    }
}

fn code_span(text: &str) -> String {
    let mut max_run = 0;
    let mut run = 0;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(max_run + 1);
    if text.starts_with('`')
        || text.ends_with('`')
        || (text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty())
    {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn indent_desc(desc: &str) -> String {
    desc.replace('\n', "\n  ").replace("\n  \n", "\n\n")
}

fn collect_struct_default_notes(
    defaults: &BracedDefaults,
    prefix: &str,
    seen: &mut std::collections::HashSet<(String, Option<String>, Option<String>)>,
    notes: &mut Vec<String>,
) {
    match defaults {
        BracedDefaults::None => {}
        BracedDefaults::Array(inner) => collect_struct_default_notes(inner, prefix, seen, notes),
        BracedDefaults::Union(variants) => {
            for v in variants {
                collect_struct_default_notes(v, prefix, seen, notes);
            }
        }
        BracedDefaults::Struct(fields) => {
            for (name, doc, child) in fields {
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                if let Some(doc) = doc {
                    if doc.default.is_some() || doc.description.is_some() {
                        let key = (
                            path.to_ascii_lowercase(),
                            doc.default.clone(),
                            doc.description.clone(),
                        );
                        if seen.insert(key) {
                            let line = match (&doc.default, &doc.description) {
                                (Some(def), Some(desc)) => {
                                    format!(
                                        "+ `{path}` (default {}): {}",
                                        code_span(def),
                                        indent_desc(desc)
                                    )
                                }
                                (Some(def), None) => {
                                    format!("+ `{path}` (default {})", code_span(def))
                                }
                                (None, Some(desc)) => {
                                    format!("+ `{path}`: {}", indent_desc(desc))
                                }
                                (None, None) => unreachable!(),
                            };
                            notes.push(line);
                        }
                    }
                }
                collect_struct_default_notes(child, &path, seen, notes);
            }
        }
    }
}

fn append_struct_default_notes(markdown: &mut String, defaults: &BracedDefaults) {
    if defaults.is_none() {
        return;
    }
    let mut seen = std::collections::HashSet::new();
    let mut notes = Vec::new();
    collect_struct_default_notes(defaults, "", &mut seen, &mut notes);
    if !notes.is_empty() {
        markdown.push_str(&format!("\n\n{}", notes.join("\n")));
    }
}

/// `name: TYPE`, or `name` without a type.
pub(crate) fn typed(name: &str, ty: Option<String>) -> String {
    match ty {
        Some(ty) => format!("{name}: {ty}"),
        None => name.to_string(),
    }
}

/// A Markdown list of `columns` with their types.
fn columns(columns: &[Column]) -> String {
    (columns.iter())
        .filter(|column| !column.name.is_empty())
        .map(|column| match &column.ty {
            Some(ty) => format!("- `{}`: {}", column.name, field_name(ty)),
            None => format!("- `{}`", column.name),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The call whose arguments hold `range`.
fn call_node(root: &SyntaxNode, range: TextRange) -> Option<SyntaxNode> {
    let element = root.covering_element(range);
    let start = match element {
        avenger_sql_syntax::SyntaxElement::Node(node) => node,
        avenger_sql_syntax::SyntaxElement::Token(token) => token.parent()?,
    };
    start.ancestors().find_map(|node| match node.kind() {
        SyntaxKind::ARG_LIST => node.parent(),
        SyntaxKind::ARG => node.parent().filter(|n| n.kind() == SyntaxKind::CALL_EXPR),
        _ => None,
    })
}

/// The hover of the constructor `function` under the name `written`, which fills `place`: its
/// form under that name, or `name(...)` when the form is longer than [`FORM`], the place, and its
/// summary and description.
fn constructor_hover(function: &Function, written: &str, place: &str) -> String {
    let form = match function.signatures_named(written).into_iter().next() {
        Some(label) if label.text.chars().count() <= FORM => label.text,
        _ => format!("{written}(...)"),
    };
    let mut markdown = format!(
        "```googlesql\n{form}\n```\n\nBuilds {place}.\n\n{}",
        function.summary
    );
    if !function.description.is_empty() && function.description != function.summary {
        markdown.push_str(&format!("\n\n{}", function.description));
    }
    markdown
}

/// The hover of the library function `function`: its forms, or `name(...)` and its result when a
/// form is longer than [`FORM`], then `resolved`, its summary, its description, and its notes.
/// The reference of the library holds its parameters, clauses, and examples, and the hover of an
/// argument's name shows its parameter.
fn brief(function: &Function, written: &str, resolved: &str) -> String {
    let labels = function.signatures_named(written);
    let forms: Vec<String> = match labels
        .iter()
        .all(|label| label.text.chars().count() <= FORM)
    {
        true => labels.into_iter().map(|label| label.text).collect(),
        false => {
            let mut results: Vec<String> = (function.forms.iter())
                .map(|form| form.signature.result.to_string())
                .collect();
            let mut seen = std::collections::HashSet::new();
            results.retain(|ty| seen.insert(ty.clone()));
            vec![format!("{}(...) -> {}", written, results.join(" | "))]
        }
    };
    let mut markdown = format!(
        "```googlesql\n{}\n```{resolved}\n\n{}",
        forms.join("\n"),
        function.summary
    );
    if !function.description.is_empty() && function.description != function.summary {
        markdown.push_str(&format!("\n\n{}", function.description));
    }
    for note in &function.notes {
        markdown.push_str(&format!("\n\n**Note:** {note}"));
    }
    markdown
}

/// The name of the function that the call, table function source, or pipe `CALL` `node` calls,
/// without a `SAFE.` prefix.
pub(crate) fn callee(node: &SyntaxNode) -> Option<String> {
    let path = match node.kind() {
        SyntaxKind::CALL_EXPR => ast::CallExpr::cast(node.clone())?.path()?,
        SyntaxKind::TVF_SOURCE => ast::TvfSource::cast(node.clone())?.path()?,
        SyntaxKind::PIPE_CALL => ast::PipeCall::cast(node.clone())?.path()?,
        _ => return None,
    };
    let names = path.names()?;
    match names.as_slice() {
        [safe, name] if safe.eq_ignore_ascii_case("safe") => Some(name.clone()),
        _ => Some(names.join(".")),
    }
}

/// The range of the call whose function's name is at `range`.
fn call_range(root: &SyntaxNode, range: TextRange) -> Option<TextRange> {
    let path = node_at(root, range, SyntaxKind::PATH)?;
    let call = path.parent()?;
    matches!(
        call.kind(),
        SyntaxKind::CALL_EXPR | SyntaxKind::TVF_SOURCE | SyntaxKind::PIPE_CALL
    )
    .then(|| call.text_range())
}

/// The text of a `CREATE FUNCTION` before its body, on one line.
/// Adds to `markdown` what a call of a function of the script does in a mark's channel: the window
/// of a mark call, `mark_window`, that a call of a window function without `OVER` takes, and the
/// parameter, `mark_title`, whose argument titles a call.
fn mark_notes(markdown: &mut String, mark_window: Option<&str>, mark_title: Option<&str>) {
    if let Some(window) = mark_window {
        markdown.push_str(&format!(
            " In a mark's channel, a call without `OVER` takes `OVER {window}`."
        ));
    }
    if let Some(parameter) = mark_title {
        markdown.push_str(&format!(
            " In a mark's channel, its argument for `{parameter}` titles a call."
        ));
    }
}

/// The header of a component or tool: the text of its `CREATE` before its body, with its
/// whitespace collapsed.
pub(crate) fn component_header(create: &ast::CreateComponentStmt) -> Option<String> {
    let start = create.syntax().text_range().start();
    let end = create.component_body()?.syntax().text_range().start();
    let text = create.syntax().text().to_string();
    Some(crate::collapse(&text[..usize::from(end - start)]))
}

/// The text of a `CREATE FUNCTION` before its body, on one line.
pub(crate) fn create_header(create: &ast::CreateFunctionStmt) -> String {
    let text = create.syntax().to_string();
    let start = create.syntax().text_range().start();
    let offset = |at: Offset| usize::from(at - start);
    let end = (create.function_body())
        .map(|body| offset(body.syntax().text_range().start()))
        .unwrap_or(text.len());
    let Some(list) = create.param_list() else {
        return crate::collapse(&text[..end]);
    };
    // The parameters, each without its options, in one line.
    let range = list.syntax().text_range();
    let parameters: Vec<String> = list.parameters().map(|p| parameter_text(&p)).collect();
    let rest = crate::collapse(&text[offset(range.end()).min(end)..end]);
    let mut header = format!(
        "{}({})",
        crate::collapse(&text[..offset(range.start())]),
        parameters.join(", ")
    );
    if !rest.is_empty() {
        header.push(' ');
        header.push_str(&rest);
    }
    header
}

/// The text of `parameter` in one line, without its options, as a header of its function writes
/// it.
pub(crate) fn parameter_text(parameter: &ast::Parameter) -> String {
    let text = parameter.syntax().to_string();
    let end = (parameter.options())
        .map(|options| {
            usize::from(
                options.syntax().text_range().start() - parameter.syntax().text_range().start(),
            )
        })
        .unwrap_or(text.len());
    crate::collapse(&text[..end])
}

/// The documentation of `parameter` from its options: its description.
pub(crate) fn parameter_doc(parameter: &ast::Parameter) -> Option<String> {
    let options = parameter.options()?;
    options_description(&options)
}

/// The documentation of the parameters of `create` that have some, after `markdown`, as the
/// reference of the library lists the parameters of a function.
pub(crate) fn parameter_notes(markdown: &mut String, create: &ast::CreateFunctionStmt) {
    let notes: Vec<String> = (create.param_list().iter())
        .flat_map(|list| list.parameters())
        .filter_map(|parameter| {
            let name = parameter.name()?.text()?;
            let doc = parameter_doc(&parameter)?;
            let doc = doc.replace('\n', "\n  ").replace("\n  \n", "\n\n");
            Some(format!("+ `{name}`: {doc}"))
        })
        .collect();
    if !notes.is_empty() {
        markdown.push_str(&format!("\n\n{}", notes.join("\n")));
    }
}

pub(crate) fn parameter_hover(
    info: crate::signature::SignatureInfo,
    range: TextRange,
) -> Option<Hover> {
    let param = info.parameters.get(info.active_parameter?)?;
    let label = &info.label[param.range.clone()];
    let mut markdown = format!("```googlesql\n{label}\n```");
    describe(&mut markdown, param.documentation.as_deref());
    Some(Hover { range, markdown })
}
