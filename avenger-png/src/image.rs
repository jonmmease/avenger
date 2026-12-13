use crate::{
    error::geometry,
    renderer::{pixmap, Canvas},
    Error, Result,
};
use avenger_scenegraph::marks::{image::SceneImageMark, mesh_image::SceneMeshImageMark};
use tiny_skia as sk;

impl Canvas<'_> {
    pub fn images(&mut self, mark: &SceneImageMark, origin: [f32; 2]) -> Result<()> {
        for (source, [x, y, w, h]) in mark.placement_iter(origin) {
            let Some(image) = source.pixels(&|url| self.images.get(url)) else {
                continue;
            };
            if !image.has_pixels() {
                if image.width == 0 && image.height == 0 && image.data.is_empty() {
                    continue;
                }
                return Err(Error::Image);
            }
            if w <= 0. || h <= 0. || ![x, y, x + w, y + h].iter().all(|v| v.is_finite()) {
                continue;
            }
            let ts = sk::Transform::from_scale(w / image.width as f32, h / image.height as f32)
                .post_translate(x, y)
                .post_scale(self.scale, self.scale);
            self.bitmap(
                image.width,
                image.height,
                &image.data,
                ts,
                mark.smooth,
                false,
            )?;
        }
        Ok(())
    }

    pub fn mesh(&mut self, mark: &SceneMeshImageMark, origin: [f32; 2]) -> Result<()> {
        let Some(bounds) = self.clip.bounds else {
            return Ok(());
        };
        let view =
            [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()].map(|n| n / self.scale);
        if let Some((image, [l, t, r, b])) =
            mark.rasterize_in_viewport(origin, self.scale, &|url| self.images.get(url), view)?
        {
            let (w, h) = (image.width, image.height);
            // The mesh helper snaps the output to the physical grid, including
            // when it halves resolution. Undo float error in its logical bounds.
            let [x, y, right, bottom] = [l, t, r, b].map(|n| (n * self.scale).round());
            let sx = (right - x) / w as f32;
            let sy = (bottom - y) / h as f32;
            let ts = sk::Transform::from_scale(sx, sy).post_translate(x, y);
            self.bitmap(
                w,
                h,
                &image.data,
                ts,
                mark.smooth && (sx != 1. || sy != 1.),
                false,
            )?;
        }
        Ok(())
    }

    /// Sample premultiplied pixels so transparent neighbors cannot introduce color.
    pub fn bitmap(
        &mut self,
        w: u32,
        h: u32,
        data: &[u8],
        ts: sk::Transform,
        smooth: bool,
        rotated: bool,
    ) -> Result<()> {
        let size = sk::IntSize::from_wh(w, h).ok_or(Error::Image)?;
        let rect = sk::Rect::from_xywh(0., 0., w as f32, h as f32).ok_or(Error::Image)?;
        let bounds = rect
            .transform(ts)
            .ok_or_else(|| geometry("invalid image transform"))?;
        if self
            .clip
            .bounds
            .and_then(|r| r.intersect(&bounds))
            .is_none()
        {
            return Ok(());
        }
        let mut source = pixmap(size)?;
        for (dst, rgba) in source.pixels_mut().iter_mut().zip(data.chunks_exact(4)) {
            *dst = sk::ColorU8::from_rgba(rgba[0], rgba[1], rgba[2], rgba[3]).premultiply();
        }
        let quality = if smooth {
            sk::FilterQuality::Bilinear
        } else {
            sk::FilterQuality::Nearest
        };
        let paint = sk::Paint {
            shader: sk::Pattern::new(
                source.as_ref(),
                sk::SpreadMode::Pad,
                quality,
                1.,
                sk::Transform::identity(),
            ),
            anti_alias: rotated,
            ..Default::default()
        };
        self.page
            .fill_rect(rect, &paint, ts, self.clip.mask.as_ref());
        Ok(())
    }
}
