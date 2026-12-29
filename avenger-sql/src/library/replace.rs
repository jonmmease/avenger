//! Struct updates. The plan carries resolved field indexes so each input is
//! evaluated once. Unchanged Arrow arrays are shared with the result.
use crate::library::error::value_err;
use std::sync::Arc;

use super::{CallError, Function};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, StructArray},
        datatypes::{DataType, FieldRef},
    },
    common::{plan_err, Result},
    logical_expr::{
        ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
        Volatility,
    },
};
use prost::Message;

pub(super) fn function() -> Function {
    Function::scalar("REPLACE_FIELDS", "Returns a struct with selected fields replaced.")
        .description("Write `REPLACE_FIELDS(s, value AS field, value AS nested.field)`. Names are case insensitive. The result keeps the names, order and types of the input fields. Paths must not overlap.")
        .param("input", "The struct to update. A null input returns null.")
        .param("value", "A value followed by `AS` and a field path. The value must coerce to the field type.")
        .note("Traversing a null intermediate struct raises an error. To keep the original value, use `IF(s.b IS NULL, s, REPLACE_FIELDS(s, 'y' AS b.d))`. SAFE. is unavailable.")
        .form::<datafusion::logical_expr::Expr>("(input: ANY, value: ANY...) -> ANY", |_| {
            Err(CallError::call("REPLACE_FIELDS requires value AS field.path"))
        })
        .example("REPLACE_FIELDS(STRUCT(1 AS a), 2 AS a).a", "2")
}

#[derive(Clone, Eq, PartialEq, Hash, Message)]
pub(crate) struct Path {
    #[prost(uint32, repeated, tag = "1")]
    pub fields: Vec<u32>,
}

#[derive(Clone, Eq, PartialEq, Hash, Message)]
pub(super) struct Paths {
    #[prost(message, repeated, tag = "1")]
    pub paths: Vec<Path>,
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Replace {
    pub paths: Paths,
    signature: Signature,
}

pub(crate) fn udf(paths: Vec<Path>) -> ScalarUDF {
    ScalarUDF::new_from_impl(Replace {
        paths: Paths { paths },
        signature: Signature::variadic_any(Volatility::Immutable),
    })
}

/// A replacement may contain nulls even if the original Arrow struct
/// came from a provider that guaranteed non-null children.
pub(crate) fn replacement_type(ty: &DataType) -> DataType {
    if crate::types::is_union_data_type(ty) {
        return ty.clone();
    }
    let DataType::Struct(fields) = ty else {
        return ty.clone();
    };
    DataType::Struct(
        fields
            .iter()
            .map(|field| {
                field
                    .as_ref()
                    .clone()
                    .with_data_type(replacement_type(field.data_type()))
                    .with_nullable(true)
            })
            .collect(),
    )
}

/// Only the replaced leaf can gain nulls. Keep field metadata, including the
/// extension names of any chart or fragment fields.
fn result_type(ty: &DataType, path: &[u32]) -> Result<DataType> {
    let (DataType::Struct(fields), Some((&first, rest))) = (ty, path.split_first()) else {
        return plan_err!("Expected a struct and a field path");
    };
    let mut fields = fields.to_vec();
    let Some(field) = fields.get_mut(first as usize) else {
        return plan_err!("Invalid REPLACE_FIELDS path");
    };
    let mut updated = field.as_ref().clone();
    if rest.is_empty() {
        updated = updated
            .with_data_type(replacement_type(field.data_type()))
            .with_nullable(true);
    } else {
        updated = updated.with_data_type(result_type(field.data_type(), rest)?);
    }
    *field = Arc::new(updated);
    Ok(DataType::Struct(fields.into()))
}

fn replace(
    input: &StructArray,
    root: &StructArray,
    path: &[u32],
    value: &ArrayRef,
    parent: &str,
) -> Result<ArrayRef> {
    let DataType::Struct(fields) = result_type(input.data_type(), path)? else {
        unreachable!()
    };
    let index = path[0] as usize;
    let mut columns = input.columns().to_vec();
    let field = &fields[index];
    columns[index] = if path.len() == 1 {
        Arc::clone(value)
    } else {
        let nested = columns[index].as_struct();
        let name = format!("{parent}{}", field.name());
        if nested.null_count() > 0
            && (0..nested.len()).any(|i| root.is_valid(i) && nested.is_null(i))
        {
            return value_err!("REPLACE_FIELDS cannot traverse null field {name}");
        }
        replace(nested, root, &path[1..], value, &format!("{name}."))?
    };
    Ok(Arc::new(StructArray::try_new(
        fields,
        columns,
        input.nulls().cloned(),
    )?))
}

impl ScalarUDFImpl for Replace {
    fn name(&self) -> &str {
        "$replace_fields"
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, args: &[DataType]) -> Result<DataType> {
        if args.len() != self.paths.paths.len() + 1 || self.paths.paths.is_empty() {
            return plan_err!("REPLACE_FIELDS needs a struct and replacement values");
        }
        self.paths
            .paths
            .iter()
            .try_fold(args[0].clone(), |ty, path| result_type(&ty, &path.fields))
    }
    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let types: Vec<_> = args
            .arg_fields
            .iter()
            .map(|f| f.data_type().clone())
            .collect();
        let ty = self.return_type(&types)?;
        Ok(Arc::new(
            args.arg_fields[0].as_ref().clone().with_data_type(ty),
        ))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(
                datafusion::arrow::array::new_empty_array(args.return_field.data_type()),
            ));
        }
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let root = arrays[0].as_struct();
        let mut result = Arc::clone(&arrays[0]);
        for (path, value) in self.paths.paths.iter().zip(&arrays[1..]) {
            result = replace(result.as_struct(), root, &path.fields, value, "")?;
        }
        super::columnar(result, &args.args)
    }
}
