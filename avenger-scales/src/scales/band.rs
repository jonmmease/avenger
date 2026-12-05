use std::{collections::HashMap, sync::Arc};

use crate::error::AvengerScaleError;
use arrow::{
    array::{ArrayRef, Float64Array, UInt32Array},
    compute::kernels::take,
};
use lazy_static::lazy_static;
use serde::{Deserialize, Serialize};

use super::domain_summary::{fit, CategorySummary, DomainOptions, DomainSummary, Extents};
use super::no_domain;
use super::point::make_band_config;
use super::ScaleContext;
use super::{
    ordinal::OrdinalScale, ConfiguredScale, DomainKind, OptionConstraint, OptionDefinition,
    ScaleConfig, ScaleImpl,
};

/// Band scale that maps discrete domain values to continuous numeric bands with optional padding.
///
/// This scale is useful for bar charts and other visualizations where each discrete value
/// needs a dedicated band of space. Each domain value is assigned a band of equal width,
/// with configurable padding between and around the bands.
///
/// # Config Options
///
/// - **align** (f64, default: 0.5): Alignment of the band layout within the range [0, 1].
///   0 aligns to the start, 0.5 centers, and 1 aligns to the end.
///
/// - **band** (f64, default: 0.0): Position within each band where the value is placed [0, 1].
///   0 places at band start, 0.5 at band center, and 1 at band end. This effectively
///   controls where within its allocated band each mark is positioned.
///
/// - **padding_inner** (f64, default: 0.0): Padding between adjacent bands
///   as a fraction [0, 1] of the step size. A value of 0.2 means 20% of the step is used for padding.
///
/// - **padding_outer** (f64, default: 0.0): Padding before the first and after
///   the last band as a multiple of the step size. Must be non-negative. A value of 0.5 adds half
///   a step of padding on each end.
///
/// - **round** (boolean, default: false): When true, band positions and widths are rounded
///   to integer pixel values for crisp rendering.
///
/// - **range_offset** (f64, default: 0.0): Additional offset applied to all band positions
///   after computing their base positions. Useful for fine-tuning placement.
///
/// - **clip_padding_lower** (f64, default: 0.0): Pixels left empty at the range start, where the
///   first band sits, so that marks at the outer bands are not clipped. The bands and their outer
///   padding fill the rest of the range. The two paddings must leave part of the range.
///
/// - **clip_padding_upper** (f64, default: 0.0): Pixels left empty at the range end, as for
///   `clip_padding_lower`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandScale;

impl BandScale {
    /// A band scale onto `range` with no domain yet. Scaling needs a domain, which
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
                    ("band".to_string(), 0.0.into()),
                    ("padding_inner".to_string(), 0.0.into()),
                    ("padding_outer".to_string(), 0.0.into()),
                    ("round".to_string(), false.into()),
                    ("range_offset".to_string(), 0.0.into()),
                ]
                .into_iter()
                .collect(),
                context: ScaleContext::default(),
            },
        }
    }

    /// Create a band scale from a point scale
    pub fn from_point_scale(point_scale: &ConfiguredScale) -> ConfiguredScale {
        ConfiguredScale {
            scale_impl: Arc::new(Self),
            config: make_band_config(&point_scale.config),
        }
    }
}

#[typetag::serde(name = "band")]
impl ScaleImpl for BandScale {
    fn scale_type(&self) -> &'static str {
        "band"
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
        fit::fit_discrete(
            config,
            options.categories()?,
            summary,
            "band",
            build_range_values,
        )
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
                OptionDefinition::optional(
                    "band",
                    OptionConstraint::FloatRange { min: 0.0, max: 1.0 }
                ),
                OptionDefinition::optional(
                    "padding_inner",
                    OptionConstraint::FloatRange { min: 0.0, max: 1.0 }
                ),
                OptionDefinition::optional("padding_outer", OptionConstraint::NonNegativeFloat),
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
        // No values take no positions, such as the rows of a chart that has none, whatever the
        // domain.
        if values.is_empty() {
            return Ok(Arc::new(
                arrow::array::Float32Array::from(Vec::<f32>::new()),
            ));
        }
        let range_values = build_range_values(config)?;
        let range_array = Arc::new(Float64Array::from(range_values));
        let ordinal_scale = OrdinalScale;
        let ordinal_config = ScaleConfig {
            domain: config.domain.clone(),
            range: range_array,
            options: HashMap::new(),
            context: config.context.clone(),
        };

        let scaled = ordinal_scale.scale(&ordinal_config, values)?;

        // Band scales return Float32 positions, so cast the ordinal output
        use arrow::compute::kernels::cast;
        use arrow::datatypes::DataType;
        Ok(cast(&scaled, &DataType::Float32)?)
    }

    fn invert_range_interval(
        &self,
        config: &ScaleConfig,
        range: (f64, f64),
    ) -> Result<ArrayRef, AvengerScaleError> {
        let (mut lo, mut hi) = range;

        // Bail if range values are invalid
        if lo.is_nan() || hi.is_nan() {
            return Ok(Arc::new(Float64Array::from(Vec::<f64>::new())));
        }

        // Order range inputs
        if hi < lo {
            std::mem::swap(&mut lo, &mut hi);
        }

        let (range_start, range_stop) = config.numeric_interval_range()?;

        let reverse = range_stop < range_start;
        let (start, stop) = if reverse {
            (range_stop, range_start)
        } else {
            (range_start, range_stop)
        };

        // Bail if outside scale range
        if hi < start || lo > stop {
            return Ok(Arc::new(Float64Array::from(Vec::<f64>::new())));
        }

        // Calculate band positions
        let values = build_range_values(config)?;

        // Binary search for indices
        let mut a = values.partition_point(|&x| x <= lo).saturating_sub(1);
        let b = if (lo - hi).abs() < f64::EPSILON {
            a
        } else {
            values.partition_point(|&x| x <= hi).saturating_sub(1)
        };

        // Increment index if lo is within padding gap
        if lo - values[a] > bandwidth(config)? + 1e-10 {
            a += 1;
        }

        // Handle reverse
        let (a, b) = if reverse {
            let n = values.len() - 1;
            (n - b, n - a)
        } else {
            (a, b)
        };

        if a > b {
            return Ok(Arc::new(Float64Array::from(Vec::<f64>::new())));
        }

        let indices = Arc::new(UInt32Array::from(
            (a..=b).map(|i| i as u32).collect::<Vec<_>>(),
        )) as ArrayRef;

        let domain_values = take::take(&config.domain, &indices, None)?;
        Ok(domain_values)
    }

    fn invert_category(
        &self,
        config: &ScaleConfig,
        position: f64,
    ) -> Result<Option<ArrayRef>, AvengerScaleError> {
        if !position.is_finite() || config.domain.is_empty() {
            return Ok(None);
        }
        let width = bandwidth(config)?;
        let band = (band_starts(config)?.iter())
            .position(|start| (*start..=*start + width).contains(&position));
        Ok(band.map(|band| config.domain.slice(band, 1)))
    }
}

/// The start of the band of each category of the domain, in the order of the domain: the low
/// edge of the band, whatever place in the band the scale's positions take.
pub(crate) fn band_starts(config: &ScaleConfig) -> Result<Vec<f64>, AvengerScaleError> {
    let mut edges = config.clone();
    edges.options.insert("band".to_string(), 0.0.into());
    edges.options.insert("range_offset".to_string(), 0.0.into());
    build_range_values(&edges)
}

pub(crate) fn build_range_values(config: &ScaleConfig) -> Result<Vec<f64>, AvengerScaleError> {
    let n = config.domain.len();

    if n == 0 {
        return Err(AvengerScaleError::EmptyDomain);
    }

    let align = config.option_f64("align", 0.5);
    let band = config.option_f64("band", 0.0);
    let round = config.option_boolean("round", false);
    let range_offset = config.option_f64("range_offset", 0.0);
    let (range_start, range_stop) = config.numeric_interval_range()?;

    if !(0.0..=1.0).contains(&align) || !align.is_finite() {
        return Err(AvengerScaleError::InvalidScalePropertyValue(format!(
            "align is {align} but must be between 0 and 1"
        )));
    }

    if !(0.0..=1.0).contains(&band) || !band.is_finite() {
        return Err(AvengerScaleError::InvalidScalePropertyValue(format!(
            "band is {band} but must be between 0 and 1"
        )));
    }

    if !range_start.is_finite() || !range_stop.is_finite() {
        return Err(AvengerScaleError::InvalidScalePropertyValue(format!(
            "range is ({range_start}, {range_stop}) but both ends must be finite"
        )));
    }

    let (start, stop, reverse) = band_extent(config)?;

    // Inner and outer padding, as fractions of the step
    let (padding_inner, padding_outer) = band_padding(config);

    // Validate computed padding values
    if !(0.0..=1.0).contains(&padding_inner) || !padding_inner.is_finite() {
        return Err(AvengerScaleError::InvalidScalePropertyValue(format!(
            "padding_inner is {padding_inner} but must be between 0 and 1"
        )));
    }

    if padding_outer < 0.0 || !padding_outer.is_finite() {
        return Err(AvengerScaleError::InvalidScalePropertyValue(format!(
            "padding_outer is {padding_outer} but must be non-negative"
        )));
    }

    let span = bandspace(n, Some(padding_inner), Some(padding_outer));
    let step = layout_step(start, stop, span, round);
    let start = layout_start(start, stop, step, n as f64 - padding_inner, align, round);

    // Generate range values
    let range_values: Vec<f64> = (0..n).map(|i| start + step * i as f64).collect::<Vec<_>>();

    // compute band offset
    let band_offset = if band != 0.0 || range_offset != 0.0 {
        bandwidth(config)? * band + range_offset
    } else {
        0.0
    };

    // Create final range values considering reverse and band offset
    let range_values = if reverse {
        range_values.into_iter().rev().collect()
    } else {
        range_values
    }
    .iter()
    .map(|v| v + band_offset)
    .collect::<Vec<_>>();

    // Create ordinal scale and map values
    Ok(range_values)
}

/// Returns the width of each band.
///
/// Calculated from range, domain size, and padding settings.
/// Returns 0 for empty domains.
pub fn bandwidth(config: &ScaleConfig) -> Result<f64, AvengerScaleError> {
    let n = config.domain.len();
    if n == 0 {
        return Ok(0.0);
    }

    let (start, stop, _) = band_extent(config)?;

    // Inner and outer padding, as fractions of the step
    let (padding_inner, padding_outer) = band_padding(config);

    let round = config.option_boolean("round", false);
    let span = bandspace(n, Some(padding_inner), Some(padding_outer));
    let bandwidth = layout_step(start, stop, span, round) * (1.0 - padding_inner);

    if round {
        Ok(bandwidth.round())
    } else {
        Ok(bandwidth)
    }
}

/// The length of the range in steps: the bands and their paddings, so a scale whose step is `s`
/// pixels fills a range `s` times this long, in pixels.
pub fn steps(config: &ScaleConfig) -> f64 {
    let (padding_inner, padding_outer) = band_padding(config);
    bandspace(
        config.domain.len(),
        Some(padding_inner),
        Some(padding_outer),
    )
}

/// Returns the distance between the starts of adjacent bands.
///
/// The step size is calculated based on the range, domain size, and padding settings.
/// Returns 0 if the domain is empty.
pub fn step(config: &ScaleConfig) -> Result<f64, AvengerScaleError> {
    let n = config.domain.len();
    if n == 0 {
        return Ok(0.0);
    }

    let (start, stop, _) = band_extent(config)?;

    // Inner and outer padding, as fractions of the step
    let (padding_inner, padding_outer) = band_padding(config);

    let span = bandspace(n, Some(padding_inner), Some(padding_outer));
    Ok(layout_step(
        start,
        stop,
        span,
        config.option_boolean("round", false),
    ))
}

/// The distance between the starts of adjacent bands when bands and padding spanning `span`
/// steps fill `[start, stop]`, floored to a whole pixel with `round`. A span under one step counts
/// as one.
pub(crate) fn layout_step(start: f64, stop: f64, span: f64, round: bool) -> f64 {
    let step = (stop - start) / 1.0_f64.max(span);
    if round {
        step.floor()
    } else {
        step
    }
}

/// Where the first band starts in `[start, stop]` when the bands and the padding between them
/// span `inner_span` steps: `align` places the space left over, and `round` rounds the start.
pub(crate) fn layout_start(
    start: f64,
    stop: f64,
    step: f64,
    inner_span: f64,
    align: f64,
    round: bool,
) -> f64 {
    let start = start + (stop - start - step * inner_span) * align;
    if round {
        start.round()
    } else {
        start
    }
}

/// Calculates required steps for a band scale based on domain count and padding.
///
/// # Arguments
/// * `count` - Number of domain elements
/// * `padding_inner` - Inner padding [0.0, 1.0], defaults to 0.0
/// * `padding_outer` - Outer padding ≥ 0.0, defaults to 0.0
pub fn bandspace(count: usize, padding_inner: Option<f64>, padding_outer: Option<f64>) -> f64 {
    let padding_inner = padding_inner.unwrap_or(0.0).clamp(0.0, 1.0);
    let padding_outer = padding_outer.unwrap_or(0.0).max(0.0);

    let count = count as f64;
    count - padding_inner + padding_outer * 2.0
}

/// Returns the low and high ends of the range that bands fill, and whether the range runs from
/// high to low. Clip padding insets the range: `clip_padding_lower` at the range start, where
/// the first band sits, and `clip_padding_upper` at the range end.
pub(crate) fn band_extent(config: &ScaleConfig) -> Result<(f64, f64, bool), AvengerScaleError> {
    let (range_start, range_stop) = config.numeric_interval_range()?;
    let reverse = range_stop < range_start;
    let (start, stop) = if reverse {
        (range_stop, range_start)
    } else {
        (range_start, range_stop)
    };
    let padding_lower = config.option_f64("clip_padding_lower", 0.0);
    let padding_upper = config.option_f64("clip_padding_upper", 0.0);
    if padding_lower == 0.0 && padding_upper == 0.0 {
        return Ok((start, stop, reverse));
    }
    if padding_lower + padding_upper >= stop - start {
        return Err(AvengerScaleError::InvalidScalePropertyValue(format!(
            "clip padding of {padding_lower} and {padding_upper} pixels leaves no room in a \
             {}-pixel range",
            stop - start
        )));
    }
    let (low, high) = if reverse {
        (padding_upper, padding_lower)
    } else {
        (padding_lower, padding_upper)
    };
    Ok((start + low, stop - high, reverse))
}

fn band_padding(config: &ScaleConfig) -> (f64, f64) {
    (
        config.option_f64("padding_inner", 0.0),
        config.option_f64("padding_outer", 0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{ArrayRef, AsArray, Float64Array, Int32Array, StringArray};
    use float_cmp::{assert_approx_eq, F32Margin};

    #[test]
    fn test_band_scale_basic() -> Result<(), AvengerScaleError> {
        let domain = StringArray::from(vec!["a", "b", "c"]);
        let scale = BandScale;
        let config = ScaleConfig {
            domain: Arc::new(domain),
            range: Arc::new(Float64Array::from(vec![0.0, 1.0])),
            options: vec![("align".to_string(), 0.5.into())]
                .into_iter()
                .collect(),
            context: ScaleContext::default(),
        };

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "f"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With 3 bands in [0,1] and no padding, expect bands at 0.0, 0.333, 0.667
        assert_approx_eq!(f32, result[0], 0.0); // "a"
        assert_approx_eq!(f32, result[1], 0.3333333); // "b"
        assert_approx_eq!(f32, result[2], 0.3333333); // "b"
        assert_approx_eq!(f32, result[3], 0.6666667); // "c"
        assert!(result[4].is_nan()); // "f"
        assert_approx_eq!(f64, bandwidth(&config)?, 0.3333333, epsilon = 1e-6);
        assert_approx_eq!(f64, step(&config)?, 0.3333333, epsilon = 1e-6);

        Ok(())
    }

    #[test]
    fn test_band_scale_padding() -> Result<(), AvengerScaleError> {
        let scale = BandScale;
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 120.0])),
            options: vec![
                ("padding_inner".to_string(), 0.2.into()),
                ("padding_outer".to_string(), 0.2.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "f"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With padding of 0.2, points should be inset
        assert_approx_eq!(f32, result[0], 7.5); // "a"
        assert_approx_eq!(f32, result[1], 45.0); // "b"
        assert_approx_eq!(f32, result[2], 45.0); // "b"
        assert_approx_eq!(f32, result[3], 82.5); // "c"
        assert!(result[4].is_nan()); // "f"

        assert_approx_eq!(f64, bandwidth(&config)?, 30.0);

        Ok(())
    }

    #[test]
    fn test_band_scale_round() -> Result<(), AvengerScaleError> {
        let domain = StringArray::from(vec!["a", "b", "c"]);
        let scale = BandScale;
        let config = ScaleConfig {
            domain: Arc::new(domain),
            range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
            options: vec![("round".to_string(), true.into())]
                .into_iter()
                .collect(),
            context: ScaleContext::default(),
        };

        let values = Arc::new(StringArray::from(vec!["a", "b", "b", "c", "f"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With rounding, positions are offset by alignment
        assert_eq!(result[0], 1.0); // "a"
        assert_eq!(result[1], 34.0); // "b"
        assert_eq!(result[2], 34.0); // "b"
        assert_eq!(result[3], 67.0); // "c"
        assert!(result[4].is_nan()); // "f"
        assert_eq!(bandwidth(&config)?, 33.0);

        Ok(())
    }

    #[test]
    fn test_band_position() -> Result<(), AvengerScaleError> {
        let scale = BandScale;
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["A", "B", "C"])),
            range: Arc::new(Float64Array::from(vec![0.0, 1.0])),
            options: vec![("band".to_string(), 0.5.into())].into_iter().collect(),
            context: ScaleContext::default(),
        };
        let values = Arc::new(StringArray::from(vec!["A", "B", "C"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);
        let margin = F32Margin {
            epsilon: 0.0001,
            ..Default::default()
        };
        assert_approx_eq!(f32, result[0], 0.166667, margin);
        assert_approx_eq!(f32, result[1], 0.5, margin);
        assert_approx_eq!(f32, result[2], 0.833333, margin);
        Ok(())
    }

    #[test]
    fn test_band_position_offset() -> Result<(), AvengerScaleError> {
        let scale = BandScale;
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["A", "B", "C"])),
            range: Arc::new(Float64Array::from(vec![0.0, 1.0])),
            options: vec![
                ("band".to_string(), 0.5.into()),
                ("range_offset".to_string(), 1.0.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };
        let values = Arc::new(StringArray::from(vec!["A", "B", "C"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        let margin = F32Margin {
            epsilon: 0.0001,
            ..Default::default()
        };
        assert_approx_eq!(f32, result[0], 1.166667, margin);
        assert_approx_eq!(f32, result[1], 1.5, margin);
        assert_approx_eq!(f32, result[2], 1.833333, margin);
        Ok(())
    }

    #[test]
    fn test_band_scale_invert() -> Result<(), AvengerScaleError> {
        let scale = BandScale;
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 120.0])),
            options: vec![
                ("padding_inner".to_string(), 0.2.into()),
                ("padding_outer".to_string(), 0.2.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };

        // Test exact band positions
        let result = scale.invert_range_interval(&config, (7.5, 7.5)).unwrap();
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        assert_eq!(result, vec![Some("a")]);

        let result = scale.invert_range_interval(&config, (45.0, 45.0)).unwrap();
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        assert_eq!(result, vec![Some("b")]);

        // Test position within band
        let result = scale.invert_range_interval(&config, (15.0, 15.0)).unwrap();
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        assert_eq!(result, vec![Some("a")]);

        // Test position in padding (should return None)
        let result = scale.invert_range_interval(&config, (40.0, 40.0)).unwrap();
        assert_eq!(result.len(), 0);

        // Test out of range
        assert!(scale
            .invert_range_interval(&config, (-10.0, -10.0))?
            .is_empty());
        assert!(scale
            .invert_range_interval(&config, (130.0, 130.0))?
            .is_empty());

        Ok(())
    }

    #[test]
    fn test_band_scale_invert_range() -> Result<(), AvengerScaleError> {
        let scale = BandScale;
        let config = ScaleConfig {
            domain: Arc::new(StringArray::from(vec!["a", "b", "c"])),
            range: Arc::new(Float64Array::from(vec![0.0, 120.0])),
            options: vec![
                ("padding_inner".to_string(), 0.2.into()),
                ("padding_outer".to_string(), 0.2.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };

        // Test range covering multiple bands
        let result = scale.invert_range_interval(&config, (7.5, 82.5)).unwrap();
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        assert_eq!(result, vec![Some("a"), Some("b"), Some("c")]);

        // Test partial range
        let result = scale.invert_range_interval(&config, (45.0, 82.5)).unwrap();
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        assert_eq!(result, vec![Some("b"), Some("c")]);

        // Test reversed range (should handle automatically)
        let result = scale.invert_range_interval(&config, (82.5, 45.0)).unwrap();
        let result = result.as_string::<i32>().iter().collect::<Vec<_>>();
        assert_eq!(result, vec![Some("b"), Some("c")]);

        // Test out of range
        assert!(scale
            .invert_range_interval(&config, (-10.0, -5.0))?
            .is_empty());
        assert!(scale
            .invert_range_interval(&config, (130.0, 140.0))?
            .is_empty());

        // Test invalid range (NaN)
        assert!(scale
            .invert_range_interval(&config, (f64::NAN, 50.0))?
            .is_empty());

        Ok(())
    }

    #[test]
    fn test_band_scale_round_various_ranges() -> Result<(), AvengerScaleError> {
        // Test rounding behavior across various ranges to ensure consistency with Vega
        let domain = Arc::new(StringArray::from(vec!["A", "B", "C", "D", "E"]));
        let scale = BandScale;

        // Test with various ranges to check rounding behavior
        let test_cases = vec![
            // (range_start, range_stop, expected_positions, expected_bandwidth)
            (0.0, 300.0, vec![0.0, 60.0, 120.0, 180.0, 240.0], 60.0),
            (0.0, 295.0, vec![0.0, 59.0, 118.0, 177.0, 236.0], 59.0),
            (10.0, 290.0, vec![10.0, 66.0, 122.0, 178.0, 234.0], 56.0),
            (0.0, 100.0, vec![0.0, 20.0, 40.0, 60.0, 80.0], 20.0),
            // With remainder of 2, offset = round(2 * 0.5) = 1
            (0.0, 97.0, vec![1.0, 20.0, 39.0, 58.0, 77.0], 19.0),
        ];

        for (start, stop, expected_positions, expected_bandwidth) in test_cases {
            let config = ScaleConfig {
                domain: domain.clone(),
                range: Arc::new(Float64Array::from(vec![start, stop])),
                options: vec![
                    ("round".to_string(), true.into()),
                    ("align".to_string(), 0.5.into()),
                ]
                .into_iter()
                .collect(),
                context: ScaleContext::default(),
            };

            let values = Arc::new(StringArray::from(vec!["A", "B", "C", "D", "E"])) as ArrayRef;
            let result = scale
                .scale_to_numeric(&config, &values)?
                .as_vec(values.len(), None);

            // Check positions
            for (i, (actual, expected)) in result.iter().zip(expected_positions.iter()).enumerate()
            {
                assert_eq!(
                    *actual, *expected,
                    "Position mismatch at index {} for range [{}, {}]: expected {}, got {}",
                    i, start, stop, expected, actual
                );
            }

            // Check bandwidth
            assert_eq!(
                bandwidth(&config)?,
                expected_bandwidth,
                "Bandwidth mismatch for range [{}, {}]",
                start,
                stop
            );
        }

        Ok(())
    }

    #[test]
    fn test_band_scale_round_with_padding_detailed() -> Result<(), AvengerScaleError> {
        // Test rounding with padding to ensure proper calculation
        let domain = Arc::new(StringArray::from(vec!["A", "B", "C"]));
        let scale = BandScale;

        let config = ScaleConfig {
            domain: domain.clone(),
            range: Arc::new(Float64Array::from(vec![0.0, 300.0])),
            options: vec![
                ("round".to_string(), true.into()),
                ("padding_inner".to_string(), 0.1.into()),
                ("padding_outer".to_string(), 0.1.into()),
                ("align".to_string(), 0.5.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };

        let values = Arc::new(StringArray::from(vec!["A", "B", "C"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With padding, the calculation follows:
        // step = floor(300 / (3 - 0.1 + 0.2)) = floor(96.774) = 96
        // bandwidth = round(96 * 0.9) = round(86.4) = 86
        // start = round(0 + (300 - 96 * 2.9) * 0.5) = round(10.8) = 11

        // Expected positions: [11, 107, 203]
        assert_eq!(result[0], 11.0, "First position should be 11");
        assert_eq!(result[1], 107.0, "Second position should be 107");
        assert_eq!(result[2], 203.0, "Third position should be 203");
        assert_eq!(bandwidth(&config)?, 86.0, "Bandwidth should be 86");
        assert_eq!(step(&config)?, 96.0, "Step should be 96");

        Ok(())
    }

    #[test]
    fn test_band_scale_round_fractional_step() -> Result<(), AvengerScaleError> {
        // Test edge case where step calculation results in fractional value
        let domain = Arc::new(StringArray::from(vec!["A", "B"]));
        let scale = BandScale;

        // Case where step = 101 / 2 = 50.5, which floors to 50
        let config = ScaleConfig {
            domain: domain.clone(),
            range: Arc::new(Float64Array::from(vec![0.0, 101.0])),
            options: vec![("round".to_string(), true.into())]
                .into_iter()
                .collect(),
            context: ScaleContext::default(),
        };

        let values = Arc::new(StringArray::from(vec!["A", "B"])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // With rounding, positions include alignment offset
        assert_eq!(result[0], 1.0, "First position should be 1");
        assert_eq!(result[1], 51.0, "Second position should be 51");
        assert_eq!(bandwidth(&config)?, 50.0, "Bandwidth should be 50");

        Ok(())
    }

    #[test]
    fn test_band_scale_matches_vega_positions() -> Result<(), AvengerScaleError> {
        // Test that positions match Vega exactly for a typical scenario
        let domain = Arc::new(StringArray::from(vec![
            "A", "B", "C", "D", "E", "F", "G", "H",
        ]));
        let scale = BandScale;

        let config = ScaleConfig {
            domain: domain.clone(),
            range: Arc::new(Float64Array::from(vec![0.0, 300.0])),
            options: vec![
                ("round".to_string(), true.into()),
                ("align".to_string(), 0.5.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };

        let values = Arc::new(StringArray::from(vec![
            "A", "B", "C", "D", "E", "F", "G", "H",
        ])) as ArrayRef;
        let result = scale
            .scale_to_numeric(&config, &values)?
            .as_vec(values.len(), None);

        // Vega positions: with step=37, remainder=4, offset=2
        let expected = [2.0, 39.0, 76.0, 113.0, 150.0, 187.0, 224.0, 261.0];

        for i in 0..8 {
            assert_eq!(result[i], expected[i], "Position mismatch at index {}", i);
        }

        assert_eq!(bandwidth(&config)?, 37.0, "Bandwidth should be 37");
        assert_eq!(step(&config)?, 37.0, "Step should be 37");

        Ok(())
    }

    /// Clip padding insets each end of the range by its own amount, starting at the range start,
    /// and outer padding applies inside the inset range.
    #[test]
    fn test_band_clip_padding_insets_each_end() -> Result<(), AvengerScaleError> {
        let domain = Arc::new(StringArray::from(vec!["a", "b"])) as ArrayRef;
        let padded = |range: (f64, f64)| {
            BandScale::configured(domain.clone(), range)
                .with_option("clip_padding_lower", 10.0)
                .with_option("clip_padding_upper", 30.0)
        };

        // The bands fill [10, 70]
        let scale = padded((0.0, 100.0));
        let positions = scale.scale_to_numeric(&domain)?.as_vec(2, None);
        assert_eq!(positions, vec![10.0, 40.0]);
        assert_approx_eq!(f64, bandwidth(&scale.config)?, 30.0);

        // A reversed range starts at 100, so the bands fill [30, 90] from the top
        let scale = padded((100.0, 0.0));
        let positions = scale.scale_to_numeric(&domain)?.as_vec(2, None);
        assert_eq!(positions, vec![60.0, 30.0]);

        // Outer padding of half a step on each side leaves two 20-pixel steps centered in [10, 70]
        let scale = padded((0.0, 100.0)).with_option("padding_outer", 0.5);
        let positions = scale.scale_to_numeric(&domain)?.as_vec(2, None);
        assert_eq!(positions, vec![20.0, 40.0]);

        // Numeric categories are still categories, so normalization keeps the clip padding
        let years = Arc::new(Int32Array::from(vec![2020, 2021])) as ArrayRef;
        let scale = BandScale::configured(years.clone(), (0.0, 100.0))
            .with_option("clip_padding_lower", 10.0)
            .with_option("clip_padding_upper", 30.0);
        assert_eq!(
            scale.scale_to_numeric(&years)?.as_vec(2, None),
            vec![10.0, 40.0]
        );

        // Padding that fills the range is rejected
        let scale = BandScale::configured(domain.clone(), (0.0, 100.0))
            .with_option("clip_padding_lower", 60.0)
            .with_option("clip_padding_upper", 40.0);
        assert!(scale.scale_to_numeric(&domain).is_err());
        Ok(())
    }

    #[test]
    fn test_band_scale_with_clip_padding() -> Result<(), AvengerScaleError> {
        // Test that band scales properly handle clip_padding and consumers can retrieve correct positions
        let domain = Arc::new(StringArray::from(vec!["A", "B", "C", "D", "E"]));
        let range = Arc::new(Float64Array::from(vec![0.0, 500.0]));

        // Test 1: Without clip_padding
        let config_no_clip = ScaleConfig {
            domain: domain.clone(),
            range: range.clone(),
            options: vec![
                ("padding_inner".to_string(), 0.1.into()),
                ("padding_outer".to_string(), 0.0.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };
        let scale = BandScale;
        let values = domain.clone() as ArrayRef;
        let positions = scale.scale_to_numeric(&config_no_clip, &values)?;
        let position_values = positions.as_vec(5, None);
        let bw_no_clip = bandwidth(&config_no_clip)? as f32;
        let step_no_clip = step(&config_no_clip)? as f32;

        // Test 2: With symmetric clip_padding
        let config_symmetric = ScaleConfig {
            domain: domain.clone(),
            range: range.clone(),
            options: vec![
                ("padding_inner".to_string(), 0.1.into()),
                ("padding_outer".to_string(), 0.0.into()),
                ("clip_padding_lower".to_string(), 20.0.into()),
                ("clip_padding_upper".to_string(), 20.0.into()),
            ]
            .into_iter()
            .collect(),
            context: ScaleContext::default(),
        };
        let positions_sym = scale.scale_to_numeric(&config_symmetric, &values)?;
        let position_values_sym = positions_sym.as_vec(5, None);
        let bw_sym = bandwidth(&config_symmetric)? as f32;
        let step_sym = step(&config_symmetric)? as f32;

        // Verify that:
        // 1. Bandwidth and step are reduced when clip_padding is applied
        assert!(bw_sym < bw_no_clip);
        assert!(step_sym < step_no_clip);

        // 2. The first band starts further from the edge
        assert!(position_values_sym[0] > position_values[0]);

        // 3. The last band ends further from the edge
        let last_end_no_clip = position_values[4] + bw_no_clip;
        let last_end_sym = position_values_sym[4] + bw_sym;
        assert!(last_end_sym < last_end_no_clip);

        // 4. With no outer padding, the bands fill the range less 20 pixels at each end
        assert_approx_eq!(f32, position_values_sym[0], 20.0);
        assert_approx_eq!(f32, last_end_sym, 480.0);

        // Test 3: Verify bandwidth() and step() functions return consistent values
        // that can be used by axis generators
        for i in 1..5 {
            // Distance between consecutive band starts should equal step
            let actual_step = position_values_sym[i] - position_values_sym[i - 1];
            assert_approx_eq!(f32, actual_step, step_sym);
        }

        Ok(())
    }
}
