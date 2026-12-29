use avenger_common::{canvas::CanvasDimensions, types::SymbolShape};
use avenger_scenegraph::marks::{group::Clip, symbol::SceneSymbolMark};
use itertools::izip;
use wgpu::{
    BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor,
    BindGroupLayoutEntry, BindingResource, BindingType, CommandEncoder, Device, Extent3d,
    FilterMode, RenderPassDescriptor, RenderPipeline, Sampler, SamplerBindingType,
    SamplerDescriptor, ShaderStages, TextureDescriptor, TextureDimension, TextureFormat,
    TextureSampleType, TextureUsages, TextureView, TextureViewDescriptor, TextureViewDimension,
    VertexBufferLayout,
};

use crate::{error::AvengerWgpuError, target::PassTarget};

use super::{
    instanced_mark::{InstancedMarkBatch, InstancedMarkPipeline, InstancedMarkShader},
    symbol::SymbolUniform,
};

const SHAPE_CIRCLE: u32 = 0;
const SHAPE_SQUARE: u32 = 1;

const QUAD_VERTICES: [SdfSymbolVertex; 4] = [
    SdfSymbolVertex {
        corner: [-1.0, -1.0],
    },
    SdfSymbolVertex {
        corner: [1.0, -1.0],
    },
    SdfSymbolVertex { corner: [1.0, 1.0] },
    SdfSymbolVertex {
        corner: [-1.0, 1.0],
    },
];

const QUAD_INDICES: [u16; 6] = [0, 1, 2, 0, 2, 3];

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SdfSymbolVertex {
    pub corner: [f32; 2],
}

const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![
    0 => Float32x2, // corner
];

impl SdfSymbolVertex {
    pub fn desc() -> VertexBufferLayout<'static> {
        VertexBufferLayout {
            array_stride: std::mem::size_of::<SdfSymbolVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &VERTEX_ATTRIBUTES,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SdfSymbolInstance {
    pub position: [f32; 2],
    pub fill_color: [f32; 4],
    pub stroke_color: [f32; 4],
    pub radius: f32,
    pub stroke_width: f32,
    pub angle: f32,
    pub shape_kind: u32,
}

const INSTANCE_ATTRIBUTES: [wgpu::VertexAttribute; 7] = wgpu::vertex_attr_array![
    1 => Float32x2, // position
    2 => Float32x4, // fill_color
    3 => Float32x4, // stroke_color
    4 => Float32,   // radius
    5 => Float32,   // stroke_width
    6 => Float32,   // angle
    7 => Uint32,    // shape_kind
];

/// Instanced analytical-SDF renderer for marks containing only circles and unit squares.
pub struct SdfSymbolShader {
    instances: Vec<SdfSymbolInstance>,
    uniform: SymbolUniform,
    batches: Vec<InstancedMarkBatch>,
}

impl SdfSymbolShader {
    pub fn from_symbol_mark(
        mark: &SceneSymbolMark,
        dimensions: CanvasDimensions,
    ) -> Result<Self, AvengerWgpuError> {
        let shape_kinds: Vec<u32> = mark
            .shapes
            .iter()
            .map(|shape| {
                if matches!(shape, SymbolShape::Circle) {
                    Ok(SHAPE_CIRCLE)
                } else if shape.is_square() {
                    Ok(SHAPE_SQUARE)
                } else {
                    Err(AvengerWgpuError::ConversionError(
                        "SdfSymbolShader only supports circle and square shapes".to_string(),
                    ))
                }
            })
            .collect::<Result<_, _>>()?;

        let mut instances = Vec::with_capacity(mark.len as usize);
        for (x, y, fill, size, stroke, stroke_width, angle, shape_index) in izip!(
            mark.x
                .as_iter_owned(mark.len as usize, mark.indices.as_ref()),
            mark.y
                .as_iter_owned(mark.len as usize, mark.indices.as_ref()),
            mark.fill_iter(),
            mark.size_iter(),
            mark.stroke_iter(),
            mark.stroke_width_iter(),
            mark.angle_iter(),
            mark.shape_index_iter(),
        ) {
            let shape_kind = *shape_kinds.get(*shape_index).ok_or_else(|| {
                AvengerWgpuError::ConversionError(format!(
                    "symbol shape_index {shape_index} out of range ({})",
                    shape_kinds.len()
                ))
            })?;
            instances.push(SdfSymbolInstance {
                position: [x, y],
                fill_color: fill.color_or_transparent(),
                stroke_color: stroke.color_or_transparent(),
                radius: 0.5 * (*size).max(0.0).sqrt(),
                stroke_width: (*stroke_width).max(0.0),
                angle: *angle,
                shape_kind,
            });
        }

        let batches = vec![InstancedMarkBatch {
            instances_range: 0..instances.len() as u32,
            image: None,
        }];
        Ok(Self {
            instances,
            uniform: SymbolUniform::new(dimensions),
            batches,
        })
    }

    /// The single-sample premultiplied pipeline shared by all SDF symbol marks for a format.
    pub(crate) fn pipeline(
        device: &Device,
        texture_format: TextureFormat,
    ) -> InstancedMarkPipeline {
        InstancedMarkPipeline::new(
            device,
            texture_format,
            1,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            include_str!("sdf_symbol.wgsl"),
            "vs_main",
            "fs_main",
            SdfSymbolVertex::desc(),
            VertexBufferLayout {
                array_stride: std::mem::size_of::<SdfSymbolInstance>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &INSTANCE_ATTRIBUTES,
            },
        )
    }
}

impl InstancedMarkShader for SdfSymbolShader {
    type Instance = SdfSymbolInstance;
    type Vertex = SdfSymbolVertex;
    type Uniform = SymbolUniform;

    fn verts(&self) -> &[Self::Vertex] {
        &QUAD_VERTICES
    }

    fn indices(&self) -> &[u16] {
        &QUAD_INDICES
    }

    fn instances(&self) -> &[Self::Instance] {
        self.instances.as_slice()
    }

    fn uniform(&self) -> Self::Uniform {
        self.uniform
    }

    fn batches(&self) -> &[InstancedMarkBatch] {
        self.batches.as_slice()
    }

    fn texture_size(&self) -> Extent3d {
        Extent3d::default()
    }
}

/// Fullscreen pass that composites the single-sample SDF scratch texture onto the main target.
pub(crate) struct SdfCompositePipeline {
    bind_group_layout: BindGroupLayout,
    sampler: Sampler,
    pipeline: RenderPipeline,
}

impl SdfCompositePipeline {
    pub(crate) fn new(device: &Device, texture_format: TextureFormat, sample_count: u32) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("sdf_composite_bind_group_layout"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        multisampled: false,
                        view_dimension: TextureViewDimension::D2,
                        sample_type: TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("sdf_composite_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: FilterMode::Nearest,
            min_filter: FilterMode::Nearest,
            mipmap_filter: FilterMode::Nearest,
            ..Default::default()
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sdf_composite_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("sdf_composite.wgsl").into()),
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sdf_composite_pipeline_layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sdf_composite_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: texture_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState {
                count: sample_count,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
            cache: None,
        });

        Self {
            bind_group_layout,
            sampler,
            pipeline,
        }
    }

    pub(crate) fn create_bind_group(&self, device: &Device, view: &TextureView) -> BindGroup {
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("sdf_composite_bind_group"),
            layout: &self.bind_group_layout,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(view),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    pub(crate) fn encode_into(
        &self,
        encoder: &mut CommandEncoder,
        target: PassTarget<'_>,
        bind_group: &BindGroup,
        clip: &Clip,
        scale: f32,
    ) {
        let mut render_pass = encoder.begin_render_pass(&RenderPassDescriptor {
            label: Some("SDF Composite Render Pass"),
            color_attachments: &[Some(target.load_attachment())],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
        });
        target.set_viewport(&mut render_pass);
        render_pass.set_pipeline(&self.pipeline);
        render_pass.set_bind_group(0, bind_group, &[]);
        let has_clip = if let Clip::Rect {
            x,
            y,
            width,
            height,
        } = *clip
        {
            let [x, y, width, height] = target.clip_scissor(x, y, width, height, scale);
            render_pass.set_scissor_rect(x, y, width, height);
            true
        } else {
            false
        };
        render_pass.draw(0..3, 0..1);
        // Reset scissor before ending a multisampled pass so wgpu-hal's GLES
        // `glBlitFramebuffer` resolve copies the full attachment.
        if has_clip && target.resolve_target.is_some() {
            let [x, y, width, height] = target.full_scissor();
            render_pass.set_scissor_rect(x, y, width, height);
        }
    }
}

/// Reusable single-sample texture that holds an SDF symbol layer before compositing onto MSAA.
pub(crate) struct SdfScratchTarget {
    pub view: TextureView,
    pub bind_group: BindGroup,
    pub extent: Extent3d,
    pub format: TextureFormat,
}

impl SdfScratchTarget {
    pub(crate) fn new(
        device: &Device,
        composite: &SdfCompositePipeline,
        extent: Extent3d,
        format: TextureFormat,
    ) -> Self {
        let texture = device.create_texture(&TextureDescriptor {
            label: Some("sdf_scratch_texture"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&TextureViewDescriptor::default());
        let bind_group = composite.create_bind_group(device, &view);
        Self {
            view,
            bind_group,
            extent,
            format,
        }
    }
}
