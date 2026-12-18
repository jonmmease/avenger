//! A layout item and its sizing expressions travel in one column, including
//! through the ordering and partial states of an aggregate composition.
use std::sync::Arc;

use arrow::{
    array::{Array, ArrayRef, AsArray, StructArray},
    datatypes::{DataType, Field, FieldRef},
};
use avenger_chart::{
    chart_field, charts_from_arrow,
    functions::{Child, Composition},
    proto::{layout_item::Basis, ItemAlignment, LayoutItem},
    results::is_chart_field,
    Decode,
};
use datafusion_common::{
    exec_datafusion_err, exec_err, plan_datafusion_err, plan_err, Result, ScalarValue,
};
use datafusion_expr::{
    simplify::{ExprSimplifyResult, SimplifyContext},
    ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
    Volatility,
};

/// The named arguments after the chart, in the order of the struct fields.
pub const ITEM_OPTIONS: [&str; 26] = [
    "length",
    "flex_grow",
    "flex_shrink",
    "flex_basis",
    "min_width",
    "max_width",
    "min_height",
    "max_height",
    "align_self",
    "classes",
    "reserve",
    "row",
    "column",
    "row_span",
    "column_span",
    "justify_self",
    "position",
    "top",
    "right",
    "bottom",
    "left",
    "anchor_name",
    "position_anchor",
    "position_area",
    "width",
    "height",
];

/// Each supplied expression retains its Arrow type through sorting and partial merges.
/// Null-typed fields denote omitted options. A null value in a supplied column is invalid.
fn item_type(types: &[DataType]) -> Result<DataType> {
    if types.len() != 1 + ITEM_OPTIONS.len() {
        return plan_err!("item() requires a chart and its item options");
    }
    let fields = std::iter::once(chart_field("child", true)).chain(
        ITEM_OPTIONS
            .iter()
            .zip(&types[1..])
            .map(|(name, ty)| Field::new(*name, ty.clone(), true)),
    );
    Ok(DataType::Struct(fields.collect()))
}

pub fn is_layout_item(spec: &Composition, ty: &DataType) -> bool {
    spec.kind.is_layout()
        && matches!(ty, DataType::Struct(fields)
        if fields.len()==1+ITEM_OPTIONS.len() && is_chart_field(&fields[0]) &&
        fields.iter().skip(1).map(|f|f.name().as_str()).eq(ITEM_OPTIONS))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Item(Signature);

pub fn item() -> ScalarUDF {
    ScalarUDF::new_from_impl(Item(Signature::user_defined(Volatility::Immutable)))
}

impl ScalarUDFImpl for Item {
    fn name(&self) -> &str {
        "avenger_item"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn coerce_types(&self, types: &[DataType]) -> Result<Vec<DataType>> {
        Ok(types.to_vec())
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        item_type(types)
    }
    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let types = args
            .arg_fields
            .iter()
            .map(|f| f.data_type().clone())
            .collect::<Vec<_>>();
        let ty = item_type(&types)?;
        let child = &args.arg_fields[0];
        if !is_chart_field(child) && child.data_type() != &DataType::Null {
            return plan_err!("item() requires a chart as its first argument");
        }
        let supplied = |key| {
            ITEM_OPTIONS
                .iter()
                .zip(&types[1..])
                .any(|(&name, t)| name == key && *t != DataType::Null)
        };
        if supplied("row") != supplied("column") {
            return plan_err!("item row and column must be supplied together");
        }
        // A conflict between supplied options is independent of their values,
        // even when the input relation is empty.
        if types[1] != DataType::Null
            && ITEM_OPTIONS.iter().zip(&types[1..]).any(|(name, t)| {
                matches!(
                    *name,
                    "flex_grow"
                        | "flex_shrink"
                        | "flex_basis"
                        | "width"
                        | "height"
                        | "min_width"
                        | "max_width"
                        | "min_height"
                        | "max_height"
                ) && *t != DataType::Null
            })
        {
            return plan_err!("item length cannot be combined with flex sizing or bounds");
        }
        let mut item = LayoutItem::default();
        for ((name, ty), value) in ITEM_OPTIONS
            .into_iter()
            .zip(&types[1..])
            .zip(&args.scalar_arguments[1..])
        {
            if *ty == DataType::Null {
                continue;
            }
            if matches!(name, "row" | "column" | "row_span" | "column_span") && !ty.is_integer() {
                return plan_err!("item(): {name} requires a positive integer");
            }
            if (name == "flex_basis" || super::is_edge(name))
                && !ty.is_numeric()
                && !matches!(
                    ty,
                    DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8
                )
            {
                if name == "flex_basis" {
                    return plan_err!("item(): flex_basis needs a number or 'auto'");
                }
                return plan_err!("item(): {name} needs a number or a CSS offset");
            }
            if let Some(v) = value {
                set(&mut item, name, v).map_err(|e| plan_datafusion_err!("{e}"))?;
            }
        }
        item.check_values()
            .map_err(|e| plan_datafusion_err!("{e}"))?;
        Ok(Arc::new(Field::new(self.name(), ty, false)))
    }
    fn simplify(&self, args: Vec<Expr>, _info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        let mut item = LayoutItem::default();
        for (name, expr) in ITEM_OPTIONS.into_iter().zip(&args[1..]) {
            if let Expr::Literal(value, _) = expr {
                if !matches!(value, ScalarValue::Null) {
                    set(&mut item, name, value).map_err(|e| plan_datafusion_err!("{e}"))?;
                }
            }
        }
        item.check_values()
            .map_err(|e| plan_datafusion_err!("{e}"))?;
        Ok(ExprSimplifyResult::Original(args))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let DataType::Struct(fields) = args.return_type() else {
            return exec_err!("expected a layout item");
        };
        let mut columns = args
            .args
            .iter()
            .map(|v| v.clone().into_array(args.number_rows))
            .collect::<Result<Vec<_>>>()?;
        if columns[0].data_type() == &DataType::Null {
            columns[0] = arrow::array::new_null_array(&DataType::BinaryView, columns[0].len());
        }
        Ok(ColumnarValue::Array(Arc::new(StructArray::try_new(
            fields.clone(),
            columns,
            None,
        )?)))
    }
}

fn set(item: &mut LayoutItem, name: &str, v: &ScalarValue) -> Result<()> {
    if v.is_null() {
        return exec_err!("item(): `{name}` cannot be NULL");
    }
    let number = || match v.cast_to(&DataType::Float64)? {
        ScalarValue::Float64(Some(n)) if n.is_finite() && n >= 0. && (n as f32).is_finite() => {
            Ok(n as f32)
        }
        _ => exec_err!("item(): `{name}` needs a finite nonnegative number"),
    };
    match name {
        "position" => item.position = super::placement_value(name, v)?,
        "top" => item.top = super::placement_value(name, v)?,
        "right" => item.right = super::placement_value(name, v)?,
        "bottom" => item.bottom = super::placement_value(name, v)?,
        "left" => item.left = super::placement_value(name, v)?,
        "anchor_name" => item.anchor_name = super::placement_value(name, v)?,
        "position_anchor" => item.position_anchor = super::placement_value(name, v)?,
        "position_area" => item.position_area = super::placement_value(name, v)?,
        "width" => item.width = Some(number()?),
        "height" => item.height = Some(number()?),
        "length" => item.length = Some(number()?),
        "flex_grow" => item.flex_grow = Some(number()?),
        "flex_shrink" => item.flex_shrink = Some(number()?),
        "flex_basis" => {
            item.basis = Some(if let Some(text) = v.try_as_str() {
                if text != Some("auto") {
                    return exec_err!("item(): flex_basis needs a number or 'auto'");
                }
                Basis::AutoBasis(true)
            } else {
                Basis::FlexBasis(number()?)
            })
        }
        "min_width" => item.min_width = Some(number()?),
        "max_width" => item.max_width = Some(number()?),
        "min_height" => item.min_height = Some(number()?),
        "max_height" => item.max_height = Some(number()?),
        "row" | "column" | "row_span" | "column_span" => {
            if !v.data_type().is_integer() {
                return exec_err!("item(): {name} requires a positive integer");
            }
            let ScalarValue::Int64(Some(n)) = v.cast_to(&DataType::Int64)? else {
                return exec_err!("item(): {name} requires a positive integer");
            };
            let index = u32::try_from(n)
                .map_err(|_| exec_datafusion_err!("item(): {name} requires a positive integer"))?;
            match name {
                "row" => item.row = Some(index),
                "column" => item.column = Some(index),
                "row_span" => item.row_span = Some(index),
                _ => item.column_span = Some(index),
            }
        }
        "align_self" | "justify_self" => {
            let alignment = match v.try_as_str().flatten() {
                Some("start") => ItemAlignment::Start,
                Some("center") => ItemAlignment::Center,
                Some("end") => ItemAlignment::End,
                Some("stretch") => ItemAlignment::Stretch,
                Some("auto") => ItemAlignment::Auto,
                _ => return exec_err!("item(): invalid {name}"),
            } as i32;
            if name == "align_self" {
                item.align_self = alignment;
            } else {
                item.justify_self = alignment;
            }
        }
        "reserve" => {
            if let ScalarValue::Boolean(Some(value)) = v {
                item.reserve = *value
            } else {
                return exec_err!("item(): reserve must be boolean");
            }
        }
        "classes" => {
            let names = match v {
                ScalarValue::List(list) => list.value(0),
                ScalarValue::LargeList(list) => list.value(0),
                ScalarValue::FixedSizeList(list) => list.value(0),
                _ => return exec_err!("item(): classes must be a list of strings"),
            };
            for i in 0..names.len() {
                let value = ScalarValue::try_from_array(&names, i)?;
                let Some(Some(class)) = value.try_as_str() else {
                    return exec_err!("item(): expected a non-null class name");
                };
                item.classes.push(class.into());
            }
        }
        _ => return exec_err!("unknown item property {name}"),
    }
    Ok(())
}

fn item_at(items: &StructArray, row: usize) -> Result<LayoutItem> {
    let mut item = LayoutItem::default();
    for (name, col) in ITEM_OPTIONS.into_iter().zip(&items.columns()[1..]) {
        if col.data_type() != &DataType::Null {
            set(&mut item, name, &ScalarValue::try_from_array(col, row)?)?;
        }
    }
    item.check().map_err(|e| exec_datafusion_err!("{e}"))?;
    Ok(item)
}

/// Decode one chart argument after any ORDER BY has been applied.
pub(super) fn children(
    spec: &Composition,
    column: &ArrayRef,
    keys: Option<&ArrayRef>,
) -> Result<Vec<Child>> {
    let items = match column.data_type() {
        ty if is_layout_item(spec, ty) => Some(column.as_struct()),
        DataType::Struct(_) => return exec_err!("{}() received an invalid child", spec.name),
        _ => None,
    };
    // Arrow permits arbitrary child buffers underneath null struct rows.
    // Mask them before decoding charts or interpreting any options.
    let masked;
    let values = match items {
        Some(items) if items.null_count() > 0 => {
            masked = arrow::compute::nullif(items.column(0), &arrow::compute::is_null(items)?)?;
            &masked
        }
        Some(items) => items.column(0),
        None => column,
    };
    let charts = if values.data_type() == &DataType::Null {
        vec![None; values.len()]
    } else {
        charts_from_arrow(values.as_ref(), Decode::Auto)
            .map_err(|error| exec_datafusion_err!("{}(): {error}", spec.name))?
    };
    charts
        .into_iter()
        .enumerate()
        .map(|(row, chart)| {
            let item = items
                .filter(|s| s.is_valid(row))
                .map(|items| item_at(items, row))
                .transpose()?;
            Ok(Child {
                chart,
                key: keys.map(|k| k.slice(row, 1)),
                item,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_lines_accept_integer_columns_without_truncating_values() {
        let mut item = LayoutItem::default();
        set(&mut item, "row", &ScalarValue::UInt32(Some(2))).unwrap();
        set(&mut item, "column", &ScalarValue::Int16(Some(1))).unwrap();
        assert_eq!((item.row, item.column), (Some(2), Some(1)));
        for bad in [
            ScalarValue::UInt64(Some(u64::MAX)),
            ScalarValue::Int32(Some(-1)),
            ScalarValue::Float64(Some(1.2)),
        ] {
            assert!(set(&mut item, "row", &bad).is_err());
        }
    }

    #[test]
    fn a_null_struct_masks_even_non_null_child_buffers() {
        use arrow::array::{BinaryViewArray, BooleanArray, NullArray};
        let mut fields: Vec<ArrayRef> = vec![Arc::new(BinaryViewArray::from(vec![Some(
            b"invalid chart".as_slice(),
        )]))];
        fields.extend(
            ITEM_OPTIONS
                .iter()
                .map(|_| Arc::new(NullArray::new(1)) as ArrayRef),
        );
        let reserve = ITEM_OPTIONS
            .iter()
            .position(|&name| name == "reserve")
            .unwrap();
        fields[1 + reserve] = Arc::new(BooleanArray::from(vec![true]));
        let types = fields
            .iter()
            .map(|f| f.data_type().clone())
            .collect::<Vec<_>>();
        let DataType::Struct(schema) = item_type(&types).unwrap() else {
            unreachable!()
        };
        let masked: ArrayRef = Arc::new(StructArray::new(
            schema,
            fields,
            Some(arrow::buffer::NullBuffer::new_null(1)),
        ));
        let layout = avenger_chart::functions::composition("layout").unwrap();
        let result = children(layout, &masked, None).unwrap();
        assert!(result[0].chart.is_none() && result[0].item.is_none());
    }
}
