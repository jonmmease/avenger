use crate::{clip::ClipState, error::geometry, paint::color, Error, PngRenderOptions, Result};
use avenger_image::{ImageResolver, RgbaImage};
use avenger_scenegraph::{
    marks::mark::SceneMark,
    render::{
        items::{path_items, path_mark_items},
        order::{SceneDisplayList, SceneDisplayMark},
    },
    scene_graph::{ResolvedImages, SceneGraph},
};
use avenger_typst_label::LabelEngine;
use std::sync::Arc;
use tiny_skia as sk;

pub(crate) const MAX_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_CANDIDATES: usize = 1_000_000;

/// A reusable, synchronous CPU renderer. Each export has its own drawing state.
#[derive(Default, Clone)]
pub struct PngRenderer {
    options: PngRenderOptions,
    images: Option<Arc<dyn ImageResolver>>,
}

impl PngRenderer {
    /// Export at 1× on white, requiring all URL resources to be ready.
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_options(mut self, options: PngRenderOptions) -> Self {
        self.options = options;
        self
    }
    /// Snapshot ready resources once per export. This never starts a fetch.
    pub fn with_images(mut self, images: Arc<dyn ImageResolver>) -> Self {
        self.images = Some(images);
        self
    }

    /// Render one PNG using the label engine that laid out the scene.
    pub fn render_scene_graph(&self, scene: &SceneGraph, engine: &LabelEngine) -> Result<Vec<u8>> {
        let image = self.render_rgba(scene, engine)?;
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&image.data)?;
        writer.finish()?;
        Ok(bytes)
    }

    /// Render straight-alpha RGBA8 pixels, in row order from the top left.
    pub fn render_rgba(&self, scene: &SceneGraph, engine: &LabelEngine) -> Result<RgbaImage> {
        let scale = self.options.scale;
        let size = dimensions(scene.width, scene.height, scale)?;
        let images = scene.resolve_images(self.images.as_deref());
        if !self.options.allow_unready_images && !images.unready.is_empty() {
            return Err(Error::ImagesNotReady(images.unready));
        }
        let mut page = pixmap(size)?;
        if let Some(bg) = self.options.background {
            page.fill(color(bg)?);
        }
        let canvas = Canvas {
            page: &mut page,
            engine,
            images: &images,
            scale,
            transform: sk::Transform::from_scale(scale, scale),
            clip: ClipState::new(size),
            remaining: MAX_CANDIDATES,
        };
        canvas.draw(scene)?;
        Ok(RgbaImage {
            width: size.width(),
            height: size.height(),
            data: page.take_demultiplied(),
        })
    }
}

fn dimensions(width: f32, height: f32, scale: f32) -> Result<sk::IntSize> {
    if !scale.is_finite() || scale <= 0. {
        return Err(Error::InvalidScale(scale));
    }
    let pixels = [(width * scale).trunc(), (height * scale).trunc()];
    let invalid = || Error::InvalidSize {
        width,
        height,
        scale,
        pixels,
    };
    if !pixels.iter().all(|n| (1.0..=MAX_PIXELS as f32).contains(n))
        || f64::from(pixels[0]) * f64::from(pixels[1]) > MAX_PIXELS as f64
    {
        return Err(invalid());
    }
    sk::IntSize::from_wh(pixels[0] as u32, pixels[1] as u32).ok_or_else(invalid)
}

pub(crate) fn buffer(size: sk::IntSize, channels: usize) -> Result<Vec<u8>> {
    let (w, h) = (size.width(), size.height());
    let n = u64::from(w) * u64::from(h);
    if n > MAX_PIXELS {
        return Err(Error::Allocation(w, h));
    }
    let len = (n as usize)
        .checked_mul(channels)
        .ok_or(Error::Allocation(w, h))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| Error::Allocation(w, h))?;
    bytes.resize(len, 0);
    Ok(bytes)
}

pub(crate) fn pixmap(size: sk::IntSize) -> Result<sk::Pixmap> {
    sk::Pixmap::from_vec(buffer(size, 4)?, size)
        .ok_or(Error::Allocation(size.width(), size.height()))
}

pub(crate) struct Canvas<'a> {
    pub page: &'a mut sk::Pixmap,
    pub engine: &'a LabelEngine,
    pub images: &'a ResolvedImages,
    pub scale: f32,
    pub transform: sk::Transform,
    pub clip: ClipState,
    pub remaining: usize,
}

impl Canvas<'_> {
    fn draw(mut self, scene: &SceneGraph) -> Result<()> {
        for item in SceneDisplayList::from_scene_graph(scene).ordered_items() {
            if !self.clip.set(&item.clip, self.transform)? {
                continue;
            }
            let origin = item.origin;
            let paths = match &item.mark {
                SceneDisplayMark::OwnedGroupPath(mark) => path_mark_items(mark, origin),
                SceneDisplayMark::Borrowed(SceneMark::Text(mark)) => {
                    self.text(mark, origin)?;
                    continue;
                }
                SceneDisplayMark::Borrowed(SceneMark::Image(mark)) => {
                    self.images(mark, origin)?;
                    continue;
                }
                SceneDisplayMark::Borrowed(SceneMark::MeshImage(mark)) => {
                    self.mesh(mark, origin)?;
                    continue;
                }
                SceneDisplayMark::Borrowed(mark) => path_items(mark, origin).map_err(geometry)?,
            };
            for path in &paths {
                self.path(path, item.pattern_origin)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn size_limits() {
        assert_eq!(
            dimensions(200.5, 70.5, 1.5).unwrap(),
            sk::IntSize::from_wh(300, 105).unwrap()
        );
        for bad in [0., -1., f32::NAN, f32::INFINITY, f32::MAX] {
            assert!(dimensions(10., 10., bad).is_err());
            assert!(dimensions(bad, 10., 1.).is_err());
            assert!(dimensions(10., bad, 1.).is_err());
        }
        assert!(dimensions(0.4, 10., 2.).is_err());
        assert!(dimensions(8192., 8192., 1.).is_ok());
        assert!(dimensions(8193., 8192., 1.).is_err());
        assert!(dimensions(32768., 128., 1.).is_ok());
    }
}
