use crate::{
    error::geometry,
    renderer::{Canvas, MAX_PIXELS},
    Result,
};
use avenger_scenegraph::{
    marks::text::{text_origin, SceneTextMark},
    render::items::path_mark_items,
};
use tiny_skia::Transform;

impl Canvas<'_> {
    pub fn text(&mut self, mark: &SceneTextMark, origin: [f32; 2]) -> Result<()> {
        if mark
            .halo
            .as_ref()
            .is_some_and(|h| !(2.0 * h.width).is_finite())
        {
            return Err(geometry("invalid halo width"));
        }
        if let Some(halo) = mark.halo_mark(self.engine)? {
            for item in path_mark_items(&halo, origin) {
                self.path(&item, origin)?;
            }
        }
        for label in mark.labels() {
            let [x, y] = [label.position[0] + origin[0], label.position[1] + origin[1]];
            let angle = label.angle;
            if ![x, y, angle].iter().all(|v| v.is_finite()) {
                continue;
            }
            let raster = self
                .engine
                .raster_bounded(&label.label, self.scale, MAX_PIXELS)?;
            let Some(image) = raster.image else { continue };
            let [left, top] = text_origin(&raster.bounds, [x, y], label.align, label.baseline);
            let dx = if angle == 0. {
                (raster.x * self.scale).round() / self.scale
            } else {
                raster.x
            };
            let ts = Transform::from_scale(1. / self.scale, 1. / self.scale)
                .post_translate(left + dx, top + raster.y)
                .post_rotate_at(angle, x, y)
                .post_scale(self.scale, self.scale);
            let rotated = ![0., 90., 180., 270., 360.]
                .iter()
                .any(|a| (angle.rem_euclid(360.) - a).abs() < 0.001);
            self.bitmap(
                image.width(),
                image.height(),
                image.as_raw(),
                ts,
                rotated,
                rotated,
            )?;
        }
        Ok(())
    }
}
