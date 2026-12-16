use avenger_wasm_guest::{arrow::Float64Array, Aggregate, Result};

#[derive(Default, avenger_wasm_guest::State)]
struct SumSquares(Option<f64>);

avenger_wasm_guest::module! {
    #[aggregate(name = "default")]
    impl Aggregate for SumSquares {
        type Input<'a> = &'a Float64Array;
        type Output = Option<f64>;
        fn initial() -> Self {
            Self::default()
        }
        fn update(&mut self, x: Self::Input<'_>) -> Result<()> {
            for v in x.iter().flatten() {
                *self.0.get_or_insert(0.) += v * v;
            }
            Ok(())
        }
        fn merge(&mut self, other: Self) -> Result<()> {
            if let Some(v) = other.0 {
                *self.0.get_or_insert(0.) += v;
            }
            Ok(())
        }
        fn finalize(self) -> Result<Self::Output> {
            Ok(self.0)
        }
    }

    #[scalar]
    fn cube(x: &Float64Array) -> Result<Float64Array> {
        Ok(x.iter().map(|v| v.map(|n| n * n * n)).collect())
    }

    #[window]
    fn reverse(x: &Float64Array) -> Result<Float64Array> {
        Ok(x.iter().rev().collect())
    }
}
