use avenger_sql_js_functions::{Body, Definition, Kind, Source, EXPORTS};
use oxc_allocator::Allocator;
use oxc_ast::{ast::*, AstKind};
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::{GetSpan, SourceType};
use std::collections::HashSet;

#[derive(Debug)]
pub struct Problem {
    pub offset: usize,
    pub message: String,
}

/// Return the declared requests that have no static reference.
pub fn check(def: &Definition) -> Result<Vec<String>, Problem> {
    inspect(def).map(|(_, unused)| unused)
}

/// Return the checked module for execution or publication. For pending
/// libraries this is the virtual ESM entry for the bundler.
pub fn entry(def: &Definition) -> Result<String, Problem> {
    inspect(def).map(|(entry, _)| entry)
}

fn inspect(def: &Definition) -> Result<(String, Vec<String>), Problem> {
    def.validate().map_err(|e| Problem {
        offset: 0,
        message: e.to_string(),
    })?;
    // An inline table implementation can declare its own default export.
    // Look at syntax so that strings and comments never switch modes.
    let module = match (&def.source, &def.origin) {
        (Body::Text(text), Source::Inline | Source::Pending(_)) if def.kind == Kind::Table => {
            let allocator = Allocator::default();
            let parsed = Parser::new(&allocator, text, SourceType::mjs()).parse();
            parsed
                .program
                .body
                .iter()
                .any(Statement::is_module_declaration)
                .then(|| (text.clone(), 0))
        }
        _ => None,
    };
    let (source, prefix) = module
        .or_else(|| def.module_source())
        .ok_or_else(|| Problem {
            offset: 0,
            message: "Missing JavaScript source".into(),
        })?;
    let problem = |at: usize, msg: &str| Problem {
        offset: at.saturating_sub(prefix).min(def.source.byte_len()),
        message: msg.into(),
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &source, SourceType::mjs()).parse();
    if let Some(e) = parsed.diagnostics.first() {
        return Err(problem(
            e.labels.first().map_or(0, |l| l.offset() as usize),
            &e.message,
        ));
    }
    let program = &parsed.program;
    let checked = SemanticBuilder::new_compiler()
        .with_build_nodes(true)
        .build(program);
    if let Some(e) = checked.diagnostics.first() {
        return Err(problem(
            e.labels.first().map_or(0, |l| l.offset() as usize),
            &e.message,
        ));
    }
    for node in checked.semantic.nodes().iter() {
        let unsupported = match node.kind() {
            AstKind::ImportMeta(_) => {
                return Err(problem(
                    node.span().start as usize,
                    "import.meta is unavailable in published functions",
                ))
            }
            AstKind::ImportDeclaration(_)
            | AstKind::ImportExpression(_)
            | AstKind::AwaitExpression(_) => true,
            AstKind::ForOfStatement(stmt) => stmt.r#await,
            AstKind::VariableDeclaration(decl) => decl.kind == VariableDeclarationKind::AwaitUsing,
            AstKind::Function(f) => f.r#async,
            AstKind::ArrowFunctionExpression(f) => f.r#async,
            _ => false,
        };
        if unsupported {
            return Err(problem(
                node.span().start as usize,
                "JavaScript functions cannot import modules or use async functions or await",
            ));
        }
    }
    // A library may initialize lookup tables or caches at module scope.
    // Check the function interface without evaluating those initializers.
    let mut functions = HashSet::<String>::new();
    let mut exports = Vec::<(String, String)>::new();
    let invalid = |at| problem(at, "Expected local synchronous function exports");
    if prefix != 0
        && (program.body.len() != 1 || program.body[0].span().end as usize != source.len())
    {
        return Err(invalid(0));
    }
    for stmt in &program.body {
        let at = stmt.span().start as usize;
        let mut register = |f: &Function, export: Option<&str>| -> Result<(), Problem> {
            if f.r#async || f.generator {
                return Err(invalid(at));
            }
            let name = f.id.as_ref().map_or("default", |id| id.name.as_str());
            functions.insert(name.into());
            if let Some(label) = export {
                exports.push((
                    if label.is_empty() { name } else { label }.into(),
                    name.into(),
                ));
            }
            Ok(())
        };
        match stmt {
            Statement::FunctionDeclaration(f) if !f.generator => register(f, None)?,
            Statement::VariableDeclaration(v) => {
                for d in &v.declarations {
                    let Some(id) = d.id.get_binding_identifier() else {
                        continue;
                    };
                    if matches!(&d.init, Some(Expression::ArrowFunctionExpression(_)))
                        || matches!(&d.init, Some(Expression::FunctionExpression(f)) if !f.generator)
                    {
                        functions.insert(id.name.to_string());
                    }
                }
            }
            Statement::ExportDefaultDeclaration(d) => match &d.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                    register(f, Some("default"))?
                }
                ExportDefaultDeclarationKind::Identifier(id) => {
                    exports.push(("default".into(), id.name.to_string()))
                }
                ExportDefaultDeclarationKind::ArrowFunctionExpression(f) if !f.r#async => {
                    functions.insert("default".into());
                    exports.push(("default".into(), "default".into()));
                }
                _ => return Err(invalid(at)),
            },
            Statement::ExportDeclaration(d) => {
                let Declaration::FunctionDeclaration(f) = &d.declaration else {
                    return Err(invalid(at));
                };
                register(f, Some(""))?
            }
            Statement::ExportNamedDeclaration(d) => {
                for spec in &d.specifiers {
                    exports.push((
                        spec.exported.name().to_string(),
                        spec.local.name().to_string(),
                    ))
                }
            }
            Statement::ExportFromDeclaration(_) | Statement::ExportAllDeclaration(_) => {
                return Err(invalid(at));
            }
            _ => {}
        }
    }
    // Modules may initialize caches, but the declared exports must stay fixed.
    let scopes = checked.semantic.scoping();
    for id in scopes.symbol_ids() {
        if scopes.symbol_scope_id(id) == scopes.root_scope_id()
            && exports
                .iter()
                .any(|(_, local)| local == scopes.symbol_name(id))
            && (scopes.symbol_is_mutated(id) || !scopes.symbol_redeclarations(id).is_empty())
        {
            return Err(invalid(scopes.symbol_span(id).start as usize));
        }
    }
    let expected: &[&str] = if def.kind == Kind::Aggregate {
        &EXPORTS
    } else {
        &["default"]
    };
    if exports.len() != expected.len()
        || !expected.iter().all(|e| {
            exports
                .iter()
                .any(|(name, local)| name == e && functions.contains(local))
        })
    {
        return Err(problem(
            0,
            &format!(
                "Expected synchronous function exports {}",
                expected.join(", ")
            ),
        ));
    }
    if let avenger_sql_js_functions::Source::Pending(requests) = &def.origin {
        return crate::libraries::lower(&checked.semantic, source.as_str(), requests).map_err(
            |mut e| {
                e.offset = e.offset.saturating_sub(prefix).min(def.source.byte_len());
                e
            },
        );
    }
    drop(checked);
    Ok((source, Vec::new()))
}
