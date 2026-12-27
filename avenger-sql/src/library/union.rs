//! Stateless runtime packing and unpacking for tagged-struct closed unions (`avenger.union`).
//!
//! Both UDFs follow the stateless typed-null convention of `structure::positional` so they need
//! no custom protobuf state in `library::codec`.
//!
//! - `$pack_union(value, tag_i8, typed_null_union)`: evaluates `value` once, copies
//!   `value.nulls()` onto the outer `StructArray` validity buffer, fills inactive variant slots
//!   with null arrays, and returns the exact union `FieldRef` (preserving nested metadata).
//! - `$unpack_union(union_val, tag_i8)`: evaluates `union_val` once, extracts child `1 + tag`
//!   with the outer `StructArray` null buffer intersected into the child's nulls (fixing
//!   DataFusion's `get_field` which ignores outer struct nulls), and returns the exact variant
//!   `FieldRef`.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, LazyLock,
};

use datafusion::{
    arrow::{
        array::{make_array, new_null_array, Array, ArrayRef, AsArray, Int8Array, StructArray},
        buffer::NullBuffer,
        datatypes::{DataType, Field, FieldRef},
    },
    common::{exec_err, plan_err, Result, ScalarValue},
    logical_expr::{
        lit, ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};

use super::{
    form::{cast_to_field, null_of_field, preserve_field, same_type, unique_min_cost, unique_union_variant},
    inference::Input,
    null, Ty,
};

fn unique_lambda_id(prefix: &str) -> String {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    format!("{prefix}_{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

fn lambda_var(id: &str, field: &Field) -> Expr {
    use datafusion::logical_expr::expr::LambdaVariable;
    let raw = Expr::LambdaVariable(LambdaVariable::new(
        id.to_owned(),
        Some(Arc::new(Field::new(id, field.data_type().clone(), true))),
    ));
    preserve_field(raw, field)
}

fn needs_union_upcast(from: &Ty, to: &Ty) -> bool {
    if same_type(from, to) {
        return false;
    }
    if matches!(from, Ty::Union(_) | Ty::StringLiteral(_))
        || matches!(to, Ty::Union(_) | Ty::StringLiteral(_))
    {
        return true;
    }
    match (from, to) {
        (Ty::Array(a), Ty::Array(b)) => needs_union_upcast(a, b),
        (Ty::Struct(a), Ty::Struct(b)) if a.len() == b.len() => a
            .iter()
            .zip(b)
            .any(|((_, at), (_, bt))| needs_union_upcast(at, bt)),
        _ => false,
    }
}

fn coerce_variant(expr: Expr, from_ty: &Ty, to_ty: &Ty) -> Expr {
    if same_type(from_ty, to_ty) {
        expr
    } else if let Some(u) = upcast_expr(expr.clone(), from_ty, to_ty, None) {
        u
    } else if to_ty.contains_struct() || to_ty.has_general() {
        super::structure::positional_field(expr, &to_ty.field(""))
    } else {
        to_ty.cast(expr)
    }
}

/// Whether `expr` is cheap and side-effect-free to reference more than once.
pub(crate) fn is_simple(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Column(_) | Expr::Placeholder(_) | Expr::Literal(..) | Expr::LambdaVariable(_)
    )
}

/// Bind `expr` once when it may be evaluated multiple times (e.g. inside a multi-branch `CASE`).
pub(crate) fn bind_once(
    id: &str,
    expr: Expr,
    field: &Field,
    body: impl FnOnce(Expr) -> Expr,
) -> Expr {
    if is_simple(&expr) {
        return body(expr);
    }
    use datafusion::{
        functions_nested::expr_fn::{array_element, array_transform, make_array},
        logical_expr::expr::Lambda,
    };
    let unique_id = unique_lambda_id(id);
    let var = lambda_var(&unique_id, field);
    let res = body(var);
    array_element(
        array_transform(
            make_array(vec![expr]),
            Expr::Lambda(Lambda::new(vec![unique_id], res)),
        ),
        lit(1i64),
    )
}

/// Coerce/upcast `expr` of type `from_ty` to `to_ty` when union/enum/literal conversions apply.
/// Returns `None` if no union/literal-specific conversion is needed (caller falls back to ordinary
/// casting/positional conversion).
pub(crate) fn upcast_expr(
    expr: Expr,
    from_ty: &Ty,
    to_ty: &Ty,
    from_field: Option<&Field>,
) -> Option<Expr> {
    if same_type(from_ty, to_ty) {
        return None;
    }
    // NULL literal -> any union / literal
    if *from_ty == Ty::Null {
        let field = to_ty.field("");
        return crate::types::has_extension(&field).then(|| cast_to_field(expr, &field));
    }
    // String literal / enum -> STRING (strip extension)
    if *to_ty == Ty::String && from_ty.is_narrow_string() {
        return Some(datafusion::logical_expr::cast(expr, DataType::Utf8View));
    }
    // String / literal -> StringLiteral or pure string-literal enum
    if to_ty.is_narrow_string() && from_ty.is_string_like() {
        return Some(cast_to_field(expr, &to_ty.field("")));
    }
    // Tagged-struct union target
    if to_ty.is_tagged_union() {
        let Ty::Union(to_vs) = to_ty else {
            unreachable!()
        };
        let to_field = to_ty.field("");
        // Case A: pure string-literal enum -> mixed tagged-struct union (e.g. Align -> Align | FLOAT64)
        if from_ty.is_string_enum() {
            let Ty::Union(from_vs) = from_ty else {
                unreachable!()
            };
            let from_field = from_ty.field("");
            let mapped = bind_once("$u_enum", expr, &from_field, |v| {
                let mut builder = datafusion::logical_expr::case(v);
                for fv in from_vs {
                    let Ty::StringLiteral(s) = fv else {
                        continue;
                    };
                    if let Some((idx, _)) = unique_union_variant(fv, false, Some(s), to_vs) {
                        let lit_expr = cast_to_field(lit_utf8view(s), &fv.field(""));
                        builder = builder.when(lit_utf8view(s), pack(lit_expr, idx, &to_field));
                    }
                }
                builder
                    .otherwise(cast_to_field(null(), &to_field))
                    .expect("enum upcast CASE")
            });
            return Some(cast_to_field(mapped, &to_field));
        }
        // Case B: tagged-struct sub-union -> tagged-struct super-union
        if from_ty.is_tagged_union() {
            let Ty::Union(from_vs) = from_ty else {
                unreachable!()
            };
            let from_field = from_field.cloned().unwrap_or_else(|| from_ty.field(""));
            let mapped = bind_once("$u_sub", expr, &from_field, |u| {
                use datafusion::functions::core::expr_fn::get_field;
                let mut whens = Vec::with_capacity(from_vs.len() + 1);
                whens.push((
                    Box::new(u.clone().is_null()),
                    Box::new(cast_to_field(null(), &to_field)),
                ));
                for (old_i, fv) in from_vs.iter().enumerate() {
                    if let Some((new_i, _)) = unique_union_variant(fv, false, None, to_vs) {
                        let coerced = coerce_variant(unpack(u.clone(), old_i), fv, &to_vs[new_i]);
                        whens.push((
                            Box::new(get_field(u.clone(), "__tag").eq(lit(old_i as i8))),
                            Box::new(pack(coerced, new_i, &to_field)),
                        ));
                    }
                }
                Expr::Case(datafusion::logical_expr::Case::new(
                    None,
                    whens,
                    Some(Box::new(cast_to_field(null(), &to_field))),
                ))
            });
            return Some(cast_to_field(mapped, &to_field));
        }
        // Case C: concrete non-union value -> tagged-struct union
        let input = Input::new(from_ty.clone(), Some(&expr));
        let (idx, _) = unique_min_cost(to_vs, |v| input.cost(v))?;
        let inner = coerce_variant(expr, from_ty, &to_vs[idx]);
        return Some(pack(inner, idx, &to_field));
    }
    // Non-constructor struct containing union/literal fields -> target struct.
    // Constructor expressions (`named_struct` / `struct`) are handled in `coerce_to` so
    // untyped `[]` elements keep their `typed_empty` coercion.
    if let (Ty::Struct(from_fs), Ty::Struct(to_fs)) = (from_ty, to_ty) {
        let is_ctor = matches!(
            &expr,
            Expr::ScalarFunction(f) if matches!(f.name(), "named_struct" | "struct")
        );
        if !is_ctor
            && from_fs.len() == to_fs.len()
            && from_fs
                .iter()
                .zip(to_fs)
                .any(|((_, ft), (_, tt))| needs_union_upcast(ft, tt))
        {
            let from_field = from_ty.field("");
            let to_field = to_ty.field("");
            let mapped = bind_once("$u_struct", expr, &from_field, |s| {
                use datafusion::functions::core::expr_fn::{get_field, named_struct};
                let mut args = Vec::with_capacity(to_fs.len() * 2);
                for ((fn_, ft), (tn, tt)) in from_fs.iter().zip(to_fs) {
                    let val = preserve_field(get_field(s.clone(), fn_), &ft.field(fn_));
                    let coerced = coerce_variant(val, ft, tt);
                    args.push(lit_utf8view(tn));
                    args.push(coerced);
                }
                let built = super::structure::positional_field(named_struct(args), &to_field);
                Expr::Case(datafusion::logical_expr::Case::new(
                    None,
                    vec![(Box::new(s.is_null()), Box::new(null_of_field(&to_field)))],
                    Some(Box::new(built)),
                ))
            });
            return Some(preserve_field(mapped, &to_field));
        }
    }
    // Array of member/sub-union/literal -> Array of union / STRING
    if let (Ty::Array(from_el), Ty::Array(to_el)) = (from_ty, to_ty) {
        if matches!(to_el.as_ref(), Ty::Union(_) | Ty::StringLiteral(_))
            || (*to_el.as_ref() == Ty::String && from_el.is_narrow_string())
        {
            let to_field = to_ty.field("");
            if let Some(args) = super::inference::array_elements(&expr) {
                let mapped: Vec<Expr> = args
                    .iter()
                    .map(|arg| coerce_variant(arg.clone(), from_el, to_el))
                    .collect();
                return Some(super::structure::positional_field(
                    datafusion::functions_nested::expr_fn::make_array(mapped),
                    &to_field,
                ));
            }
            use datafusion::{
                functions_nested::expr_fn::array_transform,
                logical_expr::expr::Lambda,
            };
            let var_id = unique_lambda_id("$u_arr_el");
            let from_field = from_el.field(&var_id);
            let var = lambda_var(&var_id, &from_field);
            let body = coerce_variant(var, from_el, to_el);
            let transformed = array_transform(expr, Expr::Lambda(Lambda::new(vec![var_id], body)));
            return Some(super::structure::positional_field(transformed, &to_field));
        }
    }
    None
}

/// Pack `value` into variant slot `tag` of `union_field`, preserving outer SQL nullability and
/// all Arrow extension metadata.
pub(crate) fn pack(value: Expr, tag: usize, union_field: &Field) -> Expr {
    PACK.call(vec![
        value,
        lit(tag as i8),
        cast_to_field(null(), union_field),
    ])
}

/// Extract variant slot `tag` from a tagged-struct union `union_val`, intersecting the outer
/// struct's null buffer into the child array and preserving variant metadata.
pub(crate) fn unpack(union_val: Expr, tag: usize) -> Expr {
    UNPACK.call(vec![union_val, lit(tag as i8)])
}

fn lit_utf8view(s: &str) -> Expr {
    Expr::Literal(ScalarValue::Utf8View(Some(s.to_owned())), None)
}

/// Extract the string literal values from a `Ty::StringLiteral` or any `Ty::StringLiteral`
/// variants of a `Ty::Union`.
fn string_literals(ty: &Ty) -> Vec<&str> {
    match ty {
        Ty::StringLiteral(s) => vec![s.as_str()],
        Ty::Union(vs) => vs
            .iter()
            .filter_map(|v| match v {
                Ty::StringLiteral(s) => Some(s.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether `CAST(from AS to)` / `SAFE_CAST(from AS to)` is statically permitted when either
/// side involves a `Ty::Union` or `Ty::StringLiteral`.
pub(crate) fn union_castable(from: &Ty, to: &Ty) -> Option<bool> {
    let involves_union_or_lit = matches!(from, Ty::Union(_) | Ty::StringLiteral(_))
        || matches!(to, Ty::Union(_) | Ty::StringLiteral(_));
    if !involves_union_or_lit {
        return None;
    }
    if *from == Ty::Null || same_type(from, to) {
        return Some(true);
    }
    // Tagged-struct union source
    if from.is_tagged_union() {
        let Ty::Union(from_vs) = from else {
            unreachable!()
        };
        if let Ty::Union(to_vs) = to {
            return Some(
                from_vs
                    .iter()
                    .any(|fv| to_vs.iter().any(|tv| same_type(fv, tv))),
            );
        }
        return Some(from_vs.iter().any(|fv| {
            same_type(fv, to) || (*to == Ty::String && matches!(fv, Ty::StringLiteral(_)))
        }));
    }
    // Pure string-literal or string-enum source
    if from.is_narrow_string() {
        let from_strs = string_literals(from);
        if *to == Ty::String {
            return Some(true);
        }
        if let Ty::StringLiteral(s) = to {
            return Some(from_strs.contains(&s.as_str()));
        }
        if let Ty::Union(to_vs) = to {
            return Some(from_strs.iter().any(|s| {
                to_vs.iter().any(|tv| match tv {
                    Ty::StringLiteral(ts) => ts == s,
                    Ty::String => true,
                    _ => false,
                })
            }));
        }
        return None; // fall back to casting as STRING
    }
    // Dynamic STRING -> StringLiteral, string enum, or tagged union with string-literal variants
    if *from == Ty::String {
        if matches!(to, Ty::StringLiteral(_)) || to.is_string_enum() {
            return Some(true);
        }
        if let Ty::Union(to_vs) = to {
            return Some(
                to_vs
                    .iter()
                    .any(|tv| matches!(tv, Ty::String | Ty::StringLiteral(_))),
            );
        }
    }
    // Concrete non-union -> tagged-struct union
    if let Ty::Union(to_vs) = to {
        return Some(unique_union_variant(from, false, None, to_vs).is_some());
    }
    Some(false)
}

/// Lower `CAST(value AS to)` / `SAFE_CAST(value AS to)` when `from` or `to` involves
/// `Ty::Union` or `Ty::StringLiteral`. Returns `None` to fall back to ordinary casting.
pub(crate) fn cast_expr(
    value: Expr,
    from: &Ty,
    to: &Ty,
    safe: bool,
    from_field: Option<&Field>,
) -> Option<Expr> {
    use datafusion::{
        functions::core::expr_fn::get_field,
        logical_expr::{expr::InList, Case},
    };
    let involves = matches!(from, Ty::Union(_) | Ty::StringLiteral(_))
        || matches!(to, Ty::Union(_) | Ty::StringLiteral(_));
    if !involves {
        return None;
    }
    let to_field = to.field("");
    if *from == Ty::Null {
        return Some(null_of_field(&to_field));
    }
    if same_type(from, to) {
        return Some(preserve_field(value, &to_field));
    }
    // 1. Tagged-struct union source
    if from.is_tagged_union() {
        let Ty::Union(from_vs) = from else {
            unreachable!()
        };
        let from_field = from_field.cloned().unwrap_or_else(|| from.field(""));
        let err_msg = format!("Cannot cast union value to {to}");
        let remap_tagged_union = |value: Expr,
                                  tags: &[usize],
                                  build_branch: &dyn Fn(Expr, usize) -> Expr|
         -> Expr {
            let null_out = null_of_field(&to_field);
            let res = bind_once("$u_cast", value, &from_field, |u| {
                let mut whens = Vec::with_capacity(tags.len() + 1);
                whens.push((Box::new(u.clone().is_null()), Box::new(null_out.clone())));
                for (pos, &tag) in tags.iter().enumerate() {
                    whens.push((
                        Box::new(get_field(u.clone(), "__tag").eq(lit(tag as i8))),
                        Box::new(build_branch(u.clone(), pos)),
                    ));
                }
                let projected = preserve_field(
                    Expr::Case(Case::new(None, whens, Some(Box::new(null_out)))),
                    &to_field,
                );
                if safe {
                    projected
                } else {
                    let tag_lits = tags.iter().map(|&i| lit(i as i8)).collect();
                    let invalid = u.clone().is_not_null().and(Expr::InList(InList::new(
                        Box::new(get_field(u, "__tag")),
                        tag_lits,
                        true,
                    )));
                    super::error::error_when(invalid, projected, &err_msg, vec![])
                }
            });
            preserve_field(res, &to_field)
        };
        // 1a. Tagged-struct union -> pure string-literal enum or STRING (e.g. Align | FLOAT64 -> Align or STRING)
        if to.is_string_enum()
            || (*to == Ty::String && !from_vs.iter().any(|fv| *fv == Ty::String))
        {
            let matches: Vec<(usize, &str)> = from_vs
                .iter()
                .enumerate()
                .filter_map(|(i, fv)| {
                    let Ty::StringLiteral(s) = fv else {
                        return None;
                    };
                    let ok = match to {
                        Ty::String => true,
                        Ty::Union(to_vs) => to_vs
                            .iter()
                            .any(|tv| matches!(tv, Ty::StringLiteral(ts) if ts == s)),
                        _ => false,
                    };
                    ok.then_some((i, s.as_str()))
                })
                .collect();
            let tags: Vec<usize> = matches.iter().map(|(i, _)| *i).collect();
            return Some(remap_tagged_union(value, &tags, &|_, pos| {
                preserve_field(lit_utf8view(matches[pos].1), &to_field)
            }));
        }
        // 1b. Tagged-struct union -> tagged-struct union (upcast or downcast/sub-union)
        if to.is_tagged_union() {
            let Ty::Union(to_vs) = to else {
                unreachable!()
            };
            let matches: Vec<(usize, usize)> = from_vs
                .iter()
                .enumerate()
                .filter_map(|(old_i, fv)| {
                    to_vs
                        .iter()
                        .position(|tv| same_type(fv, tv))
                        .map(|new_i| (old_i, new_i))
                })
                .collect();
            if matches.len() == from_vs.len() {
                return upcast_expr(value, from, to, Some(&from_field));
            }
            let tags: Vec<usize> = matches.iter().map(|(old_i, _)| *old_i).collect();
            return Some(remap_tagged_union(value, &tags, &|u, pos| {
                let (old_i, new_i) = matches[pos];
                pack(unpack(u, old_i), new_i, &to_field)
            }));
        }
        // 1c. Tagged-struct union -> single concrete variant
        let idx = from_vs.iter().position(|fv| same_type(fv, to))?;
        let res = bind_once("$u_cast", value, &from_field, |u| {
            if safe {
                let null_out = null_of_field(&to_field);
                let extracted = preserve_field(unpack(u.clone(), idx), &to_field);
                preserve_field(
                    Expr::Case(Case::new(
                        None,
                        vec![
                            (Box::new(u.clone().is_null()), Box::new(null_out.clone())),
                            (
                                Box::new(get_field(u, "__tag").eq(lit(idx as i8))),
                                Box::new(extracted),
                            ),
                        ],
                        Some(Box::new(null_out)),
                    )),
                    &to_field,
                )
            } else {
                let invalid = u
                    .clone()
                    .is_not_null()
                    .and(get_field(u.clone(), "__tag").not_eq(lit(idx as i8)));
                let extracted = preserve_field(unpack(u, idx), &to_field);
                super::error::error_when(invalid, extracted, &err_msg, vec![])
            }
        });
        return Some(preserve_field(res, &to_field));
    }

    // 2. Source is StringLiteral or pure string-literal enum -> STRING
    if *to == Ty::String && from.is_narrow_string() {
        return Some(datafusion::logical_expr::cast(value, DataType::Utf8View));
    }

    // 3. Target is StringLiteral or pure string-literal enum
    if to.is_narrow_string() {
        let allowed = string_literals(to);
        let guaranteed = match from {
            Ty::StringLiteral(s) => allowed.contains(&s.as_str()),
            Ty::Union(vs) if from.is_string_enum() => vs
                .iter()
                .all(|v| matches!(v, Ty::StringLiteral(s) if allowed.contains(&s.as_str()))),
            _ => false,
        };
        if guaranteed {
            return Some(cast_to_field(value, &to_field));
        }
        let raw_field = Field::new("", DataType::Utf8View, true);
        let raw_val = datafusion::logical_expr::cast(value, DataType::Utf8View);
        let err_msg = format!("Cannot cast '{{}}' to {to}");
        let res = bind_once("$s_cast", raw_val, &raw_field, |s| {
            let lits: Vec<Expr> = allowed.iter().map(|a| lit_utf8view(a)).collect();
            if safe {
                let in_allowed = Expr::InList(InList::new(Box::new(s.clone()), lits, false));
                cast_to_field(
                    Expr::Case(Case::new(
                        None,
                        vec![(Box::new(in_allowed), Box::new(cast_to_field(s, &to_field)))],
                        Some(Box::new(null_of_field(&to_field))),
                    )),
                    &to_field,
                )
            } else {
                let invalid = s.clone().is_not_null().and(Expr::InList(InList::new(
                    Box::new(s.clone()),
                    lits,
                    true,
                )));
                super::error::error_when(invalid, cast_to_field(s.clone(), &to_field), &err_msg, vec![s])
            }
        });
        return Some(cast_to_field(res, &to_field));
    }

    // 4. Target is tagged-struct union
    if to.is_tagged_union() {
        let Ty::Union(to_vs) = to else {
            unreachable!()
        };
        // Dynamic STRING or partially overlapping string enum -> mixed tagged-struct union
        let is_str_like = *from == Ty::String || from.is_string_enum();
        let has_lit_variants = to_vs.iter().any(|tv| matches!(tv, Ty::StringLiteral(_)));
        if is_str_like && has_lit_variants {
            let all_covered = if let Ty::Union(from_vs) = from {
                from_vs
                    .iter()
                    .all(|fv| to_vs.iter().any(|tv| same_type(fv, tv)))
            } else {
                false
            };
            if all_covered {
                return upcast_expr(value, from, to, from_field);
            }
            let raw_field = Field::new("", DataType::Utf8View, true);
            let raw_val = datafusion::logical_expr::cast(value, DataType::Utf8View);
            let err_msg = format!("Cannot cast '{{}}' to {to}");
            let lit_variants: Vec<(usize, String)> = to_vs
                .iter()
                .enumerate()
                .filter_map(|(i, tv)| match tv {
                    Ty::StringLiteral(s) => Some((i, s.clone())),
                    _ => None,
                })
                .collect();
            let null_out = null_of_field(&to_field);
            let res = bind_once("$s_cast", raw_val, &raw_field, |s| {
                let mut whens = Vec::with_capacity(lit_variants.len() + 1);
                whens.push((Box::new(s.clone().is_null()), Box::new(null_out.clone())));
                for (i, lit_s) in &lit_variants {
                    let lit_expr = cast_to_field(lit_utf8view(lit_s), &to_vs[*i].field(""));
                    whens.push((
                        Box::new(s.clone().eq(lit_utf8view(lit_s))),
                        Box::new(pack(lit_expr, *i, &to_field)),
                    ));
                }
                let packed = cast_to_field(
                    Expr::Case(Case::new(None, whens, Some(Box::new(null_out)))),
                    &to_field,
                );
                if safe {
                    packed
                } else {
                    let lits = lit_variants.iter().map(|(_, lit_s)| lit_utf8view(lit_s)).collect();
                    let invalid = s.clone().is_not_null().and(Expr::InList(InList::new(
                        Box::new(s.clone()),
                        lits,
                        true,
                    )));
                    super::error::error_when(invalid, packed, &err_msg, vec![s])
                }
            });
            return Some(cast_to_field(res, &to_field));
        }
        return upcast_expr(value, from, to, from_field);
    }

    None
}

/// Lower runtime `lhs IS [NOT] target_ty`, returning a guaranteed non-null `BOOL` expression.
/// Returns `Err` on compile-time zero-overlap unless `allow_empty_overlap` is true.
pub(crate) fn type_test_expr(
    lhs: Expr,
    from_ty: &Ty,
    target_ty: &Ty,
    not: bool,
    allow_empty_overlap: bool,
    from_field: Option<&Field>,
) -> std::result::Result<Expr, String> {
    use datafusion::{
        functions::core::expr_fn::{coalesce, get_field},
        logical_expr::expr::InList,
    };
    let finish = |cond: Expr| if not { !cond } else { cond };
    let no_overlap = || -> std::result::Result<Expr, String> {
        if allow_empty_overlap {
            Ok(lit(not))
        } else {
            Err(format!("Value of type {from_ty} can never be {target_ty}"))
        }
    };
    let match_any = |target: Expr, mut values: Vec<Expr>| -> Expr {
        if values.len() == 1 {
            target.eq(values.pop().unwrap())
        } else {
            Expr::InList(InList::new(Box::new(target), values, false))
        }
    };
    let match_utf8_lits = |id: &str, expr: Expr, lits: &[&str]| -> Expr {
        let raw_field = Field::new("", DataType::Utf8View, true);
        let raw = datafusion::logical_expr::cast(expr, DataType::Utf8View);
        bind_once(id, raw, &raw_field, |s| {
            let vals = lits.iter().map(|m| lit_utf8view(m)).collect();
            let m = match_any(s.clone(), vals);
            coalesce(vec![s.is_not_null().and(m), lit(false)])
        })
    };
    if *from_ty == Ty::Null {
        return Ok(lit(not));
    }

    // 1. Tagged-struct union operand
    if from_ty.is_tagged_union() {
        let Ty::Union(from_vs) = from_ty else {
            unreachable!()
        };
        let matches: Vec<usize> = from_vs
            .iter()
            .enumerate()
            .filter_map(|(i, fv)| {
                let matched = match target_ty {
                    Ty::Union(to_vs) => to_vs.iter().any(|tv| {
                        same_type(fv, tv)
                            || (*tv == Ty::String && matches!(fv, Ty::StringLiteral(_)))
                    }),
                    Ty::String => *fv == Ty::String || matches!(fv, Ty::StringLiteral(_)),
                    _ => same_type(fv, target_ty),
                };
                matched.then_some(i)
            })
            .collect();
        if matches.is_empty() {
            return no_overlap();
        }
        if matches.len() == from_vs.len() {
            return Ok(finish(lhs.is_not_null()));
        }
        let from_field = from_field.cloned().unwrap_or_else(|| from_ty.field(""));
        let cond = bind_once("$u_is", lhs, &from_field, |u| {
            let tags = matches.iter().map(|&i| lit(i as i8)).collect();
            let tag_match = match_any(get_field(u.clone(), "__tag"), tags);
            coalesce(vec![u.is_not_null().and(tag_match), lit(false)])
        });
        return Ok(finish(cond));
    }

    // 2. Pure string-literal enum operand
    if from_ty.is_string_enum() {
        let from_strs = string_literals(from_ty);
        let matched: Vec<&str> = from_strs
            .iter()
            .copied()
            .filter(|&s| match target_ty {
                Ty::String => true,
                Ty::StringLiteral(ts) => ts == s,
                Ty::Union(to_vs) => to_vs.iter().any(|tv| match tv {
                    Ty::String => true,
                    Ty::StringLiteral(ts) => ts == s,
                    _ => false,
                }),
                _ => false,
            })
            .collect();
        if matched.is_empty() {
            return no_overlap();
        }
        if matched.len() == from_strs.len() {
            return Ok(finish(lhs.is_not_null()));
        }
        return Ok(finish(match_utf8_lits("$e_is", lhs, &matched)));
    }

    // 3. Dynamic STRING operand tested against STRING, StringLiteral, or union containing literals
    if *from_ty == Ty::String {
        let covers_all = *target_ty == Ty::String
            || matches!(target_ty, Ty::Union(vs) if vs.iter().any(|v| *v == Ty::String));
        if covers_all {
            return Ok(finish(lhs.is_not_null()));
        }
        let lit_targets = string_literals(target_ty);
        if !lit_targets.is_empty() {
            return Ok(finish(match_utf8_lits("$s_is", lhs, &lit_targets)));
        }
        return no_overlap();
    }

    // 4. Concrete non-union operand (including Ty::StringLiteral)
    let matched = same_type(from_ty, target_ty)
        || (matches!(from_ty, Ty::StringLiteral(_)) && *target_ty == Ty::String)
        || matches!(target_ty, Ty::Union(to_vs) if to_vs.iter().any(|tv| {
            same_type(from_ty, tv)
                || (matches!(from_ty, Ty::StringLiteral(_)) && *tv == Ty::String)
        }));
    if matched {
        Ok(finish(lhs.is_not_null()))
    } else {
        no_overlap()
    }
}

/// Compute the merged type of a shared field across struct-union variants.
pub(crate) fn shared_field_ty(types: &[Ty]) -> Option<Ty> {
    if types.iter().all(|t| t.is_narrow_string()) {
        let mut unique: Vec<Ty> = Vec::new();
        for f_ty in types {
            for s in string_literals(f_ty) {
                let lit_ty = Ty::StringLiteral(s.to_owned());
                if !unique.iter().any(|u| same_type(u, &lit_ty)) {
                    unique.push(lit_ty);
                }
            }
        }
        Ty::union(unique).ok()
    } else {
        let observed: Vec<(Ty, Option<&Expr>)> =
            types.iter().map(|t| (t.clone(), None)).collect();
        super::structure::positional_supertype(&observed)
    }
}

/// Project a shared field `name` across all variants of a tagged-struct `Ty::Union` (or a
/// narrowed subset `active_indices` of its variants).
pub(crate) fn shared_field_expr(
    base: Expr,
    base_field: Option<&Field>,
    union_ty: &Ty,
    active_indices: Option<&[usize]>,
    name: &str,
) -> std::result::Result<(Expr, Ty, String), String> {
    use datafusion::{functions::core::expr_fn::get_field, logical_expr::Case};
    let Ty::Union(variants) = union_ty else {
        return Err(format!(
            "Cannot access field {name} on a value with type {union_ty}"
        ));
    };
    let indices: Vec<usize> = match active_indices {
        Some(idxs) => idxs.to_vec(),
        None => (0..variants.len()).collect(),
    };
    let mut entries: Vec<(usize, String, Ty)> = Vec::with_capacity(indices.len());
    for i in indices {
        let variant = &variants[i];
        let Ty::Struct(fields) = variant else {
            return Err(format!(
                "Cannot access field {name} on union {union_ty}: variant {variant} is not a STRUCT"
            ));
        };
        let found: Vec<&(String, Ty)> = fields
            .iter()
            .filter(|(f_name, _)| f_name.eq_ignore_ascii_case(name))
            .collect();
        match found.as_slice() {
            [(actual, f_ty)] => entries.push((i, actual.clone(), f_ty.clone())),
            [] => {
                return Err(format!(
                    "Field name {name} does not exist in variant {variant} of {union_ty}"
                ));
            }
            _ => {
                return Err(format!(
                    "Field name {name} is ambiguous in variant {variant}"
                ));
            }
        }
    }
    let display_name = entries
        .first()
        .map(|(_, n, _)| n.clone())
        .unwrap_or_else(|| name.to_owned());
    let field_tys: Vec<Ty> = entries.iter().map(|(_, _, t)| t.clone()).collect();
    let res_ty = shared_field_ty(&field_tys).ok_or_else(|| {
        format!("Shared field {name} has incompatible types across variants of {union_ty}")
    })?;
    let union_field = base_field
        .cloned()
        .unwrap_or_else(|| union_ty.field(""));
    let res_field = res_ty.field(&display_name);
    let null_out = null_of_field(&res_field);
    let expr = bind_once("$u_fld", base, &union_field, |u| {
        let mut whens = Vec::with_capacity(entries.len() + 1);
        whens.push((Box::new(u.clone().is_null()), Box::new(null_out.clone())));
        for (i, actual, f_ty) in &entries {
            let val = if let Ty::StringLiteral(s) = f_ty {
                preserve_field(lit_utf8view(s), &res_field)
            } else {
                let unpacked = unpack(u.clone(), *i);
                let raw = preserve_field(get_field(unpacked, actual.as_str()), &f_ty.field(actual));
                preserve_field(coerce_variant(raw, f_ty, &res_ty), &res_field)
            };
            whens.push((
                Box::new(get_field(u.clone(), "__tag").eq(lit(*i as i8))),
                Box::new(val),
            ));
        }
        preserve_field(
            Expr::Case(Case::new(None, whens, Some(Box::new(null_out)))),
            &res_field,
        )
    });
    Ok((preserve_field(expr, &res_field), res_ty, display_name))
}

pub(super) static PACK: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(PackUnion {
        signature: Signature::any(3, Volatility::Immutable),
    }))
});

pub(super) static UNPACK: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(UnpackUnion {
        signature: Signature::any(2, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct PackUnion {
    signature: Signature,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct UnpackUnion {
    signature: Signature,
}

fn scalar_tag(value: &ColumnarValue) -> Result<usize> {
    match value {
        ColumnarValue::Scalar(ScalarValue::Int8(Some(tag))) if *tag >= 0 => Ok(*tag as usize),
        _ => exec_err!("expected non-negative Int8 union tag"),
    }
}

fn mask_outer_nulls(child: &ArrayRef, outer: Option<&NullBuffer>) -> Result<ArrayRef> {
    let Some(outer) = outer else {
        return Ok(Arc::clone(child));
    };
    if child.data_type() == &DataType::Null {
        return Ok(Arc::clone(child));
    }
    let combined = NullBuffer::union(Some(outer), child.nulls());
    let data = child
        .to_data()
        .into_builder()
        .nulls(combined)
        .build()?;
    Ok(make_array(data))
}

impl ScalarUDFImpl for PackUnion {
    fn name(&self) -> &str {
        "$pack_union"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(types[2].clone())
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::clone(&args.arg_fields[2]))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let tag = scalar_tag(&args.args[1])?;
        let DataType::Struct(fields) = args.return_field.data_type() else {
            return exec_err!("$pack_union expects a Struct union destination");
        };
        if tag + 1 >= fields.len() {
            return exec_err!(
                "$pack_union tag {tag} out of bounds for {} variants",
                fields.len().saturating_sub(1)
            );
        }
        let is_scalar = matches!(args.args[0], ColumnarValue::Scalar(_));
        let len = if is_scalar { 1 } else { args.number_rows };
        let input = args.args[0].to_array(len)?;
        let target_ty = fields[1 + tag].data_type();
        let active = if input.data_type() == target_ty {
            Arc::clone(&input)
        } else if input.data_type() == &DataType::Null {
            new_null_array(target_ty, len)
        } else {
            super::structure::convert_array(&input, target_ty)?
        };
        let outer_nulls = active.nulls().cloned();
        let mut columns: Vec<ArrayRef> = Vec::with_capacity(fields.len());
        columns.push(Arc::new(Int8Array::from_value(tag as i8, len)));
        for (i, field) in fields.iter().skip(1).enumerate() {
            if i == tag {
                columns.push(Arc::clone(&active));
            } else {
                columns.push(new_null_array(field.data_type(), len));
            }
        }
        let packed = StructArray::try_new(fields.clone(), columns, outer_nulls)?;
        super::columnar(Arc::new(packed), &[args.args[0].clone()])
    }
}

impl ScalarUDFImpl for UnpackUnion {
    fn name(&self) -> &str {
        "$unpack_union"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        plan_err!("$unpack_union requires return_field_from_args")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let DataType::Struct(fields) = args.arg_fields[0].data_type() else {
            return plan_err!("$unpack_union expects a tagged-struct union");
        };
        let Some(Some(ScalarValue::Int8(Some(tag)))) = args.scalar_arguments.get(1) else {
            return plan_err!("$unpack_union requires a constant Int8 tag");
        };
        let idx = usize::try_from(*tag)
            .ok()
            .and_then(|t| fields.get(1 + t))
            .ok_or_else(|| {
                datafusion::common::plan_datafusion_err!("$unpack_union tag {tag} out of bounds")
            })?;
        Ok(Arc::new(idx.as_ref().clone().with_nullable(true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let tag = scalar_tag(&args.args[1])?;
        let is_scalar = matches!(args.args[0], ColumnarValue::Scalar(_));
        let len = if is_scalar { 1 } else { args.number_rows };
        let input = args.args[0].to_array(len)?;
        let s = input.as_struct();
        if tag + 1 >= s.num_columns() {
            return exec_err!("$unpack_union tag {tag} out of bounds");
        }
        let out = mask_outer_nulls(s.column(1 + tag), s.nulls())?;
        super::columnar(out, &[args.args[0].clone()])
    }
}
