# A Rust window function for Palmer penguins

Run `avenger check --run --allow-wasm refit.av.qmd` here. Use `avenger view --allow-wasm refit.av.qmd` to explore. For Quarto set `AVENGER_ALLOW_WASM=1` and include `_avenger/**` in the site resources.

The fixed report computes one joint embedding for all complete measurements. Its published graph needs no UMAP code. The second report commits a new set of training keys on **Refit**. The query worker fits the new population and keeps its coordinates until the keys change. The brush always uses bill length in millimeters, even after a refit.

The input has four features. We subtract rounded centers and divide by fixed, approximate standard deviations. This prevents body mass in grams from dominating the distances. The fit uses ten neighbors, a seed of 42 and 50 epochs. Treat this as an illustration of local neighborhoods.

The project includes the built module. To change it, install Rust 1.96.0 and its `wasm32-unknown-unknown` target, edit `component/src/lib.rs` and run `cargo build --locked --release --target-dir target` inside `component/`. Inspect `target/wasm32-unknown-unknown/release/wit_umap.wasm` with `avenger wasm check` and copy it to `../functions/umap.wasm`. The command runs the selected package's build scripts. Review its dependencies first. Commit the source, lockfile and module together.

The [Palmer penguins](https://allisonhorst.github.io/palmerpenguins/) dataset is by Dr. Kristen Gorman and the Palmer Station, Antarctica LTER (CC0). This copy comes from the [events project](../quarto-events/data/penguins.csv). We kept the original row numbers as sample keys and removed rows with missing measurements.

The fixed report also builds a table of the ten nearest neighbors of each sample in measurement space. `knn` returns one row per directed edge. It uses Euclidean distance on the same scaled features as the embedding and breaks ties by sample ID. The exact search compares all pairs, so the example limits the number of input samples to 4,096.

To rebuild the table functions, run `cargo build --locked --release --target-dir target` inside `table-component/` with `wasm-component-ld` on your path. Copy `target/wasm32-unknown-unknown/release/penguin_neighbors.wasm` to `../functions/table.wasm`. The SQL in `fixed.av.qmd` selects the `knn` export. The other exports exercise row generation and repeated row indices in the project tests.
