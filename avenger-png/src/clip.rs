use crate::{path::convert, renderer::buffer, Error, Result};
use avenger_scenegraph::marks::group::Clip;
use tiny_skia as sk;

/// Keep only the most recent mask. Bounds are physical pixels, also used for culling.
pub(crate) struct ClipState {
    last: Clip,
    size: sk::IntSize,
    pub bounds: Option<sk::Rect>,
    pub mask: Option<sk::Mask>,
}

impl ClipState {
    pub fn new(size: sk::IntSize) -> Self {
        Self {
            last: Clip::None,
            size,
            bounds: Some(size.to_int_rect(0, 0).to_rect()),
            mask: None,
        }
    }
    pub fn set(&mut self, clip: &Clip, transform: sk::Transform) -> Result<bool> {
        if &self.last == clip {
            return Ok(self.bounds.is_some());
        }
        self.mask = None;
        self.last = clip.clone();
        let page = self.size.to_int_rect(0, 0).to_rect();
        self.bounds = None;
        let path = match clip {
            Clip::None => {
                self.bounds = Some(page);
                return Ok(true);
            }
            Clip::Rect {
                x,
                y,
                width,
                height,
            } => sk::Rect::from_xywh(*x, *y, *width, *height).map(sk::PathBuilder::from_rect),
            Clip::Path(path) => convert(path),
        };
        let Some(path) = path else { return Ok(false) };
        self.bounds = path
            .bounds()
            .transform(transform)
            .and_then(|rect| rect.intersect(&page));
        if self
            .bounds
            .is_none_or(|bounds| bounds.width() <= 0. || bounds.height() <= 0.)
        {
            self.bounds = None;
            return Ok(false);
        }
        let mut mask = sk::Mask::from_vec(buffer(self.size, 1)?, self.size)
            .ok_or(Error::Allocation(self.size.width(), self.size.height()))?;
        mask.fill_path(&path, sk::FillRule::Winding, true, transform);
        self.mask = Some(mask);
        Ok(true)
    }
}
