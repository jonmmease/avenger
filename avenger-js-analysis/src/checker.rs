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

pub fn check(def: &Definition) -> Result<(), Problem> {
    def.validate().map_err(|e| Problem {
        offset: 0,
        message: e.to_string(),
    })?;
    let (source, prefix) = def.module_source();
    let problem = |at: usize, msg: &str| Problem {
        offset: at.saturating_sub(prefix).min(def.source.len()),
        message: msg.into(),
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &source, SourceType::mjs()).parse();
    if let Some(e) = parsed.errors.first() {
        return Err(problem(
            e.labels
                .as_ref()
                .and_then(|l| l.first())
                .map_or(0, |l| l.offset()),
            &e.message,
        ));
    }
    let program = &parsed.program;
    let checked = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .build(program);
    if let Some(e) = checked.errors.first() {
        return Err(problem(
            e.labels
                .as_ref()
                .and_then(|l| l.first())
                .map_or(0, |l| l.offset()),
            &e.message,
        ));
    }
    let semantic = checked.semantic;
    for node in semantic.nodes().iter() {
        if matches!(
            node.kind(),
            AstKind::ImportExpression(_) | AstKind::AwaitExpression(_)
        ) || matches!(node.kind(),AstKind::Function(f) if f.r#async)
            || matches!(node.kind(),AstKind::ArrowFunctionExpression(f) if f.r#async)
        {
            return Err(problem(
                node.span().start as usize,
                "JavaScript functions cannot import modules or use async functions or await",
            ));
        }
    }
    let scopes = semantic.scoping();
    for id in scopes.symbol_ids() {
        if scopes.symbol_scope_id(id) == scopes.root_scope_id() && scopes.symbol_is_mutated(id) {
            return Err(problem(
                scopes.symbol_span(id).start as usize,
                "Module bindings must be immutable",
            ));
        }
    }
    let mut functions = HashSet::<String>::new();
    let mut exports = Vec::<(String, String)>::new();
    let invalid = |at| {
        problem(
            at,
            "Expected synchronous functions, primitive constants and local exports only",
        )
    };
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
            Statement::EmptyStatement(_) => {}
            Statement::FunctionDeclaration(f) => register(f, None)?,
            Statement::VariableDeclaration(v) => {
                if v.kind != VariableDeclarationKind::Const {
                    return Err(invalid(at));
                }
                for d in &v.declarations {
                    let Some(id) = d.id.get_binding_identifier() else {
                        return Err(invalid(at));
                    };
                    match &d.init {
                        Some(
                            Expression::BooleanLiteral(_)
                            | Expression::NullLiteral(_)
                            | Expression::StringLiteral(_)
                            | Expression::NumericLiteral(_)
                            | Expression::BigIntLiteral(_),
                        ) => {}
                        Some(Expression::ArrowFunctionExpression(f)) if !f.r#async => {
                            functions.insert(id.name.to_string());
                        }
                        Some(Expression::FunctionExpression(f)) if !f.r#async && !f.generator => {
                            functions.insert(id.name.to_string());
                        }
                        _ => return Err(invalid(at)),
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
            Statement::ExportNamedDeclaration(d) if d.source.is_none() => {
                if let Some(decl) = &d.declaration {
                    let Declaration::FunctionDeclaration(f) = decl else {
                        return Err(invalid(at));
                    };
                    register(f, Some(""))?
                }
                for spec in &d.specifiers {
                    exports.push((
                        spec.exported.name().to_string(),
                        spec.local.name().to_string(),
                    ))
                }
            }
            _ => return Err(invalid(at)),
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
    Ok(())
}

/// Build a lexical factory for one checked module. Only syntax nodes
/// representing exports are rewritten. No loader or eval is required.
pub fn factory(def: &Definition) -> Result<String, Problem> {
    check(def)?;
    let (source, _) = def.module_source();
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &source, SourceType::mjs()).parse();
    let mut body = String::new();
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
            Statement::ExportNamedDeclaration(d) => {
                if let Some(Declaration::FunctionDeclaration(f)) = &d.declaration {
                    body.push_str(slice(f.span()));
                    body.push_str("\n;");
                    let id = f.id.as_ref().ok_or_else(|| Problem {
                        offset: 0,
                        message: "Anonymous export".into(),
                    })?;
                    fields.push(format!("{}:{}", id.name, id.name));
                }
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
    if !parsed.errors.is_empty()
        || parsed.program.body.len() != 1
        || !SemanticBuilder::new()
            .with_check_syntax_error(true)
            .build(&parsed.program)
            .errors
            .is_empty()
    {
        return Err(Problem {
            offset: 0,
            message: "Invalid JavaScript publication wrapper".into(),
        });
    }
    Ok(factory)
}
