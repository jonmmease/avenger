//! Writes the gallery into `site/`: `manifest.json`, with the name, the title, the description,
//! and the bytes of each chart's message as base64, in the gallery's order, the charts of the
//! linked page in the same form, and the fonts' files
//! in the order that the page adds them; the faces that `avenger-fonts` bundles as
//! `fonts/<FILE>`, which the page adds, since the library embeds no fonts; and the library's
//! `<avenger-chart>` element, as `avenger-chart.js`.
//!
//! Usage: `build-charts [SITE_DIR]`, where `SITE_DIR` is the example's `site` by default.

use std::path::PathBuf;

use base64::prelude::{Engine, BASE64_STANDARD};

fn main() {
    let site = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("site"));
    let mut manifest = Vec::new();
    for entry in chart_web::gallery() {
        let bytes = entry.chart.to_bytes().expect("the chart encodes");
        println!("{}: {} bytes", entry.name, bytes.len());
        manifest.push(serde_json::json!({
            "name": entry.name,
            "title": entry.title,
            "description": entry.description,
            "bytes": BASE64_STANDARD.encode(&bytes),
        }));
    }
    let fonts = site.join("fonts");
    std::fs::create_dir_all(&fonts).expect("the fonts directory");
    let mut font_files = Vec::new();
    for (file, face) in avenger_fonts::FACES {
        std::fs::write(fonts.join(file), avenger_fonts::decompress(face))
            .expect("the font's file writes");
        font_files.push(format!("fonts/{file}"));
    }
    let linked: Vec<_> = (chart_web::linked().into_iter())
        .map(|entry| {
            let bytes = entry.chart.to_bytes().expect("the chart encodes");
            serde_json::json!({
                "name": entry.name,
                "title": entry.title,
                "description": entry.description,
                "bytes": BASE64_STANDARD.encode(&bytes),
            })
        })
        .collect();
    let manifest = serde_json::json!({ "charts": manifest, "linked": linked, "fonts": font_files });
    std::fs::write(
        site.join("avenger-chart.js"),
        include_str!("../../../avenger-chart-web/element/avenger-chart.js"),
    )
    .expect("the element writes");
    std::fs::write(
        site.join("avenger-views.js"),
        include_str!("../../../avenger-chart-web/element/avenger-views.js"),
    )
    .expect("the shared view code writes");
    let manifest = serde_json::to_string_pretty(&manifest).expect("the manifest encodes");
    std::fs::write(site.join("manifest.json"), manifest).expect("the manifest writes");
}
