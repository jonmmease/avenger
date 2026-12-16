use avenger_wasm_guest::{
    arrow::{Array, Float64Array, ListArray, StructArray},
    field,
    schema::DataType,
    Result,
};
use std::sync::Arc;

/// Every row is one sample. Avenger orders rows by the stable sample key.
#[avenger_wasm_guest::window(
    input = "ARRAY<FLOAT64>, INT64 NOT AGGREGATE",
    output = "STRUCT<x FLOAT64, y FLOAT64>"
)]
fn umap(features: &ListArray, neighbors: Option<i64>) -> Result<StructArray> {
    let n = features.len();
    if n > 4096 {
        return Err("This example accepts up to 4096 samples".into());
    }
    let k = neighbors
        .and_then(|k| usize::try_from(k).ok())
        .filter(|&k| (2..=64).contains(&k) && k < n)
        .ok_or("Use 2 to 64 neighbors and more samples than neighbors")?;
    if features.null_count() != 0 {
        return Err("Missing feature vector".into());
    }
    let width = features.value_length(0) as usize;
    if !(1..=64).contains(&width)
        || features
            .value_offsets()
            .windows(2)
            .any(|w| (w[1] - w[0]) as usize != width)
    {
        return Err("Use 1 to 64 features per sample with the same width for all samples".into());
    }
    let values = features
        .values()
        .as_any()
        .downcast_ref::<Float64Array>()
        .ok_or("Expected FLOAT64 features")?;
    let values = values.slice(features.value_offsets()[0] as usize, n * width);
    if values.null_count() != 0 || !values.values().iter().all(|v| v.is_finite()) {
        return Err("Use finite features without missing values".into());
    }
    let data = ndarray::ArrayView2::from_shape((n, width), values.values().as_ref())
        .map_err(|e| e.to_string())?;
    let xy = raso_umap::Umap::new()
        .n_neighbors(k)
        .n_epochs(50)
        .random_state(42)
        .fit_transform(data)
        .map_err(|e| e.to_string())?;
    if xy.dim() != (n, 2) || !xy.iter().all(|v| v.is_finite()) {
        return Err("UMAP did not produce two finite coordinates per sample".into());
    }
    Ok(StructArray::new(
        vec![field("x", DataType::Float64), field("y", DataType::Float64)].into(),
        vec![
            Arc::new(Float64Array::from(xy.column(0).to_vec())),
            Arc::new(Float64Array::from(xy.column(1).to_vec())),
        ],
        None,
    ))
}
