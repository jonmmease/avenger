//! A uniformly scaled drawing with a top-left origin and positive y down.

use crate::PlotProjection;

/// The logical view box and its fitted rectangle in plot-local CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasProjection {
    view: [f64; 4],
    offset: [f32; 2],
    size: [f32; 2],
    scale: f64,
}

impl CanvasProjection {
    /// Fit the logical rectangle [x, y, width, height] or use CSS pixels directly.
    pub fn new([width, height]: [f32; 2], view: Option<[f64; 4]>) -> Self {
        let [w, h] = [width, height].map(f64::from);
        let view = view.unwrap_or([0., 0., w, h]);
        let scale = if w > 0. && h > 0. && view[2] > 0. && view[3] > 0. {
            (w / view[2]).min(h / view[3])
        } else {
            0.
        };
        // Marks use an f32 scale. If the renderer cannot use this frame, it
        // must not expose a pointer target either.
        let scale = if (scale as f32).is_finite() && scale as f32 > 0. {
            scale
        } else {
            0.
        };
        let size = [(scale * view[2]) as f32, (scale * view[3]) as f32];
        let offset = [(width - size[0]) / 2., (height - size[1]) / 2.];
        Self {
            view,
            offset,
            size,
            scale,
        }
    }

    /// CSS pixels per logical unit.
    pub fn scale(&self) -> f32 {
        self.scale as f32
    }

    /// The offset and size of the drawing inside the plot.
    pub fn frame(&self) -> ([f32; 2], [f32; 2]) {
        (self.offset, self.size)
    }

    /// The scale and the translation that take logical positions to positions relative to the
    /// drawing group, without narrowing: `local` of a position is its value times the scale plus
    /// the translation.
    pub fn affine(&self) -> (f64, [f64; 2]) {
        (
            self.scale,
            [-self.view[0] * self.scale, -self.view[1] * self.scale],
        )
    }

    /// Position relative to the drawing group. Its origin already includes the gutters.
    pub fn local(&self, axis: usize, value: f64) -> f32 {
        ((value - self.view[axis]) * self.scale) as f32
    }
}

impl PlotProjection for CanvasProjection {
    fn position(&self, pixel: [f32; 2]) -> Option<[f64; 2]> {
        let [low, high] = self.bounds()?;
        if !(0..2).all(|i| (low[i]..=high[i]).contains(&pixel[i])) {
            return None;
        }
        Some(std::array::from_fn(|i| {
            self.view[i] + f64::from(pixel[i] - low[i]) / self.scale
        }))
    }

    fn pixel(&self, position: [f64; 2]) -> Option<[f32; 2]> {
        self.bounds()?;
        Some(std::array::from_fn(|i| {
            self.offset[i] + self.local(i, position[i])
        }))
    }

    fn bounds(&self) -> Option<[[f32; 2]; 2]> {
        self.size.iter().all(|d| *d > 0.).then(|| {
            [
                self.offset,
                std::array::from_fn(|i| self.offset[i] + self.size[i]),
            ]
        })
    }

    fn extent(&self) -> [[f64; 2]; 2] {
        let [x, y, w, h] = self.view;
        [[x, x + w], [y, y + h]]
    }

    fn is_linear(&self) -> bool {
        true
    }

    fn tangents(&self, _position: [f64; 2]) -> Option<[[f32; 2]; 2]> {
        Some([[1., 0.], [0., 1.]])
    }
}
