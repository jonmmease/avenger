use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

use avenger_common::{
    canvas::CanvasDimensions,
    types::{LinearScaleAdjustment, WrapAdjustment},
};
use avenger_image::{ImageResolver, ImageState};
use avenger_scenegraph::{
    marks::{
        arc::SceneArcMark, area::SceneAreaMark, group::Clip, image::SceneImageMark,
        line::SceneLineMark, mark::SceneMark, mesh_image::SceneMeshImageMark, path::ScenePathMark,
        rect::SceneRectMark, rule::SceneRuleMark, symbol::SceneSymbolMark, text::SceneTextMark,
        trail::SceneTrailMark,
    },
    render::order::{SceneDisplayList, SceneDisplayMark},
    scene_graph::SceneGraph,
};
use avenger_typst_label::LabelEngine;
use wgpu::{
    Adapter, CommandBuffer, CommandEncoderDescriptor, Device, DeviceDescriptor, LoadOp,
    PowerPreference, Queue, RequestAdapterError, RequestAdapterOptions, Surface, TextureDescriptor,
    TextureDimension, TextureFormat, TextureFormatFeatureFlags, TextureUsages, TextureView,
    TextureViewDescriptor, Trace,
};

use crate::{
    context::AvengerGpuContext,
    error::AvengerWgpuError,
    marks::{
        instanced_mark::{InstancedMarkFingerprint, InstancedMarkPipeline, InstancedMarkRenderer},
        multi::{is_axis_aligned_angle, MultiMarkRenderer},
        sdf_symbol::SdfSymbolShader,
        symbol::SymbolShader,
        text::{TextAtlasBuilder, TextInstance},
    },
    offscreen::{OffscreenTarget, OffscreenTargetDescriptor},
    readback::TextureReadback,
    renderer::{AvengerRendererCore, FrameStats, ImageStatus},
    target::AvengerRenderTarget,
};

pub use crate::renderer::MarkRenderer;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasResizeFrame {
    pub size: [f32; 2],
    pub resize_width: bool,
    pub resize_height: bool,
    pub handle_thickness: f32,
}

fn instanced_symbol_renderer_cache_key(
    mark: &SceneSymbolMark,
    dimensions: CanvasDimensions,
    is_sdf: bool,
) -> u64 {
    let mut hasher = DefaultHasher::new();

    // The mark fingerprint covers the geometry and per-instance data. Canvas dimensions are
    // baked into immutable renderer uniforms; `origin`, `clip`, and scale adjustments are
    // supplied dynamically per-frame.
    "symbol".hash(&mut hasher);
    is_sdf.hash(&mut hasher);
    mark.instanced_fingerprint().hash(&mut hasher);
    dimensions.size.map(f32::to_bits).hash(&mut hasher);
    dimensions.scale.to_bits().hash(&mut hasher);

    hasher.finish()
}

#[derive(Clone, Default)]
pub struct CanvasConfig {
    pub sample_count: Option<u32>,
    /// The resolver of the scenes' image resources, which the canvas asks for them each frame.
    /// Without one, resources draw their placeholders.
    pub images: Option<Arc<dyn ImageResolver>>,
}

/// A resolver's answers for an installed scene's image resources, by URL.
pub type ImageAnswers = HashMap<String, ImageState>;

/// Where a mark draws in its scene: what it takes from its enclosing groups and the scene.
#[derive(Debug, Clone, Copy)]
pub struct MarkContext<'a> {
    /// The origin of the mark's coordinates, in scene coordinates.
    pub origin: [f32; 2],
    /// The clip of the mark's enclosing groups.
    pub clip: &'a Clip,
    /// Where group-anchored patterns start: the pattern origin of the nearest enclosing group
    /// that sets one, or the scene's top-left corner.
    pub pattern_origin: [f32; 2],
}

pub trait Canvas {
    fn add_instanced_mark_renderer(
        &mut self,
        mark_renderer: Arc<InstancedMarkRenderer>,
        fingerprint: u64,
        x_adjustment: Option<LinearScaleAdjustment>,
        y_adjustment: Option<LinearScaleAdjustment>,
        x_wrap: Option<WrapAdjustment>,
        origin: [f32; 2],
        clip: Clip,
    );
    fn clear_mark_renderer(&mut self);

    /// Start installing a scene, retaining it and the engine that draws its text for
    /// subsequent frames. Returns the answers that the scene's image resources draw with.
    fn begin_scene(
        &mut self,
        _scene: &SceneGraph,
        _text_engine: &LabelEngine,
    ) -> Arc<ImageAnswers> {
        self.clear_mark_renderer();
        Arc::default()
    }

    /// Mark a scene installation as complete.
    fn finish_scene(&mut self) {}
    fn device(&self) -> &Device;
    fn queue(&self) -> &Queue;
    fn dimensions(&self) -> CanvasDimensions;

    /// The pipeline that the canvas's instanced symbol marks share.
    fn symbol_pipeline(&self) -> Arc<InstancedMarkPipeline>;

    /// The single-sample SDF pipeline that circle and unit-square instanced symbols share.
    fn sdf_symbol_pipeline(&self) -> Arc<InstancedMarkPipeline>;

    fn get_multi_renderer(&mut self) -> &mut MultiMarkRenderer;

    /// Register labels here during scene installation. At draw time the renderer
    /// can reuse an uploaded single page with the same rasters in the same places.
    fn text_atlas_builder(&mut self) -> &mut TextAtlasBuilder;

    fn get_instanced_renderer(&mut self, fingerprint: u64) -> Option<Arc<InstancedMarkRenderer>>;

    fn add_arc_mark(
        &mut self,
        mark: &SceneArcMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer().add_arc_mark(mark, context)?;
        Ok(())
    }

    fn add_path_mark(
        &mut self,
        mark: &ScenePathMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer().add_path_mark(mark, context)?;
        Ok(())
    }

    fn add_line_mark(
        &mut self,
        mark: &SceneLineMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer()
            .add_line_mark(mark, context.origin, context.clip)?;
        Ok(())
    }

    fn add_trail_mark(
        &mut self,
        mark: &SceneTrailMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer()
            .add_trail_mark(mark, context.origin, context.clip)?;
        Ok(())
    }

    fn add_area_mark(
        &mut self,
        mark: &SceneAreaMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer().add_area_mark(mark, context)?;
        Ok(())
    }

    fn add_symbol_mark(
        &mut self,
        mark: &SceneSymbolMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        let (origin, group_clip) = (context.origin, context.clip);
        if symbol_mark_is_instanced_eligible(mark, group_clip) {
            let effective_clip = group_clip.maybe_clip(mark.clip);
            let is_sdf = symbol_mark_is_sdf_eligible(mark);
            let fingerprint =
                instanced_symbol_renderer_cache_key(mark, self.dimensions(), is_sdf);
            let renderer = if let Some(renderer) = self.get_instanced_renderer(fingerprint) {
                renderer
            } else if is_sdf {
                let shader = Box::new(SdfSymbolShader::from_symbol_mark(mark, self.dimensions())?);

                Arc::new(InstancedMarkRenderer::new(
                    self.device(),
                    &self.sdf_symbol_pipeline(),
                    shader,
                    self.dimensions().scale,
                ))
            } else {
                let shader = Box::new(SymbolShader::from_symbol_mark(mark, self.dimensions())?);

                Arc::new(InstancedMarkRenderer::new(
                    self.device(),
                    &self.symbol_pipeline(),
                    shader,
                    self.dimensions().scale,
                ))
            };

            self.add_instanced_mark_renderer(
                renderer,
                fingerprint,
                mark.x_adjustment,
                mark.y_adjustment,
                mark.x_wrap,
                origin,
                effective_clip,
            );
        } else {
            self.get_multi_renderer().add_symbol_mark(mark, context)?;
        }

        Ok(())
    }

    fn add_rect_mark(
        &mut self,
        mark: &SceneRectMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer().add_rect_mark(mark, context)?;
        Ok(())
    }

    fn add_rule_mark(
        &mut self,
        mark: &SceneRuleMark,
        context: &MarkContext,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer()
            .add_rule_mark(mark, context.origin, context.clip)?;
        Ok(())
    }

    fn add_text_mark(
        &mut self,
        mark: &SceneTextMark,
        context: &MarkContext,
        text_engine: &LabelEngine,
    ) -> Result<(), AvengerWgpuError> {
        // The halos draw before the labels, so no halo covers a label of the mark.
        if let Some(halo) = mark.halo_mark(text_engine)? {
            self.add_path_mark(&halo, context)?;
        }
        let (origin, group_clip) = (context.origin, context.clip);
        let dimensions = self.dimensions();
        let text_atlas_builder = self.text_atlas_builder();
        let mut registrations = Vec::new();
        for label in mark.labels() {
            let instance = TextInstance {
                label: label.label,
                position: [label.position[0] + origin[0], label.position[1] + origin[1]],
                align: label.align,
                baseline: label.baseline,
                angle: label.angle,
                use_nearest_filter: is_axis_aligned_angle(label.angle),
            };
            registrations.extend(text_atlas_builder.register_text(
                instance,
                dimensions,
                text_engine,
            )?);
        }

        self.get_multi_renderer()
            .add_text_registrations(registrations, group_clip, mark.clip)?;
        Ok(())
    }

    fn add_image_mark(
        &mut self,
        mark: &SceneImageMark,
        context: &MarkContext,
        images: &ImageAnswers,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer()
            .add_image_mark(mark, context.origin, context.clip, images)?;
        Ok(())
    }

    fn add_mesh_image_mark(
        &mut self,
        mark: &SceneMeshImageMark,
        context: &MarkContext,
        images: &ImageAnswers,
    ) -> Result<(), AvengerWgpuError> {
        self.get_multi_renderer().add_mesh_image_mark(
            mark,
            context.origin,
            context.clip,
            images,
        )?;
        Ok(())
    }

    /// Installs a scene, drawing its text with the engine that measured it.
    #[tracing::instrument(skip_all)]
    fn set_scene(
        &mut self,
        scene_graph: &SceneGraph,
        text_engine: &LabelEngine,
    ) -> Result<(), AvengerWgpuError> {
        let images = self.begin_scene(scene_graph, text_engine);
        let display_list = SceneDisplayList::from_scene_graph(scene_graph);
        for item in display_list.ordered_items() {
            let context = MarkContext {
                origin: item.origin,
                clip: &item.clip,
                pattern_origin: item.pattern_origin,
            };
            match &item.mark {
                SceneDisplayMark::OwnedGroupPath(mark) => self.add_path_mark(mark, &context)?,
                SceneDisplayMark::Borrowed(mark) => match mark {
                    SceneMark::Arc(mark) => self.add_arc_mark(mark, &context)?,
                    SceneMark::Symbol(mark) => self.add_symbol_mark(mark, &context)?,
                    SceneMark::Rect(mark) => self.add_rect_mark(mark, &context)?,
                    SceneMark::Rule(mark) => self.add_rule_mark(mark, &context)?,
                    SceneMark::Path(mark) => self.add_path_mark(mark, &context)?,
                    SceneMark::Line(mark) => self.add_line_mark(mark, &context)?,
                    SceneMark::Trail(mark) => self.add_trail_mark(mark, &context)?,
                    SceneMark::Area(mark) => self.add_area_mark(mark, &context)?,
                    SceneMark::Text(mark) => self.add_text_mark(mark, &context, text_engine)?,
                    SceneMark::Image(mark) => self.add_image_mark(mark, &context, &images)?,
                    SceneMark::MeshImage(mark) => {
                        self.add_mesh_image_mark(mark, &context, &images)?
                    }
                    SceneMark::Group(_) => {}
                },
            }
        }
        self.finish_scene();
        Ok(())
    }
}

fn symbol_mark_is_instanced_eligible(mark: &SceneSymbolMark, group_clip: &Clip) -> bool {
    mark.len >= 100
        && mark.gradients.is_empty()
        && mark.fill_pattern.is_none()
        && matches!(group_clip, Clip::None | Clip::Rect { .. })
}

fn symbol_mark_is_sdf_eligible(mark: &SceneSymbolMark) -> bool {
    !mark.shapes.is_empty()
        && mark.shapes.iter().all(|shape| {
            matches!(shape, avenger_common::types::SymbolShape::Circle) || shape.is_square()
        })
}

pub(crate) fn make_wgpu_instance() -> wgpu::Instance {
    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::all(),
        ..Default::default()
    })
}

pub(crate) async fn make_wgpu_adapter(
    instance: &wgpu::Instance,
    compatible_surface: Option<&Surface<'_>>,
) -> Result<Adapter, AvengerWgpuError> {
    let primary_options = RequestAdapterOptions {
        power_preference: PowerPreference::default(),
        compatible_surface,
        force_fallback_adapter: false,
    };

    match instance.request_adapter(&primary_options).await {
        Ok(adapter) => return Ok(adapter),
        Err(RequestAdapterError::NotFound { .. }) => {}
        Err(_) => return Err(AvengerWgpuError::MakeWgpuAdapterError),
    }

    let fallback_options = RequestAdapterOptions {
        power_preference: PowerPreference::LowPower,
        compatible_surface,
        force_fallback_adapter: true,
    };

    match instance.request_adapter(&fallback_options).await {
        Ok(adapter) => Ok(adapter),
        Err(_) => Err(AvengerWgpuError::MakeWgpuAdapterError),
    }
}

pub(crate) async fn request_wgpu_device(
    adapter: &Adapter,
) -> Result<(Device, Queue), AvengerWgpuError> {
    Ok(adapter
        .request_device(&DeviceDescriptor {
            label: None,
            required_features: wgpu::Features::empty(),
            // WebGL supports fewer of wgpu's limits than WebGPU and native backends do.
            required_limits: if adapter.get_info().backend == wgpu::Backend::Gl
                && cfg!(target_arch = "wasm32")
            {
                wgpu::Limits::downlevel_webgl2_defaults()
            } else {
                wgpu::Limits::default()
            },
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: Trace::Off,
        })
        .await?)
}

#[cfg(any(feature = "winit", target_arch = "wasm32"))]
pub(crate) fn create_multisampled_framebuffer(
    device: &Device,
    width: u32,
    height: u32,
    format: TextureFormat,
    sample_count: u32,
) -> TextureView {
    let multisampled_texture_extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let multisampled_frame_descriptor = &TextureDescriptor {
        size: multisampled_texture_extent,
        mip_level_count: 1,
        sample_count,
        dimension: TextureDimension::D2,
        format,
        usage: TextureUsages::RENDER_ATTACHMENT,
        label: None,
        view_formats: &[],
    };

    device
        .create_texture(multisampled_frame_descriptor)
        .create_view(&TextureViewDescriptor::default())
}

pub(crate) fn get_supported_sample_count(sample_flags: TextureFormatFeatureFlags) -> u32 {
    // Get max supported sample count up to 4
    if sample_flags.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4) {
        4
    } else if sample_flags.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X2) {
        2
    } else {
        1
    }
}

pub(crate) fn select_sample_count(
    sample_flags: TextureFormatFeatureFlags,
    requested: Option<u32>,
    default_sample_count: u32,
) -> u32 {
    let supported = get_supported_sample_count(sample_flags);
    let requested = requested.unwrap_or(default_sample_count).max(1);
    if requested >= 4 && supported >= 4 {
        4
    } else if requested >= 2 && supported >= 2 {
        2
    } else {
        1
    }
}

/// A canvas's layers, from the bottom: a renderer core for each, which draw over one another in
/// order. The canvas's `Canvas` methods install the bottom layer.
pub(crate) struct Layers {
    context: AvengerGpuContext,
    images: Option<Arc<dyn ImageResolver>>,
    /// The layers' renderers, from the bottom. There's always the bottom one.
    cores: Vec<AvengerRendererCore>,
}

impl Layers {
    pub(crate) fn new(
        context: AvengerGpuContext,
        dimensions: CanvasDimensions,
        texture_format: TextureFormat,
        sample_count: u32,
        images: Option<Arc<dyn ImageResolver>>,
    ) -> Self {
        let bottom = AvengerRendererCore::new(
            &context,
            dimensions,
            texture_format,
            sample_count,
            images.clone(),
        );
        Self {
            context,
            images,
            cores: vec![bottom],
        }
    }

    pub(crate) fn bottom(&self) -> &AvengerRendererCore {
        &self.cores[0]
    }

    pub(crate) fn bottom_mut(&mut self) -> &mut AvengerRendererCore {
        &mut self.cores[0]
    }

    /// Keep only the bottom layer, as a canvas that installs one scene draws it alone.
    pub(crate) fn keep_bottom(&mut self) {
        self.cores.truncate(1);
    }

    /// Install `scene` as the layer at `index`, adding layers without scenes up to it.
    pub(crate) fn set(
        &mut self,
        device: &Device,
        queue: &Queue,
        index: usize,
        scene: &SceneGraph,
        text_engine: &LabelEngine,
    ) -> Result<(), AvengerWgpuError> {
        let bottom = self.bottom();
        let (dimensions, format, samples) = (
            bottom.dimensions(),
            bottom.texture_format(),
            bottom.sample_count(),
        );
        while self.cores.len() <= index {
            let core = AvengerRendererCore::new(
                &self.context,
                dimensions,
                format,
                samples,
                self.images.clone(),
            );
            self.cores.push(core);
        }
        self.cores[index].set_scene(device, queue, scene, text_engine)
    }

    pub(crate) fn set_dimensions(&mut self, dimensions: CanvasDimensions) {
        for core in &mut self.cores {
            core.set_dimensions(dimensions);
        }
    }

    /// Every layer's image resources that are pending or failed, as of the last frame.
    pub(crate) fn image_status(&self) -> ImageStatus {
        let mut status = ImageStatus::default();
        for core in &self.cores {
            let layer = core.image_status();
            status.pending.extend(layer.pending);
            status.failed.extend(layer.failed);
        }
        status
    }

    /// A frame of the layers into `target`, from the bottom: the bottom layer clears the target,
    /// each layer above it that has marks draws over the layers below, and `resize_frame` draws
    /// over the last of them.
    pub(crate) fn frame_commands(
        &mut self,
        device: &Device,
        queue: &Queue,
        target: AvengerRenderTarget<'_>,
        resize_frame: Option<CanvasResizeFrame>,
    ) -> Result<Vec<CommandBuffer>, AvengerWgpuError> {
        let drawn: Vec<usize> = (0..self.cores.len())
            .filter(|&index| index == 0 || !self.cores[index].is_empty())
            .collect();
        let last = drawn.last().copied();
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor {
            label: Some("Avenger Frame Encoder"),
        });
        for index in drawn {
            let target = if index == 0 {
                target
            } else {
                target.with_load(LoadOp::Load)
            };
            let frame = resize_frame.filter(|_| Some(index) == last);
            self.cores[index].encode_frame(device, queue, &mut encoder, target, frame)?;
        }
        Ok(vec![encoder.finish()])
    }
}

pub struct PngCanvas {
    layers: Layers,
    output_target: OffscreenTarget,
    readback: Option<TextureReadback>,
    /// The color that each frame clears to, under the bottom layer.
    background: wgpu::Color,

    // The order of properties in a struct is the order in which items are dropped.
    // wgpu seems to require that the device be dropped last, otherwise there is a resouce
    // leak.
    queue: Queue,
    device: Device,
}

impl PngCanvas {
    #[tracing::instrument(skip_all)]
    pub async fn new(
        dimensions: CanvasDimensions,
        config: CanvasConfig,
    ) -> Result<Self, AvengerWgpuError> {
        let instance = make_wgpu_instance();
        let adapter = make_wgpu_adapter(&instance, None).await?;
        let (device, queue) = request_wgpu_device(&adapter).await?;
        let texture_format = TextureFormat::Rgba8Unorm;
        let format_flags = adapter.get_texture_format_features(texture_format).flags;
        let sample_count = select_sample_count(
            format_flags,
            config.sample_count,
            get_supported_sample_count(format_flags),
        );
        let output_target_descriptor = OffscreenTargetDescriptor::new(dimensions, texture_format)
            .with_usage(TextureUsages::COPY_SRC | TextureUsages::RENDER_ATTACHMENT)
            .with_sample_count(sample_count)
            .with_label("PngCanvas output texture");
        let output_target = OffscreenTarget::new(&device, &output_target_descriptor);

        let layers = Layers::new(
            AvengerGpuContext::new(&device),
            dimensions,
            texture_format,
            sample_count,
            config.images,
        );

        Ok(Self {
            device,
            queue,
            layers,
            output_target,
            readback: None,
            background: wgpu::Color::WHITE,
        })
    }

    /// Sets the color that each frame clears to, under the bottom layer, as sRGB RGBA from 0 to
    /// 1, as the colors of marks are. It is white until set.
    pub fn set_background(&mut self, color: [f32; 4]) {
        let [r, g, b, a] = color.map(f64::from);
        self.background = wgpu::Color { r, g, b, a };
    }

    /// Install `scene` at `index` without reinstalling other layers. Index 0 is the bottom layer.
    /// Missing intermediate layers are empty.
    pub fn set_layer(
        &mut self,
        index: usize,
        scene: &SceneGraph,
        text_engine: &LabelEngine,
    ) -> Result<(), AvengerWgpuError> {
        (self.layers).set(&self.device, &self.queue, index, scene, text_engine)
    }

    /// The samples per pixel that the canvas draws with.
    pub fn sample_count(&self) -> u32 {
        self.layers.bottom().sample_count()
    }

    /// The installed layers' image resources that are pending or failed, as of the last frame.
    pub fn image_status(&self) -> ImageStatus {
        self.layers.image_status()
    }

    /// Statistics for the bottom layer's most recent frame.
    pub fn frame_stats(&self) -> FrameStats {
        self.layers.bottom().frame_stats()
    }

    /// Resize the target and retain the device, pipelines and installed layers.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn resize(&mut self, dimensions: CanvasDimensions) -> Result<(), AvengerWgpuError> {
        let [width, height] = dimensions.size;
        if ![width, height, dimensions.scale]
            .iter()
            .all(|v| v.is_finite() && *v > 0.)
        {
            return Err(AvengerWgpuError::InvalidTarget(
                "offscreen dimensions and scale must be finite and positive".into(),
            ));
        }
        let limit = self.device.limits().max_texture_dimension_2d;
        let (w, h) = (
            dimensions.to_physical_width(),
            dimensions.to_physical_height(),
        );
        if !(1..=limit).contains(&w) || !(1..=limit).contains(&h) {
            return Err(AvengerWgpuError::InvalidTarget(format!(
                "invalid offscreen size {w}x{h}, each side must be 1 to {limit} pixels"
            )));
        }
        let desc = OffscreenTargetDescriptor::new(dimensions, self.output_target.format)
            .with_usage(self.output_target.usage)
            .with_sample_count(self.output_target.sample_count)
            .with_label("PngCanvas output texture");
        if self.output_target.resize_or_recreate(&self.device, &desc) {
            self.readback = None;
        }
        self.layers.set_dimensions(dimensions);
        Ok(())
    }

    fn submit(&mut self) -> Result<wgpu::SubmissionIndex, AvengerWgpuError> {
        let target = (self.output_target).render_target(wgpu::LoadOp::Clear(self.background));
        let commands = (self.layers).frame_commands(&self.device, &self.queue, target, None)?;
        Ok(self.queue.submit(commands))
    }

    /// Draw without extracting pixels. Return the time spent waiting after
    /// submission, which can include work already queued on this device.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_and_wait(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<std::time::Duration, AvengerWgpuError> {
        let index = self.submit()?;
        let start = std::time::Instant::now();
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: Some(timeout),
        })?;
        Ok(start.elapsed())
    }

    #[tracing::instrument(skip_all)]
    pub async fn render(&mut self) -> Result<image::RgbaImage, AvengerWgpuError> {
        let dimensions = self.layers.bottom().dimensions();
        self.submit()?;
        let readback = self
            .readback
            .get_or_insert_with(|| TextureReadback::new(&self.device, self.output_target.extent));
        let mut extract_encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("Extract Texture Encoder"),
            });
        readback.encode_copy_from_texture(&mut extract_encoder, &self.output_target.texture);
        self.queue.submit(Some(extract_encoder.finish()));
        let mut image = readback
            .read_rgba8(
                &self.device,
                dimensions.to_physical_width(),
                dimensions.to_physical_height(),
            )
            .await?;
        unpremultiply(&mut image);
        Ok(image)
    }
}

/// `image`, whose colors are premultiplied by their alpha, as the marks' alpha blending over a
/// cleared target leaves them, with straight alpha, as PNG stores it. A pixel that is opaque or
/// fully transparent is unchanged, so only a background that isn't opaque changes the image.
fn unpremultiply(image: &mut image::RgbaImage) {
    for pixel in image.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel.0[..3] {
            let straight = (u16::from(*channel) * 255 + alpha / 2) / alpha;
            *channel = straight.min(255) as u8;
        }
    }
}

impl Canvas for PngCanvas {
    fn get_multi_renderer(&mut self) -> &mut MultiMarkRenderer {
        self.layers.bottom_mut().shared_multi_mut()
    }

    fn text_atlas_builder(&mut self) -> &mut TextAtlasBuilder {
        self.layers.bottom_mut().text_atlas_builder_mut()
    }

    fn get_instanced_renderer(&mut self, fingerprint: u64) -> Option<Arc<InstancedMarkRenderer>> {
        self.layers.bottom().get_instanced_renderer(fingerprint)
    }

    fn add_instanced_mark_renderer(
        &mut self,
        mark_renderer: Arc<InstancedMarkRenderer>,
        fingerprint: u64,
        x_adjustment: Option<LinearScaleAdjustment>,
        y_adjustment: Option<LinearScaleAdjustment>,
        x_wrap: Option<WrapAdjustment>,
        origin: [f32; 2],
        clip: Clip,
    ) {
        self.layers.bottom_mut().add_instanced_mark_renderer(
            mark_renderer,
            fingerprint,
            x_adjustment,
            y_adjustment,
            x_wrap,
            origin,
            clip,
        );
    }

    fn clear_mark_renderer(&mut self) {
        self.layers.bottom_mut().clear_mark_renderer();
    }

    fn begin_scene(
        &mut self,
        scene: &avenger_scenegraph::scene_graph::SceneGraph,
        text_engine: &LabelEngine,
    ) -> Arc<ImageAnswers> {
        self.layers.keep_bottom();
        self.layers.bottom_mut().begin_scene(scene, text_engine)
    }

    fn finish_scene(&mut self) {
        self.layers.bottom_mut().finish_scene();
    }

    fn device(&self) -> &Device {
        &self.device
    }

    fn queue(&self) -> &Queue {
        &self.queue
    }

    fn dimensions(&self) -> CanvasDimensions {
        self.layers.bottom().dimensions()
    }

    fn symbol_pipeline(&self) -> Arc<InstancedMarkPipeline> {
        self.layers.bottom().symbol_pipeline()
    }

    fn sdf_symbol_pipeline(&self) -> Arc<InstancedMarkPipeline> {
        self.layers.bottom().sdf_symbol_pipeline()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Concurrent first lookups in the shared bundled engine can rasterize the same
    // label twice. Give each test its own memo when checking allocation identity.
    fn text_engine() -> LabelEngine {
        LabelEngine::new(avenger_typst_label::EngineOptions {
            fonts: avenger_typst_label::bundled_font_options(),
        })
    }

    fn score(text: &str, x: f32) -> SceneGraph {
        SceneGraph {
            width: 120.0,
            height: 50.0,
            origin: [0.0, 0.0],
            marks: vec![SceneTextMark {
                text: text.to_string().into(),
                x: x.into(),
                y: 32.0.into(),
                font_size: 20.0.into(),
                ..Default::default()
            }
            .into()],
        }
    }

    fn text_canvas() -> PngCanvas {
        pollster::block_on(PngCanvas::new(
            CanvasDimensions {
                size: [120.0, 50.0],
                scale: 1.0,
            },
            Default::default(),
        ))
        .unwrap()
    }

    fn bindings(canvas: &mut PngCanvas, index: usize) -> Arc<Vec<wgpu::BindGroup>> {
        canvas.layers.cores[index].text_bind_groups(&canvas.device, &canvas.queue)
    }

    #[test]
    fn offscreen_draws_reuse_the_scene_without_allocating_readback() {
        let mut canvas = text_canvas();
        assert!(canvas
            .resize(CanvasDimensions {
                size: [-100., -50.],
                scale: -1.
            })
            .is_err());
        assert!(canvas
            .resize(CanvasDimensions {
                size: [1., 1.],
                scale: f32::INFINITY
            })
            .is_err());
        let scene = score("5", 10.);
        let engine = text_engine();
        canvas.set_scene(&scene, &engine).unwrap();
        let timeout = std::time::Duration::from_secs(10);
        canvas.render_and_wait(timeout).unwrap();
        assert!(canvas.frame_stats().installed);
        canvas.render_and_wait(timeout).unwrap();
        assert!(!canvas.frame_stats().installed && !canvas.frame_stats().prepared);
        assert!(canvas.readback.is_none());
        let image = pollster::block_on(canvas.render()).unwrap();
        let mut reference = text_canvas();
        reference.set_scene(&scene, &engine).unwrap();
        assert_eq!(image, pollster::block_on(reference.render()).unwrap());
        canvas
            .resize(CanvasDimensions {
                size: [120., 50.],
                scale: 2.,
            })
            .unwrap();
        canvas.render_and_wait(timeout).unwrap();
        assert!(canvas.readback.is_none());
        assert_eq!(
            pollster::block_on(canvas.render()).unwrap().dimensions(),
            (240, 100)
        );
    }

    #[test]
    fn text_atlas_reuses_the_last_upload_with_new_vertices() {
        let mut canvas = text_canvas();
        let engine = text_engine();
        canvas.set_scene(&score("0", 10.0), &engine).unwrap();
        let original = pollster::block_on(canvas.render()).unwrap();
        let zero = bindings(&mut canvas, 0);
        // An intervening install never drawn must not replace the upload.
        let moved = score("0", 60.0);
        let changed = score("1", 60.0);
        canvas.set_scene(&changed, &engine).unwrap();
        canvas.set_scene(&moved, &engine).unwrap();
        let moved_pixels = pollster::block_on(canvas.render()).unwrap();
        assert!(Arc::ptr_eq(&zero, &bindings(&mut canvas, 0)));
        assert_ne!(original, moved_pixels);

        canvas.set_scene(&changed, &engine).unwrap();
        let one_pixels = pollster::block_on(canvas.render()).unwrap();
        let one = bindings(&mut canvas, 0);
        assert!(!Arc::ptr_eq(&zero, &one));
        assert_ne!(moved_pixels, one_pixels);

        // An independent engine may have different fonts even with equal label keys.
        canvas.set_scene(&changed, &text_engine()).unwrap();
        pollster::block_on(canvas.render()).unwrap();
        assert!(!Arc::ptr_eq(&one, &bindings(&mut canvas, 0)));
        for (scene, pixels) in [(moved, moved_pixels), (changed, one_pixels)] {
            let previous = Arc::downgrade(&bindings(&mut canvas, 0));
            canvas.clear_mark_renderer();
            assert!(previous.upgrade().is_none());
            canvas.set_scene(&scene, &engine).unwrap();
            assert_eq!(pixels, pollster::block_on(canvas.render()).unwrap());
        }
    }

    #[test]
    fn text_atlas_releases_an_empty_overlay_without_another_draw() {
        let mut canvas = text_canvas();
        let engine = text_engine();
        let mut scene = score("0", 10.0);
        canvas.set_layer(1, &scene, &engine).unwrap();
        pollster::block_on(canvas.render()).unwrap();
        let overlay = Arc::downgrade(&bindings(&mut canvas, 1));

        // Empty upper layers skip encoding, so the install must release the texture.
        scene.marks.clear();
        canvas.set_layer(1, &scene, &engine).unwrap();
        assert!(overlay.upgrade().is_none());
    }

    #[test]
    fn a_premultiplied_pixel_takes_its_straight_color_and_opaque_ones_stay() {
        // Light gray text at a quarter of its alpha, as alpha blending over a transparent target
        // leaves it: 224 × 64 / 255 = 56.
        let mut image =
            image::RgbaImage::from_raw(3, 1, vec![56, 56, 56, 64, 10, 20, 30, 255, 0, 0, 0, 0])
                .unwrap();
        unpremultiply(&mut image);
        assert_eq!(
            image.into_raw(),
            [223, 223, 223, 64, 10, 20, 30, 255, 0, 0, 0, 0]
        );
    }
}
