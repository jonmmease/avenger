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
        && !parsed
            .program
            .body
            .iter()
            .any(Statement::is_module_declaration)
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
    let invalid = |at| problem(at, "Expected local synchronous function exports");
    if prefix != 0
        && (program.body.len() != 1 || program.body[0].span().end as usize != source.len())
    {
        return Err(invalid(0));
    }
    let scopes = checked.semantic.scoping();
    let fixed = |binding: &BindingIdentifier| {
        binding.symbol_id.get().is_some_and(|id| {
            !scopes.symbol_is_mutated(id) && scopes.symbol_redeclarations(id).is_empty()
        })
    };
    let synchronous = |f: &Function| !f.r#async && !f.generator && f.id.as_ref().is_none_or(fixed);
    // Function declarations are hoisted. Variable initializers run in source order.
    let mut functions = HashSet::new();
    for stmt in &program.body {
        if let Statement::FunctionDeclaration(f) = stmt {
            if synchronous(f) {
                if let Some(id) = &f.id {
                    functions.insert(id.name.as_str());
                }
            }
        }
    }
    let mut exports = Vec::new();
    for stmt in &program.body {
        let at = stmt.span().start as usize;
        match stmt {
            Statement::VariableDeclaration(v) => {
                for d in &v.declarations {
                    let Some(id) = d.id.get_binding_identifier() else {
                        continue;
                    };
                    let callable = match &d.init {
                        Some(Expression::ArrowFunctionExpression(f)) => !f.r#async,
                        Some(Expression::FunctionExpression(f)) => !f.generator && !f.r#async,
                        // Rolldown can emit an alias for a hoisted default export.
                        Some(Expression::Identifier(src)) => functions.contains(src.name.as_str()),
                        _ => false,
                    };
                    if callable && fixed(id) {
                        functions.insert(id.name.as_str());
                    }
                }
            }
            Statement::ExportDefaultDeclaration(d) => {
                // `export default f` reads f here. A named re-export of a local
                // binding can refer to a variable initialized later.
                let callable = match &d.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(f) => synchronous(f),
                    ExportDefaultDeclarationKind::Identifier(id) => {
                        functions.contains(id.name.as_str())
                    }
                    ExportDefaultDeclarationKind::ArrowFunctionExpression(f) => !f.r#async,
                    _ => false,
                };
                if !callable {
                    return Err(invalid(at));
                }
                exports.push(("default", None));
            }
            Statement::ExportDeclaration(d) => {
                let Declaration::FunctionDeclaration(f) = &d.declaration else {
                    return Err(invalid(at));
                };
                if !synchronous(f) {
                    return Err(invalid(at));
                }
                let id = f.id.as_ref().ok_or_else(|| invalid(at))?;
                exports.push((id.name.as_str(), None));
            }
            Statement::ExportNamedDeclaration(d) => {
                for spec in &d.specifiers {
                    exports.push((
                        spec.exported.name().as_str(),
                        Some(spec.local.name().as_str()),
                    ));
                }
            }
            Statement::ExportFromDeclaration(_) | Statement::ExportAllDeclaration(_) => {
                return Err(invalid(at));
            }
            _ => {}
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
                .any(|(name, local)| name == e && local.is_none_or(|id| functions.contains(id)))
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
