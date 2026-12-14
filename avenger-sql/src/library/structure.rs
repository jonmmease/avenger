//! Positional conversion for struct comparisons. Arrow can reorder fields
//! by name. A comparison must keep their order, including inside a list.
use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, ListArray, StructArray},
        compute::{cast_with_options, CastOptions},
        datatypes::DataType,
    },
    common::Result,
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};

use super::{cast, null, Ty};

impl Ty {
    pub(crate) fn contains_struct(&self) -> bool {
        match self {
            Ty::Struct(_) => true,
            Ty::Array(element) => element.contains_struct(),
            _ => false,
        }
    }
}

/// Compare structs by position. Each field can widen independently, so
/// neither operand need have the result type. Keep the first struct's names.
pub(crate) fn positional_supertype(observed: &[(Ty, Option<&Expr>)]) -> Option<Ty> {
    let Some((first, _)) = observed.iter().find(|(ty, _)| *ty != Ty::Null) else {
        return Some(Ty::Int64);
    };
    match first {
        Ty::Struct(fields) => {
            let mut columns = vec![Vec::new(); fields.len()];
            for (ty, expr) in observed {
                if *ty == Ty::Null {
                    continue;
                }
                let Ty::Struct(other) = ty else { return None };
                if other.len() != fields.len() {
                    return None;
                }
                // A constructor can mix literals with column references.
                // Only the literal fields get literal coercions.
                for (i, (column, (_, field))) in columns.iter_mut().zip(other).enumerate() {
                    let value = match expr {
                        Some(Expr::ScalarFunction(f)) if f.name() == "named_struct" => {
                            f.args.get(2 * i + 1)
                        }
                        _ => None,
                    };
                    column.push((field.clone(), value));
                }
            }
            fields
                .iter()
                .zip(columns)
                .map(|((name, _), column)| Some((name.clone(), positional_supertype(&column)?)))
                .collect::<Option<_>>()
                .map(Ty::Struct)
        }
        // An untyped [] can precede the first array of structs.
        Ty::Array(_) if observed.iter().any(|(ty, _)| ty.contains_struct()) => {
            let mut values = Vec::new();
            for (ty, _) in observed {
                match ty {
                    Ty::Null => continue,
                    Ty::Array(other) => values.push(((**other).clone(), None)),
                    _ => return None,
                }
            }
            Some(Ty::Array(Box::new(positional_supertype(&values)?)))
        }
        _ => {
            let values = observed
                .iter()
                .map(|(ty, expr)| (ty.clone(), matches!(expr, Some(Expr::Literal(..)))))
                .collect::<Vec<_>>();
            super::form::supertype(&values)
        }
    }
}

/// Evaluate the input once. The typed null carries the destination schema
/// through the plan codec without any per-call state.
pub(crate) fn positional(expr: Expr, ty: DataType) -> Expr {
    POSITIONAL.call(vec![expr, cast(null(), ty)])
}

pub(super) static POSITIONAL: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Positional {
        signature: Signature::any(2, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Positional {
    signature: Signature,
}

impl ScalarUDFImpl for Positional {
    fn name(&self) -> &str {
        "$positional_struct"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        Ok(types[1].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let input = args.args[0].to_array(1)?;
        super::columnar(
            convert(&input, args.return_field.data_type())?,
            &args.args[..1],
        )
    }
}

/// Reuse the validity bitmap of every parent. Rebuilding a struct from
/// field accessors would turn a null struct into a row of null fields.
fn convert(array: &ArrayRef, target: &DataType) -> Result<ArrayRef> {
    if array.data_type() == target {
        return Ok(Arc::clone(array));
    }
    match (array.data_type(), target) {
        (DataType::Struct(from), DataType::Struct(fields)) => {
            if from.len() != fields.len() {
                return datafusion::common::exec_err!(
                    "A positional struct cast requires the same number of fields"
                );
            }
            let columns = array
                .as_struct()
                .columns()
                .iter()
                .zip(fields)
                .map(|(child, field)| convert(child, field.data_type()))
                .collect::<Result<Vec<_>>>()?;
            Ok(Arc::new(StructArray::try_new_with_length(
                fields.clone(),
                columns,
                array.nulls().cloned(),
                array.len(),
            )?))
        }
        // Normalize the container alone. Casting its children at the
        // same time would allow Arrow to reorder their struct fields.
        (
            DataType::LargeList(item) | DataType::FixedSizeList(item, _) | DataType::ListView(item),
            DataType::List(_),
        ) => {
            let list = datafusion::arrow::compute::cast(array, &DataType::List(item.clone()))?;
            convert(&list, target)
        }
        (DataType::List(_), DataType::List(field)) => {
            let list = array.as_list::<i32>();
            Ok(Arc::new(ListArray::try_new(
                field.clone(),
                list.offsets().clone(),
                convert(list.values(), field.data_type())?,
                list.nulls().cloned(),
            )?))
        }
        _ => Ok(cast_with_options(
            array,
            target,
            &CastOptions {
                safe: false,
                ..Default::default()
            },
        )?),
    }
}
