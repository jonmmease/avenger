//! Lumps: a column of the closed tagged unions that the `lump` transform writes, of a kept
//! category or of the Other group that holds the rest, which a categorical channel draws with the
//! Other group last.
//!
//! A lump is the packed union
//! `STRUCT<kind 'kept', value T, weight FLOAT64> | STRUCT<kind 'other', label STRING, weight FLOAT64, category_count INT64>`
//! (`__tag: Int8`, `_0`, `_1`). A kept category has `__tag = 0` and its category in `_0.value`
//! (NULL for a kept NULL category). The Other group has `__tag = 1`, its label in `_1.label`,
//! the combined weight in `_1.weight`, and the lumped category count in `_1.category_count`.
//! A dropped NULL category is a NULL outer union value.
//!
//! Categorical scales continue to read the internal 2-field key `STRUCT<value T, other Utf8>`
//! returned by [`keys`].

use std::sync::Arc;

use arrow::{
    array::{
        Array, ArrayRef, AsArray, BooleanArray, Float64Array, Int64Array, StringArray, StructArray,
    },
    compute::{cast, nullif},
    datatypes::{DataType, Field, Fields, Float64Type, Int64Type, Int8Type},
};

/// The names of a lump's internal scale-key fields, in their order.
const KEY_FIELDS: [&str; 2] = ["value", "other"];

const UNION_EXT: &str = "avenger.union";
const LITERAL_EXT: &str = "avenger.literal";

fn is_text(dt: &DataType) -> bool {
    matches!(dt, DataType::Utf8 | DataType::Utf8View)
}

fn has_extension(field: &Field, name: &str, meta: Option<&str>) -> bool {
    field.metadata().get("ARROW:extension:name").map(String::as_str) == Some(name)
        && meta.is_none_or(|m| {
            field
                .metadata()
                .get("ARROW:extension:metadata")
                .map(String::as_str)
                == Some(m)
        })
}

fn literal_field(name: &str, value: &str) -> Field {
    Field::new(name, DataType::Utf8View, true).with_metadata(
        [
            ("ARROW:extension:name".to_string(), LITERAL_EXT.to_string()),
            (
                "ARROW:extension:metadata".to_string(),
                format!("\"{value}\""),
            ),
        ]
        .into(),
    )
}

fn tag_at(lumps: &StructArray, tag: &arrow::array::Int8Array, row: usize) -> Option<i8> {
    (lumps.is_valid(row) && tag.is_valid(row)).then(|| tag.value(row))
}

fn kept_variant_fields(data_type: &DataType) -> Option<&Fields> {
    let DataType::Struct(fields) = data_type else {
        return None;
    };
    if fields.len() != 3
        || fields[0].name() != "__tag"
        || fields[0].data_type() != &DataType::Int8
        || !has_extension(&fields[0], UNION_EXT, None)
    {
        return None;
    }
    let DataType::Struct(kept) = fields[1].data_type() else {
        return None;
    };
    let DataType::Struct(other) = fields[2].data_type() else {
        return None;
    };
    if fields[1].name() != "_0" || fields[2].name() != "_1" {
        return None;
    }
    let kept_ok = kept.len() == 3
        && kept[0].name() == "kind"
        && is_text(kept[0].data_type())
        && has_extension(&kept[0], LITERAL_EXT, Some("\"kept\""))
        && kept[1].name() == "value"
        && kept[2].name() == "weight"
        && kept[2].data_type() == &DataType::Float64;
    let other_ok = other.len() == 4
        && other[0].name() == "kind"
        && is_text(other[0].data_type())
        && has_extension(&other[0], LITERAL_EXT, Some("\"other\""))
        && other[1].name() == "label"
        && is_text(other[1].data_type())
        && other[2].name() == "weight"
        && other[2].data_type() == &DataType::Float64
        && other[3].name() == "category_count"
        && other[3].data_type() == &DataType::Int64;
    (kept_ok && other_ok).then_some(kept)
}

/// Whether `data_type` is the packed tagged-union type of a lump.
pub fn is_lump(data_type: &DataType) -> bool {
    kept_variant_fields(data_type).is_some()
}

/// The type of the categories of a column of `data_type`: the type of a kept lump's `value`, or
/// `data_type` itself. Explicit domains, preferred categories, and the values of ticks and legend
/// entries of a lump's scale have this type.
pub fn values_type(data_type: &DataType) -> DataType {
    match kept_variant_fields(data_type) {
        Some(kept) => kept[1].data_type().clone(),
        None => data_type.clone(),
    }
}

/// The type of the internal scale keys of a lump of `data_type`: a struct of its `value` and its
/// `other` (`Utf8`).
pub fn key_type(data_type: &DataType) -> Option<DataType> {
    let kept = kept_variant_fields(data_type)?;
    Some(DataType::Struct(Fields::from(vec![
        Field::new(KEY_FIELDS[0], kept[1].data_type().clone(), true),
        Field::new(KEY_FIELDS[1], DataType::Utf8, true),
    ])))
}

/// The internal scale keys of the lumps of `column`: a struct of each lump's `value` and `other`,
/// which a categorical scale takes as its categories, so the Other group is one category whatever
/// the type of the kept ones. `None` for a column that is not a lump.
pub fn keys(column: &ArrayRef) -> Option<ArrayRef> {
    let key_dt = key_type(column.data_type())?;
    let DataType::Struct(key_fields) = key_dt else {
        return None;
    };
    let lumps = column.as_struct();
    let tag = lumps.column(0).as_primitive::<Int8Type>();
    let kept = lumps.column(1).as_struct();
    let other_variant = lumps.column(2).as_struct();
    let not_kept: BooleanArray = (0..lumps.len())
        .map(|row| Some(tag_at(lumps, tag, row) != Some(0)))
        .collect();
    let not_other: BooleanArray = (0..lumps.len())
        .map(|row| Some(tag_at(lumps, tag, row) != Some(1)))
        .collect();
    let value = nullif(kept.column(1).as_ref(), &not_kept).ok()?;
    let label = nullif(other_variant.column(1).as_ref(), &not_other).ok()?;
    let other = cast(&label, &DataType::Utf8).ok()?;
    let keys = StructArray::new(key_fields, vec![value, other], lumps.nulls().cloned());
    Some(Arc::new(keys))
}

/// The weight of each row of a lump column (from `_0.weight` when kept, `_1.weight` when other).
pub fn weights(column: &ArrayRef) -> Option<Float64Array> {
    if !is_lump(column.data_type()) {
        return None;
    }
    let lumps = column.as_struct();
    let tag = lumps.column(0).as_primitive::<Int8Type>();
    let kept_w = lumps.column(1).as_struct().column(2).as_primitive::<Float64Type>();
    let other_w = lumps.column(2).as_struct().column(2).as_primitive::<Float64Type>();
    Some(
        (0..lumps.len())
            .map(|row| match tag_at(lumps, tag, row) {
                Some(0) => kept_w.is_valid(row).then(|| kept_w.value(row)),
                Some(1) => other_w.is_valid(row).then(|| other_w.value(row)),
                _ => None,
            })
            .collect(),
    )
}

/// The category count of each row of a lump column (`1` when kept, `_1.category_count` when other).
pub fn counts(column: &ArrayRef) -> Option<Int64Array> {
    if !is_lump(column.data_type()) {
        return None;
    }
    let lumps = column.as_struct();
    let tag = lumps.column(0).as_primitive::<Int8Type>();
    let other_c = lumps.column(2).as_struct().column(3).as_primitive::<Int64Type>();
    Some(
        (0..lumps.len())
            .map(|row| match tag_at(lumps, tag, row) {
                Some(0) => Some(1),
                Some(1) => other_c.is_valid(row).then(|| other_c.value(row)),
                _ => None,
            })
            .collect(),
    )
}

/// The Other label of each row of a lump column (`Some(label)` when other, `None` otherwise).
pub fn other_labels(column: &ArrayRef) -> Option<StringArray> {
    if !is_lump(column.data_type()) {
        return None;
    }
    let lumps = column.as_struct();
    let tag = lumps.column(0).as_primitive::<Int8Type>();
    let label = cast(lumps.column(2).as_struct().column(1), &DataType::Utf8).ok()?;
    let label = label.as_string::<i32>();
    Some(
        (0..lumps.len())
            .map(|row| {
                (tag_at(lumps, tag, row) == Some(1) && label.is_valid(row))
                    .then(|| label.value(row))
            })
            .collect(),
    )
}

/// Whether `data_type` is the type of the keys of lumps: a struct of a `value` and an `other` of
/// Utf8.
pub fn is_key(data_type: &DataType) -> bool {
    let DataType::Struct(fields) = data_type else {
        return false;
    };
    fields.len() == 2
        && fields[0].name() == KEY_FIELDS[0]
        && fields[1].name() == KEY_FIELDS[1]
        && fields[1].data_type() == &DataType::Utf8
}

/// Whether each row of a column of lumps or of their keys is in the Other group.
/// `None` for a column of another type.
pub fn others(column: &ArrayRef) -> Option<BooleanArray> {
    if is_lump(column.data_type()) {
        let lumps = column.as_struct();
        let tag = lumps.column(0).as_primitive::<Int8Type>();
        return Some(
            (0..lumps.len())
                .map(|row| Some(tag_at(lumps, tag, row) == Some(1)))
                .collect(),
        );
    }
    if !is_key(column.data_type()) {
        return None;
    }
    let other = column.as_struct().column(1);
    Some(
        (0..other.len())
            .map(|row| Some(other.is_valid(row)))
            .collect(),
    )
}

/// Whether each row of a column of lumps or of their keys is the NULL category, a kept category
/// whose `value` is NULL. A NULL lump (dropped NULL category) is not.
/// `None` for a column of another type.
pub fn nulls(column: &ArrayRef) -> Option<BooleanArray> {
    if is_lump(column.data_type()) {
        let lumps = column.as_struct();
        let tag = lumps.column(0).as_primitive::<Int8Type>();
        let value = lumps.column(1).as_struct().column(1);
        return Some(
            (0..lumps.len())
                .map(|row| Some(tag_at(lumps, tag, row) == Some(0) && value.is_null(row)))
                .collect(),
        );
    }
    if !is_key(column.data_type()) {
        return None;
    }
    let lumps = column.as_struct();
    let (value, other) = (lumps.column(0), lumps.column(1));
    Some(
        (0..lumps.len())
            .map(|row| Some(lumps.is_valid(row) && value.is_null(row) && other.is_null(row)))
            .collect(),
    )
}

/// The keys of lumps of the key type `key_type` of the kept categories `values`, which are cast to
/// the type of the lumps' `value`: each value with a NULL `other`. `None` for a type that is not
/// the key type of lumps, or values that do not cast.
pub fn kept_keys(key_type: &DataType, values: &ArrayRef) -> Option<ArrayRef> {
    let DataType::Struct(fields) = key_type else {
        return None;
    };
    if !is_key(key_type) {
        return None;
    }
    let value = cast(values, fields[0].data_type()).ok()?;
    let other = arrow::array::new_null_array(fields[1].data_type(), values.len());
    Some(Arc::new(StructArray::new(
        fields.clone(),
        vec![value, other],
        None,
    )))
}

/// Build a packed tagged-union lump column from kept values, other labels, weights, category
/// counts, and optional row validity bitmap.
pub fn pack(
    values: ArrayRef,
    others: ArrayRef,
    weights: ArrayRef,
    counts: ArrayRef,
    valid: Option<Vec<bool>>,
) -> ArrayRef {
    let len = values.len();
    let other_view = cast(&others, &DataType::Utf8View).expect("other labels cast to Utf8View");
    let other_mask = arrow::compute::is_not_null(&other_view).expect("is_not_null");
    let tag: arrow::array::Int8Array = (0..len)
        .map(|row| {
            let is_valid = valid.as_ref().is_none_or(|v| v[row]);
            Some(if is_valid && other_mask.value(row) {
                1_i8
            } else {
                0_i8
            })
        })
        .collect();
    let kept_nulls: arrow::buffer::NullBuffer = (0..len)
        .map(|row| valid.as_ref().is_none_or(|v| v[row]) && !other_mask.value(row))
        .collect();
    let other_nulls: arrow::buffer::NullBuffer = (0..len)
        .map(|row| valid.as_ref().is_none_or(|v| v[row]) && other_mask.value(row))
        .collect();
    let kept_kind: ArrayRef = Arc::new(arrow::array::StringViewArray::from(
        (0..len)
            .map(|row| kept_nulls.is_valid(row).then_some("kept"))
            .collect::<Vec<_>>(),
    ));
    let other_kind: ArrayRef = Arc::new(arrow::array::StringViewArray::from(
        (0..len)
            .map(|row| other_nulls.is_valid(row).then_some("other"))
            .collect::<Vec<_>>(),
    ));
    let kept_fields = Fields::from(vec![
        literal_field("kind", "kept"),
        Field::new("value", values.data_type().clone(), true),
        Field::new("weight", DataType::Float64, true),
    ]);
    let other_fields = Fields::from(vec![
        literal_field("kind", "other"),
        Field::new("label", DataType::Utf8View, true),
        Field::new("weight", DataType::Float64, true),
        Field::new("category_count", DataType::Int64, true),
    ]);
    let kept = StructArray::new(
        kept_fields.clone(),
        vec![kept_kind, values, weights.clone()],
        Some(kept_nulls),
    );
    let other = StructArray::new(
        other_fields.clone(),
        vec![other_kind, other_view, weights, counts],
        Some(other_nulls),
    );
    let outer_fields = Fields::from(vec![
        Field::new("__tag", DataType::Int8, false).with_metadata(
            [("ARROW:extension:name".to_string(), UNION_EXT.to_string())].into(),
        ),
        Field::new("_0", DataType::Struct(kept_fields), true),
        Field::new("_1", DataType::Struct(other_fields), true),
    ]);
    Arc::new(StructArray::new(
        outer_fields,
        vec![Arc::new(tag), Arc::new(kept), Arc::new(other)],
        valid.map(Into::into),
    ))
}

/// The outer `Field` matching a packed tagged-union lump column with `avenger.union` metadata.
pub fn field(name: &str, category_type: &DataType) -> Field {
    let kept_fields = Fields::from(vec![
        literal_field("kind", "kept"),
        Field::new("value", category_type.clone(), true),
        Field::new("weight", DataType::Float64, true),
    ]);
    let other_fields = Fields::from(vec![
        literal_field("kind", "other"),
        Field::new("label", DataType::Utf8View, true),
        Field::new("weight", DataType::Float64, true),
        Field::new("category_count", DataType::Int64, true),
    ]);
    let outer_fields = Fields::from(vec![
        Field::new("__tag", DataType::Int8, false).with_metadata(
            [("ARROW:extension:name".to_string(), UNION_EXT.to_string())].into(),
        ),
        Field::new("_0", DataType::Struct(kept_fields), true),
        Field::new("_1", DataType::Struct(other_fields), true),
    ]);
    Field::new(name, DataType::Struct(outer_fields), true).with_metadata(
        [
            ("ARROW:extension:name".to_string(), UNION_EXT.to_string()),
            ("ARROW:extension:metadata".to_string(), "{}".to_string()),
        ]
        .into(),
    )
}

/// Single-row projection of a packed lump column (used for tooltip/label formatting without
/// allocating full-column arrays).
pub struct RowInfo<'a> {
    pub is_other: bool,
    pub is_null: bool,
    pub other_label: Option<&'a str>,
    pub weight: Option<f64>,
    pub count: Option<i64>,
}

pub fn row_info(column: &ArrayRef, row: usize) -> Option<RowInfo<'_>> {
    if !is_lump(column.data_type()) {
        return None;
    }
    let lumps = column.as_struct();
    if lumps.is_null(row) {
        return None;
    }
    let tag = lumps.column(0).as_primitive::<Int8Type>();
    let tag_val = tag_at(lumps, tag, row)?;
    let kept = lumps.column(1).as_struct();
    let other = lumps.column(2).as_struct();
    match tag_val {
        0 => {
            let weight_col = kept.column(2).as_primitive::<Float64Type>();
            Some(RowInfo {
                is_other: false,
                is_null: kept.column(1).is_null(row),
                other_label: None,
                weight: weight_col.is_valid(row).then(|| weight_col.value(row)),
                count: Some(1),
            })
        }
        1 => {
            let label_col = other.column(1);
            let other_label = if label_col.is_null(row) {
                None
            } else {
                match label_col.data_type() {
                    DataType::Utf8View => Some(label_col.as_string_view().value(row)),
                    DataType::Utf8 => Some(label_col.as_string::<i32>().value(row)),
                    _ => None,
                }
            };
            let weight_col = other.column(2).as_primitive::<Float64Type>();
            let count_col = other.column(3).as_primitive::<Int64Type>();
            Some(RowInfo {
                is_other: true,
                is_null: false,
                other_label,
                weight: weight_col.is_valid(row).then(|| weight_col.value(row)),
                count: count_col.is_valid(row).then(|| count_col.value(row)),
            })
        }
        _ => None,
    }
}
