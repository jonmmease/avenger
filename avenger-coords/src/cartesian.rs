//! Cartesian projections, whose positions are the pixels of a plot's rectangle.

use arrow::array::Float32Array;
use arrow::buffer::{NullBuffer, ScalarBuffer};
use avenger_scales::scales::fitting::PixelRange;

use crate::positions::Positions;
use crate::projection::PlotProjection;

/// The projection of a Cartesian plot of `size`, whose range positions are its pixels from its
/// top-left corner, as the plot's scales of `x` and `y` take them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CartesianProjection {
    pub size: [f32; 2],
    insets: [f32; 2],
}

impl CartesianProjection {
    pub fn new(size: [f32; 2]) -> Self {
        Self {
            size,
            insets: [0.; 2],
        }
    }

    /// Keep the full drawing and hit rectangle. Only input positions and
    /// the interval available to navigation and brushes are inset.
    pub fn with_insets(self, insets: [f32; 2]) -> Self {
        Self { insets, ..self }
    }

    /// Screen intervals for the x and y scales, in pixel order.
    pub fn ranges(&self) -> [PixelRange; 2] {
        std::array::from_fn(|i| PixelRange::new(self.size[i], self.insets[i]))
    }

    pub fn collapsed(&self) -> bool {
        self.ranges().iter().any(|range| range.collapsed)
    }
}

impl PlotProjection for CartesianProjection {
    fn position(&self, pixel: [f32; 2]) -> Option<[f64; 2]> {
        (!self.collapsed()).then(|| pixel.map(f64::from))
    }

    fn bounds(&self) -> Option<[[f32; 2]; 2]> {
        (!self.collapsed()).then_some([[0.; 2], self.size])
    }

    fn outline(&self) -> Vec<Vec<[f32; 2]>> {
        let [w, h] = self.size;
        vec![vec![[0., 0.], [w, 0.], [w, h], [0., h]]]
    }

    /// Clamp an inset margin to its endpoint. A collapsed range has no inverse.
    fn pointer_position(&self, pixel: [f32; 2]) -> Option<[f64; 2]> {
        let mut position = pixel.map(f64::from);
        for (i, range) in self.ranges().into_iter().enumerate() {
            if range.collapsed {
                return None;
            }
            position[i] = position[i].clamp(range.start, range.end);
        }
        Some(position)
    }

    fn pixel(&self, position: [f64; 2]) -> Option<[f32; 2]> {
        Some(position.map(|value| value as f32))
    }

    /// The positions themselves, which reuse the buffer of a Float32 dimension, null where either
    /// dimension is null.
    fn pixels(&self, positions: [Positions<'_>; 2]) -> [Float32Array; 2] {
        identity_pixels(positions)
    }

    fn extent(&self) -> [[f64; 2]; 2] {
        self.ranges().map(|r| [r.start, r.end])
    }

    fn is_linear(&self) -> bool {
        true
    }

    /// The pixel axes: positions are pixels, so x grows rightward and y downward.
    fn tangents(&self, _position: [f64; 2]) -> Option<[[f32; 2]; 2]> {
        Some([[1.0, 0.0], [0.0, 1.0]])
    }
}

/// Convert positions directly to pixel `Float32Array`s, reusing `Float32` buffers and unioning
/// null bitmaps across both dimensions.
pub(crate) fn identity_pixels(positions: [Positions<'_>; 2]) -> [Float32Array; 2] {
    let [x, y] = positions;
    assert_eq!(
        x.len(),
        y.len(),
        "the dimensions of positions have one length"
    );
    let nulls = NullBuffer::union(x.nulls(), y.nulls());
    [x, y].map(|positions| {
        let values: ScalarBuffer<f32> = match positions {
            Positions::F32(array) => array.values().clone(),
            Positions::F64(array) => array.values().iter().map(|v| *v as f32).collect(),
        };
        Float32Array::new(values, nulls.clone())
    })
}
