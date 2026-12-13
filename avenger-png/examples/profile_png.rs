#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    use avenger_color::ColorOrGradient;
    use avenger_common::value::ScalarOrArray;
    use avenger_png::{PngRenderOptions, PngRenderer};
    use avenger_render_fixtures::{scene, tiles};
    use avenger_scenegraph::{
        marks::{line::SceneLineMark, symbol::SceneSymbolMark},
        scene_graph::SceneGraph,
    };
    use avenger_typst_label::{EngineOptions, LabelEngine};
    use std::time::Instant;
    let engine = LabelEngine::new(EngineOptions {
        fonts: scene::fonts(),
    });
    let mut renderer = PngRenderer::new().with_options(PngRenderOptions {
        scale: 2.,
        ..Default::default()
    });
    let page = |mark| SceneGraph {
        width: 800.,
        height: 600.,
        marks: vec![mark],
        origin: [0.; 2],
    };
    let case = std::env::args()
        .nth(1)
        .expect("labels, symbols, line or map");
    let scene = match case.as_str() {
        "labels" => scene::contrast_labels(),
        "map" => {
            let case = tiles::cases()
                .into_iter()
                .find(|c| c.name == "conic-alps")
                .unwrap();
            let osm = tiles::osm_tiles(&case.tiles());
            renderer = renderer.with_images(osm.clone());
            case.scene(&osm, tiles::OSM_WATER, true)
        }
        "symbols" => page(
            SceneSymbolMark {
                len: 10000,
                x: ScalarOrArray::new_array(
                    (0..10000).map(|i| (i % 100) as f32 * 8. + 4.).collect(),
                ),
                y: ScalarOrArray::new_array(
                    (0..10000).map(|i| (i / 100) as f32 * 6. + 3.).collect(),
                ),
                fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([0., 0.3, 0.6, 1.])),
                ..Default::default()
            }
            .into(),
        ),
        "line" => page(
            SceneLineMark {
                len: 10000,
                x: ScalarOrArray::new_array((0..10000).map(|i| i as f32 * 0.08).collect()),
                y: ScalarOrArray::new_array(
                    (0..10000)
                        .map(|i| 300. + 200. * (i as f32 * 0.03).sin())
                        .collect(),
                ),
                stroke: ColorOrGradient::Color([0., 0.3, 0.6, 1.]),
                stroke_width: 1.,
                stroke_dash: Some(vec![6., 3.]),
                ..Default::default()
            }
            .into(),
        ),
        _ => panic!("expected labels, symbols, line or map"),
    };
    for i in 0..6 {
        let start = Instant::now();
        let bytes = renderer.render_scene_graph(&scene, &engine).unwrap();
        println!(
            "{case} {i} {:.2} ms {} bytes",
            start.elapsed().as_secs_f64() * 1000.,
            bytes.len()
        );
    }
}
