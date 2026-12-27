//! 2D pixel rasters: structurally recognizes `Raster2D`-shaped structs (matching the output of
//! `avenger-sql`'s `rasterize()` without depending on it), extracts grid dimensions, axis domain
//! endpoints, axis scale hints, and cell value lists.

use std::sync::Arc;

use arrow::{
    array::{
        make_array, new_null_array, Array, ArrayRef, AsArray, LargeListArray, ListArray,
        RecordBatch, UInt32Array,
    },
    buffer::NullBuffer,
    compute::{cast, take},
    datatypes::{DataType, Int64Type},
};

use crate::{
    layer::MarkMessage,
    proto::{self, encoding, scale, Channel},
};

/// Whether `data_type` is an Arrow string type (`Utf8`, `LargeUtf8`, `Utf8View`, or a dictionary
/// of one).
fn is_string(data_type: &DataType) -> bool {
    match data_type {
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => true,
        DataType::Dictionary(_, values) => is_string(values),
        _ => false,
    }
}

/// Whether `data_type` is a `List` or `LargeList`.
pub fn is_list(data_type: &DataType) -> bool {
    matches!(data_type, DataType::List(_) | DataType::LargeList(_))
}

/// The element type of a `List` or `LargeList`, if `data_type` is one.
pub fn list_element_type(data_type: &DataType) -> Option<DataType> {
    match data_type {
        DataType::List(field) | DataType::LargeList(field) => Some(field.data_type().clone()),
        _ => None,
    }
}

/// Whether `data_type` is a numeric or temporal domain pair list (`ARRAY<X>`).
pub fn is_domain_pair(data_type: &DataType) -> bool {
    list_element_type(data_type).is_some_and(|elem| elem.is_numeric() || elem.is_temporal())
}

/// Whether `data_type` is a `RasterScale`-shaped struct containing at least a string `type` field.
fn is_raster_scale(data_type: &DataType) -> bool {
    let DataType::Struct(fields) = data_type else {
        return false;
    };
    fields
        .find("type")
        .is_some_and(|(_, field)| is_string(field.data_type()))
}

/// Whether `data_type` structurally matches `Raster2D`:
/// `STRUCT<width, height, x_domain, x_scale, y_domain, y_scale, values>`.
pub fn is_raster_2d(data_type: &DataType) -> bool {
    let DataType::Struct(fields) = data_type else {
        return false;
    };
    let Some((_, width)) = fields.find("width") else {
        return false;
    };
    let Some((_, height)) = fields.find("height") else {
        return false;
    };
    let Some((_, x_domain)) = fields.find("x_domain") else {
        return false;
    };
    let Some((_, x_scale)) = fields.find("x_scale") else {
        return false;
    };
    let Some((_, y_domain)) = fields.find("y_domain") else {
        return false;
    };
    let Some((_, y_scale)) = fields.find("y_scale") else {
        return false;
    };
    let Some((_, values)) = fields.find("values") else {
        return false;
    };
    width.data_type().is_integer()
        && height.data_type().is_integer()
        && is_domain_pair(x_domain.data_type())
        && is_raster_scale(x_scale.data_type())
        && is_domain_pair(y_domain.data_type())
        && is_raster_scale(y_scale.data_type())
        && is_list(values.data_type())
}

/// The cell element type of a `Raster2D` struct or a `List`/`LargeList` array.
pub fn values_type(data_type: &DataType) -> Option<DataType> {
    if is_raster_2d(data_type) {
        let DataType::Struct(fields) = data_type else {
            unreachable!();
        };
        let (_, values) = fields.find("values")?;
        list_element_type(values.data_type())
    } else {
        list_element_type(data_type)
    }
}

/// The element type that `channel` reads from a column of `data_type` on a `RasterMark`:
/// - For `x`/`x2`/`y`/`y2`: unwraps `x_domain`/`y_domain` of a `Raster2D` or a domain list.
/// - For `fill`/`color`/`opacity`: unwraps cell elements of a `Raster2D` or a list.
/// - Otherwise returns `data_type` unchanged.
pub fn channel_values_type(data_type: &DataType, channel: Channel) -> DataType {
    match channel {
        Channel::X | Channel::X2 | Channel::Y | Channel::Y2 => {
            if is_raster_2d(data_type) {
                let DataType::Struct(fields) = data_type else {
                    unreachable!();
                };
                let name = match channel {
                    Channel::X | Channel::X2 => "x_domain",
                    _ => "y_domain",
                };
                if let Some((_, field)) = fields.find(name) {
                    if let Some(elem) = list_element_type(field.data_type()) {
                        return elem;
                    }
                }
            } else if is_domain_pair(data_type) {
                if let Some(elem) = list_element_type(data_type) {
                    return elem;
                }
            }
            data_type.clone()
        }
        Channel::Fill | Channel::Color | Channel::Opacity => {
            values_type(data_type).unwrap_or_else(|| data_type.clone())
        }
        _ => data_type.clone(),
    }
}

/// Combines `outer` nulls with `array`'s own nulls when `outer` contains any null entries.
fn apply_nulls(array: ArrayRef, outer: Option<&NullBuffer>) -> ArrayRef {
    match outer {
        Some(nulls) if nulls.null_count() > 0 => {
            let combined = NullBuffer::union(Some(nulls), array.nulls());
            let data = array
                .to_data()
                .into_builder()
                .nulls(combined)
                .build()
                .expect("the nulls of a raster fit its fields");
            make_array(data)
        }
        _ => array,
    }
}

/// Extracts per-row domain endpoints (`index 0` for `X`/`Y`, `index 1` for `X2`/`Y2`, or `NULL`
/// if the row/list is null or shorter than 2) from a `Raster2D` column or a `List` domain column.
pub fn domain_values(column: &ArrayRef, channel: Channel) -> Option<ArrayRef> {
    let (list_col, outer_nulls) = if is_raster_2d(column.data_type()) {
        let s = column.as_struct();
        let name = match channel {
            Channel::X | Channel::X2 => "x_domain",
            Channel::Y | Channel::Y2 => "y_domain",
            _ => return None,
        };
        let field = s.column_by_name(name)?.clone();
        (field, s.nulls())
    } else if is_domain_pair(column.data_type()) {
        (column.clone(), None)
    } else {
        return None;
    };

    let endpoint_index = match channel {
        Channel::X | Channel::Y => 0_i64,
        Channel::X2 | Channel::Y2 => 1_i64,
        _ => return None,
    };

    let (values, elem_ty, indices) = match list_col.data_type() {
        DataType::List(field) => {
            let list: &ListArray = list_col.as_list::<i32>();
            let offsets = list.value_offsets();
            let mut idx_builder: Vec<Option<u32>> = Vec::with_capacity(list.len());
            for row in 0..list.len() {
                let outer_null = outer_nulls.is_some_and(|n| n.is_null(row));
                if outer_null || list.is_null(row) {
                    idx_builder.push(None);
                    continue;
                }
                let start = offsets[row] as i64;
                let end = offsets[row + 1] as i64;
                let pos = start + endpoint_index;
                if pos < end {
                    idx_builder.push(Some(pos as u32));
                } else {
                    idx_builder.push(None);
                }
            }
            (
                list.values().clone(),
                field.data_type().clone(),
                UInt32Array::from(idx_builder),
            )
        }
        DataType::LargeList(field) => {
            let list: &LargeListArray = list_col.as_list::<i64>();
            let offsets = list.value_offsets();
            let mut idx_builder: Vec<Option<u32>> = Vec::with_capacity(list.len());
            for row in 0..list.len() {
                let outer_null = outer_nulls.is_some_and(|n| n.is_null(row));
                if outer_null || list.is_null(row) {
                    idx_builder.push(None);
                    continue;
                }
                let start = offsets[row];
                let end = offsets[row + 1];
                let pos = start + endpoint_index;
                if pos < end && pos <= u32::MAX as i64 {
                    idx_builder.push(Some(pos as u32));
                } else {
                    idx_builder.push(None);
                }
            }
            (
                list.values().clone(),
                field.data_type().clone(),
                UInt32Array::from(idx_builder),
            )
        }
        _ => return None,
    };

    if values.is_empty() {
        return Some(new_null_array(&elem_ty, list_col.len()));
    }
    take(&values, &indices, None).ok()
}

/// Extracts the `values` list column from a `Raster2D` column (combining outer struct nulls with
/// inner list nulls), or returns `column.clone()` if it is already a `List`/`LargeList`.
pub fn values_list(column: &ArrayRef) -> Option<ArrayRef> {
    if is_raster_2d(column.data_type()) {
        let s = column.as_struct();
        let values = s.column_by_name("values")?.clone();
        Some(apply_nulls(values, s.nulls()))
    } else if is_list(column.data_type()) {
        Some(column.clone())
    } else {
        None
    }
}

/// Extracts a single row's cell values array from a list column (`List` or `LargeList`), or `None`
/// if that row is null.
pub fn list_row(list_col: &ArrayRef, row: usize) -> Option<ArrayRef> {
    match list_col.data_type() {
        DataType::List(_) => {
            let list = list_col.as_list::<i32>();
            (!list.is_null(row)).then(|| list.value(row))
        }
        DataType::LargeList(_) => {
            let list = list_col.as_list::<i64>();
            (!list.is_null(row)).then(|| list.value(row))
        }
        _ => None,
    }
}

/// Extracts `(widths, heights)` from a `Raster2D` struct column as `Option<i64>` per row,
/// respecting outer struct nulls.
pub fn dimensions(column: &ArrayRef) -> Option<(Vec<Option<i64>>, Vec<Option<i64>>)> {
    if !is_raster_2d(column.data_type()) {
        return None;
    }
    let s = column.as_struct();
    let w_col = cast(s.column_by_name("width")?, &DataType::Int64).ok()?;
    let h_col = cast(s.column_by_name("height")?, &DataType::Int64).ok()?;
    let w_arr = w_col.as_primitive::<Int64Type>();
    let h_arr = h_col.as_primitive::<Int64Type>();
    let mut widths = Vec::with_capacity(s.len());
    let mut heights = Vec::with_capacity(s.len());
    for row in 0..s.len() {
        if s.is_null(row) {
            widths.push(None);
            heights.push(None);
        } else {
            widths.push((!w_arr.is_null(row)).then(|| w_arr.value(row)));
            heights.push((!h_arr.is_null(row)).then(|| h_arr.value(row)));
        }
    }
    Some((widths, heights))
}

/// Reads the first non-null row's `x_scale` (or `y_scale` when `is_y` is `true`) struct from a
/// `Raster2D` column and converts it into a `proto::scale::Type`.
pub fn axis_scale_from_column(column: &ArrayRef, is_y: bool) -> Option<scale::Type> {
    if !is_raster_2d(column.data_type()) {
        return None;
    }
    let s = column.as_struct();
    let field_name = if is_y { "y_scale" } else { "x_scale" };
    let scale_col = s.column_by_name(field_name)?.as_struct();
    let type_col = cast(scale_col.column_by_name("type")?, &DataType::Utf8).ok()?;
    let type_arr = type_col.as_string::<i32>();

    let opt_f64 = |name: &str, row: usize| -> Option<f64> {
        let col = scale_col.column_by_name(name)?;
        if col.is_null(row) {
            return None;
        }
        let casted = cast(col, &DataType::Float64).ok()?;
        let arr = casted.as_primitive::<arrow::datatypes::Float64Type>();
        (!arr.is_null(row)).then(|| arr.value(row))
    };

    for row in 0..s.len() {
        if s.is_null(row) || scale_col.is_null(row) || type_arr.is_null(row) {
            continue;
        }
        let scale_name = type_arr.value(row);
        return match scale_name.to_ascii_lowercase().as_str() {
            "linear" => Some(scale::Type::Linear(proto::LinearScale::default())),
            "log" => Some(scale::Type::Log(proto::LogScale {
                base: opt_f64("base", row),
                ..Default::default()
            })),
            "pow" => Some(scale::Type::Pow(proto::PowScale {
                exponent: opt_f64("exponent", row),
                ..Default::default()
            })),
            "sqrt" => Some(scale::Type::Pow(proto::PowScale {
                exponent: Some(0.5),
                ..Default::default()
            })),
            "symlog" => Some(scale::Type::Symlog(proto::SymlogScale {
                constant: opt_f64("constant", row),
                ..Default::default()
            })),
            "time" => Some(scale::Type::Time(proto::TimeScale::default())),
            _ => None,
        };
    }
    None
}

/// The active color channel on a `RasterMark`: `fill` takes precedence over `color`.
pub fn color_channel(mark: &dyn MarkMessage) -> Option<Channel> {
    if mark.encoding(Channel::Fill).is_some() {
        Some(Channel::Fill)
    } else if mark.encoding(Channel::Color).is_some() {
        Some(Channel::Color)
    } else {
        None
    }
}

/// The field name referenced by `encoding`, if it is a direct or scaled field.
pub fn field_name(encoding: &proto::Encoding) -> Option<&str> {
    match encoding.kind.as_ref() {
        Some(encoding::Kind::ScaledField(name) | encoding::Kind::DirectField(name)) => Some(name),
        _ => None,
    }
}

/// Whether `encoding` refers to a column in `table` that holds a list or `Raster2D`.
pub fn encoding_is_grid(encoding: &proto::Encoding, table: &RecordBatch) -> bool {
    field_name(encoding)
        .and_then(|name| table.column_by_name(name))
        .is_some_and(|col| is_raster_2d(col.data_type()) || is_list(col.data_type()))
}

/// Finds the first `Raster2D` field backing a `RasterMark`, checking `raster`, `fill`, `color`,
/// then `opacity`.
pub fn grid_source_field(mark: &dyn MarkMessage, table: &RecordBatch) -> Option<String> {
    for channel in [
        Channel::Raster,
        Channel::Fill,
        Channel::Color,
        Channel::Opacity,
    ] {
        let Some(encoding) = mark.encoding(channel) else {
            continue;
        };
        let Some(name) = field_name(encoding) else {
            continue;
        };
        let is_raster = table
            .schema()
            .field_with_name(name)
            .ok()
            .is_some_and(|field| is_raster_2d(field.data_type()));
        if is_raster {
            return Some(name.to_string());
        }
    }
    None
}

/// Whether a `RasterMark` is in categorical / single-color density mode: `fill`/`color` is scalar
/// (or a constant value) and `opacity` carries a grid (`List` or `Raster2D`).
pub fn is_categorical_mode(mark: &dyn MarkMessage, table: &RecordBatch) -> bool {
    let color_is_grid = color_channel(mark)
        .and_then(|ch| mark.encoding(ch))
        .is_some_and(|enc| encoding_is_grid(enc, table));
    let opacity_is_grid = mark
        .encoding(Channel::Opacity)
        .is_some_and(|enc| encoding_is_grid(enc, table));
    !color_is_grid && opacity_is_grid
}

/// Flattens a list column (`List` or `LargeList`) across all non-null rows into one 1D array of
/// its element type.
pub fn flatten_list(list_col: &ArrayRef) -> Option<ArrayRef> {
    let elem_ty = list_element_type(list_col.data_type())?;
    let mut slices: Vec<ArrayRef> = Vec::new();
    for row in 0..list_col.len() {
        if let Some(slice) = list_row(list_col, row) {
            if !slice.is_empty() {
                slices.push(slice);
            }
        }
    }
    if slices.is_empty() {
        return Some(Arc::new(arrow::array::new_empty_array(&elem_ty)));
    }
    if slices.len() == 1 {
        return Some(slices.remove(0));
    }
    let refs: Vec<&dyn Array> = slices.iter().map(|s| s.as_ref()).collect();
    arrow::compute::concat(&refs).ok()
}

/// Whether `transpose` is enabled on a `RasterMark`.
pub fn is_transposed(mark: &proto::RasterMark) -> bool {
    mark.transpose == Some(true)
}

/// Maps `channel` across `transpose`: when `transpose` is true, `X`↔`Y` and `X2`↔`Y2` swap so
/// horizontal axes read `y_domain`/`y_scale` and vertical axes read `x_domain`/`x_scale`.
pub fn effective_axis_channel(channel: Channel, transpose: bool) -> Channel {
    if !transpose {
        return channel;
    }
    match channel {
        Channel::X => Channel::Y,
        Channel::X2 => Channel::Y2,
        Channel::Y => Channel::X,
        Channel::Y2 => Channel::X2,
        other => other,
    }
}
