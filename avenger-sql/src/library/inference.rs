//! Evidence for a call, collected before its argument expressions are converted.
use super::{
    form::{coercion, coercion_value},
    Ty,
};
use datafusion::{common::ScalarValue, logical_expr::Expr};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Input {
    pub ty: Ty,
    pub literal: bool,
    pub string_literal: Option<String>,
    pub fixed: bool,
    pub fields: Vec<Input>,
    pub elements: Vec<Input>,
}

pub(crate) fn extract_string_literal(value: &Expr) -> Option<String> {
    match value {
        Expr::Literal(
            ScalarValue::Utf8(Some(s))
            | ScalarValue::Utf8View(Some(s))
            | ScalarValue::LargeUtf8(Some(s)),
            _,
        ) => Some(s.clone()),
        Expr::Cast(c) => extract_string_literal(&c.expr),
        _ => None,
    }
}

fn field(value: &Expr, i: usize) -> Option<&Expr> {
    let Expr::ScalarFunction(f) = value else {
        return None;
    };
    match f.name() {
        "named_struct" => f.args.get(i * 2 + 1),
        "struct" => f.args.get(i),
        _ => None,
    }
}

pub(crate) fn array_elements(value: &Expr) -> Option<&[Expr]> {
    match value {
        Expr::ScalarFunction(f) if f.name() == "make_array" => Some(&f.args),
        Expr::Cast(c) => array_elements(&c.expr),
        _ => None,
    }
}

impl Input {
    pub fn new(ty: Ty, value: Option<&Expr>) -> Self {
        let fields = match &ty {
            Ty::Struct(fs) | Ty::OpenStruct(fs) => fs
                .iter()
                .enumerate()
                .map(|(i, (_, t))| Self::new(t.clone(), value.and_then(|v| field(v, i))))
                .collect(),
            _ => Vec::new(),
        };
        let elements = match (&ty, value.and_then(array_elements)) {
            (Ty::Array(el), Some(args)) => args
                .iter()
                .map(|arg| Self::new((**el).clone(), Some(arg)))
                .collect(),
            _ => Vec::new(),
        };
        let literal = matches!(value, Some(Expr::Literal(..)));
        let string_literal = value.and_then(extract_string_literal);
        Self {
            ty,
            literal,
            string_literal,
            fixed: false,
            fields,
            elements,
        }
    }

    pub fn fixed(ty: Ty) -> Self {
        let mut input = Self::new(ty, None);
        input.fixed = true;
        input
    }

    fn element(&self, element: &Ty) -> Self {
        let mut child = Self::new(element.clone(), None);
        child.literal = self.literal;
        child.fixed = self.fixed;
        child
    }

    pub fn cost(&self, target: &Ty) -> Option<u32> {
        if self.fixed && self.ty != Ty::Null {
            return equivalent(&self.ty, target).then_some(0);
        }
        match (&self.ty, target) {
            (Ty::Array(_), Ty::Array(b))
                if !self.elements.is_empty()
                    && (self.literal || matches!(b.as_ref(), Ty::Union(_))) =>
            {
                self.elements
                    .iter()
                    .try_fold(0u32, |total, el| Some(total + el.cost(b)?))
            }
            (Ty::Array(a), Ty::Array(b)) if self.literal => coercion(a, true, b),
            (Ty::Struct(a), Ty::Struct(b)) if a.len() == b.len() => {
                self.fields.iter().zip(a).zip(b).try_fold(
                    0,
                    |total, ((f, (name, _)), (other, t))| {
                        compatible_names(name, other).then_some(())?;
                        Some(total + f.cost(t)?)
                    },
                )
            }
            (Ty::Struct(_), Ty::Union(variants)) if !self.fields.is_empty() => {
                let (_, c) = super::form::unique_min_cost(variants, |v| self.cost(v))?;
                Some(c + 1)
            }
            _ => coercion_value(
                &self.ty,
                self.literal,
                self.string_literal.as_deref(),
                target,
            ),
        }
    }

    pub fn collect(&self, pattern: &Ty, vars: &mut BTreeMap<String, Vec<Input>>) -> bool {
        match (pattern, &self.ty) {
            (Ty::Var(v), _) => {
                vars.entry(v.clone()).or_default().push(self.clone());
                true
            }
            (Ty::Array(t), Ty::Array(a)) => {
                if !self.elements.is_empty()
                    && self.elements.iter().any(|el| el.string_literal.is_some())
                {
                    self.elements.iter().all(|el| {
                        let mut el = el.clone();
                        el.literal = self.literal;
                        el.fixed = self.fixed;
                        el.collect(t, vars)
                    })
                } else {
                    self.element(a).collect(t, vars)
                }
            }
            (Ty::Array(t), Ty::Null) => self.collect(t, vars),
            (Ty::Struct(ps), Ty::Null) => ps.iter().all(|(_, p)| self.collect(p, vars)),
            (Ty::Struct(ps), Ty::Struct(fs)) if ps.len() == fs.len() => ps
                .iter()
                .zip(fs)
                .zip(&self.fields)
                .all(|(((n, p), (m, _)), f)| {
                    let mut f = f.clone();
                    f.fixed = self.fixed;
                    compatible_names(n, m) && f.collect(p, vars)
                }),
            (Ty::OpenStruct(ps), Ty::Struct(fs) | Ty::OpenStruct(fs)) => {
                ps.iter().all(|(pn, pt)| {
                    let mut matches = fs
                        .iter()
                        .zip(&self.fields)
                        .filter(|((fn_, _), _)| fn_.eq_ignore_ascii_case(pn));
                    let Some((_, f)) = matches.next() else {
                        return false;
                    };
                    if matches.next().is_some() {
                        return false;
                    }
                    let mut f = f.clone();
                    f.fixed = self.fixed;
                    f.collect(pt, vars)
                })
            }
            _ => coercion(&self.ty, self.literal, pattern).is_some(),
        }
    }
}

fn anonymous(name: &str) -> bool {
    name.is_empty() || name.starts_with("_field_")
}
fn compatible_names(a: &str, b: &str) -> bool {
    anonymous(a) || anonymous(b) || a.eq_ignore_ascii_case(b)
}
use super::form::same_type as equivalent;

/// Return an operand's union (or array-of-union) type that every operand coerces into.
pub(crate) fn find_covering_union(values: &[Input]) -> Option<Ty> {
    values
        .iter()
        .map(|v| &v.ty)
        .filter(|t| {
            matches!(t, Ty::Union(_)) || matches!(t, Ty::Array(el) if matches!(**el, Ty::Union(_)))
        })
        .find(|u| values.iter().all(|v| v.cost(u).is_some()))
        .cloned()
}

/// Choose a common type by specificity. A literal may adapt to a typed peer.
/// The order of equally convertible arguments does not choose the result.
pub(crate) fn infer(values: &[Input]) -> Option<Ty> {
    let typed: Vec<_> = values.iter().filter(|v| v.ty != Ty::Null).collect();
    let Some(first) = typed.first() else {
        return Some(Ty::Int64);
    };
    if let Some(v) = typed.iter().find(|v| v.fixed) {
        return values
            .iter()
            .all(|a| a.cost(&v.ty).is_some())
            .then(|| v.ty.clone());
    }
    let ty = if let Some(union_ty) = find_covering_union(values) {
        union_ty
    } else {
        match &first.ty {
            Ty::Struct(fields) => {
                let mut out = Vec::new();
                for (i, (n, _)) in fields.iter().enumerate() {
                    let mut name = n.clone();
                    let mut children = Vec::new();
                    for v in &typed {
                        let Ty::Struct(fs) = &v.ty else { return None };
                        if fs.len() != fields.len() || !compatible_names(&name, &fs[i].0) {
                            return None;
                        }
                        if anonymous(&name) {
                            name = fs[i].0.clone()
                        }
                        children.push(v.fields[i].clone());
                    }
                    out.push((name, infer(&children)?));
                }
                Ty::Struct(out)
            }
            Ty::Array(_) => {
                let mut children = Vec::new();
                for v in &typed {
                    let Ty::Array(t) = &v.ty else { return None };
                    children.push(v.element(t));
                }
                Ty::Array(Box::new(infer(&children)?))
            }
            ty if ty.is_interval() => {
                ty.join_intervals(&typed.iter().map(|v| &v.ty).collect::<Vec<_>>())
            }
            _ => {
                let mut candidates: Vec<_> = typed.iter().map(|v| &v.ty).collect();
                let string_ty = Ty::String;
                if candidates.len() > 1 && candidates.iter().all(|t| t.is_string_like()) {
                    candidates.push(&string_ty);
                }
                candidates.sort_by_key(|t| match t {
                    Ty::Int64 => 0,
                    Ty::Numeric => 1,
                    Ty::BigNumeric => 2,
                    Ty::Float64 => 3,
                    Ty::Date => 4,
                    Ty::Datetime => 5,
                    Ty::Time => 6,
                    Ty::Timestamp => 7,
                    Ty::StringLiteral(_) => 8,
                    t if t.is_string_enum() => 9,
                    Ty::String => 10,
                    _ => 11,
                });
                candidates
                    .into_iter()
                    .find(|t| values.iter().all(|v| v.cost(t).is_some()))?
                    .clone()
            }
        }
    };
    values.iter().all(|v| v.cost(&ty).is_some()).then_some(ty)
}

/// Apply a bound to the common type. The conversion of every argument
/// must also be legal, including arguments that fix the type exactly.
pub(crate) fn bounded(values: &[Input], common: Ty, allowed: &[Ty]) -> Option<Ty> {
    if allowed.is_empty() || allowed.iter().any(|t| equivalent(t, &common.generalize())) {
        return Some(common);
    }
    if values.iter().any(|v| v.fixed) {
        return None;
    }
    if let [only] = allowed {
        fn unknown(t: &Ty) -> bool {
            match t {
                Ty::Null => true,
                Ty::Array(a) => unknown(a),
                Ty::Struct(fields) => fields.iter().all(|(_, t)| unknown(t)),
                _ => false,
            }
        }
        if values
            .iter()
            .all(|v| unknown(&v.ty) && v.cost(only).is_some())
        {
            return Some(only.clone());
        }
    }
    let mut choices = allowed
        .iter()
        .filter_map(|t| {
            let distance = coercion(&common, false, t)?;
            values
                .iter()
                .all(|v| v.cost(t).is_some())
                .then_some((distance, t))
        })
        .collect::<Vec<_>>();
    choices.sort_by_key(|(distance, _)| *distance);
    let (cost, best) = *choices.first()?;
    if choices
        .iter()
        .skip(1)
        .any(|(d, t)| *d == cost && !equivalent(t, best))
    {
        return None;
    }
    Some(best.clone())
}
