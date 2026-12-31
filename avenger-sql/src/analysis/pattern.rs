//! Value pattern matching (`MATCH` and `|> MATCH`) over closed unions, string enums,
//! structs, tuples, and primitives.
//!
//! Compiles patterns into existing DataFusion tag comparisons, `union::unpack`, `get_field`,
//! lexical bindings (`locals::Binding::Parameter`), and scalar `CASE` or linear streaming
//! `Filter` + `Projection`.

use std::collections::BTreeSet;

use avenger_datafusion_shared::shared;
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::{
    common::{tree_node::TreeNode, Column, Result, ScalarValue, TableReference},
    functions::core::expr_fn::get_field,
    logical_expr::{lit, Case, Expr, LogicalPlan, LogicalPlanBuilder},
};

use super::{
    expr::{unparen, Scope},
    locals,
    narrow::{self, NarrowPath, Narrowing, Narrowings},
    pipe_case::{
        collapse_linear_branch, guard, lazy_bool_case, no_rows_from_none, output_name, ENCLOSING,
        PER_ROW_PREDICATE,
    },
    rows::{Col, Rows},
    Diagnostic, Pass,
};
use crate::library::{
    conditional::preserve_case_field,
    form::{cast_to_field, column_supertype, same_type},
    union, Ty,
};

const MAX_STRUCT_ENUM_EXPANSION: usize = 32;
const MAX_TUPLE_DOMAIN: usize = 256;

/// A single value atom in a closed scrutinee domain.
#[derive(Clone, Debug)]
struct Atom {
    /// Index of this atom's variant in the original `Ty::Union`, if `orig_ty` is a union.
    variant_idx: Option<usize>,
    /// Refined type of this atom (struct string-enum and small `BOOL` fields expanded when bounded).
    ty: Ty,
    /// When `ty == Ty::Bool`, distinguishes `TRUE` vs `FALSE`.
    bool_val: Option<bool>,
    /// Expanded boolean field values `(lowercased_field_name, value)` for struct atoms.
    struct_bool_fields: Vec<(String, bool)>,
}

impl Atom {
    fn label(&self) -> String {
        if let Some(b) = self.bool_val {
            return if b { "TRUE" } else { "FALSE" }.to_string();
        }
        if !self.struct_bool_fields.is_empty() {
            if let Ty::Struct(fs) = &self.ty {
                let parts: Vec<String> = fs
                    .iter()
                    .map(|(n, t)| {
                        if let Some((_, b)) = self
                            .struct_bool_fields
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(n))
                        {
                            format!("{n} {}", if *b { "TRUE" } else { "FALSE" })
                        } else {
                            format!("{n} {t}")
                        }
                    })
                    .collect();
                return format!("STRUCT<{}>", parts.join(", "));
            }
        }
        self.ty.to_string()
    }
}

#[derive(Clone, Debug)]
struct ScrutineeDomain {
    orig_ty: Ty,
    /// `Some(atoms)` when the domain is closed and finite; `None` when open.
    atoms: Option<Vec<Atom>>,
}

/// Cartesian-product domain across 1 or more scrutinees.
#[derive(Clone, Debug)]
struct ProductDomain {
    positions: Vec<ScrutineeDomain>,
    /// `Some(cells)` where each cell holds one atom index per scrutinee position.
    cells: Option<Vec<Vec<usize>>>,
    uncovered: Vec<bool>,
}

impl ProductDomain {
    fn from_types(types: &[Ty]) -> Self {
        let positions: Vec<ScrutineeDomain> = types.iter().map(build_scrutinee_domain).collect();
        let cells = (|| {
            let mut total = 1usize;
            for pos in &positions {
                let atoms = pos.atoms.as_ref()?;
                total = total.checked_mul(atoms.len())?;
                if total > MAX_TUPLE_DOMAIN {
                    return None;
                }
            }
            let mut out = vec![Vec::with_capacity(positions.len())];
            for pos in &positions {
                let len = pos.atoms.as_ref()?.len();
                let mut next = Vec::with_capacity(out.len() * len);
                for prefix in &out {
                    for i in 0..len {
                        let mut cell = prefix.clone();
                        cell.push(i);
                        next.push(cell);
                    }
                }
                out = next;
            }
            Some(out)
        })();
        let uncovered = cells
            .as_ref()
            .map_or_else(Vec::new, |c| vec![true; c.len()]);
        Self {
            positions,
            cells,
            uncovered,
        }
    }

    fn has_uncovered(&self) -> bool {
        self.cells.is_some() && self.uncovered.iter().any(|u| *u)
    }

    fn uncovered_labels(&self) -> Vec<String> {
        let Some(cells) = &self.cells else {
            return Vec::new();
        };
        let mut labels = Vec::new();
        for (cell, &open) in cells.iter().zip(&self.uncovered) {
            if !open {
                continue;
            }
            if cell.len() == 1 {
                let atom = &self.positions[0].atoms.as_ref().unwrap()[cell[0]];
                labels.push(atom.label());
            } else {
                let parts: Vec<String> = cell
                    .iter()
                    .enumerate()
                    .map(|(p, &ai)| self.positions[p].atoms.as_ref().unwrap()[ai].label())
                    .collect();
                labels.push(format!("({})", parts.join(", ")));
            }
        }
        labels
    }

    /// Derive the narrowed active `Ty` for each scrutinee position from remaining uncovered cells.
    fn active_types(&self) -> Vec<Ty> {
        let Some(cells) = &self.cells else {
            return self.positions.iter().map(|p| p.orig_ty.clone()).collect();
        };
        let mut out = Vec::with_capacity(self.positions.len());
        for (pos_i, pos) in self.positions.iter().enumerate() {
            let Some(atoms) = &pos.atoms else {
                out.push(pos.orig_ty.clone());
                continue;
            };
            let mut active_tys: Vec<Ty> = Vec::new();
            for (cell, &open) in cells.iter().zip(&self.uncovered) {
                if !open {
                    continue;
                }
                let ty = &atoms[cell[pos_i]].ty;
                if !active_tys.iter().any(|existing| same_type(existing, ty)) {
                    active_tys.push(ty.clone());
                }
            }
            let merged = merge_atom_types(&active_tys, &pos.orig_ty);
            out.push(merged);
        }
        out
    }

    /// Narrowing indices into `orig_ty` for position `pos_i` from remaining uncovered cells.
    fn active_variant_indices(&self, pos_i: usize) -> Option<Vec<usize>> {
        let cells = self.cells.as_ref()?;
        let pos = &self.positions[pos_i];
        let Ty::Union(_) = &pos.orig_ty else {
            return None;
        };
        let atoms = pos.atoms.as_ref()?;
        let mut idxs = Vec::new();
        for (cell, &open) in cells.iter().zip(&self.uncovered) {
            if !open {
                continue;
            }
            if let Some(vi) = atoms[cell[pos_i]].variant_idx {
                if !idxs.contains(&vi) {
                    idxs.push(vi);
                }
            }
        }
        idxs.sort_unstable();
        idxs.dedup();
        Some(idxs)
    }

    /// Given per-position matched atom index sets, count how many currently uncovered cells match
    /// and optionally mark them covered (when unguarded).
    fn cover(&mut self, per_pos_atoms: &[Option<Vec<usize>>], mark: bool) -> (usize, bool) {
        let Some(cells) = &self.cells else {
            return (1, false);
        };
        let any_before = self.uncovered.iter().any(|u| *u);
        let mut newly_covered = 0usize;
        for (ci, cell) in cells.iter().enumerate() {
            if !self.uncovered[ci] {
                continue;
            }
            let matches = cell
                .iter()
                .enumerate()
                .all(|(p, &ai)| match &per_pos_atoms[p] {
                    Some(set) => set.contains(&ai),
                    None => true,
                });
            if matches {
                newly_covered += 1;
                if mark {
                    self.uncovered[ci] = false;
                }
            }
        }
        (newly_covered, any_before)
    }
}

fn expand_struct_enum_atoms(fields: &[(String, Ty)], variant_idx: Option<usize>) -> Vec<Atom> {
    let mut product = 1usize;
    let mut expandable = Vec::new();
    let mut enum_capped = false;
    for (i, (_, ty)) in fields.iter().enumerate() {
        if ty.is_string_enum() {
            let Ty::Union(vs) = ty else { unreachable!() };
            product = product.saturating_mul(vs.len());
            if product <= MAX_STRUCT_ENUM_EXPANSION {
                expandable.push((i, vs.clone()));
            } else {
                enum_capped = true;
                break;
            }
        }
    }
    if enum_capped {
        return vec![Atom {
            variant_idx,
            ty: Ty::Struct(fields.to_vec()),
            bool_val: None,
            struct_bool_fields: Vec::new(),
        }];
    }
    #[allow(clippy::type_complexity)]
    let mut states: Vec<(Vec<(String, Ty)>, Vec<(String, bool)>)> =
        vec![(fields.to_vec(), Vec::new())];
    for (field_i, lits) in expandable {
        let mut next = Vec::with_capacity(states.len() * lits.len());
        for (state, bools) in &states {
            for lit_ty in &lits {
                let mut cloned = state.clone();
                cloned[field_i].1 = lit_ty.clone();
                next.push((cloned, bools.clone()));
            }
        }
        states = next;
    }
    for (fname, ty) in fields {
        if *ty == Ty::Bool && states.len().saturating_mul(2) <= MAX_STRUCT_ENUM_EXPANSION {
            let key = fname.to_ascii_lowercase();
            let mut next = Vec::with_capacity(states.len() * 2);
            for (state, bools) in &states {
                for b in [true, false] {
                    let mut cloned_bools = bools.clone();
                    cloned_bools.push((key.clone(), b));
                    next.push((state.clone(), cloned_bools));
                }
            }
            states = next;
        }
    }
    states
        .into_iter()
        .map(|(fs, struct_bool_fields)| Atom {
            variant_idx,
            ty: Ty::Struct(fs),
            bool_val: None,
            struct_bool_fields,
        })
        .collect()
}

fn build_scrutinee_domain(ty: &Ty) -> ScrutineeDomain {
    match ty {
        Ty::Union(variants) => {
            let mut atoms = Vec::new();
            for (vi, v) in variants.iter().enumerate() {
                match v {
                    Ty::Struct(fs) => atoms.extend(expand_struct_enum_atoms(fs, Some(vi))),
                    Ty::Bool => {
                        for b in [true, false] {
                            atoms.push(Atom {
                                variant_idx: Some(vi),
                                ty: Ty::Bool,
                                bool_val: Some(b),
                                struct_bool_fields: Vec::new(),
                            });
                        }
                    }
                    other => atoms.push(Atom {
                        variant_idx: Some(vi),
                        ty: other.clone(),
                        bool_val: None,
                        struct_bool_fields: Vec::new(),
                    }),
                }
            }
            ScrutineeDomain {
                orig_ty: ty.clone(),
                atoms: Some(atoms),
            }
        }
        Ty::Bool => ScrutineeDomain {
            orig_ty: ty.clone(),
            atoms: Some(vec![
                Atom {
                    variant_idx: None,
                    ty: Ty::Bool,
                    bool_val: Some(true),
                    struct_bool_fields: Vec::new(),
                },
                Atom {
                    variant_idx: None,
                    ty: Ty::Bool,
                    bool_val: Some(false),
                    struct_bool_fields: Vec::new(),
                },
            ]),
        },
        Ty::StringLiteral(_) => ScrutineeDomain {
            orig_ty: ty.clone(),
            atoms: Some(vec![Atom {
                variant_idx: None,
                ty: ty.clone(),
                bool_val: None,
                struct_bool_fields: Vec::new(),
            }]),
        },
        Ty::Struct(fs) => ScrutineeDomain {
            orig_ty: ty.clone(),
            atoms: Some(expand_struct_enum_atoms(fs, None)),
        },
        _ => ScrutineeDomain {
            orig_ty: ty.clone(),
            atoms: None,
        },
    }
}

/// Merge expanded atom types back into a clean `Ty` (re-combining grouped struct discriminants
/// when all other fields match).
fn merge_atom_types(atoms: &[Ty], orig_ty: &Ty) -> Ty {
    if atoms.is_empty() {
        return Ty::Null;
    }
    if atoms.len() == 1 {
        return atoms[0].clone();
    }
    // Group structs with identical field names and non-literal types back together.
    if atoms.iter().all(|t| matches!(t, Ty::Struct(_))) {
        let mut grouped: Vec<Vec<(String, Ty)>> = Vec::new();
        for atom in atoms {
            let Ty::Struct(fs) = atom else { unreachable!() };
            let merged = grouped.iter_mut().find(|g| {
                if g.len() != fs.len() {
                    return false;
                }
                let mut diffs = 0usize;
                for ((gn, gt), (fn_, ft)) in g.iter().zip(fs) {
                    if !gn.eq_ignore_ascii_case(fn_) {
                        return false;
                    }
                    if !same_type(gt, ft) {
                        let both_lit = (matches!(gt, Ty::StringLiteral(_)) || gt.is_string_enum())
                            && (matches!(ft, Ty::StringLiteral(_)) || ft.is_string_enum());
                        if !both_lit {
                            return false;
                        }
                        diffs += 1;
                    }
                }
                diffs <= 1
            });
            if let Some(g) = merged {
                for ((_, gt), (_, ft)) in g.iter_mut().zip(fs) {
                    if !same_type(gt, ft) {
                        let mut lits = collect_string_lits(gt);
                        for s in collect_string_lits(ft) {
                            if !lits.contains(&s) {
                                lits.push(s);
                            }
                        }
                        let lit_tys: Vec<Ty> = lits.into_iter().map(Ty::StringLiteral).collect();
                        if let Ok(u) = Ty::union(lit_tys) {
                            *gt = u;
                        }
                    }
                }
            } else {
                grouped.push(fs.clone());
            }
        }
        let tys: Vec<Ty> = grouped.into_iter().map(Ty::Struct).collect();
        if tys.len() == 1 {
            return tys[0].clone();
        }
        if let Ok(u) = Ty::union(tys) {
            return u;
        }
    }
    let mut flat = Vec::new();
    for a in atoms {
        if !flat.iter().any(|existing| same_type(existing, a)) {
            flat.push(a.clone());
        }
    }
    Ty::union(flat).unwrap_or_else(|_| orig_ty.clone())
}

fn collect_string_lits(ty: &Ty) -> Vec<String> {
    match ty {
        Ty::StringLiteral(s) => vec![s.clone()],
        Ty::Union(vs) if ty.is_string_enum() => vs
            .iter()
            .filter_map(|v| match v {
                Ty::StringLiteral(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn is_catch_all_pattern(pat: &ast::Pattern) -> bool {
    match pat {
        ast::Pattern::WildcardPattern(_) => true,
        ast::Pattern::AsPattern(ap) => ap.pattern().is_some_and(|p| is_catch_all_pattern(&p)),
        ast::Pattern::OrPattern(or) => or.patterns().any(|p| is_catch_all_pattern(&p)),
        ast::Pattern::TuplePattern(tp) => tp.patterns().all(|p| is_catch_all_pattern(&p)),
        _ => false,
    }
}

fn struct_field_ty<'a>(fields: &'a [(String, Ty)], name: &str) -> Option<&'a Ty> {
    fields
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, t)| t)
}

/// One bound variable introduced by a pattern.
#[derive(Clone, Debug)]
struct PatBinding {
    name: String,
    at: TextRange,
    expr: Expr,
    ty: Ty,
}

/// Result of compiling a pattern against one scrutinee or tuple of scrutinees.
#[derive(Clone, Debug)]
struct CompiledPattern {
    predicate: Expr,
    bindings: Vec<PatBinding>,
    /// Per-position matched atom indices into `ProductDomain::positions[p].atoms`.
    /// `None` means position `p` matched unconditionally (wildcard / binding / open domain).
    per_pos_atoms: Vec<Option<Vec<usize>>>,
    /// Per-position atom indices that this pattern can match at runtime (superset of
    /// `per_pos_atoms`, including partial matches such as `{ type: 'click', mark_id: 'prev', ... }`).
    /// Used for unreachable-arm checks and flow-sensitive narrowing inside the arm.
    per_pos_possible_atoms: Vec<Option<Vec<usize>>>,
    /// True only when the pattern matches SQL `NULL` (e.g. `WHEN NULL`, `WHEN _`).
    matches_null: bool,
    /// Narrowed type of the matched value (used for `AS` bindings and nested contexts).
    narrowed_ty: Ty,
    /// Whether this pattern is specifically a `NULL` pattern (suppresses unreachable warnings).
    is_null_pattern: bool,
}

#[derive(Clone, Debug)]
struct Scrutinee {
    expr: Expr,
    ty: Ty,
    narrow_path: Option<NarrowPath>,
}

enum LiteralPat {
    Scalar {
        scalar: ScalarValue,
        ty: Ty,
        str_val: Option<String>,
        bool_val: Option<bool>,
    },
    Typed {
        node: ast::TypedLiteral,
        ty: Ty,
    },
}

impl LiteralPat {
    fn ty(&self) -> &Ty {
        match self {
            LiteralPat::Scalar { ty, .. } | LiteralPat::Typed { ty, .. } => ty,
        }
    }

    fn str_val(&self) -> Option<&str> {
        match self {
            LiteralPat::Scalar { str_val, .. } => str_val.as_deref(),
            LiteralPat::Typed { .. } => None,
        }
    }

    fn bool_val(&self) -> Option<bool> {
        match self {
            LiteralPat::Scalar { bool_val, .. } => *bool_val,
            LiteralPat::Typed { .. } => None,
        }
    }
}

fn typed_literal_ty(tl: &ast::TypedLiteral) -> Option<Ty> {
    if tl.date_kw().is_some() {
        Some(Ty::Date)
    } else if tl.time_kw().is_some() {
        Some(Ty::Time)
    } else if tl.datetime_kw().is_some() {
        Some(Ty::Datetime)
    } else if tl.timestamp_kw().is_some() {
        Some(Ty::Timestamp)
    } else if tl.numeric_kw().is_some() || tl.decimal_kw().is_some() {
        Some(Ty::Numeric)
    } else if tl.bignumeric_kw().is_some() || tl.bigdecimal_kw().is_some() {
        Some(Ty::BigNumeric)
    } else {
        None
    }
}

fn extract_literal_pattern(pat: &ast::LiteralPattern) -> Result<LiteralPat, String> {
    if let Some(tl) = pat.typed_literal() {
        let Some(ty) = typed_literal_ty(&tl) else {
            return Err(format!(
                "Unsupported typed literal pattern `{}`",
                tl.syntax().text()
            ));
        };
        return Ok(LiteralPat::Typed { node: tl, ty });
    }
    let neg = pat
        .syntax()
        .children_with_tokens()
        .any(|c| c.kind() == avenger_sql_syntax::SyntaxKind::MINUS);
    let lit_node = pat
        .literal()
        .ok_or_else(|| "Invalid literal pattern".to_string())?;
    if let Some(s) = lit_node.string_value() {
        return Ok(LiteralPat::Scalar {
            scalar: ScalarValue::Utf8View(Some(s.clone())),
            ty: Ty::StringLiteral(s.clone()),
            str_val: Some(s),
            bool_val: None,
        });
    }
    if let Some(b) = lit_node.bytes_value() {
        return Ok(LiteralPat::Scalar {
            scalar: ScalarValue::Binary(Some(b)),
            ty: Ty::Bytes,
            str_val: None,
            bool_val: None,
        });
    }
    if let Some(i) = lit_node.int_value() {
        let i = i64::try_from(i).map_err(|_| {
            format!(
                "Integer literal pattern `{}` is out of INT64 range",
                pat.syntax().text()
            )
        })?;
        let v = if neg {
            i.checked_neg().ok_or_else(|| {
                format!(
                    "Integer literal pattern `{}` is out of INT64 range",
                    pat.syntax().text()
                )
            })?
        } else {
            i
        };
        return Ok(LiteralPat::Scalar {
            scalar: ScalarValue::Int64(Some(v)),
            ty: Ty::Int64,
            str_val: None,
            bool_val: None,
        });
    }
    if let Some(f) = lit_node.float_value() {
        let v = if neg { -f } else { f };
        return Ok(LiteralPat::Scalar {
            scalar: ScalarValue::Float64(Some(v)),
            ty: Ty::Float64,
            str_val: None,
            bool_val: None,
        });
    }
    match lit_node.kind() {
        Some(ast::LiteralKind::True) => Ok(LiteralPat::Scalar {
            scalar: ScalarValue::Boolean(Some(true)),
            ty: Ty::Bool,
            str_val: None,
            bool_val: Some(true),
        }),
        Some(ast::LiteralKind::False) => Ok(LiteralPat::Scalar {
            scalar: ScalarValue::Boolean(Some(false)),
            ty: Ty::Bool,
            str_val: None,
            bool_val: Some(false),
        }),
        _ => Err(format!("Invalid literal pattern `{}`", pat.syntax().text())),
    }
}

fn coerce_bool_and(a: Expr, b: Expr) -> Expr {
    match (&a, &b) {
        (Expr::Literal(ScalarValue::Boolean(Some(true)), _), _) => b,
        (_, Expr::Literal(ScalarValue::Boolean(Some(true)), _)) => a,
        (Expr::Literal(ScalarValue::Boolean(Some(false)), _), _) => lit(false),
        (_, Expr::Literal(ScalarValue::Boolean(Some(false)), _)) => lit(false),
        _ => a.is_true().and(b.is_true()),
    }
}

fn coerce_bool_or(a: Expr, b: Expr) -> Expr {
    match (&a, &b) {
        (Expr::Literal(ScalarValue::Boolean(Some(true)), _), _) => lit(true),
        (_, Expr::Literal(ScalarValue::Boolean(Some(true)), _)) => lit(true),
        (Expr::Literal(ScalarValue::Boolean(Some(false)), _), _) => b,
        (_, Expr::Literal(ScalarValue::Boolean(Some(false)), _)) => a,
        _ => a.is_true().or(b.is_true()),
    }
}

/// Lower a list of `(condition, value)` arms into a single `Expr`, using `lazy_bool_case` for
/// booleans and `preserve_case_field` for extension metadata.
fn build_case_expr(
    conds: &[Expr],
    mut values: Vec<Expr>,
    ty: &Ty,
    schema: Option<&datafusion::common::DFSchema>,
) -> Option<Expr> {
    if *ty == Ty::Bool {
        return lazy_bool_case(conds, values).ok();
    }
    let else_expr = values.pop()?;
    let when_then: Vec<(Box<Expr>, Box<Expr>)> = conds
        .iter()
        .zip(values)
        .map(|(c, v)| (Box::new(c.clone()), Box::new(v)))
        .collect();
    let case_expr = Expr::Case(Case::new(None, when_then, Some(Box::new(else_expr))));
    Some(match schema {
        Some(schema) => preserve_case_field(case_expr, ty, schema),
        None => case_expr,
    })
}

/// Find the variant index in `variants` (if `target` is a union) that matches `variant_ty`.
fn matching_variant_indices(orig_ty: &Ty, target_ty: &Ty) -> Vec<usize> {
    let Ty::Union(orig_vs) = orig_ty else {
        return Vec::new();
    };
    let target_members: Vec<&Ty> = match target_ty {
        Ty::Union(ts) => ts.iter().collect(),
        other => vec![other],
    };
    let mut idxs = Vec::new();
    for (i, ov) in orig_vs.iter().enumerate() {
        if target_members.iter().any(|tm| types_overlap(ov, tm)) {
            idxs.push(i);
        }
    }
    idxs
}

fn types_overlap(a: &Ty, b: &Ty) -> bool {
    if same_type(a, b) {
        return true;
    }
    match (a, b) {
        (Ty::String, Ty::StringLiteral(_)) | (Ty::StringLiteral(_), Ty::String) => true,
        (Ty::Union(as_), _) => as_.iter().any(|x| types_overlap(x, b)),
        (_, Ty::Union(bs)) => bs.iter().any(|y| types_overlap(a, y)),
        (Ty::Struct(af), Ty::Struct(bf)) if af.len() == bf.len() => af
            .iter()
            .zip(bf)
            .all(|((an, at), (bn, bt))| an.eq_ignore_ascii_case(bn) && types_overlap(at, bt)),
        _ => false,
    }
}

/// Check if atom `atom_ty` satisfies a literal value `lit_ty`.
fn atom_matches_literal(atom_ty: &Ty, lit_ty: &Ty) -> bool {
    match (atom_ty, lit_ty) {
        (Ty::String, Ty::StringLiteral(_)) => true,
        (Ty::StringLiteral(a), Ty::StringLiteral(b)) => a == b,
        (Ty::Float64 | Ty::Numeric | Ty::BigNumeric, Ty::Int64) => true,
        (Ty::Numeric | Ty::BigNumeric | Ty::Float64, Ty::Float64) => true,
        (Ty::BigNumeric | Ty::Float64, Ty::Numeric) => true,
        (Ty::Float64, Ty::BigNumeric) => true,
        (Ty::Datetime, Ty::Date) => true,
        (Ty::Union(vs), _) if atom_ty.is_string_enum() => {
            vs.iter().any(|v| atom_matches_literal(v, lit_ty))
        }
        (a, b) => same_type(a, b),
    }
}

/// Compute the predicate and narrowed value expression for a subset of `orig_ty`'s variants.
fn subset_expr_and_pred(
    scrutinee: &Expr,
    orig_ty: &Ty,
    variant_idxs: &[usize],
) -> (Expr, Expr, Ty) {
    let Ty::Union(orig_vs) = orig_ty else {
        return (
            scrutinee.clone().is_not_null(),
            scrutinee.clone(),
            orig_ty.clone(),
        );
    };
    if variant_idxs.is_empty() {
        return (lit(false), scrutinee.clone(), Ty::Null);
    }
    if variant_idxs.len() == orig_vs.len() {
        return (
            scrutinee.clone().is_not_null(),
            scrutinee.clone(),
            orig_ty.clone(),
        );
    }
    if orig_ty.is_string_enum() {
        let mut pred = lit(false);
        let mut tys = Vec::new();
        for &i in variant_idxs {
            if let Ty::StringLiteral(s) = &orig_vs[i] {
                let p = scrutinee.clone().is_not_null().and(
                    scrutinee
                        .clone()
                        .eq(Expr::Literal(ScalarValue::Utf8View(Some(s.clone())), None)),
                );
                pred = coerce_bool_or(pred, p);
                tys.push(orig_vs[i].clone());
            }
        }
        let target_ty = Ty::union(tys).unwrap_or_else(|_| orig_ty.clone());
        let val = cast_to_field(scrutinee.clone(), &target_ty.field(""));
        return (pred, val, target_ty);
    }
    // Tagged-struct union.
    let mut tag_pred = lit(false);
    for &i in variant_idxs {
        tag_pred = coerce_bool_or(
            tag_pred,
            get_field(scrutinee.clone(), "__tag").eq(lit(i as i8)),
        );
    }
    let pred = coerce_bool_and(scrutinee.clone().is_not_null(), tag_pred);
    if variant_idxs.len() == 1 {
        let i = variant_idxs[0];
        let val = union::unpack(scrutinee.clone(), i);
        return (pred, val, orig_vs[i].clone());
    }
    let sub_tys: Vec<Ty> = variant_idxs.iter().map(|&i| orig_vs[i].clone()).collect();
    let target_ty = Ty::union(sub_tys).unwrap_or_else(|_| orig_ty.clone());
    let target_field = target_ty.field("");
    let remapped = union::cast_expr(scrutinee.clone(), orig_ty, &target_ty, true)
        .unwrap_or_else(|| cast_to_field(scrutinee.clone(), &target_field));
    (pred, remapped, target_ty)
}

impl Pass<'_> {
    #[allow(clippy::type_complexity)]
    fn plan_scrutinees(
        &mut self,
        scrutinee_ast: &ast::Expr,
        scope: Scope,
        prefix: &str,
    ) -> Option<(Vec<Scrutinee>, Vec<(String, Expr, Ty)>)> {
        let expr_asts: Vec<ast::Expr> = match unparen(scrutinee_ast.clone())? {
            ast::Expr::TupleExpr(t) => t.exprs().collect(),
            other => vec![other],
        };
        if expr_asts.is_empty() {
            return None;
        }
        let mut scrutinees = Vec::with_capacity(expr_asts.len());
        let mut bound_temps = Vec::new();
        for (i, ast_e) in expr_asts.iter().enumerate() {
            let narrow_path = narrow::extract_path(ast_e);
            let planned = self.expr(ast_e, scope)?;
            let ty = self.observed_ty(&planned, scope)?;
            let field = ty.field("");
            let expr = if union::is_simple(&planned) {
                planned
            } else {
                let id = format!("${prefix}_{}_{}", usize::from(ast_e.range().start()), i);
                let raw_var = locals::variable(&id, field.data_type().clone());
                let var = crate::library::form::preserve_field(raw_var, &field);
                bound_temps.push((id, planned, ty.clone()));
                var
            };
            scrutinees.push(Scrutinee {
                expr,
                ty,
                narrow_path,
            });
        }
        Some((scrutinees, bound_temps))
    }

    /// Compile a scalar `MATCH` expression.
    pub(super) fn match_expr_typed(
        &mut self,
        m: &ast::MatchExpr,
        expected: Option<super::expr::Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        let range = m.syntax().text_range();
        let scrutinee_ast = m.scrutinee()?;
        let (scrutinees, bound_temps) = self.plan_scrutinees(&scrutinee_ast, scope, "match_s")?;
        let orig_tys: Vec<Ty> = scrutinees.iter().map(|s| s.ty.clone()).collect();
        let mut domain = ProductDomain::from_types(&orig_tys);

        let mut origin_candidates: Vec<narrow::OriginShape> = Vec::new();
        let mut conds: Vec<Expr> = Vec::new();
        let mut results: Vec<Expr> = Vec::new();
        let mut seen_catch_all = false;

        for arm in m.match_arms() {
            let pattern_ast = arm.pattern()?;
            let arm_range = arm.syntax().text_range();
            let active_tys = domain.active_types();
            let compiled =
                self.compile_top_pattern(&pattern_ast, &scrutinees, &active_tys, &domain)?;
            let has_guard = arm.match_guard().is_some();

            // Compute arm narrowing BEFORE mutating `domain.uncovered` so wildcard/catch-all
            // arms still see the remaining active variants.
            let mut arm_narrow = scope.narrowings.cloned().unwrap_or_default();
            for (pos_i, s) in scrutinees.iter().enumerate() {
                if let Some(path) = &s.narrow_path {
                    if let (Ty::Union(_), Some(atoms)) = (&s.ty, &domain.positions[pos_i].atoms) {
                        let pre_active: BTreeSet<usize> = domain
                            .active_variant_indices(pos_i)
                            .unwrap_or_default()
                            .into_iter()
                            .collect();
                        let matched_idxs: Vec<usize> = match &compiled.per_pos_possible_atoms[pos_i]
                        {
                            Some(set) => set
                                .iter()
                                .filter_map(|&ai| atoms[ai].variant_idx)
                                .filter(|vi| pre_active.contains(vi))
                                .collect(),
                            None => pre_active.into_iter().collect(),
                        };
                        if !matched_idxs.is_empty() {
                            arm_narrow
                                .insert(path.clone(), Narrowing::new(s.ty.clone(), matched_idxs));
                        }
                    }
                }
            }

            let is_catch_all = !has_guard && is_catch_all_pattern(&pattern_ast);
            let (reachable, _) = domain.cover(&compiled.per_pos_possible_atoms, false);
            let _ = domain.cover(&compiled.per_pos_atoms, !has_guard);
            if !compiled.is_null_pattern
                && ((domain.cells.is_some() && reachable == 0)
                    || (domain.cells.is_none() && seen_catch_all))
            {
                self.warnings.push(Diagnostic::new(
                    arm_range,
                    "Unreachable WHEN branch: earlier arms already cover all matching variants",
                ));
            }
            if is_catch_all {
                seen_catch_all = true;
            }

            let frame = self.locals.len();
            let saved_narrowing = self.narrowing_stack.clone();
            for b in &compiled.bindings {
                let field = b.ty.field(&b.name);
                self.push_match_local(b.name.clone(), b.at, b.expr.clone(), field, frame);
                arm_narrow.shadow([b.name.as_str()]);
                for f in &mut self.narrowing_stack {
                    f.shadow([b.name.as_str()]);
                }
            }

            let guard_res = (|| -> Option<(Expr, Expr)> {
                let mut cond = compiled.predicate;
                let guard_scope = Scope {
                    narrowings: (!arm_narrow.is_empty()).then_some(&arm_narrow),
                    ..scope
                };
                if let Some(guard_ast) = arm.match_guard() {
                    let g_expr_ast = guard_ast.expr()?;
                    let g_planned =
                        self.condition(&g_expr_ast, guard_scope, "MATCH WHERE guard")?;
                    let (t_narrow, _) = self.extract_narrowings(&g_expr_ast, guard_scope);
                    arm_narrow = Narrowings::intersect(&arm_narrow, &t_narrow);
                    cond = lazy_bool_case(&[cond], vec![g_planned.is_true(), lit(false)]).ok()?;
                }
                let body_scope = Scope {
                    narrowings: (!arm_narrow.is_empty()).then_some(&arm_narrow),
                    ..scope
                };
                let res_ast = arm.result()?;
                if let Some(eff) = self.effective_narrowings(body_scope) {
                    if let Some(orig) = narrow::branch_origin_shape(&res_ast, &eff) {
                        origin_candidates.push(orig);
                    }
                }
                let res = self.typed_child(&res_ast, expected, body_scope)?;
                Some((cond, res))
            })();

            self.locals.truncate(frame);
            self.narrowing_stack = saved_narrowing;
            let (cond, res) = guard_res?;
            conds.push(cond);
            results.push(res);
        }

        let otherwise = if let Some(else_clause) = m.else_clause() {
            let else_ast = else_clause.expr()?;
            let mut else_narrow = scope.narrowings.cloned().unwrap_or_default();
            for (pos_i, s) in scrutinees.iter().enumerate() {
                if let (Some(path), Some(idxs)) =
                    (&s.narrow_path, domain.active_variant_indices(pos_i))
                {
                    else_narrow.insert(path.clone(), Narrowing::new(s.ty.clone(), idxs));
                }
            }
            let else_scope = Scope {
                narrowings: (!else_narrow.is_empty()).then_some(&else_narrow),
                ..scope
            };
            if let Some(eff) = self.effective_narrowings(else_scope) {
                if let Some(orig) = narrow::branch_origin_shape(&else_ast, &eff) {
                    origin_candidates.push(orig);
                }
            }
            Some(self.typed_child(&else_ast, expected, else_scope)?)
        } else {
            if domain.has_uncovered() {
                let missing = domain.uncovered_labels();
                self.error(
                    range,
                    format!(
                        "Non-exhaustive MATCH: unhandled variant(s) {}",
                        missing.join(", ")
                    ),
                );
                return None;
            }
            if domain.cells.is_none() && !seen_catch_all {
                self.error(
                    range,
                    "Non-exhaustive MATCH: add an ELSE clause or wildcard `_` arm for open-domain scrutinee",
                );
                return None;
            }
            None
        };

        let mut all_values = results;
        all_values.extend(otherwise.clone());
        let (mut values, ty) = self.unify_branch_results(
            all_values,
            expected.map(|e| e.ty),
            &origin_candidates,
            range,
            "The results of MATCH",
            scope,
        )?;
        if otherwise.is_none() {
            // SQL NULL propagation when no arm matched NULL.
            values.push(crate::library::form::null_of_field(&ty.field("")));
        }

        let target_field = ty.field("");
        let mut expr = build_case_expr(&conds, values, &ty, scope.schema)?;
        for (id, value, _) in bound_temps.into_iter().rev() {
            expr = locals::bind(id, value, expr);
        }
        Some(crate::library::form::preserve_field(expr, &target_field))
    }

    /// Compile batch or streaming `|> MATCH`.
    pub(super) fn pipe_match(&mut self, rows: Rows, op: &ast::PipeMatch, range: TextRange) -> Rows {
        let Some(scrutinee_ast) = op.scrutinee() else {
            return rows.fail();
        };
        let Some(input_plan) = rows.plan.clone() else {
            return rows.fail();
        };
        let expr_asts: Vec<ast::Expr> = match unparen(scrutinee_ast.clone()) {
            Some(ast::Expr::TupleExpr(t)) => t.exprs().collect(),
            Some(other) => vec![other],
            None => return rows.fail(),
        };
        if expr_asts.is_empty() {
            return rows.fail();
        }

        // Materialize any non-simple scrutinee expression once onto the input plan as a hidden
        // column so volatile/complex scrutinees evaluate once per row in batch and streaming modes.
        let mut working_plan = input_plan.clone();
        let mut scrutinees: Vec<Scrutinee> = Vec::with_capacity(expr_asts.len());
        let mut added_hidden = false;
        let mut extra_exprs: Vec<Expr> = Vec::new();
        let scope = Scope::of(&rows, "Pipe MATCH scrutinee");
        let name = self.qualifiers.fresh(&format!("match_{}", self.script));
        let name_str = name.table().to_string();
        let qualifier = TableReference::bare(name_str.clone());

        for (i, ast_e) in expr_asts.iter().enumerate() {
            let narrow_path = narrow::extract_path(ast_e);
            let Some(planned) = self.expr(ast_e, scope) else {
                return rows.fail();
            };
            let Some(ty) = self.observed_ty(&planned, scope) else {
                return rows.fail();
            };
            let expr = if matches!(planned, Expr::Column(_)) {
                planned
            } else {
                added_hidden = true;
                let hidden = format!("$ms_{i}");
                extra_exprs.push(planned.alias_qualified(Some(qualifier.clone()), &hidden));
                Expr::Column(Column::new(Some(qualifier.clone()), &hidden))
            };
            scrutinees.push(Scrutinee {
                expr,
                ty,
                narrow_path,
            });
        }
        if added_hidden {
            let mut proj: Vec<Expr> = working_plan
                .schema()
                .columns()
                .into_iter()
                .map(Expr::Column)
                .collect();
            proj.extend(extra_exprs);
            working_plan = match LogicalPlanBuilder::from(working_plan)
                .project(proj)
                .and_then(|b| b.build())
            {
                Ok(p) => p,
                Err(e) => {
                    self.datafusion_error(range, e);
                    return rows.fail();
                }
            };
        }

        let streaming = self.streams.in_stream_query;
        let orig_tys: Vec<Ty> = scrutinees.iter().map(|s| s.ty.clone()).collect();
        let mut domain = ProductDomain::from_types(&orig_tys);

        let pipe_arms: Vec<ast::PipeMatchArm> = op.pipe_match_arms().collect();
        let else_arm = op.if_else();

        struct PreparedArm {
            cond: Expr,
            subpipeline: Option<ast::Subpipeline>,
            at: TextRange,
            bindings: Vec<PatBinding>,
            narrow: Narrowings,
            is_else: bool,
        }

        let mut prepared = Vec::with_capacity(pipe_arms.len() + usize::from(else_arm.is_some()));
        let mut ok = true;
        let work_rows = Rows {
            plan: Some(working_plan.clone()),
            ..rows.clone()
        };
        let work_scope = Scope::of(&work_rows, "Pipe MATCH");

        for arm in &pipe_arms {
            let Some(pat_ast) = arm.pattern() else {
                ok = false;
                continue;
            };
            let arm_range = arm.syntax().text_range();
            let active_tys = domain.active_types();
            let Some(compiled) =
                self.compile_top_pattern(&pat_ast, &scrutinees, &active_tys, &domain)
            else {
                ok = false;
                continue;
            };
            let has_guard = arm.match_guard().is_some();
            let mut arm_narrow = Narrowings::default();
            for (pos_i, s) in scrutinees.iter().enumerate() {
                if let Some(path) = &s.narrow_path {
                    if let (Ty::Union(_), Some(atoms)) = (&s.ty, &domain.positions[pos_i].atoms) {
                        let pre_active: BTreeSet<usize> = domain
                            .active_variant_indices(pos_i)
                            .unwrap_or_default()
                            .into_iter()
                            .collect();
                        let matched_idxs: Vec<usize> = match &compiled.per_pos_possible_atoms[pos_i]
                        {
                            Some(set) => set
                                .iter()
                                .filter_map(|&ai| atoms[ai].variant_idx)
                                .filter(|vi| pre_active.contains(vi))
                                .collect(),
                            None => pre_active.into_iter().collect(),
                        };
                        if !matched_idxs.is_empty() {
                            arm_narrow
                                .insert(path.clone(), Narrowing::new(s.ty.clone(), matched_idxs));
                        }
                    }
                }
            }
            let (reachable, _) = domain.cover(&compiled.per_pos_possible_atoms, false);
            let _ = domain.cover(&compiled.per_pos_atoms, !has_guard);
            if !compiled.is_null_pattern && domain.cells.is_some() && reachable == 0 {
                self.warnings.push(Diagnostic::new(
                    arm_range,
                    "Unreachable WHEN branch: earlier arms already cover all matching variants",
                ));
            }
            let mut cond = compiled.predicate;
            if let Some(guard_ast) = arm.match_guard() {
                let frame = self.locals.len();
                let saved_narrowing = self.narrowing_stack.clone();
                for b in &compiled.bindings {
                    let field = b.ty.field(&b.name);
                    self.push_match_local(b.name.clone(), b.at, b.expr.clone(), field, frame);
                    arm_narrow.shadow([b.name.as_str()]);
                    for f in &mut self.narrowing_stack {
                        f.shadow([b.name.as_str()]);
                    }
                }
                let g_scope = Scope {
                    narrowings: (!arm_narrow.is_empty()).then_some(&arm_narrow),
                    ..work_scope
                };
                if let Some(g_expr_ast) = guard_ast.expr() {
                    match self.condition(&g_expr_ast, g_scope, "MATCH WHERE guard") {
                        Some(g_planned) => {
                            let pred = g_planned
                                .exists(|e| Ok(matches!(e, Expr::Exists(_) | Expr::InSubquery(_))))
                                .unwrap_or(false);
                            if pred {
                                self.report(g_expr_ast.syntax().text_range(), PER_ROW_PREDICATE);
                                ok = false;
                            }
                            if self
                                .scalar(
                                    &g_planned,
                                    g_expr_ast.syntax().text_range(),
                                    work_rows.schema(),
                                )
                                .is_none()
                            {
                                ok = false;
                            }
                            let (t_narrow, _) = self.extract_narrowings(&g_expr_ast, g_scope);
                            arm_narrow = Narrowings::intersect(&arm_narrow, &t_narrow);
                            cond = lazy_bool_case(&[cond], vec![g_planned.is_true(), lit(false)])
                                .unwrap_or(lit(false));
                        }
                        None => ok = false,
                    }
                }
                self.locals.truncate(frame);
                self.narrowing_stack = saved_narrowing;
            }

            let sub = arm.subpipeline();
            let branch_at = sub.as_ref().map_or(arm_range, |s| s.syntax().text_range());
            prepared.push(PreparedArm {
                cond,
                subpipeline: sub,
                at: branch_at,
                bindings: compiled.bindings,
                narrow: arm_narrow,
                is_else: false,
            });
        }

        if let Some(else_clause) = else_arm {
            let mut else_narrow = Narrowings::default();
            for (pos_i, s) in scrutinees.iter().enumerate() {
                if let (Some(path), Some(idxs)) =
                    (&s.narrow_path, domain.active_variant_indices(pos_i))
                {
                    else_narrow.insert(path.clone(), Narrowing::new(s.ty.clone(), idxs));
                }
            }
            let sub = else_clause.subpipeline();
            let branch_at = sub.as_ref().map_or(else_clause.syntax().text_range(), |s| {
                s.syntax().text_range()
            });
            prepared.push(PreparedArm {
                cond: lit(true),
                subpipeline: sub,
                at: branch_at,
                bindings: Vec::new(),
                narrow: else_narrow,
                is_else: true,
            });
        }

        if prepared.is_empty() || !ok {
            return rows.fail();
        }

        let has_else = prepared.last().is_some_and(|a| a.is_else);
        let conds: Vec<Expr> = prepared
            .iter()
            .filter(|a| !a.is_else)
            .map(|a| a.cond.clone())
            .collect();

        let branch_base_plan = if streaming {
            LogicalPlan::EmptyRelation(datafusion::logical_expr::EmptyRelation {
                produce_one_row: false,
                schema: std::sync::Arc::clone(working_plan.schema()),
            })
        } else {
            working_plan.clone()
        };

        // For batch mode, number each row with its matching arm index (1..=N, or 0 for unmatched).
        let batch_arms: Option<Vec<LogicalPlan>> = if !streaming {
            let whens: Vec<(Box<Expr>, Box<Expr>)> = conds
                .iter()
                .enumerate()
                .map(|(i, c)| (Box::new(c.clone()), Box::new(lit(i as i64 + 1))))
                .collect();
            let default_arm = if has_else {
                lit(prepared.len() as i64)
            } else {
                lit(0i64)
            };
            let number = Expr::Case(Case::new(None, whens, Some(Box::new(default_arm))));
            let cols: Vec<Expr> = working_plan
                .schema()
                .columns()
                .into_iter()
                .map(Expr::Column)
                .collect();
            let tag_col = Column::new(Some(qualifier.clone()), "$mbranch");
            let mut exprs = cols.clone();
            exprs.push(number.alias_qualified(Some(qualifier.clone()), "$mbranch"));
            let built = LogicalPlanBuilder::from(working_plan.clone())
                .project(exprs)
                .and_then(|b| b.build())
                .map(shared)
                .and_then(|numbered| {
                    (1..=prepared.len())
                        .map(|k| {
                            LogicalPlanBuilder::from(numbered.clone())
                                .filter(Expr::Column(tag_col.clone()).eq(lit(k as i64)))?
                                .project(cols.clone())?
                                .build()
                        })
                        .collect::<Result<Vec<_>>>()
                });
            match built {
                Ok(a) => Some(a),
                Err(e) => {
                    self.datafusion_error(range, e);
                    return rows.fail();
                }
            }
        } else {
            None
        };

        let mut branches: Vec<(Rows, TextRange)> = Vec::with_capacity(prepared.len());
        for (i, arm) in prepared.iter().enumerate() {
            let arm_plan = if streaming {
                branch_base_plan.clone()
            } else {
                batch_arms.as_ref().unwrap()[i].clone()
            };
            let arm_input = Rows {
                plan: Some(arm_plan),
                ..work_rows.clone()
            };
            let output = match &arm.subpipeline {
                Some(sub) => {
                    let frame = self.locals.len();
                    let with_names = self.with_names.len();
                    let mut arm_narrow = match self.narrowing_stack.last() {
                        Some(top) => Narrowings::intersect(top, &arm.narrow),
                        None => arm.narrow.clone(),
                    };
                    for b in &arm.bindings {
                        let field = b.ty.field(&b.name);
                        self.push_match_local(b.name.clone(), b.at, b.expr.clone(), field, frame);
                        arm_narrow.shadow([b.name.as_str()]);
                    }
                    self.narrowing_stack.push(arm_narrow);
                    let out = if streaming {
                        let mut dummy_rec = None;
                        let mut dummy_part = None;
                        self.stream_pipe_operators(
                            arm_input.clone(),
                            sub.pipe_operators(),
                            false,
                            &mut dummy_rec,
                            &mut dummy_part,
                        )
                        .unwrap_or_else(|| arm_input.fail())
                    } else {
                        self.operators(arm_input, sub.pipe_operators())
                    };
                    self.narrowing_stack.pop();
                    self.with_names.truncate(with_names);
                    self.locals.truncate(frame);
                    out
                }
                None => arm_input.fail(),
            };
            branches.push((output, arm.at));
        }

        let columns: Vec<Col> = branches[0].0.columns.clone();
        let failed = || Rows::failed(columns.clone(), Vec::new());
        if branches.iter().any(|(b, _)| b.plan.is_none()) {
            return failed();
        }
        if !self.same_names(&branches, None) {
            return failed();
        }
        let correlated = working_plan
            .all_out_ref_exprs()
            .into_iter()
            .next()
            .is_some()
            || branches.iter().any(|(b, _)| {
                b.plan
                    .as_ref()
                    .is_some_and(|p| !p.all_out_ref_exprs().is_empty())
            });
        if correlated {
            self.error(range, ENCLOSING);
            return failed();
        }
        let Some(types) = self.common_types(&branches, range, None) else {
            return failed();
        };

        let built: Result<LogicalPlan> = (|| {
            if streaming {
                let mut branch_filters = Vec::with_capacity(branches.len());
                let mut branch_exprs: Vec<Vec<Expr>> = Vec::with_capacity(branches.len());
                for (branch, _) in &branches {
                    let conformed = self.conformed(branch, &types, false, &qualifier)?;
                    let (filter, exprs) = collapse_linear_branch(&conformed)?;
                    branch_filters.push(filter);
                    branch_exprs.push(exprs);
                }
                let mut plan = working_plan;
                let need_filter = !has_else || branch_filters.iter().any(Option::is_some);
                if need_filter {
                    let mut filter_values: Vec<Expr> = branch_filters
                        .into_iter()
                        .map(|f| match f {
                            Some(p) => p.is_true(),
                            None => lit(true),
                        })
                        .collect();
                    if !has_else {
                        filter_values.push(lit(false));
                    }
                    let combined = lazy_bool_case(&conds, filter_values)?;
                    plan = LogicalPlanBuilder::from(plan).filter(combined)?.build()?;
                }
                let mut proj_exprs = Vec::with_capacity(types.len());
                for (col_idx, (ty, _)) in types.iter().enumerate() {
                    let mut col_values: Vec<Expr> = branch_exprs
                        .iter()
                        .map(|exprs| exprs[col_idx].clone())
                        .collect();
                    let value = if col_values.iter().all(|e| e == &col_values[0])
                        && (has_else || matches!(col_values[0], Expr::Column(_)))
                    {
                        col_values[0].clone()
                    } else {
                        if !has_else {
                            col_values.push(crate::library::form::null_of_field(&ty.field("")));
                        }
                        build_case_expr(&conds, col_values, ty, Some(plan.schema()))
                            .expect("CASE expression")
                    };
                    proj_exprs
                        .push(value.alias_qualified(Some(qualifier.clone()), output_name(col_idx)));
                }
                LogicalPlanBuilder::from(plan).project(proj_exprs)?.build()
            } else {
                let mut union_builder: Option<LogicalPlanBuilder> = None;
                let arms = batch_arms.as_ref().unwrap();
                for (index, (branch, _)) in branches.iter().enumerate() {
                    let mut b = branch.clone().unordered();
                    if prepared[index]
                        .subpipeline
                        .as_ref()
                        .is_some_and(|s| !no_rows_from_none(s))
                    {
                        let plan = b.plan.take().expect("branch plan");
                        b.plan = Some(guard(plan, &arms[index], &qualifier, index)?);
                    }
                    let conformed = self.conformed(&b, &types, false, &qualifier)?;
                    union_builder = Some(match union_builder {
                        Some(ub) => ub.union(conformed)?,
                        None => LogicalPlanBuilder::from(conformed),
                    });
                }
                let union_plan = union_builder.expect("at least one arm").build()?;
                let exprs: Vec<Expr> = union_plan
                    .schema()
                    .columns()
                    .into_iter()
                    .map(|c| {
                        let cname = c.name.clone();
                        Expr::Column(c).alias_qualified(Some(qualifier.clone()), cname)
                    })
                    .collect();
                LogicalPlanBuilder::from(union_plan).project(exprs)?.build()
            }
        })();

        let plan = match built {
            Ok(p) => p,
            Err(e) => {
                self.datafusion_error(range, e);
                return failed();
            }
        };
        self.finish_rows(plan, &rows, &branches, name_str, qualifier, false)
    }

    fn compile_top_pattern(
        &mut self,
        pat: &ast::Pattern,
        scrutinees: &[Scrutinee],
        active_tys: &[Ty],
        domain: &ProductDomain,
    ) -> Option<CompiledPattern> {
        if scrutinees.len() == 1 {
            return self.compile_pattern(
                pat,
                &scrutinees[0].expr,
                &active_tys[0],
                &scrutinees[0].ty,
                domain.positions[0].atoms.as_deref(),
            );
        }
        // Multi-scrutinee tuple match.
        match pat {
            ast::Pattern::WildcardPattern(_) => Some(CompiledPattern {
                predicate: lit(true),
                bindings: Vec::new(),
                per_pos_atoms: vec![None; scrutinees.len()],
                per_pos_possible_atoms: vec![None; scrutinees.len()],
                matches_null: true,
                narrowed_ty: Ty::Null,
                is_null_pattern: false,
            }),
            ast::Pattern::TuplePattern(tp) => {
                let subs: Vec<ast::Pattern> = tp.patterns().collect();
                if subs.len() != scrutinees.len() {
                    self.error(
                        tp.syntax().text_range(),
                        format!(
                            "Tuple pattern has {} element(s), but MATCH scrutinee has {}",
                            subs.len(),
                            scrutinees.len()
                        ),
                    );
                    return None;
                }
                let mut pred = lit(true);
                let mut bindings = Vec::new();
                let mut per_pos_atoms = Vec::with_capacity(scrutinees.len());
                let mut per_pos_possible_atoms = Vec::with_capacity(scrutinees.len());
                let mut matches_null = true;
                let mut any_null_elem = false;
                for (i, sub) in subs.iter().enumerate() {
                    let compiled = self.compile_pattern(
                        sub,
                        &scrutinees[i].expr,
                        &active_tys[i],
                        &scrutinees[i].ty,
                        domain.positions[i].atoms.as_deref(),
                    )?;
                    pred = coerce_bool_and(pred, compiled.predicate);
                    bindings.extend(compiled.bindings);
                    per_pos_atoms.push(compiled.per_pos_atoms[0].clone());
                    per_pos_possible_atoms.push(compiled.per_pos_possible_atoms[0].clone());
                    matches_null = matches_null && compiled.matches_null;
                    any_null_elem |= compiled.is_null_pattern;
                }
                Some(CompiledPattern {
                    predicate: pred,
                    bindings,
                    per_pos_atoms,
                    per_pos_possible_atoms,
                    matches_null,
                    narrowed_ty: Ty::Null,
                    is_null_pattern: any_null_elem,
                })
            }
            ast::Pattern::OrPattern(or) => {
                let alts: Vec<ast::Pattern> = or.patterns().collect();
                self.compile_or_patterns(&alts, or.syntax().text_range(), |pass, alt| {
                    pass.compile_top_pattern(alt, scrutinees, active_tys, domain)
                })
            }
            _ => {
                self.error(
                    pat.syntax().text_range(),
                    "Expected a tuple pattern `(p1, p2, ...)` or `_` for tuple MATCH scrutinee",
                );
                None
            }
        }
    }

    fn compile_or_patterns<F>(
        &mut self,
        alts: &[ast::Pattern],
        range: TextRange,
        mut compile_one: F,
    ) -> Option<CompiledPattern>
    where
        F: FnMut(&mut Self, &ast::Pattern) -> Option<CompiledPattern>,
    {
        if alts.is_empty() {
            return None;
        }
        let mut compiled_alts = Vec::with_capacity(alts.len());
        for alt in alts {
            compiled_alts.push(compile_one(self, alt)?);
        }
        // Check identical binding sets across alternatives.
        let first_names: Vec<String> = compiled_alts[0]
            .bindings
            .iter()
            .map(|b| b.name.to_ascii_lowercase())
            .collect();
        for alt in &compiled_alts[1..] {
            let names: Vec<String> = alt
                .bindings
                .iter()
                .map(|b| b.name.to_ascii_lowercase())
                .collect();
            if names.len() != first_names.len() || first_names.iter().any(|n| !names.contains(n)) {
                self.error(
                    range,
                    "Every alternative of an or-pattern (`|`) must bind the same variable names",
                );
                return None;
            }
        }
        let mut pred = lit(false);
        let alt_preds: Vec<Expr> = compiled_alts.iter().map(|a| a.predicate.clone()).collect();
        for p in &alt_preds {
            pred = coerce_bool_or(pred, p.clone());
        }
        let mut merged_bindings = Vec::new();
        for first_b in &compiled_alts[0].bindings {
            let key = first_b.name.to_ascii_lowercase();
            let mut per_alt = Vec::with_capacity(compiled_alts.len());
            let mut observed = Vec::with_capacity(compiled_alts.len());
            for alt in &compiled_alts {
                let b = alt
                    .bindings
                    .iter()
                    .find(|x| x.name.to_ascii_lowercase() == key)
                    .expect("verified identical binding set");
                observed.push((b.ty.clone(), false));
                per_alt.push((b.expr.clone(), b.ty.clone()));
            }
            let Some(common_ty) = column_supertype(&observed) else {
                self.error(
                    range,
                    format!(
                        "Binding `{}` has incompatible types across or-pattern alternatives",
                        first_b.name
                    ),
                );
                return None;
            };
            let expr = if per_alt.len() == 1 || per_alt.iter().all(|(e, _)| e == &per_alt[0].0) {
                per_alt[0].0.clone()
            } else {
                let target_field = common_ty.field("");
                let mut values: Vec<Expr> = per_alt
                    .into_iter()
                    .map(|(e, from_ty)| {
                        union::upcast_expr(e.clone(), &from_ty, &common_ty).unwrap_or_else(|| {
                            if crate::types::has_extension(&target_field) {
                                cast_to_field(e, &target_field)
                            } else {
                                datafusion::logical_expr::cast(e, common_ty.arrow())
                            }
                        })
                    })
                    .collect();
                let cond_slice = &alt_preds[..values.len() - 1];
                build_case_expr(cond_slice, std::mem::take(&mut values), &common_ty, None)?
            };
            merged_bindings.push(PatBinding {
                name: first_b.name.clone(),
                at: first_b.at,
                expr,
                ty: common_ty,
            });
        }
        // Merge per-position atom sets (union across alternatives).
        let merge_atom_sets = |pick: fn(&CompiledPattern) -> &[Option<Vec<usize>>]| {
            let n_pos = pick(&compiled_alts[0]).len();
            let mut merged = Vec::with_capacity(n_pos);
            for p in 0..n_pos {
                if compiled_alts.iter().any(|a| pick(a)[p].is_none()) {
                    merged.push(None);
                } else {
                    let mut set = Vec::new();
                    for a in &compiled_alts {
                        for &ai in pick(a)[p].as_ref().unwrap() {
                            if !set.contains(&ai) {
                                set.push(ai);
                            }
                        }
                    }
                    set.sort_unstable();
                    merged.push(Some(set));
                }
            }
            merged
        };
        let per_pos_atoms = merge_atom_sets(|a| &a.per_pos_atoms);
        let per_pos_possible_atoms = merge_atom_sets(|a| &a.per_pos_possible_atoms);
        let matches_null = compiled_alts.iter().any(|a| a.matches_null);
        let mut distinct_non_null = Vec::new();
        for a in &compiled_alts {
            if !a.is_null_pattern
                && !distinct_non_null
                    .iter()
                    .any(|t: &Ty| same_type(t, &a.narrowed_ty))
            {
                distinct_non_null.push(a.narrowed_ty.clone());
            }
        }
        let narrowed_tys: Vec<(Ty, bool)> = compiled_alts
            .iter()
            .map(|a| (a.narrowed_ty.clone(), false))
            .collect();
        let narrowed_ty = match distinct_non_null.len() {
            0 => Ty::Null,
            1 => distinct_non_null.into_iter().next().unwrap(),
            _ => Ty::union(distinct_non_null)
                .ok()
                .or_else(|| column_supertype(&narrowed_tys))
                .unwrap_or_else(|| compiled_alts[0].narrowed_ty.clone()),
        };
        let is_null_pattern = compiled_alts.iter().all(|a| a.is_null_pattern);
        Some(CompiledPattern {
            predicate: pred,
            bindings: merged_bindings,
            per_pos_atoms,
            per_pos_possible_atoms,
            matches_null,
            narrowed_ty,
            is_null_pattern,
        })
    }

    fn compile_pattern(
        &mut self,
        pat: &ast::Pattern,
        scrutinee: &Expr,
        active_ty: &Ty,
        orig_ty: &Ty,
        atoms: Option<&[Atom]>,
    ) -> Option<CompiledPattern> {
        let range = pat.syntax().text_range();
        let all_atoms = || atoms.map(|list| (0..list.len()).collect::<Vec<_>>());
        match pat {
            ast::Pattern::WildcardPattern(_) => Some(CompiledPattern {
                predicate: lit(true),
                bindings: Vec::new(),
                per_pos_atoms: vec![all_atoms()],
                per_pos_possible_atoms: vec![all_atoms()],
                matches_null: true,
                narrowed_ty: active_ty.clone(),
                is_null_pattern: false,
            }),
            ast::Pattern::NullPattern(_) => Some(CompiledPattern {
                predicate: scrutinee.clone().is_null(),
                bindings: Vec::new(),
                per_pos_atoms: vec![Some(Vec::new())],
                per_pos_possible_atoms: vec![Some(Vec::new())],
                matches_null: true,
                narrowed_ty: Ty::Null,
                is_null_pattern: true,
            }),
            ast::Pattern::LiteralPattern(lp) => {
                let lit_pat = match extract_literal_pattern(lp) {
                    Ok(p) => p,
                    Err(msg) => {
                        self.error(range, msg);
                        return None;
                    }
                };
                let lit_ty = lit_pat.ty();
                let str_opt = lit_pat.str_val();
                let bool_opt = lit_pat.bool_val();
                if let Ty::Union(orig_vs) = orig_ty {
                    let match_res = if str_opt.is_some() {
                        let str_matches: Vec<usize> = orig_vs
                            .iter()
                            .enumerate()
                            .filter_map(|(i, v)| match v {
                                Ty::StringLiteral(s) if Some(s.as_str()) == str_opt => Some(i),
                                Ty::String => Some(i),
                                _ => None,
                            })
                            .collect();
                        let exact_lit = str_matches
                            .iter()
                            .copied()
                            .find(|&i| matches!(orig_vs[i], Ty::StringLiteral(_)));
                        if let Some(i) = exact_lit {
                            Ok(i)
                        } else if str_matches.len() == 1 {
                            Ok(str_matches[0])
                        } else if str_matches.is_empty() {
                            Err(format!(
                                "Literal '{}' cannot match type {orig_ty}",
                                str_opt.unwrap_or_default()
                            ))
                        } else {
                            Err(format!(
                                "Literal '{}' ambiguously matches multiple variants of {orig_ty}",
                                str_opt.unwrap_or_default()
                            ))
                        }
                    } else {
                        let mut best: Option<(u32, Vec<usize>)> = None;
                        for (i, v) in orig_vs.iter().enumerate() {
                            if let Some(cost) =
                                crate::library::form::coercion_value(lit_ty, true, str_opt, v)
                            {
                                match &mut best {
                                    None => best = Some((cost, vec![i])),
                                    Some((bc, idxs)) if cost < *bc => {
                                        *bc = cost;
                                        *idxs = vec![i];
                                    }
                                    Some((bc, idxs)) if cost == *bc => idxs.push(i),
                                    _ => {}
                                }
                            }
                        }
                        match best {
                            Some((_, idxs)) if idxs.len() == 1 => Ok(idxs[0]),
                            Some((_, _)) => Err(format!(
                                "Literal pattern of type {lit_ty} ambiguously matches multiple variants of {orig_ty}"
                            )),
                            None => Err(format!(
                                "Literal pattern of type {lit_ty} cannot match type {orig_ty}"
                            )),
                        }
                    };
                    let vi = match match_res {
                        Ok(i) => i,
                        Err(msg) => {
                            self.error(range, msg);
                            return None;
                        }
                    };
                    let variant_ty = &orig_vs[vi];
                    if matches!(variant_ty, Ty::StringLiteral(_)) {
                        let (pred, _, _) = subset_expr_and_pred(scrutinee, orig_ty, &[vi]);
                        let matched_atoms = atoms.map(|list| {
                            list.iter()
                                .enumerate()
                                .filter(|(_, a)| a.variant_idx == Some(vi))
                                .map(|(i, _)| i)
                                .collect()
                        });
                        return Some(CompiledPattern {
                            predicate: pred,
                            bindings: Vec::new(),
                            per_pos_possible_atoms: vec![matched_atoms.clone()],
                            per_pos_atoms: vec![matched_atoms],
                            matches_null: false,
                            narrowed_ty: variant_ty.clone(),
                            is_null_pattern: false,
                        });
                    }
                    if *variant_ty == Ty::Bool {
                        if let Some(b) = bool_opt {
                            let (tag_pred, unpacked_val, _) =
                                subset_expr_and_pred(scrutinee, orig_ty, &[vi]);
                            let pred = coerce_bool_and(tag_pred, unpacked_val.eq(lit(b)));
                            let matched_atoms = atoms.map(|list| {
                                list.iter()
                                    .enumerate()
                                    .filter(|(_, a)| {
                                        a.variant_idx == Some(vi) && a.bool_val == Some(b)
                                    })
                                    .map(|(i, _)| i)
                                    .collect()
                            });
                            return Some(CompiledPattern {
                                predicate: pred,
                                bindings: Vec::new(),
                                per_pos_possible_atoms: vec![matched_atoms.clone()],
                                per_pos_atoms: vec![matched_atoms],
                                matches_null: false,
                                narrowed_ty: Ty::Bool,
                                is_null_pattern: false,
                            });
                        }
                    }
                    let (tag_pred, unpacked_val, _) =
                        subset_expr_and_pred(scrutinee, orig_ty, &[vi]);
                    let rhs = self.coerce_literal_pat_expr(&lit_pat, variant_ty)?;
                    let pred = coerce_bool_and(tag_pred, unpacked_val.eq(rhs));
                    let possible_atoms = atoms.map(|list| {
                        list.iter()
                            .enumerate()
                            .filter(|(_, a)| a.variant_idx == Some(vi))
                            .map(|(i, _)| i)
                            .collect()
                    });
                    return Some(CompiledPattern {
                        predicate: pred,
                        bindings: Vec::new(),
                        per_pos_atoms: vec![Some(Vec::new())],
                        per_pos_possible_atoms: vec![possible_atoms],
                        matches_null: false,
                        narrowed_ty: variant_ty.clone(),
                        is_null_pattern: false,
                    });
                }
                if !atom_matches_literal(orig_ty, lit_ty) {
                    let msg = if matches!(orig_ty, Ty::StringLiteral(_)) {
                        format!("Literal pattern cannot match singleton type {orig_ty}")
                    } else {
                        format!(
                            "Literal pattern of type {lit_ty} cannot match scrutinee of type {orig_ty}"
                        )
                    };
                    self.error(range, msg);
                    return None;
                }
                let rhs = self.coerce_literal_pat_expr(&lit_pat, orig_ty)?;
                let pred = scrutinee
                    .clone()
                    .is_not_null()
                    .and(scrutinee.clone().eq(rhs));
                let matched_atoms = if *orig_ty == Ty::Bool {
                    atoms.map(|list| {
                        list.iter()
                            .enumerate()
                            .filter(|(_, a)| a.bool_val == bool_opt)
                            .map(|(i, _)| i)
                            .collect()
                    })
                } else if matches!(orig_ty, Ty::StringLiteral(_)) {
                    atoms.map(|list| (0..list.len()).collect())
                } else {
                    atoms.map(|list| {
                        list.iter()
                            .enumerate()
                            .filter(|(_, a)| atom_matches_literal(&a.ty, lit_ty))
                            .map(|(i, _)| i)
                            .collect()
                    })
                };
                let narrowed_ty = if matches!(orig_ty, Ty::StringLiteral(_)) {
                    lit_ty.clone()
                } else {
                    orig_ty.clone()
                };
                Some(CompiledPattern {
                    predicate: pred,
                    bindings: Vec::new(),
                    per_pos_possible_atoms: vec![matched_atoms.clone()],
                    per_pos_atoms: vec![matched_atoms],
                    matches_null: false,
                    narrowed_ty,
                    is_null_pattern: false,
                })
            }
            ast::Pattern::TypePattern(tp) => {
                let ty_ast = tp.ty()?;
                let target_ty = self.body_type(&ty_ast)?;
                self.compile_type_pattern(scrutinee, orig_ty, &target_ty, atoms, range)
            }
            ast::Pattern::AsPattern(ap) => {
                let inner_ast = ap.pattern()?;
                let mut compiled =
                    self.compile_pattern(&inner_ast, scrutinee, active_ty, orig_ty, atoms)?;
                let name = ap.name()?;
                let text = name.text()?;
                compiled.bindings.push(build_as_binding(
                    text,
                    name.syntax().text_range(),
                    scrutinee,
                    orig_ty,
                    &compiled,
                ));
                Some(compiled)
            }
            ast::Pattern::OrPattern(or) => {
                let alts: Vec<ast::Pattern> = or.patterns().collect();
                self.compile_or_patterns(&alts, range, |pass, alt| {
                    pass.compile_pattern(alt, scrutinee, active_ty, orig_ty, atoms)
                })
            }
            ast::Pattern::TuplePattern(tp) => {
                let subs: Vec<ast::Pattern> = tp.patterns().collect();
                if subs.len() == 1 {
                    return self.compile_pattern(&subs[0], scrutinee, active_ty, orig_ty, atoms);
                }
                self.error(
                    range,
                    "Tuple pattern requires a matching tuple MATCH (a, b, ...) scrutinee",
                );
                None
            }
            ast::Pattern::StructPattern(sp) => {
                self.compile_struct_pattern(sp, scrutinee, orig_ty, atoms, range)
            }
        }
    }

    fn compile_type_pattern(
        &mut self,
        scrutinee: &Expr,
        orig_ty: &Ty,
        target_ty: &Ty,
        atoms: Option<&[Atom]>,
        range: TextRange,
    ) -> Option<CompiledPattern> {
        if let Ty::Union(_) = orig_ty {
            let idxs = matching_variant_indices(orig_ty, target_ty);
            if idxs.is_empty() {
                self.error(
                    range,
                    format!("Type {target_ty} cannot match scrutinee of type {orig_ty}"),
                );
                return None;
            }
            let (pred, _, narrowed_ty) = subset_expr_and_pred(scrutinee, orig_ty, &idxs);
            let matched_atoms = atoms.map(|list| {
                list.iter()
                    .enumerate()
                    .filter(|(_, a)| a.variant_idx.is_some_and(|vi| idxs.contains(&vi)))
                    .map(|(i, _)| i)
                    .collect()
            });
            return Some(CompiledPattern {
                predicate: pred,
                bindings: Vec::new(),
                per_pos_possible_atoms: vec![matched_atoms.clone()],
                per_pos_atoms: vec![matched_atoms],
                matches_null: false,
                narrowed_ty,
                is_null_pattern: false,
            });
        }
        if !types_overlap(orig_ty, target_ty) {
            self.error(
                range,
                format!("Type {target_ty} cannot match scrutinee of type {orig_ty}"),
            );
            return None;
        }
        let all_matched = atoms.map(|l| (0..l.len()).collect());
        Some(CompiledPattern {
            predicate: scrutinee.clone().is_not_null(),
            bindings: Vec::new(),
            per_pos_possible_atoms: vec![all_matched.clone()],
            per_pos_atoms: vec![all_matched],
            matches_null: false,
            narrowed_ty: orig_ty.clone(),
            is_null_pattern: false,
        })
    }

    fn compile_struct_pattern(
        &mut self,
        sp: &ast::StructPattern,
        scrutinee: &Expr,
        orig_ty: &Ty,
        atoms: Option<&[Atom]>,
        range: TextRange,
    ) -> Option<CompiledPattern> {
        let named_ty = match sp.named_type() {
            Some(nt) => Some(self.body_type(&ast::Type::NamedType(nt))?),
            None => None,
        };
        let has_rest = sp
            .struct_pattern_entries()
            .any(|e| matches!(e, ast::StructPatternEntry::PatternRest(_)));
        let field_entries: Vec<ast::StructPatternField> = sp
            .struct_pattern_entries()
            .filter_map(|e| match e {
                ast::StructPatternEntry::StructPatternField(f) => Some(f),
                ast::StructPatternEntry::PatternRest(_) => None,
            })
            .collect();

        // Collect literal field constraints first for variant disambiguation & errors.
        let mut lit_constraints: Vec<(String, Vec<String>)> = Vec::new();
        let mut mentioned_names: Vec<String> = Vec::new();
        for fe in &field_entries {
            let fname = fe.name()?.text()?;
            mentioned_names.push(fname.to_ascii_lowercase());
            if let Some(sub) = fe.pattern() {
                if let Some(lits) = extract_string_literal_set(&sub) {
                    lit_constraints.push((fname.to_ascii_lowercase(), lits));
                }
            }
        }

        // Gather candidate (variant_idx, struct_fields) pairs.
        #[allow(clippy::type_complexity)]
        let candidates: Vec<(Option<usize>, Vec<(String, Ty)>)> = match orig_ty {
            Ty::Union(orig_vs) => {
                let allowed_vs: Vec<usize> = match &named_ty {
                    Some(nt) => matching_variant_indices(orig_ty, nt),
                    None => (0..orig_vs.len()).collect(),
                };
                allowed_vs
                    .into_iter()
                    .filter_map(|vi| match &orig_vs[vi] {
                        Ty::Struct(fs) => Some((Some(vi), fs.clone())),
                        _ => None,
                    })
                    .collect()
            }
            Ty::Struct(fs) => {
                if let Some(nt) = &named_ty {
                    if !types_overlap(orig_ty, nt) {
                        self.error(
                            range,
                            format!("Pattern type {nt} cannot match scrutinee of type {orig_ty}"),
                        );
                        return None;
                    }
                }
                vec![(None, fs.clone())]
            }
            _ => {
                self.error(
                    range,
                    format!("Struct pattern cannot match non-struct type {orig_ty}"),
                );
                return None;
            }
        };

        // Determine if named_ty is a single concrete struct alias (for implicit singleton literals).
        let named_concrete_struct = matches!(&named_ty, Some(Ty::Struct(_)));

        #[allow(clippy::type_complexity)]
        let mut matching_variants: Vec<(Option<usize>, Vec<(String, Ty)>)> = Vec::new();
        let mut missing_field_hint: Option<Vec<String>> = None;
        let mut missing_by_field_lit: Vec<(usize, String, Vec<String>)> = Vec::new();
        for (vi, fs) in &candidates {
            let has_all_mentioned = mentioned_names
                .iter()
                .all(|m| struct_field_ty(fs, m).is_some());
            if !has_all_mentioned {
                continue;
            }
            let lits_ok = lit_constraints.iter().all(|(k, wants)| {
                let Some(ft) = struct_field_ty(fs, k) else {
                    return false;
                };
                wants
                    .iter()
                    .any(|want| atom_matches_literal(ft, &Ty::StringLiteral(want.clone())))
            });
            if !lits_ok {
                continue;
            }
            if !has_rest {
                let missing: Vec<String> = fs
                    .iter()
                    .filter(|(fn_, ft)| {
                        let lower = fn_.to_ascii_lowercase();
                        if mentioned_names.contains(&lower) {
                            return false;
                        }
                        if named_concrete_struct && matches!(ft, Ty::StringLiteral(_)) {
                            return false;
                        }
                        true
                    })
                    .map(|(fn_, _)| fn_.clone())
                    .collect();
                if !missing.is_empty() {
                    if missing_field_hint.is_none() {
                        missing_field_hint = Some(missing.clone());
                    }
                    for (fi, fe) in field_entries.iter().enumerate() {
                        let Some(k) = fe.name().and_then(|n| n.text()) else {
                            continue;
                        };
                        let Some(ft) = struct_field_ty(fs, &k) else {
                            continue;
                        };
                        if let Some(sub) = fe.pattern() {
                            if let Some(lits) = extract_string_literal_set(&sub) {
                                for l in lits {
                                    if atom_matches_literal(ft, &Ty::StringLiteral(l.clone())) {
                                        missing_by_field_lit.push((fi, l, missing.clone()));
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
            }
            matching_variants.push((*vi, fs.clone()));
        }

        if matching_variants.is_empty() {
            if let Some(missing) = missing_field_hint {
                self.report(
                    range,
                    format!(
                        "Struct pattern omits field(s) {} without trailing `...`",
                        missing.join(", ")
                    ),
                )
                .help("add the missing fields or a trailing `...` to ignore remaining fields");
            } else {
                self.error(
                    range,
                    format!("Struct pattern cannot match any variant of {orig_ty}"),
                );
            }
            return None;
        }

        // Compile each matching variant independently, then combine.
        let is_union_scrutinee = matches!(orig_ty, Ty::Union(_));
        let mut field_alt_hits: Vec<Option<Vec<bool>>> = vec![None; field_entries.len()];
        let mut per_variant: Vec<(Expr, Vec<PatBinding>, Option<usize>, Ty)> = Vec::new();
        for (vi, fs) in &matching_variants {
            let (base_pred, struct_expr) = match vi {
                Some(i) => (
                    coerce_bool_and(
                        scrutinee.clone().is_not_null(),
                        get_field(scrutinee.clone(), "__tag").eq(lit(*i as i8)),
                    ),
                    union::unpack(scrutinee.clone(), *i),
                ),
                None => (scrutinee.clone().is_not_null(), scrutinee.clone()),
            };
            let mut v_pred = base_pred;
            let mut v_bindings = Vec::new();
            for (fi, fe) in field_entries.iter().enumerate() {
                let name_node = fe.name()?;
                let fname = name_node.text()?;
                let (canonical_name, ft) =
                    fs.iter().find(|(n, _)| n.eq_ignore_ascii_case(&fname))?;
                let field_meta = ft.field(canonical_name);
                let raw_get = get_field(struct_expr.clone(), canonical_name.as_str());
                let field_val = crate::library::form::preserve_field(raw_get, &field_meta);
                if let Some(sub_pat) = fe.pattern() {
                    let sub = self.compile_struct_field_pattern(
                        &sub_pat,
                        &field_val,
                        ft,
                        is_union_scrutinee,
                        &mut field_alt_hits[fi],
                    )?;
                    v_pred = coerce_bool_and(v_pred, sub.predicate);
                    v_bindings.extend(sub.bindings);
                } else {
                    let bind_node = fe
                        .alias()
                        .and_then(|a| a.name())
                        .unwrap_or_else(|| name_node.clone());
                    let bind_name = bind_node.text()?;
                    v_bindings.push(PatBinding {
                        name: bind_name,
                        at: bind_node.syntax().text_range(),
                        expr: field_val,
                        ty: ft.clone(),
                    });
                }
            }
            per_variant.push((v_pred, v_bindings, *vi, Ty::Struct(fs.clone())));
        }

        // Report any cross-variant or-pattern alternative that matched zero variants.
        for (fi, (fe, hits_opt)) in field_entries.iter().zip(&field_alt_hits).enumerate() {
            let Some(hits) = hits_opt else {
                continue;
            };
            let Some(sub_pat) = fe.pattern() else {
                continue;
            };
            let Some(alts) = unwrap_or_pattern_alts(&sub_pat) else {
                continue;
            };
            for (alt, matched) in alts.iter().zip(hits) {
                if !matched {
                    let alt_lit =
                        extract_string_literal_set(alt).and_then(|v| v.into_iter().next());
                    let alt_missing = alt_lit.as_deref().and_then(|lit_s| {
                        missing_by_field_lit
                            .iter()
                            .find(|(mfi, ml, _)| *mfi == fi && ml == lit_s)
                            .map(|(_, _, ms)| ms)
                    });
                    if let Some(missing) = alt_missing {
                        self.report(
                            alt.syntax().text_range(),
                            format!(
                                "Struct pattern omits field(s) {} without trailing `...`",
                                missing.join(", ")
                            ),
                        )
                        .help(
                            "add the missing fields or a trailing `...` to ignore remaining fields",
                        );
                    } else {
                        self.error(
                            alt.syntax().text_range(),
                            format!("Pattern alternative cannot match any variant of {orig_ty}"),
                        );
                    }
                    return None;
                }
            }
        }

        // Combine across matching variants.
        let mut combined_pred = lit(false);
        let var_preds: Vec<Expr> = per_variant.iter().map(|(p, _, _, _)| p.clone()).collect();
        for p in &var_preds {
            combined_pred = coerce_bool_or(combined_pred, p.clone());
        }

        let mut merged_bindings = Vec::new();
        for first_b in &per_variant[0].1 {
            let key = first_b.name.to_ascii_lowercase();
            let mut observed = Vec::with_capacity(per_variant.len());
            let mut per_v = Vec::with_capacity(per_variant.len());
            for (_, bs, _, _) in &per_variant {
                let b = bs
                    .iter()
                    .find(|x| x.name.to_ascii_lowercase() == key)
                    .expect("binding exists in every matched variant");
                observed.push((b.ty.clone(), false));
                per_v.push((b.expr.clone(), b.ty.clone()));
            }
            let Some(common_ty) = column_supertype(&observed) else {
                self.error(
                    range,
                    format!(
                        "Binding `{}` has incompatible types across matching variants",
                        first_b.name
                    ),
                );
                return None;
            };
            let expr = if per_v.len() == 1 || per_v.iter().all(|(e, _)| e == &per_v[0].0) {
                per_v[0].0.clone()
            } else {
                let target_field = common_ty.field("");
                let values: Vec<Expr> = per_v
                    .into_iter()
                    .map(|(e, from_ty)| {
                        union::upcast_expr(e.clone(), &from_ty, &common_ty).unwrap_or_else(|| {
                            if crate::types::has_extension(&target_field) {
                                cast_to_field(e, &target_field)
                            } else {
                                datafusion::logical_expr::cast(e, common_ty.arrow())
                            }
                        })
                    })
                    .collect();
                build_case_expr(&var_preds[..values.len() - 1], values, &common_ty, None)?
            };
            merged_bindings.push(PatBinding {
                name: first_b.name.clone(),
                at: first_b.at,
                expr,
                ty: common_ty,
            });
        }

        // Compute matched atoms (checking nested literal constraints on struct enum fields)
        // and possible atoms (superset including partial matches such as plain STRING literals).
        let collect_struct_atoms = |check: fn(&ast::Pattern, &Ty, Option<bool>) -> bool| {
            atoms.map(|list| {
                let mut out = Vec::new();
                for (ai, atom) in list.iter().enumerate() {
                    if !matching_variants
                        .iter()
                        .any(|(vi, _)| *vi == atom.variant_idx)
                    {
                        continue;
                    }
                    let Ty::Struct(afs) = &atom.ty else {
                        continue;
                    };
                    let fields_match = field_entries.iter().all(|fe| {
                        let Some(fname) = fe.name().and_then(|n| n.text()) else {
                            return false;
                        };
                        let Some(aft) = struct_field_ty(afs, &fname) else {
                            return false;
                        };
                        let atom_bool = atom
                            .struct_bool_fields
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(&fname))
                            .map(|(_, b)| *b);
                        match fe.pattern() {
                            None | Some(ast::Pattern::WildcardPattern(_)) => true,
                            Some(sub) => check(&sub, aft, atom_bool),
                        }
                    });
                    if fields_match {
                        out.push(ai);
                    }
                }
                out
            })
        };
        let matched_atoms = collect_struct_atoms(pattern_covers_atom_ty);
        let possible_atoms = collect_struct_atoms(pattern_could_match_atom_ty);

        let narrowed_tys: Vec<Ty> = per_variant.iter().map(|(_, _, _, t)| t.clone()).collect();
        let narrowed_ty = if narrowed_tys.len() == 1 {
            narrowed_tys[0].clone()
        } else {
            Ty::union(narrowed_tys).unwrap_or_else(|_| orig_ty.clone())
        };

        Some(CompiledPattern {
            predicate: combined_pred,
            bindings: merged_bindings,
            per_pos_atoms: vec![matched_atoms],
            per_pos_possible_atoms: vec![possible_atoms],
            matches_null: false,
            narrowed_ty,
            is_null_pattern: false,
        })
    }

    fn coerce_literal_pat_expr(&mut self, lp: &LiteralPat, target_ty: &Ty) -> Option<Expr> {
        match lp {
            LiteralPat::Scalar { scalar, ty, .. } => {
                if same_type(target_ty, ty) {
                    return Some(Expr::Literal(scalar.clone(), None));
                }
                match (target_ty, ty) {
                    (Ty::String, Ty::StringLiteral(_)) => Some(Expr::Literal(scalar.clone(), None)),
                    (Ty::StringLiteral(a), Ty::StringLiteral(b)) => {
                        (a == b).then(|| Expr::Literal(scalar.clone(), None))
                    }
                    (Ty::Float64, Ty::Int64) => match scalar {
                        ScalarValue::Int64(Some(i)) => {
                            Some(Expr::Literal(ScalarValue::Float64(Some(*i as f64)), None))
                        }
                        _ => None,
                    },
                    (Ty::Numeric | Ty::BigNumeric, Ty::Int64 | Ty::Float64) => {
                        Some(target_ty.cast(Expr::Literal(scalar.clone(), None)))
                    }
                    _ => None,
                }
            }
            LiteralPat::Typed { node, ty } => {
                if !atom_matches_literal(target_ty, ty) {
                    return None;
                }
                let expr = self.typed_literal(node)?;
                Some(if same_type(target_ty, ty) {
                    expr
                } else {
                    target_ty.cast(expr)
                })
            }
        }
    }

    /// Compile a struct field sub-pattern against one candidate variant's field type, filtering
    /// cross-variant `OrPattern` alternatives to those compatible with `ft` and recording hits.
    fn compile_struct_field_pattern(
        &mut self,
        sub_pat: &ast::Pattern,
        field_val: &Expr,
        ft: &Ty,
        is_union_scrutinee: bool,
        alt_hits: &mut Option<Vec<bool>>,
    ) -> Option<CompiledPattern> {
        match sub_pat {
            ast::Pattern::TuplePattern(tp) => {
                let subs: Vec<ast::Pattern> = tp.patterns().collect();
                if subs.len() == 1 {
                    return self.compile_struct_field_pattern(
                        &subs[0],
                        field_val,
                        ft,
                        is_union_scrutinee,
                        alt_hits,
                    );
                }
            }
            ast::Pattern::AsPattern(ap) => {
                let inner_ast = ap.pattern()?;
                let mut compiled = self.compile_struct_field_pattern(
                    &inner_ast,
                    field_val,
                    ft,
                    is_union_scrutinee,
                    alt_hits,
                )?;
                let name = ap.name()?;
                let text = name.text()?;
                compiled.bindings.push(build_as_binding(
                    text,
                    name.syntax().text_range(),
                    field_val,
                    ft,
                    &compiled,
                ));
                return Some(compiled);
            }
            ast::Pattern::OrPattern(or) if is_union_scrutinee => {
                let alts: Vec<ast::Pattern> = or.patterns().collect();
                let hits = alt_hits.get_or_insert_with(|| vec![false; alts.len()]);
                let mut compat_alts = Vec::new();
                for (i, alt) in alts.iter().enumerate() {
                    if pattern_could_match_atom_ty(alt, ft, None) {
                        hits[i] = true;
                        compat_alts.push(alt.clone());
                    }
                }
                if !compat_alts.is_empty() {
                    let sub_domain = build_scrutinee_domain(ft);
                    return self.compile_or_patterns(
                        &compat_alts,
                        or.syntax().text_range(),
                        |pass, alt| {
                            pass.compile_pattern(
                                alt,
                                field_val,
                                ft,
                                ft,
                                sub_domain.atoms.as_deref(),
                            )
                        },
                    );
                }
            }
            _ => {}
        }
        let sub_domain = build_scrutinee_domain(ft);
        self.compile_pattern(sub_pat, field_val, ft, ft, sub_domain.atoms.as_deref())
    }
}

fn build_as_binding(
    name: String,
    at: TextRange,
    scrutinee: &Expr,
    orig_ty: &Ty,
    compiled: &CompiledPattern,
) -> PatBinding {
    let (val, val_ty) = if compiled.is_null_pattern {
        (Expr::Literal(ScalarValue::Null, None), Ty::Null)
    } else if let Ty::Union(_) = orig_ty {
        let idxs = matching_variant_indices(orig_ty, &compiled.narrowed_ty);
        if idxs.is_empty() {
            (scrutinee.clone(), compiled.narrowed_ty.clone())
        } else {
            let (_, v, t) = subset_expr_and_pred(scrutinee, orig_ty, &idxs);
            (v, t)
        }
    } else {
        (scrutinee.clone(), compiled.narrowed_ty.clone())
    };
    PatBinding {
        name,
        at,
        expr: val,
        ty: val_ty,
    }
}

fn unwrap_single_wrapper(pat: &ast::Pattern) -> Option<ast::Pattern> {
    match pat {
        ast::Pattern::AsPattern(ap) => ap.pattern(),
        ast::Pattern::TuplePattern(tp) => {
            let mut subs = tp.patterns();
            match (subs.next(), subs.next()) {
                (Some(only), None) => Some(only),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Extract a deduplicated list of string literal values from a pattern made solely of string
/// literals joined by `|` (optionally wrapped in parentheses or `AS`).
fn extract_string_literal_set(pat: &ast::Pattern) -> Option<Vec<String>> {
    if let Some(inner) = unwrap_single_wrapper(pat) {
        return extract_string_literal_set(&inner);
    }
    match pat {
        ast::Pattern::LiteralPattern(lp) => Some(vec![lp.literal()?.string_value()?]),
        ast::Pattern::OrPattern(or) => {
            let mut out = Vec::new();
            for alt in or.patterns() {
                for s in extract_string_literal_set(&alt)? {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            (!out.is_empty()).then_some(out)
        }
        _ => None,
    }
}

/// Unwrap outer 1-element `TuplePattern` and `AsPattern` wrappers to reach an `OrPattern`'s
/// alternatives.
fn unwrap_or_pattern_alts(pat: &ast::Pattern) -> Option<Vec<ast::Pattern>> {
    if let Some(inner) = unwrap_single_wrapper(pat) {
        return unwrap_or_pattern_alts(&inner);
    }
    match pat {
        ast::Pattern::OrPattern(or) => Some(or.patterns().collect()),
        _ => None,
    }
}

/// Conservatively check whether a field sub-pattern completely covers `atom_ty`.
fn pattern_covers_atom_ty(pat: &ast::Pattern, atom_ty: &Ty, atom_bool: Option<bool>) -> bool {
    if let Some(inner) = unwrap_single_wrapper(pat) {
        return pattern_covers_atom_ty(&inner, atom_ty, atom_bool);
    }
    match pat {
        ast::Pattern::WildcardPattern(_) => true,
        ast::Pattern::LiteralPattern(lp) => extract_literal_pattern(lp).is_ok_and(|lit| {
            (matches!(lit.ty(), Ty::StringLiteral(_)) && same_type(atom_ty, lit.ty()))
                || (lit.bool_val().is_some() && lit.bool_val() == atom_bool)
        }),
        ast::Pattern::OrPattern(or) => or
            .patterns()
            .any(|p| pattern_covers_atom_ty(&p, atom_ty, atom_bool)),
        ast::Pattern::NullPattern(_) => false,
        ast::Pattern::StructPattern(sp) => {
            let Ty::Struct(fs) = atom_ty else {
                return false;
            };
            let has_rest = sp
                .struct_pattern_entries()
                .any(|e| matches!(e, ast::StructPatternEntry::PatternRest(_)));
            let fields: Vec<ast::StructPatternField> = sp
                .struct_pattern_entries()
                .filter_map(|e| match e {
                    ast::StructPatternEntry::StructPatternField(f) => Some(f),
                    ast::StructPatternEntry::PatternRest(_) => None,
                })
                .collect();
            if !has_rest && fields.len() < fs.len() {
                return false;
            }
            fields.iter().all(|fe| {
                let Some(fname) = fe.name().and_then(|n| n.text()) else {
                    return false;
                };
                let Some(ft) = struct_field_ty(fs, &fname) else {
                    return false;
                };
                match fe.pattern() {
                    None | Some(ast::Pattern::WildcardPattern(_)) => true,
                    Some(sub) => pattern_covers_atom_ty(&sub, ft, None),
                }
            })
        }
        _ => false,
    }
}

/// Check whether a field sub-pattern could match some value of `atom_ty` at runtime.
fn pattern_could_match_atom_ty(pat: &ast::Pattern, atom_ty: &Ty, atom_bool: Option<bool>) -> bool {
    if let Some(inner) = unwrap_single_wrapper(pat) {
        return pattern_could_match_atom_ty(&inner, atom_ty, atom_bool);
    }
    match pat {
        ast::Pattern::WildcardPattern(_) => true,
        ast::Pattern::LiteralPattern(lp) => {
            extract_literal_pattern(lp).is_ok_and(|lit| match (lit.bool_val(), atom_bool) {
                (Some(lb), Some(ab)) => lb == ab,
                _ => atom_matches_literal(atom_ty, lit.ty()),
            })
        }
        ast::Pattern::OrPattern(or) => or
            .patterns()
            .any(|p| pattern_could_match_atom_ty(&p, atom_ty, atom_bool)),
        _ => true,
    }
}
