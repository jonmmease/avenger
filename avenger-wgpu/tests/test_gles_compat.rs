use avenger_color::{ColorOrGradient, LinearGradient};
use avenger_common::{
    canvas::CanvasDimensions,
    pattern::{PatternFill, PatternInk, StripeLayer},
    types::{SymbolShape, TextAlign, TextBaseline},
    value::ScalarOrArray,
};
use avenger_image::RgbaImage;
use avenger_scenegraph::{
    marks::{
        group::{Clip, SceneGroup},
        image::SceneImageMark,
        rect::SceneRectMark,
        symbol::SceneSymbolMark,
        text::SceneTextMark,
    },
    scene_graph::SceneGraph,
};
use avenger_wgpu::{
    context::AvengerGpuContext,
    offscreen::{OffscreenTarget, OffscreenTargetDescriptor},
    renderer::{AvengerRendererConfig, AvengerWgpuRenderer},
    wgpu,
};
use lyon::{geom::point, path::Path as LyonPath};

#[test]
fn shaders_compile_to_glsl_for_gles_and_webgl2() {
    use naga::{
        back::{glsl, pipeline_constants, PipelineConstants},
        front::wgsl,
        proc::BoundsCheckPolicies,
        valid::{Capabilities, ValidationFlags, Validator},
        ShaderStage,
    };

    let multi_source = concat!(
        include_str!("../src/marks/multi.wgsl"),
        include_str!("../src/marks/image_array.wgsl"),
    );
    let symbol_source = include_str!("../src/marks/symbol.wgsl");
    let sdf_symbol_source = include_str!("../src/marks/sdf_symbol.wgsl");
    let sdf_composite_source = include_str!("../src/marks/sdf_composite.wgsl");

    let versions = [
        ("webgl2-es300", glsl::Version::new_gles(300)),
        (
            "gles300",
            glsl::Version::Embedded {
                version: 300,
                is_webgl: false,
            },
        ),
        ("desktop-330", glsl::Version::Desktop(330)),
    ];

    for (shader_name, source, has_srgb_override, entry_points) in [
        (
            "multi",
            multi_source,
            true,
            vec![
                (ShaderStage::Vertex, "vs_main"),
                (ShaderStage::Fragment, "fs_main"),
                (ShaderStage::Fragment, "fs_stencil"),
            ],
        ),
        (
            "symbol",
            symbol_source,
            true,
            vec![
                (ShaderStage::Vertex, "vs_main"),
                (ShaderStage::Fragment, "fs_main"),
            ],
        ),
        (
            "sdf_symbol",
            sdf_symbol_source,
            true,
            vec![
                (ShaderStage::Vertex, "vs_main"),
                (ShaderStage::Fragment, "fs_main"),
            ],
        ),
        (
            "sdf_composite",
            sdf_composite_source,
            false,
            vec![
                (ShaderStage::Vertex, "vs_main"),
                (ShaderStage::Fragment, "fs_main"),
            ],
        ),
    ] {
        let raw_module = wgsl::parse_str(source).unwrap_or_else(|e| {
            panic!(
                "{shader_name} WGSL parse failed: {}",
                e.emit_to_string(source)
            )
        });
        let raw_info = Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&raw_module)
            .unwrap_or_else(|e| panic!("{shader_name} WGSL validation failed: {e:?}"));

        for (version_name, version) in versions {
            for &(stage, entry_point) in &entry_points {
                let srgb_values: &[bool] = if has_srgb_override && entry_point == "fs_main" {
                    &[false, true]
                } else {
                    &[false]
                };
                for &srgb_target in srgb_values {
                    let mut constants = PipelineConstants::default();
                    if has_srgb_override && entry_point == "fs_main" {
                        constants.insert(
                            "srgb_target".to_string(),
                            if srgb_target { 1.0 } else { 0.0 },
                        );
                    }
                    let (module, info) = pipeline_constants::process_overrides(
                        &raw_module,
                        &raw_info,
                        Some((stage, entry_point)),
                        &constants,
                    )
                    .unwrap_or_else(|e| {
                        panic!(
                            "{shader_name} ({version_name}, {entry_point}, srgb={srgb_target}) override processing failed: {e}"
                        )
                    });

                    let mut output = String::new();
                    let options = glsl::Options {
                        version,
                        writer_flags: glsl::WriterFlags::empty(),
                        ..Default::default()
                    };
                    let pipeline_options = glsl::PipelineOptions {
                        shader_stage: stage,
                        entry_point: entry_point.to_string(),
                        multiview: None,
                    };
                    let mut writer = glsl::Writer::new(
                        &mut output,
                        &module,
                        &info,
                        &options,
                        &pipeline_options,
                        BoundsCheckPolicies::default(),
                    )
                    .unwrap_or_else(|e| {
                        panic!(
                            "{shader_name} ({version_name}, {entry_point}, srgb={srgb_target}) GLSL writer init failed: {e:?}"
                        )
                    });
                    writer.write().unwrap_or_else(|e| {
                        panic!(
                            "{shader_name} ({version_name}, {entry_point}, srgb={srgb_target}) GLSL write failed: {e:?}"
                        )
                    });
                    assert!(!output.is_empty());
                }
            }
        }
    }
}

fn read_rgba8(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    target: &OffscreenTarget,
) -> image::RgbaImage {
    let stride = (target.extent.width * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gles_test_readback"),
        size: u64::from(stride * target.extent.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(target.extent.height),
            },
        },
        target.extent,
    );
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = slice.get_mapped_range();
    let mut pixels = Vec::with_capacity((target.extent.width * target.extent.height * 4) as usize);
    for row in 0..target.extent.height as usize {
        let start = row * stride as usize;
        let end = start + (target.extent.width * 4) as usize;
        pixels.extend_from_slice(&mapped[start..end]);
    }
    drop(mapped);
    buffer.unmap();
    image::RgbaImage::from_raw(target.extent.width, target.extent.height, pixels).unwrap()
}

fn gl_smoke_scene() -> SceneGraph {
    let outer_rect = SceneRectMark {
        x: ScalarOrArray::new_scalar(0.0),
        y: ScalarOrArray::new_scalar(0.0),
        width: Some(ScalarOrArray::new_scalar(160.0)),
        height: Some(ScalarOrArray::new_scalar(120.0)),
        fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([0.0, 0.2, 0.8, 1.0])),
        ..Default::default()
    };
    let gradient_rect = SceneRectMark {
        x: ScalarOrArray::new_scalar(10.0),
        y: ScalarOrArray::new_scalar(10.0),
        width: Some(ScalarOrArray::new_scalar(40.0)),
        height: Some(ScalarOrArray::new_scalar(20.0)),
        fill: ScalarOrArray::new_scalar(ColorOrGradient::GradientIndex(0)),
        gradients: vec![avenger_color::Gradient::LinearGradient(LinearGradient {
            x0: 0.0,
            y0: 0.0,
            x1: 1.0,
            y1: 0.0,
            stops: vec![
                avenger_color::GradientStop {
                    offset: 0.0,
                    color: [1.0, 0.0, 0.0, 1.0],
                },
                avenger_color::GradientStop {
                    offset: 1.0,
                    color: [0.0, 1.0, 0.0, 1.0],
                },
            ],
        })],
        ..Default::default()
    };
    let pattern_rect = SceneRectMark {
        x: ScalarOrArray::new_scalar(60.0),
        y: ScalarOrArray::new_scalar(10.0),
        width: Some(ScalarOrArray::new_scalar(40.0)),
        height: Some(ScalarOrArray::new_scalar(20.0)),
        fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([0.9, 0.9, 0.9, 1.0])),
        fill_pattern: PatternFill {
            ink: PatternInk::AutoContrast { opacity: 1.0 },
            layers: vec![StripeLayer::new(45.0, 8.0, 2.0).into()],
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let image_mark = SceneImageMark {
        len: 1,
        aspect: false,
        x: ScalarOrArray::new_scalar(110.0),
        y: ScalarOrArray::new_scalar(10.0),
        width: ScalarOrArray::new_scalar(30.0),
        height: ScalarOrArray::new_scalar(20.0),
        image: vec![RgbaImage {
            width: 2,
            height: 2,
            data: vec![
                255, 255, 0, 255, 0, 255, 255, 255, 255, 0, 255, 255, 255, 255, 255, 255,
            ],
        }
        .into()]
        .into(),
        ..Default::default()
    };
    let axis_aligned_text = SceneTextMark {
        text: "HI".to_string().into(),
        x: 12.0.into(),
        y: 40.0.into(),
        font_size: 18.0.into(),
        align: TextAlign::Left.into(),
        baseline: TextBaseline::Top.into(),
        color: [1.0, 1.0, 1.0, 1.0].into(),
        ..Default::default()
    };
    let rotated_text = SceneTextMark {
        text: "ROT".to_string().into(),
        x: 60.0.into(),
        y: 40.0.into(),
        angle: 25.0.into(),
        font_size: 16.0.into(),
        align: TextAlign::Left.into(),
        baseline: TextBaseline::Top.into(),
        color: [1.0, 1.0, 1.0, 1.0].into(),
        ..Default::default()
    };
    let mut diamond_builder = LyonPath::builder();
    diamond_builder.begin(point(130.0, 40.0));
    diamond_builder.line_to(point(145.0, 54.0));
    diamond_builder.line_to(point(130.0, 68.0));
    diamond_builder.line_to(point(115.0, 54.0));
    diamond_builder.close();
    let path_clipped_group = SceneGroup {
        clip: Clip::Path(diamond_builder.build()),
        marks: vec![SceneRectMark {
            x: ScalarOrArray::new_scalar(110.0),
            y: ScalarOrArray::new_scalar(38.0),
            width: Some(ScalarOrArray::new_scalar(40.0)),
            height: Some(ScalarOrArray::new_scalar(32.0)),
            fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([1.0, 1.0, 0.0, 1.0])),
            clip: true,
            ..Default::default()
        }
        .into()],
        ..Default::default()
    };
    // Clipped group ending the multi-mark pass checks that MSAA resolve on GLES
    // does not truncate the unclipped outer rect outside the clip scissor.
    let clipped_group = SceneGroup {
        clip: Clip::Rect {
            x: 20.0,
            y: 80.0,
            width: 40.0,
            height: 20.0,
        },
        marks: vec![SceneRectMark {
            x: ScalarOrArray::new_scalar(0.0),
            y: ScalarOrArray::new_scalar(70.0),
            width: Some(ScalarOrArray::new_scalar(160.0)),
            height: Some(ScalarOrArray::new_scalar(40.0)),
            fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([1.0, 0.0, 0.0, 1.0])),
            clip: true,
            ..Default::default()
        }
        .into()],
        ..Default::default()
    };
    // Instanced symbol mark (>= 100 instances) with a rect clip.
    let clipped_symbols = SceneGroup {
        clip: Clip::Rect {
            x: 90.0,
            y: 80.0,
            width: 40.0,
            height: 20.0,
        },
        marks: vec![SceneSymbolMark {
            len: 100,
            shapes: vec![SymbolShape::Circle],
            x: ScalarOrArray::new_array((0..100).map(|i| 80.0 + (i % 10) as f32 * 6.0).collect()),
            y: ScalarOrArray::new_array((0..100).map(|i| 75.0 + (i / 10) as f32 * 3.0).collect()),
            size: ScalarOrArray::new_scalar(16.0),
            fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([0.0, 1.0, 0.0, 1.0])),
            clip: true,
            ..Default::default()
        }
        .into()],
        ..Default::default()
    };

    SceneGraph {
        width: 160.0,
        height: 120.0,
        origin: [0.0, 0.0],
        marks: vec![
            outer_rect.into(),
            gradient_rect.into(),
            pattern_rect.into(),
            image_mark.into(),
            axis_aligned_text.into(),
            rotated_text.into(),
            path_clipped_group.into(),
            clipped_group.into(),
            clipped_symbols.into(),
        ],
    }
}

#[test]
fn pipelines_build_and_render_on_gl_backend_if_available() {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::GL,
            ..Default::default()
        });
        let adapter = match instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::default(),
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await
        {
            Ok(adapter) => adapter,
            Err(err) => {
                eprintln!("no GL adapter available: {err}");
                return;
            }
        };
        let (device, queue) = match adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("gles_test"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_webgl2_defaults(),
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                memory_hints: wgpu::MemoryHints::default(),
                trace: wgpu::Trace::Off,
            })
            .await
        {
            Ok(pair) => pair,
            Err(err) => {
                eprintln!("GL device unavailable on {:?}: {err}", adapter.get_info());
                return;
            }
        };

        let context = AvengerGpuContext::new(&device);
        let dimensions = CanvasDimensions {
            size: [160.0, 120.0],
            scale: 1.0,
        };
        let scene = gl_smoke_scene();
        let engine = avenger_typst_label::bundled_label_engine();

        for (format, samples) in [
            (wgpu::TextureFormat::Rgba8Unorm, 1),
            (wgpu::TextureFormat::Rgba8Unorm, 4),
            (wgpu::TextureFormat::Rgba8UnormSrgb, 1),
        ] {
            if samples == 4
                && !adapter
                    .get_texture_format_features(format)
                    .flags
                    .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4)
            {
                eprintln!("skipping {format:?} 4x MSAA (unsupported by adapter)");
                continue;
            }
            let config = AvengerRendererConfig::new(dimensions, format).with_sample_count(samples);
            let mut renderer = AvengerWgpuRenderer::new(&context, config);
            let desc = OffscreenTargetDescriptor::new(dimensions, format)
                .with_sample_count(samples)
                .with_usage(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
            let target = OffscreenTarget::new(&device, &desc);
            renderer
                .set_scene(&device, &queue, &scene, &engine)
                .expect("install smoke scene on GL backend");
            renderer
                .render_to_offscreen(&device, &queue, &target)
                .expect("render smoke scene on GL backend");

            if format == wgpu::TextureFormat::Rgba8Unorm {
                let image = read_rgba8(&device, &queue, &target);
                // Corner outside both clip rects must keep the unclipped blue outer rect.
                let corner = image.get_pixel(2, 2).0;
                assert!(
                    corner[2] > 180 && corner[0] < 30,
                    "samples={samples}: unclipped corner truncated or wrong: {corner:?}"
                );
                // Inside clipped red rect.
                let inside_clip = image.get_pixel(40, 90).0;
                assert!(
                    inside_clip[0] > 200 && inside_clip[2] < 30,
                    "samples={samples}: clipped rect missing: {inside_clip:?}"
                );
                // Outside clipped red rect stays blue.
                let outside_clip = image.get_pixel(10, 90).0;
                assert!(
                    outside_clip[2] > 180 && outside_clip[0] < 30,
                    "samples={samples}: clip rect leaked: {outside_clip:?}"
                );
                // Gradient rect (10..50, 10..30): red on the left, green on the right.
                let grad_left = image.get_pixel(14, 20).0;
                assert!(
                    grad_left[0] > 180 && grad_left[1] < 80 && grad_left[2] < 30,
                    "samples={samples}: gradient left pixel wrong: {grad_left:?}"
                );
                let grad_right = image.get_pixel(46, 20).0;
                assert!(
                    grad_right[1] > 180 && grad_right[0] < 80 && grad_right[2] < 30,
                    "samples={samples}: gradient right pixel wrong: {grad_right:?}"
                );
                // Pattern rect (60..100, 10..30): contains both light background and dark stripes.
                let mut saw_light = false;
                let mut saw_dark = false;
                for y in 12..28 {
                    for x in 62..98 {
                        let p = image.get_pixel(x, y).0;
                        if p[0] > 200 && p[1] > 200 && p[2] > 200 {
                            saw_light = true;
                        }
                        if p[0] < 80 && p[1] < 80 && p[2] < 80 {
                            saw_dark = true;
                        }
                    }
                }
                assert!(
                    saw_light && saw_dark,
                    "samples={samples}: pattern rect missing light ({saw_light}) or dark ({saw_dark}) pixels"
                );
                // Image mark (110..140, 10..30): yellow top-left, cyan top-right.
                let img_left = image.get_pixel(114, 14).0;
                assert!(
                    img_left[0] > 200 && img_left[1] > 200 && img_left[2] < 60,
                    "samples={samples}: image left pixel wrong: {img_left:?}"
                );
                let img_right = image.get_pixel(136, 14).0;
                assert!(
                    img_right[0] < 60 && img_right[1] > 200 && img_right[2] > 200,
                    "samples={samples}: image right pixel wrong: {img_right:?}"
                );
                // Axis-aligned text (TEXT_TEXTURE_NEAREST_CODE / textureLoad).
                let saw_aligned_text = (38..66).any(|y| {
                    (10..48).any(|x| {
                        let p = image.get_pixel(x, y).0;
                        p[0] > 180 && p[1] > 180 && p[2] > 180
                    })
                });
                assert!(
                    saw_aligned_text,
                    "samples={samples}: axis-aligned text ink missing"
                );
                // Rotated text (TEXT_TEXTURE_CODE / textureSampleLevel).
                let saw_rotated_text = (36..76).any(|y| {
                    (52..108).any(|x| {
                        let p = image.get_pixel(x, y).0;
                        p[0] > 160 && p[1] > 160 && p[2] > 160
                    })
                });
                assert!(
                    saw_rotated_text,
                    "samples={samples}: rotated text ink missing"
                );
                // Path clip (fs_stencil + Stencil8): yellow inside diamond, blue outside.
                let path_inside = image.get_pixel(130, 54).0;
                assert!(
                    path_inside[0] > 200 && path_inside[1] > 200 && path_inside[2] < 30,
                    "samples={samples}: path-clipped diamond center wrong: {path_inside:?}"
                );
                let path_outside = image.get_pixel(116, 41).0;
                assert!(
                    path_outside[2] > 180 && path_outside[0] < 30,
                    "samples={samples}: path clip leaked outside diamond: {path_outside:?}"
                );
                // Clipped instanced symbols: green inside clip rect, blue outside.
                let saw_symbol = (82..98).any(|y| {
                    (92..128).any(|x| {
                        let p = image.get_pixel(x, y).0;
                        p[1] > 180 && p[0] < 40 && p[2] < 60
                    })
                });
                assert!(
                    saw_symbol,
                    "samples={samples}: clipped instanced symbols missing"
                );
                let symbol_outside = image.get_pixel(80, 75).0;
                assert!(
                    symbol_outside[2] > 180 && symbol_outside[1] < 80,
                    "samples={samples}: instanced symbol clip leaked: {symbol_outside:?}"
                );
            }
        }
    });
}
