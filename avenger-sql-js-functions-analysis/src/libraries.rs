//! Lower the reserved libraries binding to ordinary static imports. Use
//! syntax spans so comments and strings cannot introduce dependencies.
use crate::Problem;
use oxc_ast::{ast::*, AstKind};
use oxc_semantic::Semantic;
use oxc_span::GetSpan;
use std::collections::{BTreeMap, HashSet};

pub(super) fn lower(
    semantic: &Semantic<'_>,
    source: &str,
    requests: &[String],
) -> Result<(String, Vec<String>), Problem> {
    let nodes = semantic.nodes();
    let mut taken = HashSet::new();
    for node in nodes.iter() {
        let name = match node.kind() {
            AstKind::BindingIdentifier(id) if id.name == "libraries" => {
                return Err(Problem {
                    offset: id.span.start as usize,
                    message: "libraries is reserved when the library option is present".into(),
                })
            }
            AstKind::BindingIdentifier(id) => id.name.as_str(),
            AstKind::IdentifierReference(id) => id.name.as_str(),
            _ => continue,
        };
        taken.insert(name.to_owned());
    }
    let mut imports = BTreeMap::new();
    let mut changes = Vec::new();
    let mut next = 0;
    for node in nodes.iter() {
        if !matches!(node.kind(),AstKind::IdentifierReference(id) if id.name=="libraries") {
            continue;
        }
        let error = |message: &str| Problem {
            offset: node.span().start as usize,
            message: message.into(),
        };
        let invalid =
            || error("Use libraries[\"package\"].name or const { name } = libraries[\"package\"]");
        let binding = nodes.parent_node(node.id());
        let AstKind::ComputedMemberExpression(member) = binding.kind() else {
            return Err(invalid());
        };
        if member.optional || member.object.span() != node.span() {
            return Err(invalid());
        }
        let Expression::StringLiteral(key) = &member.expression else {
            return Err(invalid());
        };
        let pkg = key.value.as_str();
        if !requests
            .iter()
            .any(|r| avenger_lock::specifier(r).is_ok_and(|(name, _)| name == pkg))
        {
            return Err(error(&format!("Undeclared JavaScript library {pkg}")));
        }
        let mut named = |name: &str| -> Result<String, Problem> {
            if name != "default" && !avenger_sql_js_functions::binding_name(name) {
                return Err(invalid());
            }
            Ok(imports
                .entry((pkg, name.to_string()))
                .or_insert_with(|| loop {
                    let fresh = format!("__avengerImport{next}");
                    next += 1;
                    if taken.insert(fresh.clone()) {
                        break fresh;
                    }
                })
                .clone())
        };
        let parent = nodes.parent_node(binding.id());
        let (span, replacement) = match parent.kind() {
            AstKind::StaticMemberExpression(m) if !m.optional && m.object.span() == member.span => {
                (m.span, named(m.property.name.as_str())?)
            }
            AstKind::ComputedMemberExpression(m)
                if !m.optional && m.object.span() == member.span =>
            {
                let Expression::StringLiteral(export) = &m.expression else {
                    return Err(invalid());
                };
                (m.span, named(export.value.as_str())?)
            }
            AstKind::VariableDeclarator(d) if matches!(nodes.parent_kind(parent.id()),AstKind::VariableDeclaration(v) if v.kind==VariableDeclarationKind::Const) =>
            {
                let BindingPattern::ObjectPattern(pattern) = &d.id else {
                    return Err(invalid());
                };
                if pattern.rest.is_some() || pattern.properties.is_empty() {
                    return Err(invalid());
                }
                let mut aliases = Vec::new();
                for prop in &pattern.properties {
                    let PropertyKey::StaticIdentifier(key) = &prop.key else {
                        return Err(invalid());
                    };
                    let BindingPattern::BindingIdentifier(local) = &prop.value else {
                        return Err(invalid());
                    };
                    if prop.computed {
                        return Err(invalid());
                    }
                    aliases.push(format!("{} = {}", local.name, named(key.name.as_str())?));
                }
                (d.span, aliases.join(", "))
            }
            _ => return Err(invalid()),
        };
        if span == parent.span() && !matches!(parent.kind(), AstKind::VariableDeclarator(_)) {
            let mut target = parent;
            while matches!(
                nodes.parent_kind(target.id()),
                AstKind::ParenthesizedExpression(_)
            ) {
                target = nodes.parent_node(target.id());
            }
            let span = target.span();
            let writes = match nodes.parent_kind(target.id()) {
                AstKind::ForInStatement(s) => s.left.span() == span,
                AstKind::ForOfStatement(s) => s.left.span() == span,
                AstKind::ArrayAssignmentTarget(_)
                | AstKind::ObjectAssignmentTarget(_)
                | AstKind::AssignmentTargetRest(_) => true,
                AstKind::AssignmentTargetPropertyProperty(p) => p.binding.span() == span,
                AstKind::AssignmentTargetWithDefault(t) => t.binding.span() == span,
                AstKind::AssignmentExpression(a) => a.left.span() == span,
                AstKind::UpdateExpression(_) => true,
                AstKind::UnaryExpression(u) => u.operator.as_str() == "delete",
                _ => false,
            };
            if writes {
                return Err(error("Library exports are read-only"));
            }
        }
        changes.push((span, replacement));
    }
    let unused = requests
        .iter()
        .filter(|req| {
            avenger_lock::specifier(req)
                .is_ok_and(|(name, _)| !imports.keys().any(|(pkg, _)| *pkg == name))
        })
        .cloned()
        .collect();
    let mut result = String::new();
    for ((pkg, name), local) in imports {
        result.push_str(&format!("import {{ {name} as {local} }} from \"{pkg}\";\n"));
    }
    let mut end = 0;
    changes.sort_by_key(|(s, _)| s.start);
    for (s, text) in changes {
        if s.start < end {
            return Err(Problem {
                offset: s.start as usize,
                message: "Overlapping library references".into(),
            });
        }
        result.push_str(&source[end as usize..s.start as usize]);
        // A replacement may turn punctuation into an identifier next
        // to a keyword (for example, const{sum}=libraries["pkg"]).
        result.push(' ');
        result.push_str(&text);
        result.push(' ');
        end = s.end;
    }
    result.push_str(&source[end as usize..]);
    Ok((result, unused))
}
