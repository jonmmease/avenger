//! Force a draw of the input chart without recording or extracting a GPU image.
use super::{ns, process_cpu, Host, Timing};
use crate::render::{Options, Rasterizer};
use avenger_common::canvas::CanvasDimensions;
use avenger_scenegraph::scene_graph::SceneGraph;
use avenger_wgpu::renderer::FrameStats;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(in crate::interact) struct Probe {
    raster: Rasterizer,
    dimensions: CanvasDimensions,
    layers: Vec<Arc<SceneGraph>>,
    flattened: Option<SceneGraph>,
    timeout: Duration,
}

#[derive(Clone, Copy)]
pub(super) struct Draw {
    pub wall: u64,
    pub cpu: Option<u64>,
    pub wait: Option<u64>,
    pub stats: Option<FrameStats>,
    pub changed: bool,
    pub dimensions: CanvasDimensions,
}

impl Draw {
    pub fn submit(&self) -> Option<u64> {
        self.wall.checked_sub(self.wait?)
    }
}

fn dimensions(host: &Host, scale: f32) -> Result<CanvasDimensions, String> {
    let d = CanvasDimensions {
        size: host.target().app.size(),
        scale,
    };
    let (w, h) = (d.to_physical_width(), d.to_physical_height());
    if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) {
        return Err(format!(
            "invalid profile size {w}x{h}, each side must be 1 to 16384 pixels"
        ));
    }
    Ok(d)
}

impl Probe {
    pub(in crate::interact) async fn open(
        host: &Host,
        options: &Options,
        scale: f32,
    ) -> Result<Self, String> {
        let dimensions = dimensions(host, scale)?;
        let raster = Rasterizer::new(dimensions, options, &host.renderer).await?;
        Ok(Self {
            raster,
            dimensions,
            layers: Vec::new(),
            flattened: None,
            timeout: options.timeout,
        })
    }

    pub(in crate::interact) fn draw(
        &mut self,
        host: &Host,
        timing: Option<&mut Timing>,
        changed: bool,
    ) -> Result<(), String> {
        // Resolve images and emit warnings before the clocks start. A slow
        // image should neither inflate draw time nor stall every idle tick.
        let scenes = host.target().app.scenes();
        let mut dirty = false;
        for (i, scene) in scenes.iter().enumerate() {
            if self
                .layers
                .get(i)
                .is_none_or(|prev| !Arc::ptr_eq(prev, scene))
            {
                host.wait_for_images(scene);
                dirty = true;
            }
        }
        let cpu = timing.as_ref().and_then(|_| process_cpu());
        let start = timing.as_ref().map(|_| Instant::now());
        let dims = dimensions(host, self.dimensions.scale)?;
        let engine = &host.renderer.engine;
        let (wait, stats) = match &mut self.raster {
            Rasterizer::Cpu(renderer) => {
                if dirty || dims.size != self.dimensions.size {
                    self.flattened = None;
                }
                let scene = self.flattened.get_or_insert_with(|| host.target().scene());
                renderer
                    .render_rgba(scene, engine)
                    .map_err(|e| e.to_string())?;
                (None, None)
            }
            Rasterizer::Wgpu(canvas) => {
                if self.dimensions.size != dims.size {
                    canvas.resize(dims).map_err(|e| e.to_string())?;
                }
                // Each app has fixed scene slots. Empty slots receive an empty
                // graph. A hover can replace a layer without a new chart.
                for (i, scene) in scenes.iter().enumerate() {
                    if self
                        .layers
                        .get(i)
                        .is_some_and(|prev| Arc::ptr_eq(prev, scene))
                    {
                        continue;
                    }
                    canvas
                        .set_layer(i, scene, engine)
                        .map_err(|e| e.to_string())?;
                }
                let wait = canvas
                    .render_and_wait(self.timeout)
                    .map_err(|e| e.to_string())?;
                (Some(ns(wait)), Some(canvas.frame_stats()))
            }
        };
        if dirty {
            scenes.clone_into(&mut self.layers);
        }
        self.dimensions = dims;
        if let (Some(t), Some(start)) = (timing, start) {
            let wall = ns(start.elapsed());
            let cpu = process_cpu().and_then(|end| end.checked_sub(cpu?));
            t.sample.draw = Some(Draw {
                wall,
                cpu,
                wait,
                stats,
                changed,
                dimensions: dims,
            });
        }
        Ok(())
    }
}
