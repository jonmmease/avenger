use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array};
use avenger_common::value::ScalarOrArray;
use lazy_static::lazy_static;
use serde::{Deserialize, Serialize};

use crate::error::AvengerScaleError;

use super::band::build_range_values;
use super::domain_summary::{fit, CategorySummary, DomainOptions, DomainSummary, Extents};
use super::no_domain;
use super::{
    band::BandScale, ConfiguredScale, DomainKind, OptionConstraint, OptionDefinition, ScaleConfig,
    ScaleContext, ScaleImpl,
};

/// Point scale that maps discrete domain values to evenly-spaced points along a continuous range.
///
/// This scale is implemented as a special case of band scale where the band width is zero,
/// resulting in points instead of bands. It's useful for scatter plots and other visualizations
/// where discrete categories need to be positioned at specific points.
///
/// # Config Options
///
/// - **align** (f64, default: 0.5): Alignment of the point layout within the range [0, 1].
///   0 aligns points to the start, 0.5 centers them, and 1 aligns to the end.
///
/// - **padding** (f64, default: 0.0): Padding before the first and after the last point
///   as a fraction of the spacing between points. A value of 0.5 adds half the step
///   distance as padding on each end.
///
/// - **round** (boolean, default: false): When true, point positions are rounded to
///   integer pixel values for crisp rendering.
///
/// - **range_offset** (f64, default: 0.0): Additional offset applied to all point positions
///   after computing their base positions. Useful for fine-tuning placement.
///
/// - **clip_padding_lower** (f64, default: 0.0): Pixels left empty at the range start, where the
///   first point sits, so that marks at the outer points are not clipped. The points and their outer
///   padding fill the rest of the range. The two paddings must leave part of the range.
///
/// - **clip_padding_upper** (f64, default: 0.0): Pixels left empty at the range end, as for
///   `clip_padding_lower`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointScale;

/// The length of the range in steps: the spaces between the points and the padding at the ends, so
/// a scale whose step is `s` pixels fills a range `s` times this long, in pixels.
pub fn steps(config: &ScaleConfig) -> f64 {
    super::band::bandspace(
        config.domain.len(),
        Some(1.0),
        Some(config.option_f64("padding", 0.0)),
    )
}

impl PointScale {
    /// A point scale onto `range` with no domain yet. Scaling needs a domain, which
    /// [`ConfiguredScale::fit_domain`] fits to data.
    pub fn unfitted(range: (f64, f64)) -> ConfiguredScale {
        Self::configured(no_domain(), range)
    }

    pub fn configured(domain: ArrayRef, range: (f64, f64)) -> ConfiguredScale {
        ConfiguredScale {
            scale_impl: Arc::new(Self),
            config: ScaleConfig {
                domain,
                range: Arc::new(Float64Array::from(vec![range.0, range.1])),
                options: vec![
                    ("align".to_string(), 0.5.into()),
                    ("padding".to_string(), 0.0.into()),
                    ("round".to_string(), false.into()),
                    ("range_offset".to_string(), 0.0.into()),
                ]
                .into_iter()
                .collect(),
                context: ScaleContext::default(),
            },
        }
    }
}

#[typetag::serde(name = "point")]
impl ScaleImpl for PointScale {
    fn scale_type(&self) -> &'static str {
        "point"
    }

    fn summarize(
        &self,
        _config: &ScaleConfig,
        values: &ArrayRef,
        extents: Extents,
    ) -> Result<DomainSummary, AvengerScaleError> {
        Ok(DomainSummary::Categories(CategorySummary::new(
            values, extents,
        )?))
    }

    fn fit_domain(
        &self,
        config: &ScaleConfig,
        options: &DomainOptions,
        summary: &DomainSummary,
    ) -> Result<ScaleConfig, AvengerScaleError> {
        fit::fit_discrete(config, options.categories()?, summary, "point", |unit| {
            build_range_values(&make_band_config(unit))
        })
    }

    fn domain_kind(&self) -> DomainKind {
        DomainKind::Categorical
    }

    fn option_definitions(&self) -> &[OptionDefinition] {
        lazy_static! {
            static ref DEFINITIONS: Vec<OptionDefinition> = vec![
                OptionDefinition::optional(
                    "align",
                    OptionConstraint::FloatRange { min: 0.0, max: 1.0 }
                ),
                OptionDefinition::optional("padding", OptionConstraint::NonNegativeFloat),
                OptionDefinition::optional("round", OptionConstraint::Boolean),
                OptionDefinition::optional("range_offset", OptionConstraint::Float),
                OptionDefinition::optional(
                    "clip_padding_lower",
                    OptionConstraint::NonNegativeFloat
                ),
                OptionDefinition::optional(
                    "clip_padding_upper",
                    OptionConstraint::NonNegativeFloat
                ),
            ];
        }

        &DEFINITIONS
    }

    fn scale(
        &self,
        config: &ScaleConfig,
        values: &ArrayRef,
    ) -> Result<ArrayRef, AvengerScaleError> {
        let band_config = make_band_config(config);
        let band_scale = BandScale;
        band_scale.scale(&band_config, values)
    }

    /// Scale to numeric values
    fn scale_to_numeric(
        &self,
        config: &ScaleConfig,
        values: &ArrayRef,
    ) -> Result<ScalarOrArray<f32>, AvengerScaleError> {
        // Implement point scale in terms of a band scale.
        let band_config = make_band_config(config);
        let band_scale = BandScale;
        band_scale.scale_to_numeric(&band_config, values)
    }

    fn invert_range_interval(
        &self,
        config: &ScaleConfig,
        range: (f64, f64),
    ) -> Result<ArrayRef, AvengerScaleError> {
        let band_config = make_band_config(config);
        let band_scale = BandScale;
        band_scale.invert_range_interval(&band_config, range)
    }

    fn invert_category(
        &self,
        config: &ScaleConfig,
        position: f64,
    ) -> Result<Option<ArrayRef>, AvengerScaleError> {
        let (start, stop) = config.numeric_interval_range()?;
        let inside = (start.min(stop)..=start.max(stop)).contains(&position);
        if !inside || config.domain.is_empty() {
            return Ok(None);
        }
        // A point has no width, so the pointer is at the nearest point.
        let points = super::band::band_starts(&make_band_config(config))?;
        let nearest = (points.iter().enumerate())
            .min_by(|(_, a), (_, b)| (*a - position).abs().total_cmp(&(*b - position).abs()))
            .map(|(point, _)| point);
        Ok(nearest.map(|point| config.domain.slice(point, 1)))
    }
}

pub(crate) fn make_band_config(point_config: &ScaleConfig) -> ScaleConfig {
    let padding = point_config.option_f64("padding", 0.0);
    let align = point_config.option_f64("align", 0.5);
    let range_offset = point_config.option_f64("range_offset", 0.0);
    let round = point_config.option_boolean("round", false);
    let clip_padding_lower = point_config.option_f64("clip_padding_lower", 0.0);
    let clip_padding_upper = point_config.option_f64("clip_padding_upper", 0.0);

    ScaleConfig {
        domain: point_config.domain.clone(),
        range: point_config.range.clone(),
        options: vec![
            ("padding_inner".to_string(), 1.0.into()),
            ("padding_outer".to_string(), padding.into()),
            ("band".to_string(), 0.0.into()),
            ("align".to_string(), align.into()),
            ("range_offset".to_string(), range_offset.into()),
            ("round".to_string(), round.into()),
            ("clip_padding_lower".to_string(), clip_padding_lower.into()),
            ("clip_padding_upper".to_string(), clip_padding_upper.into()),
        ]
        .into_iter()
        .collect(),
        context: point_config.context.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use arrow::array::{AsArray, StringArray};
    use float_cmp::assert_approx_eq;

    #[test]
    fn test_point_scale_basic() -> Result<(), AvengerScaleError> {
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 1.0])),
            options: HashMap::new(),
            context: ScaleContext::default(),
        };
        let scale = PointScale;

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "f"])) as ArrayRef;

        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With 3 points in [0,1], expect points at 0.0, 0.5, 1.0
        assert_approx_eq!(f32, result[0], 0.0); // "a"
        assert_approx_eq!(f32, result[1], 0.5); // "b"
        assert_approx_eq!(f32, result[2], 0.5); // "b"
        assert_approx_eq!(f32, result[3], 1.0); // "c"
        assert!(result[4].is_nan()); // "f"

        Ok(())
    }

    #[test]
    fn test_point_scale_custom_range() -> Result<(), AvengerScaleError> {
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
            options: HashMap::new(),
            context: ScaleContext::default(),
        };
        let scale = PointScale;

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "f"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        assert_approx_eq!(f32, result[0], 0.0); // "a"
        assert_approx_eq!(f32, result[1], 50.0); // "b"
        assert_approx_eq!(f32, result[2], 50.0); // "b"
        assert_approx_eq!(f32, result[3], 100.0); // "c"
        assert!(result[4].is_nan()); // "f"
        Ok(())
    }

    #[test]
    fn test_point_scale_with_padding() -> Result<(), AvengerScaleError> {
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
            options: HashMap::from([("padding".to_string(), 0.5.into())]),
            context: ScaleContext::default(),
        };
        let scale = PointScale;

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "f"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With padding of 0.5, points should be at specific positions
        assert_approx_eq!(f32, result[0], 16.666667); // "a"
        assert_approx_eq!(f32, result[1], 50.0); // "b"
        assert_approx_eq!(f32, result[2], 50.0); // "b"
        assert_approx_eq!(f32, result[3], 83.333333); // "c"
        assert!(result[4].is_nan()); // "f"

        Ok(())
    }

    #[test]
    fn test_point_scale_round() -> Result<(), AvengerScaleError> {
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c", "d"])),
            range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
            options: vec![("round".to_string(), true.into())]
                .into_iter()
                .collect(),
            context: ScaleContext::default(),
        };
        let scale = PointScale;

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "d", "f"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With 4 points in [0,100] and rounding, expect points at 0, 34, 67, 100
        // Confirmed with d3-scale
        println!("{:?}", result);
        assert_approx_eq!(f32, result[0], 1.0); // "a"
        assert_approx_eq!(f32, result[1], 34.0); // "b"
        assert_approx_eq!(f32, result[2], 34.0); // "b"
        assert_approx_eq!(f32, result[3], 67.0); // "c"
        assert_approx_eq!(f32, result[4], 100.0); // "d"
        assert!(result[5].is_nan()); // "f"
        Ok(())
    }

    #[test]
    fn test_point_scale_range_offset() -> Result<(), AvengerScaleError> {
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c", "d"])),
            range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
            options: vec![
                ("range_offset".to_string(), 1.0.into()),
                ("round".to_string(), true.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };
        let scale = PointScale;

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "d", "f"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With 4 points in [0,100] and rounding, expect points at 0, 34, 67, 100
        // Confirmed with d3-scale
        assert_approx_eq!(f32, result[0], 2.0); // "a"
        assert_approx_eq!(f32, result[1], 35.0); // "b"
        assert_approx_eq!(f32, result[2], 35.0); // "b"
        assert_approx_eq!(f32, result[3], 68.0); // "c"
        assert_approx_eq!(f32, result[4], 101.0); // "d"
        assert!(result[5].is_nan()); // "f"
        Ok(())
    }

    #[test]
    fn test_point_scale_invert() -> Result<(), AvengerScaleError> {
        let scale = PointScale;
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
            options: HashMap::new(),
            context: ScaleContext::default(),
        };

        // Test exact point positions
        let result = scale.invert_range_interval(&config, (0.0, 0.0))?;
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        let expected = vec![Some("a")];
        assert_eq!(result, expected);

        let result = scale.invert_range_interval(&config, (50.0, 50.0))?;
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        let expected = vec![Some("b")];
        assert_eq!(result, expected);

        let result = scale.invert_range_interval(&config, (100.0, 100.0))?;
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        let expected = vec![Some("c")];
        assert_eq!(result, expected);

        // Test positions between points (should return None)
        assert!(scale
            .invert_range_interval(&config, (25.0, 25.0))?
            .is_empty());
        assert!(scale
            .invert_range_interval(&config, (75.0, 75.0))?
            .is_empty());

        // Test out of range
        assert!(scale
            .invert_range_interval(&config, (-10.0, -10.0))?
            .is_empty());
        assert!(scale
            .invert_range_interval(&config, (110.0, 110.0))?
            .is_empty());

        Ok(())
    }

    #[test]
    fn test_point_scale_invert_range() -> Result<(), AvengerScaleError> {
        let scale = PointScale;
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
            options: HashMap::new(),
            context: ScaleContext::default(),
        };

        // Test range covering multiple points
        let result = scale.invert_range_interval(&config, (0.0, 100.0))?;
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        let expected = vec![Some("a"), Some("b"), Some("c")];
        assert_eq!(result, expected);

        // Test partial range
        let result = scale.invert_range_interval(&config, (50.0, 100.0))?;
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        let expected = vec![Some("b"), Some("c")];
        assert_eq!(result, expected);

        // Test reversed range
        let result = scale.invert_range_interval(&config, (100.0, 50.0))?;
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        let expected = vec![Some("b"), Some("c")];
        assert_eq!(result, expected);

        Ok(())
    }
}
