#![cfg(not(target_arch = "wasm32"))]
use avenger_png::{PngRenderOptions, PngRenderer};
use avenger_render_fixtures::{parity, raster};
use avenger_svg::{SvgRenderOptions, SvgRenderer};

#[test]
fn parity_scenes_match_samples_and_svg() {
    let engine = avenger_typst_label::bundled_label_engine();
    let svg = SvgRenderer::new().with_options(SvgRenderOptions {
        allow_unready_images: true,
        ..Default::default()
    });
    let png = PngRenderer::new().with_options(PngRenderOptions {
        scale: 2.,
        allow_unready_images: true,
        ..Default::default()
    });
    for case in parity::cases() {
        let reference =
            raster::svg_to_png(&svg.render_scene_graph(&case.scene, &engine).unwrap(), 2.);
        let image = png
            .render_rgba(&case.scene, &engine)
            .unwrap()
            .to_image()
            .unwrap();
        assert_eq!(image.dimensions(), reference.dimensions(), "{}", case.name);
        case.assert_image(&image, Some(&reference), 3);
    }
}
