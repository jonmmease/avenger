//! Bind declaration-local type parameters once per call, before checking the SQL body.
use super::Pass;
use crate::library::{
    inference::{bounded, infer, Input as Observation},
    Ty,
};
use crate::{
    aliases::{Resolver, StructDefaults, MAX_TYPE_DEPTH, MAX_TYPE_NODES},
    types::TypeError,
};
use avenger_sql_syntax::SyntaxNode;
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::logical_expr::Expr;
use std::collections::BTreeMap;

pub(super) type Types = BTreeMap<String, Ty>;

// A missing entry is an alias candidate. A declared but unavailable type
// must shadow the alias even before a component has its rows.
#[derive(Default, Clone, Debug)]
pub(super) struct TypeScope(BTreeMap<String, Option<Ty>>);

impl TypeScope {
    pub(super) fn contains(&self, name: &str) -> bool {
        self.0.contains_key(&name.to_ascii_uppercase())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn has_bound_ty(&self, ty: &Ty) -> bool {
        self.0
            .values()
            .flatten()
            .any(|bound| same_type(bound, ty))
    }

    pub(super) fn binds_chart(&self) -> bool {
        self.0.values().flatten().any(has_chart)
    }

    pub(super) fn state_type(
        &self,
        aliases: &Resolver<'_>,
        syntax: &ast::Type,
    ) -> Result<datafusion::arrow::datatypes::Field, TypeError> {
        self.state_type_with_defaults(aliases, syntax)
            .map(|(f, _)| f)
    }

    pub(super) fn state_type_with_defaults(
        &self,
        aliases: &Resolver<'_>,
        syntax: &ast::Type,
    ) -> Result<(datafusion::arrow::datatypes::Field, StructDefaults), TypeError> {
        if self.0.is_empty() {
            return aliases.resolve_with_defaults(syntax);
        }
        let (ty, defaults) = self.resolve_with_defaults(aliases, syntax)?;
        if has_chart(&ty) {
            return Err(TypeError::new(
                syntax.range(),
                "A chart cannot be a private state type",
            ));
        }
        Ok((ty.field(""), defaults))
    }

    pub(super) fn resolve(
        &self,
        aliases: &Resolver<'_>,
        syntax: &ast::Type,
    ) -> Result<Ty, TypeError> {
        let mut left = crate::aliases::MAX_TYPE_NODES;
        self.resolve_in(aliases, syntax, &mut left, 0)
    }

    pub(super) fn resolve_with_defaults(
        &self,
        aliases: &Resolver<'_>,
        syntax: &ast::Type,
    ) -> Result<(Ty, StructDefaults), TypeError> {
        let mut left = crate::aliases::MAX_TYPE_NODES;
        self.resolve_in_with_defaults(aliases, syntax, &mut left, 0)
    }

    pub(super) fn resolve_in(
        &self,
        aliases: &Resolver<'_>,
        syntax: &ast::Type,
        left: &mut usize,
        depth: usize,
    ) -> Result<Ty, TypeError> {
        self.resolve_in_with_defaults(aliases, syntax, left, depth)
            .map(|(ty, _)| ty)
    }

    pub(super) fn resolve_in_with_defaults(
        &self,
        aliases: &Resolver<'_>,
        syntax: &ast::Type,
        left: &mut usize,
        depth: usize,
    ) -> Result<(Ty, StructDefaults), TypeError> {
        let names = self.0.keys().collect::<Vec<_>>();
        let (ty, defaults, checks) = aliases.pattern_with_defaults(syntax, &names)?;
        let at = syntax.range();
        let lookup = |key: &str| self.0.get(key).and_then(Option::as_ref);
        // A discarded argument is checked in full but is not a child of
        // the resulting type. Bound this work separately from the result.
        let mut discarded = MAX_TYPE_NODES;
        for check in checks {
            instantiate(&check, &lookup, &mut discarded, 0, at)?;
        }
        let (ty, defaults) = instantiate_with_defaults(&ty, &defaults, &lookup, left, depth, at)?;
        check_constructor(syntax, &names, &ty)?;
        Ok((ty, defaults))
    }

    pub(super) fn resolve_struct_expr_with_defaults(
        &self,
        aliases: &Resolver<'_>,
        structure: &ast::StructExpr,
    ) -> Result<(Vec<(String, Ty)>, StructDefaults), TypeError> {
        let names = self.0.keys().collect::<Vec<_>>();
        let at = structure.range();
        let (ty, defaults, checks) =
            aliases.struct_entries_with_defaults(structure.struct_entries(), at, &names)?;
        let lookup = |key: &str| self.0.get(key).and_then(Option::as_ref);
        let mut discarded = MAX_TYPE_NODES;
        for check in checks {
            instantiate(&check, &lookup, &mut discarded, 0, at)?;
        }
        let mut left = MAX_TYPE_NODES;
        let (inst_ty, inst_defs) =
            instantiate_with_defaults(&ty, &defaults, &lookup, &mut left, 0, at)?;
        match inst_ty {
            Ty::Struct(fields) => Ok((fields, inst_defs)),
            _ => unreachable!("struct_entries_with_defaults always returns Ty::Struct"),
        }
    }
}

// Check a substitution before cloning the inserted type. All occurrences
// share a budget, including when a template duplicated a parameter.
fn instantiate<'a>(
    pattern: &Ty,
    lookup: &impl Fn(&str) -> Option<&'a Ty>,
    left: &mut usize,
    depth: usize,
    at: TextRange,
) -> Result<Ty, TypeError> {
    instantiate_with_defaults(pattern, &StructDefaults::None, lookup, left, depth, at)
        .map(|(ty, _)| ty)
}

fn instantiate_with_defaults<'a>(
    pattern: &Ty,
    defaults: &StructDefaults,
    lookup: &impl Fn(&str) -> Option<&'a Ty>,
    left: &mut usize,
    depth: usize,
    at: TextRange,
) -> Result<(Ty, StructDefaults), TypeError> {
    if *left == 0 || depth > MAX_TYPE_DEPTH {
        return Err(TypeError::new(at, "Expanded type alias is too large"));
    }
    *left -= 1;
    Ok(match pattern {
        Ty::Var(key) => {
            let value = lookup(key).ok_or_else(|| {
                TypeError::new(
                    at,
                    format!(
                        "Type {key} is only known in the view. State requires an early argument"
                    ),
                )
            })?;
            if matches!(value, Ty::Var(_)) {
                return Ok((value.clone(), StructDefaults::None));
            }
            *left += 1;
            let ty = instantiate(value, lookup, left, depth, at)?;
            (ty, StructDefaults::None)
        }
        Ty::Array(t) => {
            let (element, el_defs) = instantiate_with_defaults(
                t,
                defaults.array_element(),
                lookup,
                left,
                depth + 1,
                at,
            )?;
            if matches!(element, Ty::Array(_)) {
                return Err(TypeError::new(at, "An array cannot hold arrays"));
            }
            let defs = if el_defs.is_none() {
                StructDefaults::None
            } else {
                StructDefaults::Array(Box::new(el_defs))
            };
            (Ty::Array(Box::new(element)), defs)
        }
        Ty::Struct(fields) => {
            let mut out_fields = Vec::with_capacity(fields.len());
            let mut out_defs = Vec::with_capacity(fields.len());
            let mut any_def = false;
            let src_defs = defaults.struct_fields();
            for (i, (n, t)) in fields.iter().enumerate() {
                let (meta, child_defs) = match src_defs.and_then(|fs| fs.get(i)) {
                    Some((_, m, cd)) => (m.clone(), cd),
                    None => (None, &StructDefaults::None),
                };
                let (ft, fd) =
                    instantiate_with_defaults(t, child_defs, lookup, left, depth + 1, at)?;
                if meta.is_some() || !fd.is_none() {
                    any_def = true;
                }
                out_fields.push((n.clone(), ft));
                out_defs.push((n.clone(), meta, fd));
            }
            let defs = if any_def {
                StructDefaults::Struct(out_defs)
            } else {
                StructDefaults::None
            };
            (Ty::Struct(out_fields), defs)
        }
        Ty::OpenStruct(fields) => (
            Ty::OpenStruct(
                fields
                    .iter()
                    .map(|(n, t)| {
                        Ok((
                            n.clone(),
                            instantiate(t, lookup, left, depth + 1, at)?,
                        ))
                    })
                    .collect::<Result<_, TypeError>>()?,
            ),
            StructDefaults::None,
        ),
        Ty::Union(variants) => {
            let mut expanded = Vec::with_capacity(variants.len());
            for (i, v) in variants.iter().enumerate() {
                expanded.push(instantiate_with_defaults(
                    v,
                    defaults.union_variant(i),
                    lookup,
                    left,
                    depth + 1,
                    at,
                )?);
            }
            let (ty, metas) = Ty::union_with_meta(expanded, StructDefaults::flatten_for_union)
                .map_err(|msg| TypeError::new(at, msg))?;
            let defs = StructDefaults::from_union(&ty, metas);
            (ty, defs)
        }
        _ => (pattern.clone(), StructDefaults::None),
    })
}

pub(super) fn has_unique_named_fields(fields: &[(String, Ty)]) -> bool {
    let mut seen = std::collections::HashSet::new();
    !fields.is_empty()
        && fields
            .iter()
            .all(|(k, _)| !k.is_empty() && seen.insert(k.to_ascii_lowercase()))
}

fn check_constructor(syntax: &ast::Type, names: &[&String], ty: &Ty) -> Result<(), TypeError> {
    // In ARRAY<T>[...] the syntax node represents just the element.
    if matches!(ty, Ty::Array(_))
        && syntax
            .syntax()
            .parent()
            .is_some_and(|p| ast::ArrayExpr::can_cast(p.kind()))
    {
        return Err(TypeError::new(
            syntax.range(),
            "An array cannot hold arrays",
        ));
    }
    let ast::Type::NamedType(n) = syntax else {
        return Ok(());
    };
    if !n
        .syntax()
        .parent()
        .is_some_and(|p| ast::BracedExpr::can_cast(p.kind()))
    {
        return Ok(());
    }
    if n.name_ref()
        .and_then(|r| r.text())
        .is_some_and(|name| names.iter().any(|k| k.eq_ignore_ascii_case(&name)))
    {
        return Err(TypeError::new(
            n.range(),
            "NEW requires a concrete struct alias",
        ));
    }
    match ty {
        // An identity alias may produce a struct when the call binds T.
        Ty::Var(_) => Ok(()),
        Ty::Struct(fields) => {
            if !has_unique_named_fields(fields) {
                return Err(TypeError::new(
                    n.range(),
                    "A braced constructor requires unique named fields",
                ));
            }
            Ok(())
        }
        Ty::Union(variants) => {
            let mut has_struct = false;
            for variant in variants {
                match variant {
                    Ty::Var(_) => return Ok(()),
                    Ty::Struct(fields) => {
                        has_struct = true;
                        if has_unique_named_fields(fields) {
                            return Ok(());
                        }
                    }
                    _ => {}
                }
            }
            if has_struct {
                Err(TypeError::new(
                    n.range(),
                    "A braced constructor requires unique named fields",
                ))
            } else {
                Err(TypeError::new(
                    n.range(),
                    "NEW requires a struct alias or a union with a struct variant",
                ))
            }
        }
        _ => Err(TypeError::new(n.range(), "NEW requires a struct alias")),
    }
}

pub(super) fn has_unbound(pattern: &Ty, bindings: &Types) -> bool {
    match pattern {
        Ty::Var(name) => !bindings.contains_key(name),
        Ty::Array(t) => has_unbound(t, bindings),
        Ty::Struct(fields) | Ty::OpenStruct(fields) => {
            fields.iter().any(|(_, t)| has_unbound(t, bindings))
        }
        Ty::Union(variants) => variants.iter().any(|t| has_unbound(t, bindings)),
        _ => false,
    }
}

pub(super) fn has_chart(ty: &Ty) -> bool {
    match ty {
        Ty::Chart => true,
        Ty::Array(t) => has_chart(t),
        Ty::Struct(fields) | Ty::OpenStruct(fields) => fields.iter().any(|(_, t)| has_chart(t)),
        Ty::Union(variants) => variants.iter().any(has_chart),
        _ => false,
    }
}

fn body(node: &SyntaxNode) -> bool {
    ast::FunctionBody::can_cast(node.kind()) || ast::ComponentBody::can_cast(node.kind())
}

fn target(node: SyntaxNode) -> Option<ast::Type> {
    use avenger_sql_syntax::SyntaxKind::*;
    match node.kind() {
        DECLARE_STMT => {
            let stmt = ast::DeclareStmt::cast(node)?;
            if crate::data::declares_selection(&stmt) {
                return None;
            }
            stmt.ty()
        }
        COLUMN_DEF if node.parent()?.parent()?.kind() == CREATE_TABLE_STMT => {
            ast::ColumnDef::cast(node)?.ty()
        }
        BRACED_EXPR => ast::BracedExpr::cast(node)?
            .named_type()
            .map(ast::Type::NamedType),
        TYPE_TEST_EXPR => ast::TypeTestExpr::cast(node)?.ty(),
        CAST_EXPR => ast::CastExpr::cast(node)?.ty(),
        ARRAY_EXPR => ast::ArrayExpr::cast(node)?.ty(),
        STRUCT_FIELD if node.parent()?.kind() == STRUCT_EXPR => ast::StructField::cast(node)?.ty(),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Generics {
    names: Vec<(String, TextRange)>,
    bounds: BTreeMap<String, Vec<Ty>>,
    bound_text: BTreeMap<String, String>,
    checks: Vec<Ty>,
}

pub(crate) fn symbolic(ty: &Ty) -> bool {
    ty.has_type_var()
}

fn contains(ty: &Ty, name: &str) -> bool {
    match ty {
        Ty::Var(v) => v == name,
        Ty::Array(element) => contains(element, name),
        Ty::Struct(fields) | Ty::OpenStruct(fields) => {
            fields.iter().any(|(_, t)| contains(t, name))
        }
        Ty::Union(variants) => variants.iter().any(|t| contains(t, name)),
        _ => false,
    }
}

use crate::aliases::reserved;
impl Generics {
    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub(super) fn validate_body_types(
        &self,
        pass: &mut Pass<'_>,
        root: &avenger_sql_syntax::SyntaxNode,
    ) -> Option<()> {
        for test in root.descendants().filter_map(ast::TypeTestExpr::cast) {
            // Different calls can select different branches. Resolve their tests at the call.
            if super::pipe_if::in_branch(test.syntax()) {
                continue;
            }
            self.body_pattern(pass, &test.ty()?)?;
        }
        if !self.is_empty() {
            for node in root.children().filter(body).flat_map(|b| b.descendants()) {
                if ast::TypeTestExpr::can_cast(node.kind()) || super::pipe_if::in_branch(&node) {
                    continue;
                }
                if let Some(ty) = target(node) {
                    self.body_pattern(pass, &ty)?;
                }
            }
        }
        Some(())
    }

    fn body_pattern(&self, pass: &mut Pass<'_>, syntax: &ast::Type) -> Option<Ty> {
        let names = self.names.iter().map(|(n, _)| n).collect::<Vec<_>>();
        let (ty, _) = pass
            .aliases
            .pattern(syntax, &names)
            .map_err(|e| pass.error(e.range, e.message))
            .ok()?;
        check_constructor(syntax, &names, &ty)
            .map_err(|e| pass.error(e.range, e.message))
            .ok()?;
        Some(ty)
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
            result.names.push((name, param.range()));
        }
        for param in list.iter().flat_map(|l| l.generic_params()) {
            let name = param.name()?.text()?.to_ascii_uppercase();
            let mut allowed = Vec::new();
            let mut spellings = Vec::new();
            for syntax in param.types() {
                let data = pass
                    .aliases
                    .resolve(&syntax)
                    .map_err(|e| pass.error(e.range, e.message))
                    .ok()?;
                let ty = Ty::of_field(&data)?;
                if let Some(first) = allowed.iter().position(|other| same_type(&ty, other)) {
                    pass.report(
                        syntax.range(),
                        format!("Duplicate bound {} for {name}", syntax.syntax()),
                    )
                    .help(format!(
                        "This is the same type as the earlier alternative `{}`",
                        spellings[first]
                    ));
                    return None;
                }
                spellings.push(syntax.syntax().to_string());
                allowed.push(ty);
            }
            if !allowed.is_empty() {
                result
                    .bound_text
                    .insert(name.clone(), spellings.join(" | "));
                result.bounds.insert(name, allowed);
            }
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
        if !Observation::fixed(ty.clone()).collect(pattern, &mut vars) {
            return false;
        }
        let mut types = Types::new();
        for (name, values) in vars {
            let allowed = self.bounds.get(&name).map_or(&[][..], Vec::as_slice);
            let Some(t) = infer(&values).and_then(|ty| bounded(&values, ty, allowed)) else {
                return false;
            };
            types.insert(name, t);
        }
        self.check_arguments(&types, TextRange::default()).is_ok()
    }

    // A selector or early component argument can bind only some of the
    // variables. Recheck discarded arguments as their inputs become known.
    fn check_arguments(&self, types: &Types, at: TextRange) -> Result<(), TypeError> {
        let mut left = MAX_TYPE_NODES;
        for check in &self.checks {
            if !has_unbound(check, types) {
                let ty = instantiate(check, &|name| types.get(name), &mut left, 0, at)?;
                if !known(&ty) {
                    return Err(TypeError::new(
                        at,
                        format!("Cannot instantiate {check} as {ty}"),
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn needed<'a>(&self, inputs: impl Iterator<Item = &'a Ty> + Clone) -> Self {
        let mut result = self.clone();
        result
            .names
            .retain(|(name, _)| inputs.clone().any(|t| contains(t, name)));
        result
    }

    pub(super) fn is_subset_of(&self, other: &Self) -> bool {
        self.names
            .iter()
            .all(|(name, _)| other.names.iter().any(|(o, _)| o == name))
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

    pub(super) fn scope(&self, types: &Types) -> TypeScope {
        TypeScope(
            self.names
                .iter()
                .map(|(name, _)| (name.clone(), types.get(name).cloned()))
                .collect(),
        )
    }

    pub(super) fn needs_binding(&self, types: &Types, call: &ast::CallExpr) -> bool {
        let missing = |name: String| {
            let key = name.to_ascii_uppercase();
            !types.contains_key(&key) && self.names.iter().any(|(n, _)| *n == key)
        };
        call.syntax().descendants().any(|node| {
            if let Some(test) = ast::TypeTestExpr::cast(node.clone()) {
                if test_name(&test).is_some_and(missing) {
                    return true;
                }
            }
            target(node).is_some_and(|ty| {
                ty.syntax()
                    .descendants()
                    .filter_map(ast::NamedType::cast)
                    .filter_map(|n| n.name_ref()?.text())
                    .any(missing)
            })
        })
    }

    pub(super) fn complete(&self, types: &Types) -> bool {
        self.names.iter().all(|(n, _)| types.contains_key(n))
    }

    pub(super) fn pattern(&mut self, pass: &mut Pass<'_>, syntax: &ast::Type) -> Option<Ty> {
        self.pattern_with_defaults(pass, syntax).map(|(ty, _)| ty)
    }

    pub(super) fn pattern_with_defaults(
        &mut self,
        pass: &mut Pass<'_>,
        syntax: &ast::Type,
    ) -> Option<(Ty, StructDefaults)> {
        let names = self.names.iter().map(|(n, _)| n).collect::<Vec<_>>();
        let (ty, defaults, checks) = pass
            .aliases
            .pattern_with_defaults(syntax, &names)
            .map_err(|e| pass.error(e.range, e.message))
            .ok()?;
        self.checks.extend(checks);
        Some((ty, defaults))
    }

    pub(super) fn open_pattern(&mut self, pass: &mut Pass<'_>, syntax: &ast::Type) -> Option<Ty> {
        self.open_pattern_with_defaults(pass, syntax)
            .map(|(ty, _)| ty)
    }

    pub(super) fn open_pattern_with_defaults(
        &mut self,
        pass: &mut Pass<'_>,
        syntax: &ast::Type,
    ) -> Option<(Ty, StructDefaults)> {
        let names = self.names.iter().map(|(n, _)| n).collect::<Vec<_>>();
        let (ty, defaults, checks) = pass
            .aliases
            .open_pattern_with_defaults(syntax, &names)
            .map_err(|e| pass.error(e.range, e.message))
            .ok()?;
        self.checks.extend(checks);
        Some((ty, defaults))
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
                Some(t) if known(&t) && !t.contains_open_struct() => t,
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
                    let choices = &self.bound_text[name];
                    if matches!(ty, Ty::Union(_)) {
                        pass.error(
                            at,
                            format!(
                                "Inferred {name} = {ty}, expected a single concrete type from {choices}; narrow the union with CASE/IF or accept {ty} directly"
                            ),
                        );
                    } else {
                        pass.error(at, format!("Inferred {name} = {ty}, expected {choices}"));
                    }
                    return None;
                }
            }
            types.insert(name.clone(), ty);
        }
        self.check_arguments(&types, at)
            .map_err(|e| pass.error(e.range, e.message))
            .ok()?;
        Some(types)
    }
}

fn known(t: &Ty) -> bool {
    match t {
        Ty::Array(t) => !matches!(**t, Ty::Array(_)) && known(t),
        Ty::Struct(f) | Ty::OpenStruct(f) => f.iter().all(|(_, t)| known(t)),
        Ty::Union(variants) => variants.iter().all(known),
        Ty::Null | Ty::Var(_) | Ty::Any | Ty::Table => false,
        _ => true,
    }
}

pub(super) fn concrete_with_defaults(
    pass: &mut Pass<'_>,
    pattern: &Ty,
    defaults: &StructDefaults,
    types: &Types,
    at: TextRange,
) -> Option<(Ty, StructDefaults)> {
    let mut left = MAX_TYPE_NODES;
    let (ty, inst_defaults) =
        instantiate_with_defaults(pattern, defaults, &|name| types.get(name), &mut left, 0, at)
            .map_err(|e| pass.error(e.range, e.message))
            .ok()?;
    if known(&ty) {
        Some((ty, inst_defaults))
    } else {
        pass.error(at, format!("Cannot instantiate {pattern} as {ty}"));
        None
    }
}

pub(super) fn concrete(
    pass: &mut Pass<'_>,
    pattern: &Ty,
    types: &Types,
    at: TextRange,
) -> Option<Ty> {
    concrete_with_defaults(pass, pattern, &StructDefaults::None, types, at).map(|(ty, _)| ty)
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

pub(super) use crate::library::form::same_type;

/// A declaration can have no calls, or calls with different types. Link its type names
/// directly from the signature, independently of which bodies the pass planned.
pub(super) fn record_names(model: &mut super::model::Model, root: &avenger_sql_syntax::SyntaxNode) {
    use super::model::{Definition, NameUse};
    fn parameters(
        model: &mut super::model::Model,
        params: impl Iterator<Item = (Option<ast::Name>, String)>,
    ) -> BTreeMap<String, Definition> {
        let mut definitions = BTreeMap::new();
        for (name, declaration) in params {
            let Some(name) = name else { continue };
            let Some(key) = name.text() else { continue };
            let key = key.to_ascii_uppercase();
            if reserved(&key) || definitions.contains_key(&key) {
                continue;
            }
            let definition = Definition::TypeParameter {
                declaration,
                definition: name.range(),
            };
            definitions.insert(key, definition.clone());
            model.names.push(NameUse {
                range: name.range(),
                definition,
            });
        }
        definitions
    }

    fn references(
        model: &mut super::model::Model,
        definitions: &BTreeMap<String, Definition>,
        slot: SyntaxNode,
    ) {
        if ast::RangeType::can_cast(slot.kind()) {
            return;
        }
        for t in slot.descendants().filter_map(ast::NamedType::cast) {
            if t.type_params().is_some()
                || t.type_args().is_some()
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

    for decl in root.children().filter_map(ast::CreateTypeStmt::cast) {
        let Some(list) = decl.alias_param_list() else {
            continue;
        };
        let definitions = parameters(
            model,
            list.alias_params()
                .map(|p| (p.name(), p.syntax().to_string())),
        );
        if let Some(body) = decl.ty() {
            references(model, &definitions, body.syntax().clone());
        }
    }
    for list in root.descendants().filter_map(ast::GenericList::cast) {
        let Some(owner) = list.syntax().parent() else {
            continue;
        };
        let definitions = parameters(
            model,
            list.generic_params()
                .map(|p| (p.name(), p.syntax().to_string())),
        );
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
        let targets = owner
            .children()
            .filter(body)
            .flat_map(|b| b.descendants())
            .filter_map(target)
            .map(|ty| ty.syntax().clone());
        for slot in owner
            .children()
            .filter(|n| {
                ast::ParamList::can_cast(n.kind()) || ast::ReturnsClause::can_cast(n.kind())
            })
            .chain(targets)
        {
            references(model, &definitions, slot);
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

impl Pass<'_> {
    pub(super) fn body_type(&mut self, syntax: &ast::Type) -> Option<Ty> {
        self.body_type_with_defaults(syntax).map(|(ty, _)| ty)
    }

    pub(super) fn body_type_with_defaults(
        &mut self,
        syntax: &ast::Type,
    ) -> Option<(Ty, StructDefaults)> {
        self.type_args
            .resolve_with_defaults(&self.aliases, syntax)
            .map_err(|e| self.error(e.range, e.message))
            .ok()
    }

    pub(super) fn check_private_types(
        &mut self,
        stmt: &ast::Stmt,
        generics: &Generics,
    ) -> Option<()> {
        for node in stmt.syntax().descendants() {
            let Some(ty) = target(node.clone()) else {
                continue;
            };
            if !self.selected(stmt.syntax(), &node) {
                continue;
            }
            if let Some(test) = ast::TypeTestExpr::cast(node.clone()) {
                if let Some(name) = test_name(&test) {
                    let upper = name.to_ascii_uppercase();
                    if generics.names.iter().any(|(n, _)| n == &upper)
                        && !matches!(self.type_args.0.get(&upper), Some(Some(_)))
                    {
                        self.error(
                            test.range(),
                            format!(
                                "Type {name} is only known in the view. State requires an early argument"
                            ),
                        );
                        return None;
                    }
                }
            }
            if ast::DeclareStmt::can_cast(node.kind()) || ast::ColumnDef::can_cast(node.kind()) {
                self.type_args
                    .state_type(&self.aliases, &ty)
                    .map_err(|e| self.error(e.range, e.message))
                    .ok()?;
            } else {
                self.body_type(&ty)?;
            }
        }
        Some(())
    }

    pub(super) fn type_test(&mut self, test: &ast::TypeTestExpr) -> Option<Expr> {
        let Some(name) = test_name(test) else {
            self.error(
                test.range(),
                "A type test requires a type parameter on the left",
            );
            return None;
        };
        let actual = match self.type_args.0.get(&name.to_ascii_uppercase()) {
            Some(Some(ty)) => ty.generalize(),
            Some(None) => {
                self.error(
                    test.range(),
                    format!(
                        "Type {name} is only known in the view. State requires an early argument"
                    ),
                );
                return None;
            }
            None => {
                self.error(
                    test.range(),
                    format!("No type parameter {name} is bound here"),
                );
                return None;
            }
        };
        let target = self.body_type(&test.ty()?)?;
        let matched = same_type(&actual, &target.generalize());
        Some(datafusion::logical_expr::lit(
            matched != test.not_kw().is_some(),
        ))
    }
}
