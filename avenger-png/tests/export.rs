#![cfg(not(target_arch = "wasm32"))]
use avenger_color::ColorOrGradient;
use avenger_common::value::ScalarOrArray;
use avenger_png::{AvengerPngError, PngRenderOptions, PngRenderer};
use avenger_render_fixtures::{raster, scene};
use avenger_scenegraph::{
    marks::{mark::SceneMark, rect::SceneRectMark},
    scene_graph::SceneGraph,
};
use avenger_typst_label::{EngineOptions, LabelEngine};

fn engine() -> LabelEngine {
    LabelEngine::new(EngineOptions {
        fonts: scene::fonts(),
    })
}
fn render(scale: f32, background: Option<[f32; 4]>) -> PngRenderer {
    PngRenderer::new().with_options(PngRenderOptions {
        scale,
        background,
        ..Default::default()
    })
}
fn page(marks: Vec<SceneMark>) -> SceneGraph {
    SceneGraph {
        marks,
        width: 10.,
        height: 10.,
        origin: [0.; 2],
    }
}
fn baseline(name: &str, scene: SceneGraph) {
    let image = render(2., Some([1.; 4]))
        .render_rgba(&scene, &engine())
        .unwrap()
        .to_image()
        .unwrap();
    raster::assert_baseline(env!("CARGO_MANIFEST_DIR"), &image, name);
}
#[test]
fn gallery() {
    baseline("gallery", scene::gallery());
}
#[test]
fn contrast() {
    baseline("contrast-labels", scene::contrast_labels());
}
#[test]
fn curved_labels() {
    baseline("konva-text-path", scene::konva_text_path());
}

#[test]
fn straight_pixels_match_decoded_png() {
    let rect = SceneRectMark {
        width: Some(5.0.into()),
        height: Some(5.0.into()),
        fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([1., 0., 0., 0.25])),
        ..Default::default()
    };
    let scene = page(vec![rect.into()]);
    let engine = engine();
    for scale in [1., 1.55, 2., 3.] {
        let renderer = render(scale, None);
        let image = renderer.render_rgba(&scene, &engine).unwrap();
        assert_eq!(image.width, (scale * 10.) as u32);
        assert_eq!(&image.data[..4], &[255, 0, 0, 64]);
        assert_eq!(&image.data[image.data.len() - 4..], &[0; 4]);
        let png = renderer.render_scene_graph(&scene, &engine).unwrap();
        assert_eq!(
            image::load_from_memory(&png).unwrap().to_rgba8().into_raw(),
            image.data
        );
    }
    let image = render(1., Some([0., 0., 1., 0.5]))
        .render_rgba(&scene, &engine)
        .unwrap();
    assert_eq!(&image.data[..4], &[102, 0, 153, 160]);
    assert_eq!(&image.data[396..], &[0, 0, 255, 128]);
    assert!(matches!(
        render(1., Some([f32::NAN; 4])).render_rgba(&scene, &engine),
        Err(AvengerPngError::Paint(_))
    ));
}

use avenger_common::pattern::{PatternAnchor, PatternFill, PatternInk, StripeDash, StripeLayer};
use avenger_image::{ImageLease, ImageResolver, ImageState, RgbaImage};
use avenger_scenegraph::marks::{
    group::{Clip, SceneGroup},
    image::{SceneImageMark, SceneImageResource, SceneImageSource},
    mesh_image::{MeshImage, SceneMeshImageMark},
    rule::SceneRuleMark,
    text::TextHalo,
};
use std::sync::{Arc, Mutex};

fn pixel(rgba: [u8; 4]) -> Arc<RgbaImage> {
    Arc::new(RgbaImage {
        width: 1,
        height: 1,
        data: rgba.to_vec(),
    })
}
#[derive(Default)]
struct Lookup(Mutex<Vec<String>>);
impl ImageResolver for Lookup {
    fn ready(&self, url: &str) -> Option<Arc<RgbaImage>> {
        self.0.lock().unwrap().push(url.into());
        (url == "ready").then(|| pixel([255, 0, 0, 255]))
    }
    fn image(&self, _: &str) -> ImageState {
        panic!("unexpected request")
    }
    fn prefetch(&self, _: &str) {
        panic!("unexpected prefetch")
    }
    fn retain(&self, _: &[&str]) -> ImageLease {
        panic!("unexpected lease")
    }
}
fn picture(source: SceneImageSource) -> SceneImageMark {
    SceneImageMark {
        width: 10.0.into(),
        height: 10.0.into(),
        image: ScalarOrArray::new_scalar(source),
        ..Default::default()
    }
}

#[test]
fn snapshot_is_ordered_and_read_once_per_export() {
    let lookup = Arc::new(Lookup::default());
    let mark = |url: &str, x: f32| {
        let mut mark = picture(
            SceneImageResource {
                url: url.into(),
                width: 1,
                height: 1,
                placeholder: (url == "failed").then(|| pixel([0, 255, 0, 255])),
            }
            .into(),
        );
        mark.x = x.into();
        mark.width = 2.0.into();
        mark.aspect = false;
        mark.into()
    };
    let scene = page(vec![
        mark("missing", 0.),
        mark("ready", 2.),
        mark("failed", 4.),
        mark("ready", 6.),
    ]);
    let renderer = PngRenderer::new().with_images(lookup.clone());
    let engine = engine();
    assert!(
        matches!(renderer.render_rgba(&scene,&engine),Err(AvengerPngError::ImagesNotReady(urls)) if urls==["missing","failed"])
    );
    assert_eq!(*lookup.0.lock().unwrap(), ["missing", "ready", "failed"]);
    let image = renderer
        .with_options(PngRenderOptions {
            allow_unready_images: true,
            ..Default::default()
        })
        .render_rgba(&scene, &engine)
        .unwrap();
    assert_eq!(lookup.0.lock().unwrap().len(), 6);
    assert_eq!(&image.data[0..4], &[255; 4]);
    assert_eq!(&image.data[8..12], &[255, 0, 0, 255]);
    assert_eq!(&image.data[16..20], &[0, 255, 0, 255]);
    assert_eq!(&image.data[24..28], &[255, 0, 0, 255]);
}

#[test]
fn image_sampling_ignores_hidden_channels() {
    let mut mark = picture(
        RgbaImage {
            width: 2,
            height: 1,
            data: vec![255, 0, 0, 255, 0, 255, 0, 0],
        }
        .into(),
    );
    mark.aspect = false;
    let image = render(1., None)
        .render_rgba(&page(vec![mark.into()]), &engine())
        .unwrap();
    assert!(image.data.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255));
    for p in image.data.chunks_exact(4).filter(|p| p[3] != 0) {
        assert_eq!(p[..3], [255, 0, 0]);
    }
}

fn mesh(image: SceneImageSource, side: f32) -> SceneMark {
    SceneMeshImageMark {
        instances: vec![MeshImage {
            image,
            positions: vec![[0., 0.], [side, 0.], [0., side]],
            uvs: vec![[0., 0.], [1., 0.], [0., 1.]],
            indices: vec![0, 1, 2],
        }],
        ..Default::default()
    }
    .into()
}
#[test]
fn mesh_viewport_and_malformed_sources() {
    let renderer = PngRenderer::new();
    let engine = engine();
    let draw = |mark| renderer.render_rgba(&page(vec![mark]), &engine);
    let image = draw(mesh(pixel([0, 0, 255, 255]).into(), 8192.)).unwrap();
    assert_eq!(image.data, [0, 0, 255, 255].repeat(100));
    assert!(draw(mesh(pixel([0; 4]).into(), f32::MAX)).is_err());
    for source in [
        RgbaImage {
            width: 1,
            height: 0,
            data: vec![],
        },
        RgbaImage {
            width: 1,
            height: 1,
            data: vec![0],
        },
    ] {
        assert!(draw(picture(source.clone().into()).into()).is_err());
        assert!(draw(mesh(source.into(), 10.)).is_err());
    }
}

fn striped(width: f32, stripe: StripeLayer) -> SceneRectMark {
    SceneRectMark {
        width: Some(width.into()),
        height: Some(10.0.into()),
        fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([0.; 4])),
        fill_pattern: PatternFill {
            anchor: PatternAnchor::Scene,
            ink: PatternInk::Solid {
                color: [1., 0., 0., 1.],
                opacity: 0.5,
            },
            layers: vec![stripe.into()],
        }
        .into(),
        ..Default::default()
    }
}

#[test]
fn tiled_dashes_keep_scene_phase_and_alpha() {
    let mut stripe = StripeLayer::new(0., 4., 2.);
    stripe.dash = Some(StripeDash {
        length: 7.,
        gap: 3.,
        phase: 0.,
    });
    let scene = SceneGraph {
        width: 600.,
        ..page(vec![striped(1e6, stripe).into()])
    };
    let image = render(1., None)
        .render_rgba(&scene, &engine())
        .unwrap()
        .to_image()
        .unwrap();
    for x in 0..600 {
        assert_eq!(
            image.get_pixel(x, 4)[3],
            if x % 10 < 7 { 128 } else { 0 },
            "x={x}"
        );
        assert_eq!(image.get_pixel(x, 6)[3], 0);
    }
}

#[test]
fn bounded_intermediates_fail_on_a_small_page() {
    let renderer = PngRenderer::new();
    let engine = engine();
    let draw = |mark| renderer.render_rgba(&page(vec![mark]), &engine);
    assert!(matches!(
        draw(striped(10., StripeLayer::new(0., 1e-5, 0.001)).into()),
        Err(AvengerPngError::Pattern(_))
    ));
    let line = SceneRuleMark {
        x2: 10.0.into(),
        stroke_dash: Some(ScalarOrArray::new_scalar(vec![1e-6, 1e-6])),
        ..Default::default()
    };
    assert!(matches!(
        draw(line.into()),
        Err(AvengerPngError::Geometry(_))
    ));
    let mut text = scene::text("A", 0., 8., 10.);
    text.halo = Some(TextHalo {
        color: ScalarOrArray::new_scalar([1.; 4]),
        width: f32::INFINITY,
    });
    assert!(draw(text.clone().into()).is_err());
    text.halo.as_mut().unwrap().width = f32::MAX;
    assert!(draw(text.into()).is_err());
    assert!(matches!(
        draw(scene::text("Large", 0., 0., 100000.).into()),
        Err(AvengerPngError::Raster(
            avenger_typst_label::RasterError::TooLarge { .. }
        ))
    ));
    let text = scene::text("test", 0., 0., 15.);
    let label = &text.labels().next().unwrap().label;
    assert!(engine.raster_bounded(label, 1., 1).is_err());
    engine.raster(label, 1.).unwrap();
    assert!(engine.raster_bounded(label, 1., 1).is_err());
}

#[test]
fn nested_translations_keep_clips_in_scene_space() {
    let inner = SceneGroup {
        origin: [1., 1.],
        clip: Clip::Rect {
            x: 1.,
            y: 1.,
            width: 2.,
            height: 2.,
        },
        marks: vec![picture(pixel([0, 0, 255, 255]).into()).into()],
        ..Default::default()
    };
    let outer = SceneGroup {
        origin: [2., 2.],
        marks: vec![inner.into()],
        ..Default::default()
    };
    let scene = SceneGraph {
        origin: [1., 1.],
        ..page(vec![outer.into()])
    };
    for scale in [1., 2.] {
        let image = render(scale, None)
            .render_rgba(&scene, &engine())
            .unwrap()
            .to_image()
            .unwrap();
        for (x, y, p) in image.enumerate_pixels() {
            let range = 5. * scale..7. * scale;
            assert_eq!(
                p[3] != 0,
                range.contains(&(x as f32)) && range.contains(&(y as f32)),
                "{x},{y}"
            );
        }
    }
}

#[test]
fn fractional_label_anchors_and_quarter_turns() {
    let engine = engine();
    for angle in [0., 90., 180., 270., 28., f32::NAN] {
        let mut text = scene::text("Ågj", 50.3, 50.7, 12.);
        text.angle = angle.into();
        let scene = SceneGraph {
            width: 100.,
            height: 100.,
            ..page(vec![text.into()])
        };
        let image = render(1.5, None)
            .render_rgba(&scene, &engine)
            .unwrap()
            .to_image()
            .unwrap();
        let ink: Vec<_> = image
            .enumerate_pixels()
            .filter(|(_, _, p)| p[3] > 0)
            .collect();
        if !angle.is_finite() {
            assert!(ink.is_empty());
            continue;
        }
        assert!(ink.len() > 50);
        let (sin, cos) = angle.to_radians().sin_cos();
        let along = ink
            .iter()
            .map(|(x, y, _)| (*x as f32 - 75.45) * cos + (*y as f32 - 76.05) * sin)
            .sum::<f32>()
            / ink.len() as f32;
        assert!((5.0..21.).contains(&along), "{angle}: {along}");
    }
}

#[test]
fn open_stars_and_triangles_follow_vector_miters_across_tiles() {
    use avenger_common::pattern::{
        PatternSymbol, PatternSymbolShape, SymbolLattice2d, SymbolLayer, SymbolPaint,
    };
    use avenger_svg::SvgRenderer;
    let engine = engine();
    for shape in [PatternSymbolShape::Star, PatternSymbolShape::Triangle] {
        let layer = SymbolLayer {
            lattice: SymbolLattice2d {
                u_spacing: 32.,
                v_spacing: 32.,
                u_angle: 0.,
                v_angle: 90.,
                u_phase: 0.,
                v_phase: 16.,
            },
            symbol: PatternSymbol {
                shape,
                size: 256.,
                rotation: 10.,
            },
            paint: SymbolPaint::Open { stroke_width: 2. },
        };
        let mark = SceneRectMark {
            width: Some(300.0.into()),
            height: Some(100.0.into()),
            fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([1.; 4])),
            fill_pattern: PatternFill {
                anchor: PatternAnchor::Scene,
                ink: PatternInk::Solid {
                    color: [0., 0., 0., 1.],
                    opacity: 1.,
                },
                layers: vec![layer.into()],
            }
            .into(),
            ..Default::default()
        };
        let scene = SceneGraph {
            width: 300.,
            height: 100.,
            ..page(vec![mark.into()])
        };
        let reference = raster::svg_to_png(
            &SvgRenderer::new()
                .render_scene_graph(&scene, &engine)
                .unwrap(),
            2.,
        );
        let actual = render(2., Some([1.; 4]))
            .render_rgba(&scene, &engine)
            .unwrap()
            .to_image()
            .unwrap();
        let differing = actual
            .pixels()
            .zip(reference.pixels())
            .filter(|(p, q)| p[0].abs_diff(q[0]) > 20)
            .count();
        assert!(
            differing < actual.pixels().len() / 100,
            "{shape:?}: {differing}"
        );
        assert_eq!(actual.get_pixel(256, 32)[0], 255);
        assert!(actual.pixels().any(|p| p[0] == 0));
    }
}

#[test]
fn invalid_and_repeated_gradient_stops() {
    use avenger_color::{Gradient, GradientStop, LinearGradient, RadialGradient};
    let engine = engine();
    let draw = |gradients: Vec<Gradient>| {
        let mark = SceneRectMark {
            gradients,
            width: Some(10.0.into()),
            height: Some(10.0.into()),
            fill: ScalarOrArray::new_scalar(ColorOrGradient::GradientIndex(0)),
            ..Default::default()
        };
        render(1., None).render_rgba(&page(vec![mark.into()]), &engine)
    };
    assert!(matches!(draw(vec![]), Err(AvengerPngError::Gradient(_))));
    let red = [1., 0., 0., 1.];
    let blue = [0., 0., 1., 1.];
    let stops = vec![
        GradientStop {
            offset: 0.5,
            color: red,
        },
        GradientStop {
            offset: 0.2,
            color: blue,
        },
    ];
    let linear = |x0| {
        Gradient::LinearGradient(LinearGradient {
            x0,
            y0: 0.,
            x1: 1.,
            y1: 0.,
            stops: stops.clone(),
        })
    };
    let pixels = draw(vec![linear(0.)]).unwrap().data;
    assert_eq!(pixels[16..24], [255, 0, 0, 255, 0, 0, 255, 255]);
    assert!(matches!(
        draw(vec![linear(f32::NAN)]),
        Err(AvengerPngError::Paint(_))
    ));
    let radial = Gradient::RadialGradient(RadialGradient {
        x0: 0.,
        y0: 0.,
        x1: 1.,
        y1: 1.,
        r0: -1.,
        r1: 1.,
        stops,
    });
    assert!(matches!(draw(vec![radial]), Err(AvengerPngError::Paint(_))));
}

#[test]
fn aspect_fitting_does_not_revive_empty_images() {
    let engine = engine();
    for height in [-2., -0., 0., f32::NAN] {
        let mut mark = picture(pixel([255; 4]).into());
        mark.height = height.into();
        mark.y = 5.0.into();
        let output = render(1., None)
            .render_rgba(&page(vec![mark.into()]), &engine)
            .unwrap();
        assert!(output.data.iter().all(|&n| n == 0));
    }
}

#[test]
fn nearly_flat_gradients_keep_their_scene_mapping() {
    use avenger_color::{Gradient, GradientStop, LinearGradient, RadialGradient};
    let stops = vec![
        GradientStop {
            offset: 0.,
            color: [1., 0., 0., 1.],
        },
        GradientStop {
            offset: 1.,
            color: [0., 0., 1., 1.],
        },
    ];
    let rule = SceneRuleMark {
        x2: 10.0.into(),
        y2: 1e-9.into(),
        stroke_width: 4.0.into(),
        stroke: ColorOrGradient::GradientIndex(0).into(),
        gradients: vec![Gradient::LinearGradient(LinearGradient {
            x0: 0.,
            y0: 0.,
            x1: 1.,
            y1: 0.,
            stops: stops.clone(),
        })],
        ..Default::default()
    };
    let engine = engine();
    let image = render(1., None)
        .render_rgba(&page(vec![rule.into()]), &engine)
        .unwrap();
    assert!(image.data[0] > 200 && image.data[38] > 200);
    for (r0, r1) in [(0.5, 0.5001), (0., 1e-6)] {
        let mark = SceneRectMark {
            width: Some(10.0.into()),
            height: Some(10.0.into()),
            fill: ColorOrGradient::GradientIndex(0).into(),
            gradients: vec![Gradient::RadialGradient(RadialGradient {
                x0: 0.5,
                y0: 0.5,
                x1: 0.5,
                y1: 0.5,
                r0,
                r1,
                stops: stops.clone(),
            })],
            ..Default::default()
        };
        let image = render(1., None)
            .render_rgba(&page(vec![mark.into()]), &engine)
            .unwrap();
        assert_eq!(&image.data[..4], &[0, 0, 255, 255]);
    }
}
