use avenger_wasm_guest::{arrow::*, field, schema::DataType, Result};
use std::sync::Arc;

#[avenger_wasm_guest::window(
    input = "ARRAY<FLOAT64>, INT64 NOT AGGREGATE",
    output = "STRUCT<x FLOAT64, y FLOAT64>"
)]
fn totals(a: &ListArray, k: Option<i64>) -> Result<StructArray> {
    let k = k.ok_or("expected scale")? as f64;
    let sums: Float64Array = a
        .iter()
        .map(|v| {
            v.map(|v| {
                v.as_any()
                    .downcast_ref::<Float64Array>()
                    .unwrap()
                    .iter()
                    .flatten()
                    .sum::<f64>()
            })
        })
        .collect();
    let total = sums.iter().flatten().sum::<f64>();
    let scaled = Float64Array::from(vec![total * k; a.len()]);
    Ok(StructArray::new(
        vec![field("x", DataType::Float64), field("y", DataType::Float64)].into(),
        vec![Arc::new(sums), Arc::new(scaled)],
        a.nulls().cloned(),
    ))
}
