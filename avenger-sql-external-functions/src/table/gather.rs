//! Bound the expanded result, including repeated source indices, before Arrow take.
use super::*;
use datafusion::arrow::array::{
    BinaryArray, BinaryViewArray, FixedSizeListArray, LargeBinaryArray, LargeListArray,
    LargeStringArray, ListArray, StringArray, StringViewArray, StructArray,
};

pub(super) fn supported(ty: &DataType) -> Result<()> {
    match ty {
        DataType::Boolean
        | DataType::Null
        | DataType::Utf8
        | DataType::LargeUtf8
        | DataType::Utf8View
        | DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView => Ok(()),
        DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _) => {
            supported(f.data_type())
        }
        DataType::Struct(fields) => fields.iter().try_for_each(|f| supported(f.data_type())),
        _ if ty.primitive_width().is_some() => Ok(()),
        _ => plan_err!("Cannot gather external table column of type {ty}"),
    }
}

pub(super) fn logical_bytes(array: &ArrayRef) -> Result<usize> {
    let mut bytes = 0;
    if supported(array.data_type()).is_err() {
        return Ok(array.get_buffer_memory_size());
    }
    cells(array, 0, array.len(), &mut bytes)?;
    Ok(bytes)
}

pub(super) fn estimate(array: &ArrayRef, indices: &UInt32Array) -> Result<usize> {
    let mut bytes = 0;
    for &i in indices.values() {
        cells(array, i as usize, 1, &mut bytes)?;
    }
    Ok(bytes)
}

// Include one byte per validity bit as a conservative upper bound.
fn cells(array: &ArrayRef, start: usize, count: usize, bytes: &mut usize) -> Result<()> {
    *bytes = limit(*bytes, count, MAX_BYTES)?;
    let end = start + count;
    let data = array.as_any();
    let size = match array.data_type() {
        DataType::Null => 0,
        DataType::Boolean => count,
        DataType::Utf8 | DataType::Binary => {
            let offsets = if let Some(strings) = data.downcast_ref::<StringArray>() {
                strings.value_offsets()
            } else {
                data.downcast_ref::<BinaryArray>().unwrap().value_offsets()
            };
            (offsets[end] - offsets[start]) as usize + (count + 1) * 4
        }
        DataType::LargeUtf8 | DataType::LargeBinary => {
            let offsets = if let Some(strings) = data.downcast_ref::<LargeStringArray>() {
                strings.value_offsets()
            } else {
                data.downcast_ref::<LargeBinaryArray>()
                    .unwrap()
                    .value_offsets()
            };
            (offsets[end] - offsets[start]) as usize + (count + 1) * 8
        }
        DataType::Utf8View | DataType::BinaryView => {
            let views = if let Some(s) = data.downcast_ref::<StringViewArray>() {
                s.views()
            } else {
                data.downcast_ref::<BinaryViewArray>().unwrap().views()
            };
            // The low word holds the byte length, including inline values.
            views[start..end]
                .iter()
                .try_fold(count.saturating_mul(16), |size, view| {
                    limit(size, *view as u32 as usize, MAX_BYTES)
                })?
        }
        DataType::List(_) => {
            let a = data.downcast_ref::<ListArray>().unwrap();
            let offsets = a.value_offsets();
            cells(
                a.values(),
                offsets[start] as usize,
                (offsets[end] - offsets[start]) as usize,
                bytes,
            )?;
            (count + 1) * 4
        }
        DataType::LargeList(_) => {
            let a = data.downcast_ref::<LargeListArray>().unwrap();
            let offsets = a.value_offsets();
            cells(
                a.values(),
                offsets[start] as usize,
                (offsets[end] - offsets[start]) as usize,
                bytes,
            )?;
            (count + 1) * 8
        }
        DataType::FixedSizeList(_, width) => {
            let a = data.downcast_ref::<FixedSizeListArray>().unwrap();
            let width = *width as usize;
            cells(
                a.values(),
                start.saturating_mul(width),
                count.saturating_mul(width),
                bytes,
            )?;
            0
        }
        DataType::Struct(_) => {
            for child in data.downcast_ref::<StructArray>().unwrap().columns() {
                cells(child, start, count, bytes)?;
            }
            0
        }
        ty => count.saturating_mul(ty.primitive_width().unwrap()),
    };
    *bytes = limit(*bytes, size, MAX_BYTES)?;
    Ok(())
}

#[test]
fn repeated_views_count_toward_the_result_limit() {
    let value = "x".repeat(1 << 16);
    let array = Arc::new(StringViewArray::from(vec![value.as_str()])) as ArrayRef;
    assert!(estimate(&array, &UInt32Array::from(vec![0; 1024])).is_err());
}
