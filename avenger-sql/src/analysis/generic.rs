//! Bind declaration-local type parameters once per call, before checking the SQL body.
use super::Pass;
use crate::{
    library::{
        inference::{bounded, infer, Input as Observation},
        Ty,
    },
    types,
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::logical_expr::Expr;
use std::collections::BTreeMap;

pub(super) type Types = BTreeMap<String, Ty>;

#[derive(Clone, Debug, Default)]
pub(super) struct Generics {
    names: Vec<(String, TextRange)>,
    bounds: BTreeMap<String, Vec<Ty>>,
}

pub(super) fn symbolic(ty: &Ty) -> bool {
    match ty {
        Ty::Var(_) => true,
        Ty::Array(element) => symbolic(element),
        Ty::Struct(fields) => fields.iter().any(|(_, t)| symbolic(t)),
        _ => false,
    }
}

fn contains(ty: &Ty, name: &str) -> bool {
    match ty {
        Ty::Var(v) => v == name,
        Ty::Array(element) => contains(element, name),
        Ty::Struct(fields) => fields.iter().any(|(_, t)| contains(t, name)),
        _ => false,
    }
}

fn reserved(name: &str) -> bool {
    matches!(
        name,
        "BOOL"
            | "BYTES"
            | "STRING"
            | "INT64"
            | "FLOAT64"
            | "NUMERIC"
            | "BIGNUMERIC"
            | "DECIMAL"
            | "BIGDECIMAL"
            | "DATE"
            | "TIME"
            | "TIMESTAMP"
            | "DATETIME"
            | "INTERVAL"
            | "JSON"
            | "ARRAY"
            | "STRUCT"
            | "RANGE"
            | "SELECTION"
            | "ANY"
            | "TABLE"
            | "CHART"
    )
}

impl Generics {
    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub(super) fn validate_tests(
        &self,
        pass: &mut Pass<'_>,
        root: &avenger_sql_syntax::SyntaxNode,
    ) -> Option<()> {
        for test in root.descendants().filter_map(ast::TypeTestExpr::cast) {
            let Some(name) = test_name(&test) else {
                pass.error(
                    test.range(),
                    "A type test requires a type parameter on the left",
                );
                return None;
            };
            if !self
                .names
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                pass.error(
                    test.range(),
                    format!("No type parameter {name} is declared here"),
                );
                return None;
            }
            types::arrow_type(&test.ty()?)
                .map_err(|e| pass.error(e.range, e.message))
                .ok()?;
        }
        Some(())
    }

    pub(super) fn declare(pass: &mut Pass<'_>, list: Option<ast::GenericList>) -> Option<Self> {
        let mut result = Self::default();
        for param in list.iter().flat_map(|l| l.generic_params()) {
            let name = param.name()?.text()?.to_ascii_uppercase();
            if reserved(&name) {
                pass.error(param.range(), format!("{name} is reserved as a type name"));
                return None;
            }
            if result.names.iter().any(|(n, _)| n == &name) {
                pass.error(param.range(), format!("Duplicate type parameter {name}"));
                return None;
            }
            let mut allowed = Vec::new();
            for syntax in param.types() {
                let data = types::arrow_type(&syntax)
                    .map_err(|e| pass.error(e.range, e.message))
                    .ok()?;
                let ty = Ty::of_arrow(&data)?;
                if allowed.iter().any(|other| same_type(&ty, other)) {
                    pass.error(syntax.range(), format!("Duplicate bound {ty} for {name}"));
                    return None;
                }
                allowed.push(ty);
            }
            if !allowed.is_empty() {
                result.bounds.insert(name.clone(), allowed);
            }
            result.names.push((name, param.range()));
        }
        Some(result)
    }

    // An unknown input can take its type from the rows of this instance.
    pub(super) fn defer(&mut self, rows: &Self, evidence: &Evidence) {
        self.names.retain(|(name, _)| {
            !rows.names.iter().any(|(n, _)| n == name)
                || evidence
                    .0
                    .get(name)
                    .is_some_and(|vs| vs.iter().any(|v| v.fixed || known(&v.ty)))
        });
    }
    pub(super) fn accepts_selector(&self, pattern: &Ty, ty: &Ty) -> bool {
        if !symbolic(pattern) {
            return crate::library::form::coercion(ty, false, pattern).is_some();
        }
        let mut vars = BTreeMap::new();
        Observation::fixed(ty.clone()).collect(pattern, &mut vars)
            && vars.iter().all(|(name, values)| {
                infer(values)
                    .and_then(|ty| {
                        bounded(values, ty, self.bounds.get(name).map_or(&[], Vec::as_slice))
                    })
                    .is_some()
            })
    }

    pub(super) fn needed<'a>(&self, inputs: impl Iterator<Item = &'a Ty> + Clone) -> Self {
        let mut result = self.clone();
        result
            .names
            .retain(|(name, _)| inputs.clone().any(|t| contains(t, name)));
        result
    }

    pub(super) fn check_inputs<'a>(
        &self,
        pass: &mut Pass<'_>,
        inputs: impl Iterator<Item = &'a Ty> + Clone,
    ) -> Option<()> {
        for (name, at) in &self.names {
            if !inputs.clone().any(|ty| contains(ty, name)) {
                pass.error(
                    *at,
                    format!("Type parameter {name} must occur in an input type"),
                );
                return None;
            }
        }
        Some(())
    }

    pub(super) fn pattern(&self, pass: &mut Pass<'_>, syntax: &ast::Type) -> Option<Ty> {
        if !self.is_empty() {
            match syntax {
                ast::Type::NamedType(n) if n.type_params().is_none() => {
                    if let Some(name) = n.name_ref().and_then(|n| n.text()) {
                        if let Some((key, _)) = self
                            .names
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(&name))
                        {
                            return Some(Ty::Var(key.clone()));
                        }
                    }
                }
                ast::Type::ArrayType(a) => {
                    let t = self.pattern(pass, &a.ty()?)?;
                    if matches!(t, Ty::Array(_)) {
                        pass.error(a.range(), "An array cannot hold arrays");
                        return None;
                    }
                    return Some(Ty::Array(Box::new(t)));
                }
                ast::Type::StructType(s) => {
                    let fields = s
                        .struct_fields()
                        .map(|f| {
                            Some((
                                f.name().and_then(|n| n.text()).unwrap_or_default(),
                                self.pattern(pass, &f.ty()?)?,
                            ))
                        })
                        .collect::<Option<_>>()?;
                    return Some(Ty::Struct(fields));
                }
                _ => {}
            }
        }
        let data = types::arrow_type(syntax)
            .map_err(|e| pass.error(e.range, e.message))
            .ok()?;
        Ty::of_arrow(&data)
    }

    pub(super) fn resolve(
        &self,
        pass: &mut Pass<'_>,
        evidence: &Evidence,
        at: TextRange,
    ) -> Option<Types> {
        let mut types = Types::new();
        for (name, _) in &self.names {
            let Some(values) = evidence.0.get(name) else {
                pass.error(
                    at,
                    format!("Cannot infer {name}. Supply a typed argument or a CAST"),
                );
                return None;
            };
            let ty = match infer(values) {
                Some(t) if known(&t) => t,
                _ => {
                    let actual = values
                        .iter()
                        .map(|v| v.ty.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    pass.error(
                        at,
                        format!(
                            "Cannot infer {name} from {actual}. Supply compatible types or a CAST"
                        ),
                    );
                    return None;
                }
            };
            if let Some(allowed) = self.bounds.get(name) {
                if let Some(target) = bounded(values, ty.clone(), allowed) {
                    types.insert(name.clone(), target);
                    continue;
                } else {
                    let choices = allowed
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" | ");
                    pass.error(at, format!("Inferred {name} = {ty}, expected {choices}"));
                    return None;
                }
            }
            types.insert(name.clone(), ty);
        }
        Some(types)
    }
}

fn known(t: &Ty) -> bool {
    match t {
        Ty::Array(t) => !matches!(**t, Ty::Array(_)) && known(t),
        Ty::Struct(f) => f.iter().all(|(_, t)| known(t)),
        Ty::Null | Ty::Var(_) | Ty::Any | Ty::Table => false,
        _ => true,
    }
}

pub(super) fn concrete(
    pass: &mut Pass<'_>,
    pattern: &Ty,
    types: &Types,
    at: TextRange,
) -> Option<Ty> {
    let ty = pattern.substitute(types);
    if known(&ty) {
        Some(ty)
    } else {
        pass.error(at, format!("Cannot instantiate {pattern} as {ty}"));
        None
    }
}

#[derive(Default)]
pub(super) struct Evidence(BTreeMap<String, Vec<Observation>>);
impl Evidence {
    pub(super) fn fixed(types: &Types) -> Self {
        Self(
            types
                .iter()
                .map(|(v, t)| (v.clone(), vec![Observation::fixed(t.clone())]))
                .collect(),
        )
    }

    pub(super) fn observe(
        &mut self,
        pass: &mut Pass<'_>,
        pattern: &Ty,
        ty: &Ty,
        value: Option<&Expr>,
        fixed: bool,
        at: TextRange,
    ) -> Option<()> {
        let mut input = if fixed {
            Observation::fixed(ty.clone())
        } else {
            Observation::new(ty.clone(), value)
        };
        input.fixed = fixed;
        self.add(pass, pattern, input, at)
    }

    pub(super) fn add(
        &mut self,
        pass: &mut Pass<'_>,
        pattern: &Ty,
        input: Observation,
        at: TextRange,
    ) -> Option<()> {
        if !input.collect(pattern, &mut self.0) {
            pass.error(at, format!("Expected {pattern}, found {}", input.ty));
            return None;
        }
        Some(())
    }
}

pub(super) fn same_type(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Array(a), Ty::Array(b)) => same_type(a, b),
        (Ty::Struct(a), Ty::Struct(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|((an, at), (bn, bt))| {
                    let anonymous = |n: &str| n.is_empty() || n.starts_with("_field_");
                    (an.eq_ignore_ascii_case(bn) || (anonymous(an) && anonymous(bn)))
                        && same_type(at, bt)
                })
        }
        _ => a == b,
    }
}

/// A declaration can have no calls, or calls with different types. Link its type names
/// directly from the signature, independently of which bodies the pass planned.
pub(super) fn record_names(model: &mut super::model::Model, root: &avenger_sql_syntax::SyntaxNode) {
    use super::model::{Definition, NameUse};
    for list in root.descendants().filter_map(ast::GenericList::cast) {
        let Some(owner) = list.syntax().parent() else {
            continue;
        };
        let mut definitions = BTreeMap::new();
        for p in list.generic_params() {
            let Some(name) = p.name() else { continue };
            let Some(key) = name.text() else { continue };
            if reserved(&key.to_ascii_uppercase())
                || definitions.contains_key(&key.to_ascii_uppercase())
            {
                continue;
            }
            let definition = Definition::TypeParameter {
                declaration: p.syntax().to_string(),
                definition: name.range(),
            };
            definitions.insert(key.to_ascii_uppercase(), definition.clone());
            model.names.push(NameUse {
                range: name.range(),
                definition,
            });
        }
        for test in owner.descendants().filter_map(ast::TypeTestExpr::cast) {
            if let Some(key) = test_name(&test) {
                if let Some(definition) = definitions.get(&key.to_ascii_uppercase()) {
                    if let Some(lhs) = test.expr() {
                        model.names.push(NameUse {
                            range: lhs.range(),
                            definition: definition.clone(),
                        });
                    }
                }
            }
        }
        for slot in owner.children().filter(|n| {
            ast::ParamList::can_cast(n.kind()) || ast::ReturnsClause::can_cast(n.kind())
        }) {
            for t in slot.descendants().filter_map(ast::NamedType::cast) {
                if t.type_params().is_some()
                    || t.syntax().ancestors().take_while(|n| n != &slot).any(|n| {
                        ast::Expr::can_cast(n.kind())
                            || ast::Options::can_cast(n.kind())
                            || ast::RangeType::can_cast(n.kind())
                    })
                {
                    continue;
                }
                let Some(name) = t.name_ref() else { continue };
                let Some(key) = name.text() else { continue };
                if let Some(definition) = definitions.get(&key.to_ascii_uppercase()) {
                    model.names.push(NameUse {
                        range: name.range(),
                        definition: definition.clone(),
                    });
                }
            }
        }
    }
}

pub(super) fn test_name(test: &ast::TypeTestExpr) -> Option<String> {
    let ast::Expr::PathExpr(p) = test.expr()? else {
        return None;
    };
    let names = p.path()?.names()?;
    if names.len() != 1 {
        return None;
    }
    names.into_iter().next()
}
