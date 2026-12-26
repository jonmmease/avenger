//! Positional conversion for struct comparisons. Arrow can reorder fields
//! by name. A comparison must keep their order, including inside a list.
use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, ListArray, StructArray},
        compute::{cast_with_options, CastOptions},
        datatypes::{DataType, Field, FieldRef},
    },
    common::Result,
    logical_expr::{
        ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};

use super::{cast, null, Ty};

impl Ty {
    pub(crate) fn contains_struct(&self) -> bool {
        match self {
            Ty::Struct(_) => true,
            Ty::Union(_) if self.is_tagged_union() => true,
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
    // If any operand already has a union type that every operand coerces into, keep it.
    let inputs: Vec<super::inference::Input> = observed
        .iter()
        .map(|(ty, expr)| super::inference::Input::new(ty.clone(), *expr))
        .collect();
    if let Some(union_ty) = super::inference::find_covering_union(&inputs) {
        return Some(union_ty);
    }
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
        _ => super::inference::infer(&inputs),
    }
}

/// Convert `input` positionally to `target` (struct fields matched by position, not name).
pub(super) fn convert_array(input: &ArrayRef, target: &DataType) -> Result<ArrayRef> {
    convert(input, target)
}

/// Evaluate the input once. The typed null carries the destination schema
/// through the plan codec without any per-call state.
pub(crate) fn positional(expr: Expr, ty: DataType) -> Expr {
    POSITIONAL.call(vec![expr, cast(null(), ty)])
}

/// Like [`positional`], preserving top-level and nested Arrow extension metadata from `field`.
pub(crate) fn positional_field(expr: Expr, field: &Field) -> Expr {
    POSITIONAL.call(vec![expr, super::form::cast_to_field(null(), field)])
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

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::clone(&args.arg_fields[1]))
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
pub(super) fn convert(array: &ArrayRef, target: &DataType) -> Result<ArrayRef> {
    if array.data_type() == target {
        return Ok(Arc::clone(array));
    }
    use datafusion::arrow::compute::{cast, is_null, nullif};
    use datafusion::arrow::datatypes::{IntervalUnit, TimeUnit};
    match (array.data_type(), target) {
        (DataType::Dictionary(_, item), _) => convert(&cast(array, item)?, target),
        (
            DataType::Duration(_) | DataType::Interval(IntervalUnit::DayTime),
            DataType::Duration(TimeUnit::Microsecond),
        ) => super::interval::to_fixed(array),
        (
            DataType::Interval(IntervalUnit::DayTime)
            | DataType::Duration(TimeUnit::Nanosecond | TimeUnit::Millisecond | TimeUnit::Second),
            DataType::Interval(IntervalUnit::MonthDayNano),
        ) => convert(&super::interval::to_fixed(array)?, target),
        (
            DataType::Duration(_),
            DataType::Interval(datafusion::arrow::datatypes::IntervalUnit::MonthDayNano),
        ) => {
            use datafusion::arrow::{
                array::IntervalMonthDayNanoArray, datatypes::DurationMicrosecondType,
            };
            Ok(Arc::new(
                array
                    .as_primitive::<DurationMicrosecondType>()
                    .iter()
                    .map(|v| v.map(super::interval::fixed_parts))
                    .collect::<IntervalMonthDayNanoArray>(),
            ))
        }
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
                .map(|(child, field)| {
                    if array.null_count() > 0
                        && super::interval::canonical(child.data_type()).is_some()
                    {
                        return convert(&nullif(child, &is_null(array)?)?, field.data_type());
                    }
                    convert(child, field.data_type())
                })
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
            // Ignore hidden slots of null lists and values outside a slice.
            if super::interval::canonical(list.values().data_type()).is_some()
                && (list.null_count() > 0
                    || list.value_offsets()[0] != 0
                    || *list.value_offsets().last().unwrap() as usize != list.values().len())
            {
                let data = array.to_data();
                let mut compact =
                    datafusion::arrow::array::MutableArrayData::new(vec![&data], true, list.len());
                for i in 0..list.len() {
                    if list.is_null(i) {
                        compact.try_extend_nulls(1)?
                    } else {
                        compact.try_extend(0, i, i + 1)?
                    }
                }
                let compact = ListArray::from(compact.freeze());
                return Ok(Arc::new(ListArray::try_new(
                    field.clone(),
                    compact.offsets().clone(),
                    convert(compact.values(), field.data_type())?,
                    compact.nulls().cloned(),
                )?));
            }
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
