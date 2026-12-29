use std::sync::Arc;

use avenger_color::{ColorOrGradient, Gradient};
use avenger_common::pattern::{PatternFill, PatternFills};
use avenger_common::{
    types::{LinearScaleAdjustment, PathTransform, SymbolShape, WrapAdjustment},
    value::{ScalarOrArray, ScalarOrArrayValue},
};
use educe::Educe;
use itertools::izip;
use lyon_extra::euclid::Vector2D;
use lyon_path::{geom::Angle, Path};
use serde::{Deserialize, Serialize};

use super::mark::SceneMark;

#[derive(Debug, Clone, PartialEq, Educe, Serialize, Deserialize)]
#[educe(Hash)]
#[serde(rename_all = "kebab-case")]
pub struct SceneSymbolMark {
    pub name: String,
    /// Whether hits find the mark. `None` takes the enclosing group's setting, and marks at the
    /// scene root are interactive.
    pub interactive: Option<bool>,
    pub clip: bool,
    pub len: u32,
    pub gradients: Vec<Gradient>,
    pub shapes: Vec<SymbolShape>,
    /// The width of each symbol's stroke, in pixels. A width of 0 draws no stroke.
    pub stroke_width: ScalarOrArray<f32>,
    pub shape_index: ScalarOrArray<usize>,
    pub x: ScalarOrArray<f32>,
    pub y: ScalarOrArray<f32>,
    pub fill: ScalarOrArray<ColorOrGradient>,
    #[serde(default, skip_serializing_if = "PatternFills::is_none")]
    pub fill_pattern: PatternFills,
    pub size: ScalarOrArray<f32>,
    pub stroke: ScalarOrArray<ColorOrGradient>,
    pub angle: ScalarOrArray<f32>,
    pub indices: Option<Arc<Vec<usize>>>,
    pub zindex: Option<i32>,
    pub x_adjustment: Option<LinearScaleAdjustment>,
    pub y_adjustment: Option<LinearScaleAdjustment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_wrap: Option<WrapAdjustment>,
}

impl SceneSymbolMark {
    pub fn x_iter(&self) -> Box<dyn Iterator<Item = f32> + '_> {
        match (self.x_adjustment, self.x_wrap) {
            (Some(adjustment), Some(wrap)) => {
                let scale = adjustment.scale;
                let offset = adjustment.offset;
                Box::new(
                    self.x
                        .as_iter(self.len as usize, self.indices.as_ref())
                        .map(move |x| wrap.apply(scale * x + offset)),
                )
            }
            (Some(adjustment), None) => {
                let scale = adjustment.scale;
                let offset = adjustment.offset;
                Box::new(
                    self.x
                        .as_iter(self.len as usize, self.indices.as_ref())
                        .map(move |x| scale * x + offset),
                )
            }
            (None, Some(wrap)) => Box::new(
                self.x
                    .as_iter_owned(self.len as usize, self.indices.as_ref())
                    .map(move |x| wrap.apply(x)),
            ),
            (None, None) => self
                .x
                .as_iter_owned(self.len as usize, self.indices.as_ref()),
        }
    }

    pub fn x_vec(&self) -> Vec<f32> {
        self.x_iter().collect()
    }

    pub fn y_iter(&self) -> Box<dyn Iterator<Item = f32> + '_> {
        if let Some(adjustment) = self.y_adjustment {
            let scale = adjustment.scale;
            let offset = adjustment.offset;
            Box::new(
                self.y
                    .as_iter(self.len as usize, self.indices.as_ref())
                    .map(move |y| scale * y + offset),
            )
        } else {
            self.y
                .as_iter_owned(self.len as usize, self.indices.as_ref())
        }
    }

    pub fn y_vec(&self) -> Vec<f32> {
        self.y_iter().collect()
    }

    pub fn fill_iter(&self) -> Box<dyn Iterator<Item = &ColorOrGradient> + '_> {
        self.fill.as_iter(self.len as usize, self.indices.as_ref())
    }

    pub fn fill_vec(&self) -> Vec<ColorOrGradient> {
        self.fill.as_vec(self.len as usize, self.indices.as_ref())
    }

    pub fn fill_pattern_iter(&self) -> Box<dyn Iterator<Item = &Option<PatternFill>> + '_> {
        self.fill_pattern
            .iter(self.len as usize, self.indices.as_ref())
    }

    pub fn size_iter(&self) -> Box<dyn Iterator<Item = &f32> + '_> {
        self.size.as_iter(self.len as usize, self.indices.as_ref())
    }

    pub fn size_vec(&self) -> Vec<f32> {
        self.size.as_vec(self.len as usize, self.indices.as_ref())
    }

    pub fn stroke_iter(&self) -> Box<dyn Iterator<Item = &ColorOrGradient> + '_> {
        self.stroke
            .as_iter(self.len as usize, self.indices.as_ref())
    }

    pub fn stroke_vec(&self) -> Vec<ColorOrGradient> {
        self.stroke.as_vec(self.len as usize, self.indices.as_ref())
    }

    pub fn stroke_width_iter(&self) -> Box<dyn Iterator<Item = &f32> + '_> {
        self.stroke_width
            .as_iter(self.len as usize, self.indices.as_ref())
    }

    pub fn stroke_width_vec(&self) -> Vec<f32> {
        self.stroke_width
            .as_vec(self.len as usize, self.indices.as_ref())
    }

    /// The widest stroke of the symbols, or 0 when none has a stroke.
    pub fn max_stroke_width(&self) -> f32 {
        self.stroke_width_iter().copied().fold(0.0, f32::max)
    }

    pub fn angle_iter(&self) -> Box<dyn Iterator<Item = &f32> + '_> {
        self.angle.as_iter(self.len as usize, self.indices.as_ref())
    }

    pub fn angle_vec(&self) -> Vec<f32> {
        self.angle.as_vec(self.len as usize, self.indices.as_ref())
    }

    pub fn shape_index_iter(&self) -> Box<dyn Iterator<Item = &usize> + '_> {
        self.shape_index
            .as_iter(self.len as usize, self.indices.as_ref())
    }

    pub fn shape_index_vec(&self) -> Vec<usize> {
        self.shape_index
            .as_vec(self.len as usize, self.indices.as_ref())
    }

    pub fn indices_iter(&self) -> Box<dyn Iterator<Item = usize> + '_> {
        if let Some(indices) = self.indices.as_ref() {
            Box::new(indices.iter().cloned())
        } else {
            Box::new(0..self.len as usize)
        }
    }

    pub fn transformed_path_iter(&self, origin: [f32; 2]) -> Box<dyn Iterator<Item = Path> + '_> {
        let paths = self.shapes.iter().map(|s| s.as_path()).collect::<Vec<_>>();
        Box::new(
            izip!(
                self.x_iter(),
                self.y_iter(),
                self.size_iter(),
                self.angle_iter(),
                self.shape_index_iter()
            )
            .map(move |(x, y, size, angle, shape_idx)| {
                let scale = size.sqrt();
                let angle = Angle::degrees(*angle);
                let transform = PathTransform::scale(scale, scale)
                    .then_rotate(angle)
                    .then_translate(Vector2D::new(x + origin[0], y + origin[1]));

                paths[*shape_idx].as_ref().clone().transformed(&transform)
            }),
        )
    }

    pub fn max_size(&self) -> f32 {
        match self.size.value() {
            ScalarOrArrayValue::Scalar(size) => *size,
            ScalarOrArrayValue::Array(values) => values
                .iter()
                .max_by(|a, b| a.partial_cmp(b).unwrap())
                .cloned()
                .unwrap_or(1.0),
        }
    }

    pub fn single_symbol_mark(&self, index: usize) -> SceneSymbolMark {
        let mut mark = self.clone();
        mark.len = 1;
        mark.indices = Some(Arc::new(vec![index]));
        mark
    }
}

impl Default for SceneSymbolMark {
    fn default() -> Self {
        Self {
            name: "".to_string(),
            interactive: None,
            clip: true,
            shapes: vec![Default::default()],
            stroke_width: ScalarOrArray::new_scalar(0.0),
            len: 1,
            x: ScalarOrArray::new_scalar(0.0),
            y: ScalarOrArray::new_scalar(0.0),
            shape_index: ScalarOrArray::new_scalar(0),
            fill: ScalarOrArray::new_scalar(ColorOrGradient::Color([0.0, 0.0, 0.0, 0.0])),
            fill_pattern: Default::default(),
            size: ScalarOrArray::new_scalar(20.0),
            stroke: ScalarOrArray::new_scalar(ColorOrGradient::Color([0.0, 0.0, 0.0, 0.0])),
            angle: ScalarOrArray::new_scalar(0.0),
            indices: None,
            gradients: vec![],
            zindex: None,
            x_adjustment: None,
            y_adjustment: None,
            x_wrap: None,
        }
    }
}

impl From<SceneSymbolMark> for SceneMark {
    fn from(mark: SceneSymbolMark) -> Self {
        SceneMark::Symbol(mark)
    }
}
