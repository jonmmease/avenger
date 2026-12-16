use avenger_js::{Body, Definition, Kind, Source, EXPORTS};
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

/// Check the source and return the module used by the engine and publisher.
/// Pending libraries produce a virtual entry for the bundler.
pub fn entry(def: &Definition) -> Result<String, Problem> {
    inspect(def).map(|(entry, _)| entry)
}

fn inspect(def: &Definition) -> Result<(String, Vec<String>), Problem> {
    def.validate().map_err(|e| Problem {
        offset: 0,
        message: e.to_string(),
    })?;
    let Body::Text(text) = &def.source else {
        return Err(Problem {
            offset: 0,
            message: "Missing JavaScript source".into(),
        });
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, text, SourceType::mjs()).parse();
    // Let the parser distinguish module declarations from comments and strings.
    // Only the wrapped parse reports diagnostics for a function body.
    let wrapped;
    let (source, prefix, parsed) = if matches!(def.origin, Source::Inline | Source::Pending(_))
        && def.kind != Kind::Aggregate
        && !parsed.module_record.has_module_syntax
    {
        let args = def
            .params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let prefix = format!("export default function({args}){{\n");
        wrapped = format!("{prefix}{text}\n}}");
        let body = Parser::new(&allocator, &wrapped, SourceType::mjs()).parse();
        (wrapped.as_str(), prefix.len(), body)
    } else {
        (text.as_str(), 0, parsed)
    };
    let problem = |at: usize, msg: &str| Problem {
        offset: at.saturating_sub(prefix).min(def.source.byte_len()),
        message: msg.into(),
    };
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
            AstKind::ImportDeclaration(_) | AstKind::ImportExpression(_) => {
                return Err(problem(
                    node.span().start as usize,
                    "JavaScript functions cannot import modules",
                ));
            }
            AstKind::AwaitExpression(_) => true,
            AstKind::ForOfStatement(stmt) => stmt.r#await,
            AstKind::VariableDeclaration(decl) => decl.kind == VariableDeclarationKind::AwaitUsing,
            AstKind::Function(f) => f.r#async,
            AstKind::ArrowFunctionExpression(f) => f.r#async,
            _ => false,
        };
        if prefix != 0 && unsupported {
            return Err(problem(
                node.span().start as usize,
                "Use a module with a synchronous default export for asynchronous setup",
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
            Statement::FunctionDeclaration(f) if !f.generator && !f.r#async => register(f, None)?,
            Statement::VariableDeclaration(v) => {
                for d in &v.declarations {
                    let Some(id) = d.id.get_binding_identifier() else {
                        continue;
                    };
                    if matches!(&d.init, Some(Expression::ArrowFunctionExpression(f)) if !f.r#async)
                        || matches!(&d.init, Some(Expression::FunctionExpression(f)) if !f.generator && !f.r#async)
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
    if let Source::Pending(requests) = &def.origin {
        return crate::libraries::lower(&checked.semantic, source, requests).map_err(|mut e| {
            e.offset = e.offset.saturating_sub(prefix).min(def.source.byte_len());
            e
        });
    }
    drop(checked);
    Ok((source.to_owned(), Vec::new()))
}
