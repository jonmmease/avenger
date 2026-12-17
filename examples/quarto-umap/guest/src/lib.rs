wit_bindgen::generate!({path:"umap.wit",world:"example"});
use exports::avenger::umap::layout::{FixedSizeListF64Column, Guest, Positions};
struct Layout;
impl Guest for Layout {
    fn umap(features: FixedSizeListF64Column, neighbors: Option<i64>) -> Result<Positions, String> {
        let width = features.width as usize;
        if !(1..=64).contains(&width)
            || features.values.len() % width != 0
            || !features.values.iter().all(|v| v.is_finite())
        {
            return Err("Use 1 to 64 finite features per sample".into());
        }
        let n = features.values.len() / width;
        if n > 4096 {
            return Err("This example accepts up to 4096 samples".into());
        }
        let k = neighbors
            .and_then(|k| usize::try_from(k).ok())
            .filter(|&k| (2..=64).contains(&k) && k < n)
            .ok_or("Use 2 to 64 neighbors and more samples than neighbors")?;
        let data = ndarray::ArrayView2::from_shape((n, width), &features.values)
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
        Ok(Positions {
            x: xy.column(0).to_vec(),
            y: xy.column(1).to_vec(),
        })
    }
}
export!(Layout);
