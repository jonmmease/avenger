use super::*;
use datafusion::{arrow::array::new_empty_array, common::ScalarValue, logical_expr::Expr};
pub fn constant(expr: &Expr) -> Result<ScalarValue> {
    match expr {
        Expr::Literal(v, _) => Ok(v.clone()),
        Expr::Cast(c) => constant(&c.expr)?.cast_to(c.field.data_type()),
        Expr::TryCast(c) => constant(&c.expr)?
            .cast_to(c.field.data_type())
            .or_else(|_| ScalarValue::try_new_null(c.field.data_type())),
        Expr::Negative(v) => constant(v)?.arithmetic_negate(),
        Expr::ScalarFunction(call) if call.name() == "make_array" => {
            use datafusion::common::utils::SingleRowListArrayBuilder;
            let items = call.args.iter().map(constant).collect::<Result<Vec<_>>>()?;
            let a = if items.is_empty() {
                new_empty_array(&DataType::Null)
            } else {
                ScalarValue::iter_to_array(items)?
            };
            Ok(SingleRowListArrayBuilder::new(a)
                .with_nullable(true)
                .build_list_scalar())
        }
        Expr::ScalarFunction(call) if matches!(call.name(), "struct" | "named_struct") => {
            use datafusion::common::scalar::ScalarStructBuilder;
            let named = call.name() == "named_struct";
            let mut builder = ScalarStructBuilder::new();
            for (i, args) in call.args.chunks(if named { 2 } else { 1 }).enumerate() {
                let (name, v) = match args {
                    [key, value] => {
                        let key = constant(key)?;
                        let Some(name) = key.try_as_str().flatten() else {
                            return exec_err!("Invalid constant struct field");
                        };
                        (name.to_owned(), constant(value)?)
                    }
                    [value] if !named => (format!("_field_{}", i + 1), constant(value)?),
                    _ => return exec_err!("Invalid constant struct"),
                };
                builder = builder.with_array(Field::new(name, v.data_type(), true), v.to_array()?);
            }
            builder.build()
        }
        Expr::ScalarFunction(call)
            if call.name() == "$positional_struct" && call.args.len() == 2 =>
        {
            let input = constant(&call.args[0])?;
            let target = constant(&call.args[1])?;
            let DataType::Struct(fields) = target.data_type() else {
                return exec_err!("Expected a constant struct");
            };
            if input.is_null() {
                return Ok(target);
            }
            let ScalarValue::Struct(v) = input else {
                return exec_err!("Expected a constant struct");
            };
            if fields.len() != v.num_columns() {
                return exec_err!("Invalid constant struct width");
            }
            let mut builder = datafusion::common::scalar::ScalarStructBuilder::new();
            for (field, col) in fields.iter().zip(v.columns()) {
                let value = ScalarValue::try_from_array(col, 0)?.cast_to(field.data_type())?;
                builder = builder.with_array(field.clone(), value.to_array()?);
            }
            builder.build()
        }
        _ => exec_err!("Unresolved NOT AGGREGATE value in external function"),
    }
}

pub fn check_allowed(p: &Parameter, v: &ScalarValue) -> Result<()> {
    if let Some(allowed) = &p.allowed {
        if v.is_null() || !allowed.contains(&option_bytes(v)?) {
            return exec_err!("Invalid value for external function parameter {}", p.name);
        }
    }
    Ok(())
}

/// SQL membership tests equate signed zeroes and normalize NaN payloads.
pub fn option_bytes(value: &ScalarValue) -> Result<Vec<u8>> {
    encode_option(value, true)
}

// Guest code observes the sign of zero, including inside lists and structs.
// Preserve it in callback arguments and in the aggregate state fingerprint.
pub fn argument_bytes(value: &ScalarValue) -> Result<Vec<u8>> {
    encode_option(value, false)
}

fn encode_option(value: &ScalarValue, normalize_floats: bool) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    nested::Writer {
        bytes: &mut bytes,
        left: nested::LIMIT,
        normalize_floats,
    }
    .scalar(value)?;
    if bytes.len() > MAX_BYTES {
        return exec_err!("external function option exceeds 64 MiB");
    }
    Ok(bytes)
}

#[test]
fn signed_zero_is_equal_in_options_but_distinct_in_guest_arguments() -> Result<()> {
    let zero = ScalarValue::Float64(Some(-0.0));
    assert_eq!(option_bytes(&zero)?, [4, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(argument_bytes(&zero)?, [4, 0, 0, 0, 0, 0, 0, 0, 128]);
    Ok(())
}
