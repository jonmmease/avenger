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
    } else if let Some(u) = upcast_expr(expr.clone(), from_ty, to_ty) {
        u
    } else if to_ty.contains_struct() || to_ty.has_general() {
        super::structure::positional_field(expr, &to_ty.field(""))
    } else {
        to_ty.cast(expr)
    }
}

/// Whether `expr` is cheap and side-effect-free to reference more than once.
fn is_simple(expr: &Expr) -> bool {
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
pub(crate) fn upcast_expr(expr: Expr, from_ty: &Ty, to_ty: &Ty) -> Option<Expr> {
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
                        let lit_expr = cast_to_field(
                            Expr::Literal(ScalarValue::Utf8View(Some(s.clone())), None),
                            &fv.field(""),
                        );
                        builder = builder.when(
                            Expr::Literal(ScalarValue::Utf8View(Some(s.clone())), None),
                            pack(lit_expr, idx, &to_field),
                        );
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
            let from_field = from_ty.field("");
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
                    args.push(Expr::Literal(ScalarValue::Utf8View(Some(tn.clone())), None));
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
