//! Flow-sensitive type narrowing for closed unions (`A | B`) and string-literal enums.
//!
//! Narrowings are purely compile-time overlays on `Scope` (and `Pass::narrowing_stack` for
//! pipe `CASE` subpipelines). Physical `Rows` schemas stay untouched so branches unify cleanly.

use std::collections::{BTreeMap, BTreeSet};

use avenger_sql_syntax::ast::{self, AstNode, BinaryOp, PrefixOp};
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::ScalarValue,
    functions::core::expr_fn::get_field,
    logical_expr::{cast, lit, Case, Expr},
};

use super::{
    expr::{unparen, Scope},
    Pass,
};
use crate::library::{
    form::{cast_to_field, same_type},
    inference::Input,
    union, Ty,
};

/// A lowercased root-plus-fields path eligible for flow-sensitive narrowing (e.g. `state`,
/// `t.state`, `model.overlay`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct NarrowPath {
    /// Lowercased root identifier (column, variable, range variable, or lambda parameter).
    pub root: String,
    /// Lowercased trailing `.field` segments.
    pub fields: Vec<String>,
}

impl NarrowPath {
    pub(super) fn from_names(names: &[String]) -> Option<Self> {
        let (first, rest) = names.split_first()?;
        Some(Self {
            root: first.to_ascii_lowercase(),
            fields: rest.iter().map(|s| s.to_ascii_lowercase()).collect(),
        })
    }

    pub(super) fn len(&self) -> usize {
        1 + self.fields.len()
    }

    pub(super) fn is_prefix_of(&self, other: &Self) -> bool {
        self.root == other.root
            && self.fields.len() <= other.fields.len()
            && self.fields == other.fields[..self.fields.len()]
    }

    pub(super) fn split_last(&self) -> Option<(Self, &str)> {
        let (last, init) = self.fields.split_last()?;
        Some((
            Self {
                root: self.root.clone(),
                fields: init.to_vec(),
            },
            last.as_str(),
        ))
    }

    pub(super) fn prefixed(&self, root: String) -> Self {
        let mut fields = Vec::with_capacity(1 + self.fields.len());
        fields.push(self.root.clone());
        fields.extend(self.fields.iter().cloned());
        Self { root, fields }
    }
}

/// Narrowed union state for a single `NarrowPath`.
#[derive(Clone, Debug)]
pub(super) struct Narrowing {
    /// The union type before this narrowing chain began (used for origin-union re-unification).
    pub origin_ty: Ty,
    /// Active variant indices into `origin_ty` (sorted, deduplicated).
    /// Empty => all variants eliminated => narrowed type is `Ty::Null`.
    pub variants: Vec<usize>,
    /// Derived type: `Ty::Null` if empty, single variant `Ty` if len == 1, sub-union `Ty::Union` if len >= 2.
    pub narrowed_ty: Ty,
}

impl Narrowing {
    pub(super) fn new(origin_ty: Ty, mut variants: Vec<usize>) -> Self {
        variants.sort_unstable();
        variants.dedup();
        let narrowed_ty = match (&origin_ty, variants.as_slice()) {
            (_, []) => Ty::Null,
            (Ty::Union(vs), [i]) => vs[*i].clone(),
            (Ty::Union(vs), many) => {
                let sub: Vec<Ty> = many.iter().map(|&i| vs[i].clone()).collect();
                Ty::union(sub).unwrap_or_else(|_| origin_ty.clone())
            }
            _ => origin_ty.clone(),
        };
        Self {
            origin_ty,
            variants,
            narrowed_ty,
        }
    }
}

/// A map of active narrowings in a scope.
#[derive(Clone, Debug, Default)]
pub(crate) struct Narrowings(BTreeMap<NarrowPath, Narrowing>);

impl Narrowings {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn single(path: NarrowPath, narrowing: Narrowing) -> Self {
        let mut map = BTreeMap::new();
        map.insert(path, narrowing);
        Self(map)
    }

    pub(super) fn get(&self, path: &NarrowPath) -> Option<&Narrowing> {
        self.0.get(path)
    }

    pub(super) fn insert(&mut self, path: NarrowPath, narrowing: Narrowing) {
        self.0.insert(path, narrowing);
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&NarrowPath, &Narrowing)> {
        self.0.iter()
    }

    /// Find the longest prefix of `path` present in `self`.
    pub(super) fn longest_prefix(&self, path: &NarrowPath) -> Option<(&NarrowPath, &Narrowing)> {
        self.0
            .iter()
            .filter(|(p, _)| p.is_prefix_of(path))
            .max_by_key(|(p, _)| p.len())
    }

    /// Keep only entries that are not at or below `path` (used when resolving the live
    /// underlying expression for `path` without infinite recursion).
    pub(super) fn without_path_and_longer(&self, path: &NarrowPath) -> Self {
        Self(
            self.0
                .iter()
                .filter(|(p, _)| !path.is_prefix_of(p))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    }

    /// Combine two narrowing maps that BOTH hold (conjunction / nested branch).
    pub(super) fn intersect(a: &Self, b: &Self) -> Self {
        if a.is_empty() {
            return b.clone();
        }
        if b.is_empty() {
            return a.clone();
        }
        let mut out = a.0.clone();
        for (path, nb) in &b.0 {
            // If `b` narrows `path`, drop any stale strictly-longer child narrowings from `a`
            // unless `b` also supplies an updated narrowing for that child.
            out.retain(|existing, _| {
                existing == path || !path.is_prefix_of(existing) || b.0.contains_key(existing)
            });
            match out.get(path) {
                Some(na) if same_type(&na.origin_ty, &nb.origin_ty) => {
                    let set_b: BTreeSet<usize> = nb.variants.iter().copied().collect();
                    let variants: Vec<usize> = na
                        .variants
                        .iter()
                        .copied()
                        .filter(|i| set_b.contains(i))
                        .collect();
                    out.insert(path.clone(), Narrowing::new(na.origin_ty.clone(), variants));
                }
                _ => {
                    out.insert(path.clone(), nb.clone());
                }
            }
        }
        Self(out)
    }

    /// Combine two narrowing maps where EITHER `a` OR `b` holds (disjunction / `False(c1 AND c2)`).
    /// Only keeps paths constrained on BOTH sides, taking the union of their active variants.
    pub(super) fn union(a: &Self, b: &Self) -> Self {
        if a.is_empty() || b.is_empty() {
            return Self::default();
        }
        let mut out = BTreeMap::new();
        for (path, na) in &a.0 {
            let Some(nb) = b.0.get(path) else { continue };
            if !same_type(&na.origin_ty, &nb.origin_ty) {
                continue;
            }
            let mut variants = na.variants.clone();
            variants.extend_from_slice(&nb.variants);
            let combined = Narrowing::new(na.origin_ty.clone(), variants);
            // If all variants of `origin_ty` are active again, drop the no-op narrowing.
            if let Ty::Union(orig) = &combined.origin_ty {
                if combined.variants.len() == orig.len() {
                    continue;
                }
            }
            out.insert(path.clone(), combined);
        }
        Self(out)
    }

    /// Drop every narrowing whose root identifier matches any name in `roots` (case-insensitive).
    pub(super) fn shadow<'a>(&mut self, roots: impl IntoIterator<Item = &'a str>) {
        let shadowed: BTreeSet<String> =
            roots.into_iter().map(|s| s.to_ascii_lowercase()).collect();
        if shadowed.is_empty() {
            return;
        }
        self.0.retain(|p, _| !shadowed.contains(&p.root));
    }

    /// Simultaneously migrate unqualified column narrowings from `old` to `new` (never
    /// touching range-variable paths `var.<col>`), dropping any ambiguous or overwritten targets.
    pub(super) fn rename_columns(
        &mut self,
        renames: &[(String, String)],
        ambiguous_targets: &BTreeSet<String>,
    ) {
        if renames.is_empty() && ambiguous_targets.is_empty() {
            return;
        }
        let rename_map: BTreeMap<String, String> = renames
            .iter()
            .map(|(o, n)| (o.to_ascii_lowercase(), n.to_ascii_lowercase()))
            .collect();
        let target_names: BTreeSet<String> = rename_map.values().cloned().collect();
        let entries = std::mem::take(&mut self.0);
        let mut next = BTreeMap::new();
        for (path, narrowing) in entries {
            if let Some(new_root) = rename_map.get(&path.root) {
                if !ambiguous_targets.contains(new_root) {
                    next.insert(
                        NarrowPath {
                            root: new_root.clone(),
                            fields: path.fields,
                        },
                        narrowing,
                    );
                }
            } else if target_names.contains(&path.root) || ambiguous_targets.contains(&path.root) {
                continue;
            } else {
                next.insert(path, narrowing);
            }
        }
        self.0 = next;
    }

    /// Mirror column-level narrowings (`root == col`) onto `var.<col>` when binding a new alias.
    pub(super) fn mirror_into_var(&mut self, var: &str, col_names: &[String]) {
        let var_lc = var.to_ascii_lowercase();
        if var_lc.is_empty() {
            return;
        }
        let cols_lc: BTreeSet<String> = col_names.iter().map(|c| c.to_ascii_lowercase()).collect();
        let mirrored: Vec<(NarrowPath, Narrowing)> = self
            .0
            .iter()
            .filter(|(p, _)| cols_lc.contains(&p.root))
            .map(|(p, n)| (p.prefixed(var_lc.clone()), n.clone()))
            .collect();
        for (path, n) in mirrored {
            self.0.insert(path, n);
        }
    }
}

/// Extract a narrowable `NarrowPath` from an AST expression (`a`, `a.b`, `(a.b).c`).
pub(super) fn extract_path(expr: &ast::Expr) -> Option<NarrowPath> {
    match unparen(expr.clone())? {
        ast::Expr::PathExpr(p) => NarrowPath::from_names(&p.path()?.names()?),
        ast::Expr::FieldExpr(f) => {
            let mut path = extract_path(&f.expr()?)?;
            path.fields.push(f.name_ref()?.text()?.to_ascii_lowercase());
            Some(path)
        }
        _ => None,
    }
}

/// Extract a string literal value from an AST expression, unwrapping parentheses.
fn extract_ast_string_literal(expr: &ast::Expr) -> Option<String> {
    match unparen(expr.clone())? {
        ast::Expr::Literal(l) => l.string_value(),
        _ => None,
    }
}

/// Origin-union information carried from narrowed branch expressions so `CASE`, `IF`, and `MATCH`
/// can re-unify direct unions and nested struct fields constructed from narrowed paths.
#[derive(Clone, Debug)]
pub(super) enum OriginShape {
    Union(Ty),
    Struct(Vec<Option<OriginShape>>),
}

/// Extract origin-union shape from `expr`, recursing through struct/tuple constructors,
/// `REPLACE_FIELDS`, `IF`, `CASE`, `MATCH`, and `WITH`.
pub(super) fn branch_origin_shape(
    expr: &ast::Expr,
    narrowings: &Narrowings,
) -> Option<OriginShape> {
    if narrowings.is_empty() {
        return None;
    }
    let inner = unparen(expr.clone())?;
    if let Some(path) = extract_path(&inner) {
        if let Some(n) = narrowings.get(&path) {
            return Some(OriginShape::Union(n.origin_ty.clone()));
        }
    }
    match &inner {
        ast::Expr::StructExpr(s)
            if s.struct_entries().next().is_none() && s.braced_fields().is_none() =>
        {
            let fields: Vec<Option<OriginShape>> = s
                .aliased_exprs()
                .map(|a| a.expr().and_then(|e| branch_origin_shape(&e, narrowings)))
                .collect();
            fields
                .iter()
                .any(Option::is_some)
                .then_some(OriginShape::Struct(fields))
        }
        ast::Expr::TupleExpr(t) => {
            let fields: Vec<Option<OriginShape>> = t
                .exprs()
                .map(|e| branch_origin_shape(&e, narrowings))
                .collect();
            fields
                .iter()
                .any(Option::is_some)
                .then_some(OriginShape::Struct(fields))
        }
        ast::Expr::CallExpr(call) => {
            let is_replace_fields = call.path().and_then(|p| p.names()).is_some_and(|names| {
                names
                    .last()
                    .is_some_and(|n| n.eq_ignore_ascii_case("REPLACE_FIELDS"))
            });
            if is_replace_fields {
                if let Some(recv) = call.receiver().and_then(|r| r.expr()) {
                    return branch_origin_shape(&recv, narrowings);
                }
                if let Some(ast::Argument::Arg(first)) =
                    call.arg_list().and_then(|l| l.arguments().next())
                {
                    if let Some(e) = first.expr() {
                        return branch_origin_shape(&e, narrowings);
                    }
                }
            }
            let is_if = call
                .path()
                .and_then(|p| p.names())
                .is_some_and(|names| names.last().is_some_and(|n| n.eq_ignore_ascii_case("IF")));
            if is_if {
                let args: Vec<ast::Expr> = call
                    .arg_list()
                    .into_iter()
                    .flat_map(|l| l.arguments())
                    .filter_map(|a| match a {
                        ast::Argument::Arg(arg) => arg.expr(),
                        ast::Argument::NamedArg(arg) => arg.expr(),
                        _ => None,
                    })
                    .collect();
                let mut acc = None;
                for arg in args.iter().skip(1) {
                    if let Some(orig) = branch_origin_shape(arg, narrowings) {
                        acc = merge_origin_shape(acc, orig);
                    }
                }
                return acc;
            }
            None
        }
        ast::Expr::CaseExpr(case) => {
            let mut acc = None;
            for w in case.when_clauses() {
                if let Some(res) = w.result() {
                    if let Some(orig) = branch_origin_shape(&res, narrowings) {
                        acc = merge_origin_shape(acc, orig);
                    }
                }
            }
            if let Some(orig) = case
                .else_clause()
                .and_then(|c| c.expr())
                .and_then(|e| branch_origin_shape(&e, narrowings))
            {
                acc = merge_origin_shape(acc, orig);
            }
            acc
        }
        ast::Expr::MatchExpr(m) => {
            let mut acc = None;
            for arm in m.match_arms() {
                if let Some(res) = arm.result() {
                    if let Some(orig) = branch_origin_shape(&res, narrowings) {
                        acc = merge_origin_shape(acc, orig);
                    }
                }
            }
            if let Some(orig) = m
                .else_clause()
                .and_then(|c| c.expr())
                .and_then(|e| branch_origin_shape(&e, narrowings))
            {
                acc = merge_origin_shape(acc, orig);
            }
            acc
        }
        ast::Expr::WithExpr(w) => w.expr().and_then(|e| branch_origin_shape(&e, narrowings)),
        _ => None,
    }
}

fn merge_origin_shape(acc: Option<OriginShape>, next: OriginShape) -> Option<OriginShape> {
    match (acc, next) {
        (None, n) => Some(n),
        (Some(OriginShape::Struct(mut a)), OriginShape::Struct(b)) if a.len() == b.len() => {
            for (slot, nb) in a.iter_mut().zip(b) {
                if slot.is_none() {
                    *slot = nb;
                } else if let (Some(sa), Some(sb)) = (slot.take(), nb) {
                    *slot = merge_origin_shape(Some(sa), sb);
                }
            }
            Some(OriginShape::Struct(a))
        }
        (Some(existing), _) => Some(existing),
    }
}

/// Attempt origin-union re-unification when normal `positional_supertype` fails on branches:
/// if every non-null branch type is a member/sub-union (or unambiguous coercion target) of
/// `origin`, return the minimal union of the matched variants from `origin`.
pub(super) fn reunify_with_origin(origin: &Ty, observed: &[(Ty, Option<&Expr>)]) -> Option<Ty> {
    let Ty::Union(orig_vs) = origin else {
        return None;
    };
    let mut matched = BTreeSet::new();
    for (ty, expr) in observed {
        if *ty == Ty::Null {
            continue;
        }
        if let Ty::Union(sub_vs) = ty {
            for sv in sub_vs {
                let idx = orig_vs.iter().position(|ov| same_type(sv, ov))?;
                matched.insert(idx);
            }
            continue;
        }
        if let Some(idx) = orig_vs.iter().position(|ov| same_type(ty, ov)) {
            matched.insert(idx);
            continue;
        }
        let input = Input::new(ty.clone(), *expr);
        let (idx, _) = crate::library::form::unique_min_cost(orig_vs, |ov| input.cost(ov))?;
        matched.insert(idx);
    }
    if matched.is_empty() {
        return None;
    }
    let selected: Vec<Ty> = matched.into_iter().map(|i| orig_vs[i].clone()).collect();
    Ty::union(selected).ok()
}

/// Unify branch `observed` types using `positional_supertype`, falling back to origin-union
/// re-unification directly or recursively per field for same-arity `Ty::Struct` results.
pub(super) fn reunify_observed(
    observed: &[(Ty, Option<&Expr>)],
    origins: &[OriginShape],
) -> Option<Ty> {
    if let Some(ty) = crate::library::structure::positional_supertype(observed) {
        return Some(ty);
    }
    for shape in origins {
        if let OriginShape::Union(origin) = shape {
            if let Some(ty) = reunify_with_origin(origin, observed) {
                return Some(ty);
            }
        }
    }
    let Some((Ty::Struct(first_fields), _)) = observed.iter().find(|(ty, _)| *ty != Ty::Null)
    else {
        return None;
    };
    let n = first_fields.len();
    let mut columns: Vec<Vec<(Ty, Option<&Expr>)>> = vec![Vec::new(); n];
    for (ty, expr) in observed {
        if *ty == Ty::Null {
            continue;
        }
        let Ty::Struct(other) = ty else {
            return None;
        };
        if other.len() != n {
            return None;
        }
        for (i, (column, (_, field))) in columns.iter_mut().zip(other).enumerate() {
            let value = match expr {
                Some(Expr::ScalarFunction(f)) if f.name() == "named_struct" => {
                    f.args.get(2 * i + 1)
                }
                Some(Expr::ScalarFunction(f)) if f.name() == "struct" => f.args.get(i),
                _ => None,
            };
            column.push((field.clone(), value));
        }
    }
    let mut field_origins: Vec<Vec<OriginShape>> = vec![Vec::new(); n];
    for shape in origins {
        if let OriginShape::Struct(fs) = shape {
            if fs.len() == n {
                for (i, slot) in fs.iter().enumerate() {
                    if let Some(child) = slot {
                        field_origins[i].push(child.clone());
                    }
                }
            }
        }
    }
    let mut out = Vec::with_capacity(n);
    for (i, (name, _)) in first_fields.iter().enumerate() {
        let field_ty = reunify_observed(&columns[i], &field_origins[i])?;
        out.push((name.clone(), field_ty));
    }
    Some(Ty::Struct(out))
}

fn lit_utf8view(s: &str) -> Expr {
    Expr::Literal(ScalarValue::Utf8View(Some(s.to_string())), None)
}

/// Apply a `Narrowing` to the live `base_expr` of the narrowed prefix.
pub(super) fn apply_narrowing(base_expr: Expr, narrowing: &Narrowing, in_join_on: bool) -> Expr {
    if narrowing.variants.is_empty() {
        return Expr::Literal(ScalarValue::Null, None);
    }
    if narrowing.origin_ty.is_string_enum() {
        let target_field = narrowing.narrowed_ty.field("");
        if in_join_on {
            return union::bind_once("$e_join", base_expr, &narrowing.origin_ty.field(""), |v| {
                let raw = cast(v.clone(), DataType::Utf8View);
                let cond = match &narrowing.narrowed_ty {
                    Ty::StringLiteral(s) => Some(raw.eq(lit_utf8view(s))),
                    Ty::Union(sub_vs) => {
                        let lits: Vec<Expr> = sub_vs
                            .iter()
                            .filter_map(|sub| match sub {
                                Ty::StringLiteral(s) => Some(lit_utf8view(s)),
                                _ => None,
                            })
                            .collect();
                        Some(Expr::InList(datafusion::logical_expr::expr::InList::new(
                            Box::new(raw),
                            lits,
                            false,
                        )))
                    }
                    _ => None,
                };
                if let Some(cond) = cond {
                    let guarded = Expr::Case(Case::new(
                        None,
                        vec![(Box::new(cond), Box::new(v))],
                        Some(Box::new(cast(
                            Expr::Literal(ScalarValue::Null, None),
                            DataType::Utf8View,
                        ))),
                    ));
                    cast_to_field(guarded, &target_field)
                } else {
                    cast_to_field(v, &target_field)
                }
            });
        }
        return cast_to_field(base_expr, &target_field);
    }
    if narrowing.variants.len() == 1 {
        return union::unpack(base_expr, narrowing.variants[0]);
    }
    union::cast_expr(
        base_expr.clone(),
        &narrowing.origin_ty,
        &narrowing.narrowed_ty,
        true,
    )
    .unwrap_or(base_expr)
}

fn extract_path_and_string_literal_ast<'a>(
    lhs: &'a ast::Expr,
    rhs: &'a ast::Expr,
) -> Option<(&'a ast::Expr, NarrowPath, String)> {
    if let (Some(p), Some(s)) = (extract_path(lhs), extract_ast_string_literal(rhs)) {
        Some((lhs, p, s))
    } else if let (Some(s), Some(p)) = (extract_ast_string_literal(lhs), extract_path(rhs)) {
        Some((rhs, p, s))
    } else {
        None
    }
}

fn extract_path_and_string_literal(
    lhs: &ast::Expr,
    rhs: &ast::Expr,
) -> Option<(NarrowPath, String)> {
    extract_path_and_string_literal_ast(lhs, rhs).map(|(_, p, s)| (p, s))
}

fn is_classifier_call(expr: &ast::Expr) -> bool {
    let Some(ast::Expr::CallExpr(call)) = unparen(expr.clone()) else {
        return false;
    };
    if call.receiver().is_some() {
        return false;
    }
    let has_args = call
        .arg_list()
        .is_some_and(|list| list.arguments().next().is_some());
    if has_args {
        return false;
    }
    call.path()
        .and_then(|p| p.names())
        .is_some_and(|names| names.len() == 1 && names[0].eq_ignore_ascii_case("CLASSIFIER"))
}

fn extract_classifier_and_string_literal(lhs: &ast::Expr, rhs: &ast::Expr) -> Option<String> {
    if is_classifier_call(lhs) {
        extract_ast_string_literal(rhs)
    } else if is_classifier_call(rhs) {
        extract_ast_string_literal(lhs)
    } else {
        None
    }
}

impl Pass<'_> {
    /// Run `f` in a scope with `effective` narrowings stripped at and below `prefix`, saving and
    /// restoring `self.narrowing_stack` around the call.
    pub(super) fn with_narrowings_below<R>(
        &mut self,
        effective: &Narrowings,
        prefix: &NarrowPath,
        scope: Scope,
        f: impl FnOnce(&mut Self, Scope) -> R,
    ) -> R {
        let reduced = effective.without_path_and_longer(prefix);
        let reduced_scope = Scope {
            narrowings: (!reduced.is_empty()).then_some(&reduced),
            ..scope
        };
        let saved_stack = std::mem::take(&mut self.narrowing_stack);
        let out = f(self, reduced_scope);
        self.narrowing_stack = saved_stack;
        out
    }
    /// Combine the current pipe `CASE` narrowing stack (if any) with `scope.narrowings`.
    pub(super) fn effective_narrowings(&self, scope: Scope) -> Option<Narrowings> {
        let stack_top = self.narrowing_stack.last();
        match (stack_top, scope.narrowings) {
            (None, None) => None,
            (Some(s), None) if s.is_empty() => None,
            (None, Some(n)) if n.is_empty() => None,
            (Some(s), None) => Some(s.clone()),
            (None, Some(n)) => Some(n.clone()),
            (Some(s), Some(n)) => Some(Narrowings::intersect(s, n)),
        }
    }

    /// Look up the current union info `(origin_ty, active_variants)` for `path` in `scope`,
    /// without emitting diagnostics.
    fn union_state_for_path(
        &mut self,
        path: &NarrowPath,
        scope: Scope,
    ) -> Option<(Ty, Vec<usize>)> {
        if let Some(narrowings) = self.effective_narrowings(scope) {
            if let Some(n) = narrowings.get(path) {
                return Some((n.origin_ty.clone(), n.variants.clone()));
            }
        }
        let field = self.probe_path_field(path, scope)?;
        let ty = Ty::of_field(&field)?;
        let Ty::Union(vs) = &ty else {
            return None;
        };
        let all: Vec<usize> = (0..vs.len()).collect();
        Some((ty, all))
    }

    /// Resolve the Arrow `Field` of a `NarrowPath` silently (rolling back any diagnostics or
    /// model entries if probing fails).
    fn probe_path_field(&mut self, path: &NarrowPath, scope: Scope) -> Option<Field> {
        let diag_len = self.diagnostics.len();
        let warn_len = self.warnings.len();
        let names_len = self.model.names.len();
        let fb_len = self.model.field_bases.len();
        let bs_len = self.model.braced_shapes.len();
        let prev_len = self.previous_reads.len();
        let expr = self.resolve_narrow_path_expr(path, scope);
        let field = expr.and_then(|e| self.field_of(&e, scope));
        self.diagnostics.truncate(diag_len);
        self.warnings.truncate(warn_len);
        self.model.names.truncate(names_len);
        self.model.field_bases.truncate(fb_len);
        self.model.braced_shapes.truncate(bs_len);
        self.previous_reads.truncate(prev_len);
        field
    }

    /// Extract `(when_true, when_false)` narrowings from a boolean condition AST in `scope`.
    pub(super) fn extract_narrowings(
        &mut self,
        cond: &ast::Expr,
        scope: Scope,
    ) -> (Narrowings, Narrowings) {
        let Some(inner) = unparen(cond.clone()) else {
            return (Narrowings::default(), Narrowings::default());
        };
        match inner {
            ast::Expr::PrefixExpr(p) if p.operator() == Some(PrefixOp::Not) => {
                let Some(sub) = p.expr() else {
                    return (Narrowings::default(), Narrowings::default());
                };
                let (t, f) = self.extract_narrowings(&sub, scope);
                (f, t)
            }
            ast::Expr::BinExpr(b) => match b.operator() {
                Some(BinaryOp::And) => {
                    let (Some(lhs), Some(rhs)) = (b.lhs(), b.rhs()) else {
                        return (Narrowings::default(), Narrowings::default());
                    };
                    let (t1, f1) = self.extract_narrowings(&lhs, scope);
                    let rhs_narrow = match scope.narrowings {
                        Some(cur) => Narrowings::intersect(cur, &t1),
                        None => t1.clone(),
                    };
                    let rhs_scope = Scope {
                        narrowings: (!rhs_narrow.is_empty()).then_some(&rhs_narrow),
                        ..scope
                    };
                    let (t2, f2) = self.extract_narrowings(&rhs, rhs_scope);
                    (Narrowings::intersect(&t1, &t2), Narrowings::union(&f1, &f2))
                }
                Some(BinaryOp::Or) => {
                    let (Some(lhs), Some(rhs)) = (b.lhs(), b.rhs()) else {
                        return (Narrowings::default(), Narrowings::default());
                    };
                    let (t1, f1) = self.extract_narrowings(&lhs, scope);
                    let rhs_narrow = match scope.narrowings {
                        Some(cur) => Narrowings::intersect(cur, &f1),
                        None => f1.clone(),
                    };
                    let rhs_scope = Scope {
                        narrowings: (!rhs_narrow.is_empty()).then_some(&rhs_narrow),
                        ..scope
                    };
                    let (t2, f2) = self.extract_narrowings(&rhs, rhs_scope);
                    (Narrowings::union(&t1, &t2), Narrowings::intersect(&f1, &f2))
                }
                Some(BinaryOp::Eq) => {
                    let (Some(lhs), Some(rhs)) = (b.lhs(), b.rhs()) else {
                        return (Narrowings::default(), Narrowings::default());
                    };
                    self.extract_eq_narrowing(&lhs, &rhs, false, scope)
                }
                Some(BinaryOp::NotEq) => {
                    let (Some(lhs), Some(rhs)) = (b.lhs(), b.rhs()) else {
                        return (Narrowings::default(), Narrowings::default());
                    };
                    self.extract_eq_narrowing(&lhs, &rhs, true, scope)
                }
                _ => (Narrowings::default(), Narrowings::default()),
            },
            ast::Expr::TypeTestExpr(test) => self.extract_type_test_narrowing(&test, scope),
            ast::Expr::IsDistinctExpr(is) => {
                let (Some(lhs), Some(rhs)) = (is.lhs(), is.rhs()) else {
                    return (Narrowings::default(), Narrowings::default());
                };
                // IS DISTINCT FROM behaves like `!=`; IS NOT DISTINCT FROM behaves like `=`.
                let negated = is.not_kw().is_none();
                self.extract_eq_narrowing(&lhs, &rhs, negated, scope)
            }
            ast::Expr::InExpr(in_expr) => self.extract_in_narrowing(&in_expr, scope),
            _ => (Narrowings::default(), Narrowings::default()),
        }
    }

    /// Synthesize `(when_true, when_false)` for simple `CASE operand WHEN when_val THEN ...`.
    pub(super) fn extract_simple_case_when_narrowings(
        &mut self,
        operand: &ast::Expr,
        when_val: &ast::Expr,
        scope: Scope,
    ) -> (Narrowings, Narrowings) {
        self.extract_eq_narrowing(operand, when_val, false, scope)
    }

    fn extract_type_test_narrowing(
        &mut self,
        test: &ast::TypeTestExpr,
        scope: Scope,
    ) -> (Narrowings, Narrowings) {
        let Some(lhs_ast) = test.expr() else {
            return (Narrowings::default(), Narrowings::default());
        };
        let Some(path) = extract_path(&lhs_ast) else {
            return (Narrowings::default(), Narrowings::default());
        };
        let Some(target_ast) = test.ty() else {
            return (Narrowings::default(), Narrowings::default());
        };
        let Ok(target_ty) = self.type_args.resolve(&self.aliases, &target_ast) else {
            return (Narrowings::default(), Narrowings::default());
        };
        let Some((origin_ty, active)) = self.union_state_for_path(&path, scope) else {
            return (Narrowings::default(), Narrowings::default());
        };
        let Ty::Union(orig_vs) = &origin_ty else {
            return (Narrowings::default(), Narrowings::default());
        };
        let mut matched = Vec::new();
        let mut unmatched = Vec::new();
        for i in active {
            let fv = &orig_vs[i];
            let is_match = match &target_ty {
                Ty::Union(to_vs) => to_vs.iter().any(|tv| {
                    same_type(fv, tv) || (*tv == Ty::String && matches!(fv, Ty::StringLiteral(_)))
                }),
                Ty::String => *fv == Ty::String || matches!(fv, Ty::StringLiteral(_)),
                _ => same_type(fv, &target_ty),
            };
            if is_match {
                matched.push(i);
            } else {
                unmatched.push(i);
            }
        }
        let (true_vs, false_vs) = if test.not_kw().is_some() {
            (unmatched, matched)
        } else {
            (matched, unmatched)
        };
        (
            Narrowings::single(path.clone(), Narrowing::new(origin_ty.clone(), true_vs)),
            Narrowings::single(path, Narrowing::new(origin_ty, false_vs)),
        )
    }

    fn extract_classifier_narrowing(
        &self,
        target_strs: &BTreeSet<String>,
        all_items_literal: bool,
        negated: bool,
    ) -> (Narrowings, Narrowings) {
        let Some(frame) = self.mr_frame() else {
            return (Narrowings::default(), Narrowings::default());
        };
        if frame.clause != super::match_recognize::Clause::Measures
            || frame.var_narrowings.is_empty()
        {
            return (Narrowings::default(), Narrowings::default());
        }
        let mut matched = Vec::new();
        let mut unmatched = Vec::new();
        for (i, (name, _)) in frame.variables.iter().enumerate() {
            if target_strs.contains(name) {
                matched.push(i);
            } else {
                unmatched.push(i);
            }
        }
        let combine = |indices: &[usize]| -> Narrowings {
            let Some((&first, rest)) = indices.split_first() else {
                return Narrowings::default();
            };
            let mut acc = frame.var_narrowings.get(first).cloned().unwrap_or_default();
            for &idx in rest {
                let next = frame.var_narrowings.get(idx).cloned().unwrap_or_default();
                acc = Narrowings::union(&acc, &next);
            }
            acc
        };
        let positive = if all_items_literal {
            combine(&matched)
        } else {
            Narrowings::default()
        };
        let negative = combine(&unmatched);
        if negated {
            (negative, positive)
        } else {
            (positive, negative)
        }
    }

    fn extract_eq_narrowing(
        &mut self,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        negated: bool,
        scope: Scope,
    ) -> (Narrowings, Narrowings) {
        if let Some(literal) = extract_classifier_and_string_literal(lhs, rhs) {
            let mut set = BTreeSet::new();
            set.insert(literal);
            return self.extract_classifier_narrowing(&set, true, negated);
        }
        let Some((path, literal)) = extract_path_and_string_literal(lhs, rhs) else {
            return (Narrowings::default(), Narrowings::default());
        };
        let mut set = BTreeSet::new();
        set.insert(literal);
        self.narrow_path_by_string_set(&path, &set, true, negated, scope)
    }

    fn extract_in_narrowing(
        &mut self,
        in_expr: &ast::InExpr,
        scope: Scope,
    ) -> (Narrowings, Narrowings) {
        let Some(lhs) = in_expr.expr() else {
            return (Narrowings::default(), Narrowings::default());
        };
        let Some(ast::InSet::InList(list)) = in_expr.in_set() else {
            return (Narrowings::default(), Narrowings::default());
        };
        let mut literals = BTreeSet::new();
        let mut all_literals = true;
        for item in list.exprs() {
            if let Some(s) = extract_ast_string_literal(&item) {
                literals.insert(s);
            } else {
                all_literals = false;
            }
        }
        if literals.is_empty() {
            return (Narrowings::default(), Narrowings::default());
        }
        if is_classifier_call(&lhs) {
            return self.extract_classifier_narrowing(
                &literals,
                all_literals,
                in_expr.not_kw().is_some(),
            );
        }
        let Some(path) = extract_path(&lhs) else {
            return (Narrowings::default(), Narrowings::default());
        };
        self.narrow_path_by_string_set(
            &path,
            &literals,
            all_literals,
            in_expr.not_kw().is_some(),
            scope,
        )
    }

    fn narrow_path_by_string_set(
        &mut self,
        path: &NarrowPath,
        target_strs: &BTreeSet<String>,
        all_items_literal: bool,
        negated: bool,
        scope: Scope,
    ) -> (Narrowings, Narrowings) {
        // Case 1 (checked FIRST!): `path = parent.field` where `parent` is a tagged-struct union
        // (e.g. `shape.kind = 'circle'`, `shape.kind IN ('circle', 'rect')`).
        // Must come before Case 2 because `shape.kind` itself projects to a string-literal enum.
        if let Some((parent, field_name)) = path.split_last() {
            if let Some((origin_ty, active)) = self.union_state_for_path(&parent, scope) {
                if origin_ty.is_tagged_union() && active.len() > 1 {
                    let Ty::Union(orig_vs) = &origin_ty else {
                        unreachable!()
                    };
                    fn variant_field_lits(
                        variant: &Ty,
                        field_name: &str,
                    ) -> Option<Option<BTreeSet<String>>> {
                        let Ty::Struct(fields) = variant else {
                            return None;
                        };
                        let (_, f_ty) = fields
                            .iter()
                            .find(|(n, _)| n.eq_ignore_ascii_case(field_name))?;
                        match f_ty {
                            Ty::StringLiteral(s) => Some(Some([s.clone()].into_iter().collect())),
                            Ty::Union(f_vs) if f_ty.is_string_enum() => Some(Some(
                                f_vs.iter()
                                    .filter_map(|v| match v {
                                        Ty::StringLiteral(s) => Some(s.clone()),
                                        _ => None,
                                    })
                                    .collect(),
                            )),
                            Ty::String => Some(None),
                            _ => None,
                        }
                    }
                    let mut all_valid = true;
                    let mut has_plain_string = false;
                    let mut per_variant_lits: Vec<(usize, Option<BTreeSet<String>>)> =
                        Vec::with_capacity(active.len());
                    for &i in &active {
                        match variant_field_lits(&orig_vs[i], field_name) {
                            Some(lits) => {
                                if lits.is_none() {
                                    has_plain_string = true;
                                }
                                per_variant_lits.push((i, lits));
                            }
                            None => {
                                all_valid = false;
                                break;
                            }
                        }
                    }
                    if all_valid && !has_plain_string {
                        // Compute the canonical full literal union for `field_name` across
                        // `origin_ty` so OR/union across branches always compares identical origins.
                        let mut full_lits = BTreeSet::new();
                        let mut full_ok = true;
                        for ov in orig_vs {
                            match variant_field_lits(ov, field_name) {
                                Some(Some(lits)) => full_lits.extend(lits),
                                _ => {
                                    full_ok = false;
                                    break;
                                }
                            }
                        }
                        if full_ok && !full_lits.is_empty() {
                            let field_origin_ty = if full_lits.len() == 1 {
                                Ty::StringLiteral(full_lits.iter().next().unwrap().clone())
                            } else {
                                Ty::union(
                                    full_lits.iter().cloned().map(Ty::StringLiteral).collect(),
                                )
                                .unwrap_or(Ty::String)
                            };
                            let variant_lits: BTreeSet<String> = per_variant_lits
                                .iter()
                                .filter_map(|(_, lits)| lits.as_ref())
                                .flatten()
                                .cloned()
                                .collect();
                            let active_field_lits: BTreeSet<String> = self
                                .effective_narrowings(scope)
                                .and_then(|n| n.get(path).cloned())
                                .map(|n| {
                                    let from_field: BTreeSet<String> = match n.narrowed_ty {
                                        Ty::Null => BTreeSet::new(),
                                        Ty::StringLiteral(s) => [s].into_iter().collect(),
                                        Ty::Union(vs) => vs
                                            .into_iter()
                                            .filter_map(|v| match v {
                                                Ty::StringLiteral(s) => Some(s),
                                                _ => None,
                                            })
                                            .collect(),
                                        _ => variant_lits.clone(),
                                    };
                                    from_field.intersection(&variant_lits).cloned().collect()
                                })
                                .unwrap_or(variant_lits);
                            let true_lits: BTreeSet<String> = active_field_lits
                                .intersection(target_strs)
                                .cloned()
                                .collect();
                            let false_lits: BTreeSet<String> =
                                active_field_lits.difference(target_strs).cloned().collect();
                            let variants_for = |lits: &BTreeSet<String>| -> Vec<usize> {
                                per_variant_lits
                                    .iter()
                                    .filter_map(|(i, s)| {
                                        s.as_ref()
                                            .is_some_and(|s| !s.is_disjoint(lits))
                                            .then_some(*i)
                                    })
                                    .collect()
                            };
                            let build = |lits: &BTreeSet<String>| {
                                let mut out = Narrowings::single(
                                    parent.clone(),
                                    Narrowing::new(origin_ty.clone(), variants_for(lits)),
                                );
                                if let Ty::Union(orig_f_vs) = &field_origin_ty {
                                    if lits.len() < full_lits.len() {
                                        let idxs = orig_f_vs
                                            .iter()
                                            .enumerate()
                                            .filter_map(|(idx, v)| match v {
                                                Ty::StringLiteral(s) if lits.contains(s) => {
                                                    Some(idx)
                                                }
                                                _ => None,
                                            })
                                            .collect();
                                        out.insert(
                                            path.clone(),
                                            Narrowing::new(field_origin_ty.clone(), idxs),
                                        );
                                    }
                                }
                                out
                            };
                            let positive = if all_items_literal {
                                build(&true_lits)
                            } else {
                                Narrowings::default()
                            };
                            let negative = build(&false_lits);
                            return if negated {
                                (negative, positive)
                            } else {
                                (positive, negative)
                            };
                        }
                    }
                    if all_valid {
                        let mut possibly_matches = Vec::new();
                        let mut definitely_matches = BTreeSet::new();
                        for (i, lits) in per_variant_lits {
                            match lits {
                                Some(f_lits) => {
                                    if !f_lits.is_disjoint(target_strs) {
                                        possibly_matches.push(i);
                                    }
                                    if f_lits.is_subset(target_strs) {
                                        definitely_matches.insert(i);
                                    }
                                }
                                None => possibly_matches.push(i),
                            }
                        }
                        let without_definite: Vec<usize> = active
                            .iter()
                            .copied()
                            .filter(|i| !definitely_matches.contains(i))
                            .collect();
                        let positive = if all_items_literal {
                            Narrowings::single(
                                parent.clone(),
                                Narrowing::new(origin_ty.clone(), possibly_matches),
                            )
                        } else {
                            Narrowings::default()
                        };
                        let negative =
                            Narrowings::single(parent, Narrowing::new(origin_ty, without_definite));
                        return if negated {
                            (negative, positive)
                        } else {
                            (positive, negative)
                        };
                    }
                }
            }
        }

        // Case 2: `path` itself is a pure string-literal enum (e.g. `align = 'left'`, `op IN ('add', 'sub')`).
        if let Some((origin_ty, active)) = self.union_state_for_path(path, scope) {
            if origin_ty.is_string_enum() {
                let Ty::Union(orig_vs) = &origin_ty else {
                    unreachable!()
                };
                let mut matched = Vec::new();
                let mut unmatched = Vec::new();
                for i in &active {
                    let is_in =
                        matches!(&orig_vs[*i], Ty::StringLiteral(s) if target_strs.contains(s));
                    if is_in {
                        matched.push(*i);
                    } else {
                        unmatched.push(*i);
                    }
                }
                let positive = if all_items_literal {
                    Narrowings::single(path.clone(), Narrowing::new(origin_ty.clone(), matched))
                } else {
                    Narrowings::default()
                };
                let negative =
                    Narrowings::single(path.clone(), Narrowing::new(origin_ty, unmatched));
                return if negated {
                    (negative, positive)
                } else {
                    (positive, negative)
                };
            }
        }

        (Narrowings::default(), Narrowings::default())
    }

    /// Optimization: lower `p.kind = 'x'` / `p.kind != 'x'` on a tagged-struct union whose active
    /// variants all have `Ty::StringLiteral` for `kind` directly to a `__tag` comparison
    /// (preserving SQL 3-valued `NULL` semantics when `p` is `NULL`).
    pub(super) fn try_discriminant_eq_expr(
        &mut self,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        negated: bool,
        range: avenger_sql_syntax::TextRange,
        scope: Scope,
    ) -> Option<Option<Expr>> {
        let (path_ast, path, target_s) = extract_path_and_string_literal_ast(lhs, rhs)?;
        let (parent, field_name) = path.split_last()?;
        let (origin_ty, active) = self.union_state_for_path(&parent, scope)?;
        if !origin_ty.is_tagged_union() || active.is_empty() {
            return None;
        }
        let Ty::Union(orig_vs) = &origin_ty else {
            return None;
        };
        let mut all_lit_vals = BTreeSet::new();
        let mut matched_tags = Vec::new();
        let mut display_name = field_name.to_string();
        for &i in &active {
            let Ty::Struct(fields) = &orig_vs[i] else {
                return None;
            };
            let (actual_name, f_ty) = fields
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(field_name))?;
            if all_lit_vals.is_empty() {
                display_name = actual_name.clone();
            }
            let Ty::StringLiteral(s) = f_ty else {
                return None;
            };
            all_lit_vals.insert(s.clone());
            if s == &target_s {
                matched_tags.push(i);
            }
        }
        let inner_path_ast = unparen(path_ast.clone());
        let field_range = match &inner_path_ast {
            Some(ast::Expr::FieldExpr(f)) => f.name_ref().map(|n| n.syntax().text_range()),
            Some(ast::Expr::PathExpr(p)) => p
                .path()
                .and_then(|p_node| p_node.name_refs().last())
                .map(|r| r.syntax().text_range()),
            _ => None,
        };
        if let Some(field_range) = field_range {
            let enum_ty = Ty::union(
                all_lit_vals
                    .iter()
                    .cloned()
                    .map(Ty::StringLiteral)
                    .collect(),
            )
            .unwrap_or(Ty::String);
            self.record_field_use(field_range, display_name, &enum_ty);
        }
        // Check zero-overlap error just like normal enum comparison!
        if matched_tags.is_empty() {
            let allowed = all_lit_vals
                .iter()
                .map(|s| crate::types::format_string_literal(s))
                .collect::<Vec<_>>()
                .join(" | ");
            let target = crate::types::format_string_literal(&target_s);
            self.error(
                range,
                format!("Comparison between {allowed} and {target} has no overlapping values"),
            );
            return Some(None);
        }
        // Resolve the live parent union expression (without narrowing `parent` itself).
        let effective = self.effective_narrowings(scope).unwrap_or_default();
        let parent_expr =
            self.with_narrowings_below(
                &effective,
                &parent,
                scope,
                |pass, s| match inner_path_ast {
                    Some(ast::Expr::FieldExpr(f)) => pass.child(f.expr(), s),
                    Some(ast::Expr::PathExpr(p)) => {
                        let p_node = p.path()?;
                        let refs: Vec<ast::NameRef> = p_node.name_refs().collect();
                        let names: Vec<String> =
                            refs.iter().map(|n| n.text()).collect::<Option<_>>()?;
                        if refs.len() >= 2 {
                            pass.path_with_narrowings(
                                &names[..names.len() - 1],
                                &refs[..refs.len() - 1],
                                p_node.syntax().text_range(),
                                s,
                            )
                        } else {
                            pass.resolve_narrow_path_expr(&parent, s)
                        }
                    }
                    _ => pass.resolve_narrow_path_expr(&parent, s),
                },
            )?;
        let origin_field = origin_ty.field("");
        let cond = union::bind_once("$u_tag", parent_expr, &origin_field, |u| {
            let tag_match = if matched_tags.len() == 1 {
                if negated {
                    get_field(u.clone(), "__tag").not_eq(lit(matched_tags[0] as i8))
                } else {
                    get_field(u.clone(), "__tag").eq(lit(matched_tags[0] as i8))
                }
            } else {
                let lits = matched_tags.iter().map(|&i| lit(i as i8)).collect();
                Expr::InList(datafusion::logical_expr::expr::InList::new(
                    Box::new(get_field(u.clone(), "__tag")),
                    lits,
                    negated,
                ))
            };
            Expr::Case(Case::new(
                None,
                vec![(
                    Box::new(u.is_null()),
                    Box::new(Expr::Literal(ScalarValue::Boolean(None), None)),
                )],
                Some(Box::new(tag_match)),
            ))
        });
        Some(Some(cond))
    }
}
