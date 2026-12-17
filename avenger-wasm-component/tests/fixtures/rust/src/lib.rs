#[cfg(feature = "small")]
wit_bindgen::generate!({path:"square.wit",world:"example"});
#[cfg(not(feature = "small"))]
wit_bindgen::generate!({path:"demo.wit",world:"example"});
use avenger::demo::columns::*;
struct Demo;
fn valid(x: &Float64Column, i: usize) -> bool {
    x.validity.is_empty() || x.validity[i / 8] & (1 << (i % 8)) != 0
}
impl exports::avenger::demo::functions::Guest for Demo {
    fn square(mut x: Float64Column) -> Result<Float64Column, String> {
        if !x.validity.is_empty() && x.validity.len() != x.values.len().div_ceil(8) {
            return Err("invalid validity".into());
        }
        for v in &mut x.values {
            *v *= *v;
        }
        Ok(x)
    }
    #[cfg(not(feature = "small"))]
    fn project(
        features: FixedSizeListF64Column,
        neighbors: Option<i64>,
    ) -> Result<Positions, String> {
        if features.width < 2 || features.values.len() % features.width as usize != 0 {
            return Err("expected fixed-size lists of at least two values".into());
        }
        let bias = neighbors.unwrap_or(0) as f64;
        let mut p = Positions {
            x: vec![],
            y: vec![],
        };
        for row in features.values.chunks_exact(features.width as usize) {
            p.x.push(row[0] + bias);
            p.y.push(row[1]);
        }
        Ok(p)
    }
    #[cfg(not(feature = "small"))]
    fn degrees(ids: Strings, parents: StringLists) -> Result<Positions, String> {
        let n = ids.offsets.len() - 1;
        if parents.offsets.len() != n + 1 {
            return Err("length".into());
        }
        let lengths = |o: &[u32]| o.windows(2).map(|w| (w[1] - w[0]) as f64).collect();
        Ok(Positions {
            x: lengths(&ids.offsets),
            y: lengths(&parents.offsets),
        })
    }
}
#[cfg(not(feature = "small"))]
impl exports::avenger::demo::grouped_sum::Guest for Demo {
    fn initialize(groups: u32) -> Result<Float64Column, String> {
        Ok(Float64Column {
            values: vec![0.; groups as usize],
            validity: vec![0; (groups as usize).div_ceil(8)],
        })
    }
    fn update(
        mut state: Float64Column,
        ranges: Vec<u32>,
        x: Float64Column,
    ) -> Result<Float64Column, String> {
        for (g, r) in ranges.windows(2).enumerate() {
            for i in r[0] as usize..r[1] as usize {
                if valid(&x, i) {
                    state.values[g] += x.values[i];
                    if !state.validity.is_empty() {
                        state.validity[g / 8] |= 1 << (g % 8);
                    }
                }
            }
        }
        Ok(state)
    }
    fn merge(ranges: Vec<u32>, partials: Float64Column) -> Result<Float64Column, String> {
        Self::update(
            Self::initialize((ranges.len() - 1) as u32)?,
            ranges,
            partials,
        )
    }
    fn finalize(state: Float64Column) -> Result<Float64Column, String> {
        Ok(state)
    }
}
export!(Demo);
