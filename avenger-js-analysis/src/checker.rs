use avenger_js::{Definition, Kind, EXPORTS};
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

/// Generate a virtual ESM entry from a checked inline declaration.
pub fn entry(def: &Definition) -> Result<String, Problem> {
    inspect(def).map(|(entry, _)| entry)
}

fn inspect(def: &Definition) -> Result<(String, Vec<String>), Problem> {
    def.validate().map_err(|e| Problem {
        offset: 0,
        message: e.to_string(),
    })?;
    let (source, prefix) = def.module_source().ok_or_else(|| Problem {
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
    // Only the exported bindings must stay fixed. A factory snapshots
    // their values, whereas ESM also supports live bindings.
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
    if let avenger_js::Source::Pending(requests) = &def.origin {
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

/// Build a lexical factory for one checked module. Only syntax nodes
/// representing exports are rewritten. No loader or eval is required.
pub fn factory(def: &Definition) -> Result<String, Problem> {
    if matches!(def.origin, avenger_js::Source::Pending(_)) {
        return Err(Problem {
            offset: 0,
            message: "Unresolved JavaScript libraries".into(),
        });
    }
    check(def)?;
    let (source, _) = def.module_source().ok_or_else(|| Problem {
        offset: 0,
        message: "Missing JavaScript source".into(),
    })?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &source, SourceType::mjs()).parse();
    // Keep the notices collected before bundling and any top-level legal
    // comments (esbuild can put them at the end). Statement slices below
    // already include their own internal comments.
    let mut body = String::new();
    let statements = &parsed.program.body;
    for comment in &parsed.program.comments {
        let i = statements.partition_point(|stmt| stmt.span().end <= comment.span.start);
        if statements
            .get(i)
            .is_some_and(|stmt| stmt.span().start < comment.span.end)
        {
            continue;
        }
        if comment.is_legal() || (i == 0 && matches!(def.origin, avenger_js::Source::Bundle)) {
            body.push_str(&source[comment.span.start as usize..comment.span.end as usize]);
            body.push('\n');
        }
    }
    let mut fields = Vec::new();
    for stmt in &parsed.program.body {
        let slice = |span: oxc_span::Span| &source[span.start as usize..span.end as usize];
        match stmt {
            Statement::ExportDefaultDeclaration(d) => {
                let text = slice(d.declaration.span());
                if let ExportDefaultDeclarationKind::FunctionDeclaration(f) = &d.declaration {
                    if let Some(id) = &f.id {
                        body.push_str(text);
                        body.push_str("\n;");
                        fields.push(format!("default:{}", id.name));
                        continue;
                    }
                }
                fields.push(format!("default:({text}\n)"));
            }
            Statement::ExportDeclaration(d) => {
                if let Declaration::FunctionDeclaration(f) = &d.declaration {
                    body.push_str(slice(f.span()));
                    body.push_str("\n;");
                    let id = f.id.as_ref().ok_or_else(|| Problem {
                        offset: 0,
                        message: "Anonymous export".into(),
                    })?;
                    fields.push(format!("{}:{}", id.name, id.name));
                }
            }
            Statement::ExportNamedDeclaration(d) => {
                for spec in &d.specifiers {
                    fields.push(format!("{}:{}", spec.exported.name(), spec.local.name()));
                }
            }
            _ => {
                body.push_str(slice(stmt.span()));
                body.push_str("\n;");
            }
        }
    }
    let factory = format!(
        "(function(){{\"use strict\";\n{body}\nreturn {{{}}};\n}})",
        fields.join(",")
    );
    let parsed = Parser::new(&allocator, &factory, SourceType::cjs()).parse();
    if !parsed.diagnostics.is_empty()
        || parsed.program.body.len() != 1
        || !SemanticBuilder::new_compiler()
            .build(&parsed.program)
            .diagnostics
            .is_empty()
    {
        return Err(Problem {
            offset: 0,
            message: "Invalid JavaScript publication wrapper".into(),
        });
    }
    Ok(factory)
}
