use avenger_guest::{arrow::Float64Array, Result};

#[avenger_guest::scalar]
fn square(x: &Float64Array) -> Result<Float64Array> {
    Ok(x.iter().map(|v| v.map(|n| n * n)).collect())
}
