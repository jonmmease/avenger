use std::path::{Path, PathBuf};

/// The input files of the Vega fixture. A local Quarto run can leave other
/// reports, extensions and compiled graphs beside these files.
pub fn project() -> (tempfile::TempDir, PathBuf) {
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-sql-project/tests/projects/vega");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    for file in [
        "avenger.toml",
        "charts/origins.av.sql",
        "charts/weather/warm-days.av.sql",
        "data/regions.csv",
        "data/vega_datasets/cars.json",
        "data/vega_datasets/seattle-weather.csv",
        "modules/summaries.av.sql",
        "modules/vega_datasets.av.sql",
        "modules/weather.av.sql",
        "reports/linked-cars.av.qmd",
        "styles/main.css",
    ] {
        let target = root.join(file);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::copy(source.join(file), target).unwrap();
    }
    (directory, root)
}
