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
    #[derive(Clone, Copy, PartialEq)]
    enum Export {
        Function,
        Aggregate,
    }
    let mut bindings = std::collections::HashMap::new();
    let file = matches!(def.origin, Source::File { .. });
    for stmt in &program.body {
        let f = match stmt {
            Statement::FunctionDeclaration(f) => f,
            Statement::ExportDeclaration(d) => match &d.declaration {
                Declaration::FunctionDeclaration(f) => f,
                _ => continue,
            },
            _ => continue,
        };
        if let Some(id) = &f.id {
            if synchronous(f) {
                bindings.insert(id.name.as_str(), Export::Function);
            }
        }
    }
    // Named exports are live bindings. An export of a default expression
    // instead reads its value at that statement.
    let mut exports = Vec::new();
    for stmt in &program.body {
        let at = stmt.span().start as usize;
        let mut exported = false;
        let vars = match stmt {
            Statement::VariableDeclaration(v) => v,
            Statement::ExportDeclaration(d) => match &d.declaration {
                Declaration::FunctionDeclaration(f) => {
                    let id = f.id.as_ref().ok_or_else(|| invalid(at))?;
                    exports.push((id.name.as_str(), Some(id.name.as_str()), None));
                    continue;
                }
                Declaration::VariableDeclaration(v) if file => {
                    exported = true;
                    v
                }
                _ => return Err(invalid(at)),
            },
            Statement::ExportDefaultDeclaration(d) => {
                let value = match &d.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(f) if synchronous(f) => {
                        Some(Export::Function)
                    }
                    ExportDefaultDeclarationKind::Identifier(id) => {
                        bindings.get(id.name.as_str()).copied()
                    }
                    ExportDefaultDeclarationKind::ArrowFunctionExpression(f) if !f.r#async => {
                        Some(Export::Function)
                    }
                    _ => None,
                }
                .ok_or_else(|| invalid(at))?;
                exports.push(("default", None, Some(value)));
                continue;
            }
            Statement::ExportNamedDeclaration(d) => {
                for spec in &d.specifiers {
                    exports.push((
                        spec.exported.name().as_str(),
                        Some(spec.local.name().as_str()),
                        None,
                    ));
                }
                continue;
            }
            Statement::ExportFromDeclaration(_) | Statement::ExportAllDeclaration(_) => {
                return Err(invalid(at))
            }
            _ => continue,
        };
        for d in &vars.declarations {
            let Some(id) = d.id.get_binding_identifier() else {
                if exported {
                    return Err(invalid(at));
                }
                continue;
            };
            let value = |expr: &Expression| match expr {
                Expression::ArrowFunctionExpression(f) if !f.r#async => Some(Export::Function),
                Expression::FunctionExpression(f) if !f.generator && !f.r#async => {
                    Some(Export::Function)
                }
                Expression::Identifier(src) => bindings.get(src.name.as_str()).copied(),
                _ => None,
            };
            let shape = match &d.init {
                Some(Expression::ObjectExpression(obj)) if file => {
                    let mut keys = HashSet::new();
                    obj.properties
                        .iter()
                        .all(|prop| {
                            let ObjectPropertyKind::ObjectProperty(p) = prop else {
                                return false;
                            };
                            !p.computed
                                && p.kind == PropertyKind::Init
                                && value(&p.value) == Some(Export::Function)
                                && p.key.static_name().is_some_and(|key| {
                                    EXPORTS.contains(&key.as_ref()) && keys.insert(key)
                                })
                        })
                        .then_some(Export::Aggregate)
                        .filter(|_| keys.len() == EXPORTS.len())
                }
                other => other.as_ref().and_then(value),
            };
            if let Some(shape) = shape.filter(|_| fixed(id)) {
                bindings.insert(id.name.as_str(), shape);
            }
            if exported {
                exports.push((id.name.as_str(), Some(id.name.as_str()), None));
            }
        }
    }
    let exports = exports
        .into_iter()
        .map(|(name, local, shape)| {
            let shape = shape
                .or_else(|| local.and_then(|id| bindings.get(id).copied()))
                .ok_or_else(|| invalid(0))?;
            Ok((name, shape))
        })
        .collect::<Result<Vec<_>, Problem>>()?;
    let aggregate = def.kind == Kind::Aggregate;
    let expected: &[&str] = if let Some(name) = def.entry_point() {
        &[name]
    } else if aggregate {
        &EXPORTS
    } else {
        &["default"]
    };
    let shape = if aggregate && def.entry_point().is_some() {
        Export::Aggregate
    } else {
        Export::Function
    };
    if (!file && exports.len() != expected.len())
        || !expected
            .iter()
            .all(|name| exports.contains(&(*name, shape)))
    {
        let what = if shape == Export::Aggregate {
            "aggregate object with initialState, update, merge and finalize"
        } else {
            "synchronous function exports"
        };
        return Err(problem(
            0,
            &format!("Expected {what} {}", expected.join(", ")),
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
