//! `ST_Dump`: the parts of a geometry, each with its place.

use std::sync::Arc;

use datafusion::{
    arrow::{
        array::{ArrayRef, BinaryViewBuilder, Int64Array, ListArray, StructArray},
        buffer::{NullBuffer, OffsetBuffer},
        datatypes::DataType,
    },
    common::{internal_err, Result},
};

use super::{
    kernel::bytes,
    shape::{Body, Shape},
    wkb::POLYGON,
};
use crate::library::{error::value_err, form::Ty};

/// The type of the result: an array of the parts, each with its path and its geometry.
pub(super) fn parts_type() -> DataType {
    let path = Ty::Array(Box::new(Ty::Int64));
    let part = Ty::Struct(vec![
        ("path".to_string(), path),
        ("geom".to_string(), Ty::Geometry),
    ]);
    Ty::Array(Box::new(part)).arrow()
}

/// Calls `each` with each point, line and polygon of the geometry and its path: the place of
/// the part in each multi geometry and collection that holds it, from 1.
fn dump(
    shape: &Shape,
    path: &mut Vec<i64>,
    each: &mut impl FnMut(&[i64], &Shape) -> Result<()>,
) -> Result<()> {
    match &shape.body {
        Body::Parts(parts) if shape.kind > POLYGON => {
            for (i, part) in parts.iter().enumerate() {
                path.push(i as i64 + 1);
                dump(part, path, each)?;
                path.pop();
            }
            Ok(())
        }
        _ => each(path, shape),
    }
}

pub(super) fn st_dump(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let DataType::List(part) = parts_type() else {
        return internal_err!("the type of the parts");
    };
    let DataType::Struct(fields) = part.data_type() else {
        return internal_err!("the type of a part");
    };
    let DataType::List(place) = fields[0].data_type() else {
        return internal_err!("the type of a path");
    };
    let (mut places, mut path_ends) = (Vec::<i64>::new(), vec![0_i32]);
    let mut geometries = BinaryViewBuilder::new();
    let (mut part_ends, mut valid) = (vec![0_i32], Vec::with_capacity(rows));
    let mut result = Vec::new();
    for i in 0..rows {
        let geometry = bytes(&arrays[0], i);
        valid.push(geometry.is_some());
        if let Some(geometry) = geometry {
            let shape = Shape::of(geometry)?;
            // A geometry without points has no parts, but an empty point or line or polygon of a
            // collection that has points is a part.
            if !shape.is_empty() {
                dump(&shape, &mut Vec::new(), &mut |path, part| {
                    if places.len().saturating_add(path.len()) > i32::MAX as usize
                        || path_ends.len() > i32::MAX as usize
                    {
                        return value_err!(
                            "ST_Dump gives more parts than an array of a batch of rows holds"
                        );
                    }
                    places.extend(path);
                    path_ends.push(places.len() as i32);
                    result.clear();
                    part.write(&mut result);
                    geometries.append_value(&result);
                    Ok(())
                })?;
            }
        }
        part_ends.push(path_ends.len() as i32 - 1);
    }
    let paths = ListArray::new(
        place.clone(),
        OffsetBuffer::new(path_ends.into()),
        Arc::new(Int64Array::from(places)),
        None,
    );
    let parts = StructArray::new(
        fields.clone(),
        vec![Arc::new(paths), Arc::new(geometries.finish())],
        None,
    );
    Ok(Arc::new(ListArray::new(
        part.clone(),
        OffsetBuffer::new(part_ends.into()),
        Arc::new(parts),
        Some(NullBuffer::from(valid)),
    )))
}
