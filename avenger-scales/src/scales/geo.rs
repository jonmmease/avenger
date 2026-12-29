//! Orthogonal geographic scales for unrotated cylindrical projections.
//!
//! These scales expose the separable 1D longitude and latitude transforms of Web Mercator,
//! Miller, and Cylindrical Equal-Area projections in degrees, matching `avenger-geo`'s formulas
//! without pulling geographic geometry dependencies into `avenger-scales`.

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::sync::Arc;

use arrow::{
    array::{ArrayRef, AsArray, Float32Array, Float64Array},
    compute::{kernels::cast, unary},
    datatypes::{DataType, Float64Type},
};
use avenger_common::{
    types::{LinearScaleAdjustment, WrapAdjustment},
    value::{ScalarOrArray, ScalarOrArrayValue},
};
use lazy_static::lazy_static;
use serde::{Deserialize, Serialize};

use super::domain_summary::{fit, DomainOptions, DomainSummary, Extents, NiceStep};
use super::no_domain;
use super::{
    ConfiguredScale, DomainKind, OptionConstraint, OptionDefinition, ScaleConfig, ScaleContext,
    ScaleImpl,
};
use crate::{array, color_interpolator::scale_numeric_to_color, error::AvengerScaleError};

/// Maximum latitude (in degrees) inside Web Mercator's world square (`y = ±π`).
/// Equals `(2.0 * PI.exp().atan() - FRAC_PI_2).to_degrees()`.
pub const MERCATOR_MAX_LAT: f64 = 85.051_128_779_806_6;

/// Wrap a longitude delta (in degrees) into `[-180, 180]`, matching `avenger-geo`'s
/// `wrap_lambda` rule (half-turns round up so `-180` and `+180` are preserved).
pub fn wrap_degrees(delta: f64) -> f64 {
    if delta.abs() > 180.0 {
        delta - (delta / 360.0 + 0.5).floor() * 360.0
    } else {
        delta
    }
}

fn lat_option_definitions() -> &'static [OptionDefinition] {
    lazy_static! {
        static ref DEFINITIONS: Vec<OptionDefinition> = vec![
            OptionDefinition::optional("clamp", OptionConstraint::Boolean),
            OptionDefinition::optional("range_offset", OptionConstraint::Float),
            OptionDefinition::optional("round", OptionConstraint::Boolean),
            OptionDefinition::optional("default", OptionConstraint::Float),
        ];
    }
    &DEFINITIONS
}

fn default_lat_options() -> std::collections::HashMap<String, crate::scalar::Scalar> {
    vec![
        ("clamp".to_string(), false.into()),
        ("range_offset".to_string(), 0.0.into()),
        ("round".to_string(), false.into()),
    ]
    .into_iter()
    .collect()
}

fn check_affine_options(
    from_config: &ScaleConfig,
    to_config: &ScaleConfig,
) -> Result<(), AvengerScaleError> {
    if from_config.option_boolean("clamp", false) || to_config.option_boolean("clamp", false) {
        return Err(AvengerScaleError::ScaleOperationNotSupported(
            "adjust with clamp enabled".to_string(),
        ));
    }
    if from_config.option_boolean("round", false) || to_config.option_boolean("round", false) {
        return Err(AvengerScaleError::ScaleOperationNotSupported(
            "adjust with round enabled".to_string(),
        ));
    }
    Ok(())
}

fn affine_adjust(
    t_from_start: f64,
    t_from_end: f64,
    from_config: &ScaleConfig,
    t_to_start: f64,
    t_to_end: f64,
    to_config: &ScaleConfig,
) -> Result<LinearScaleAdjustment, AvengerScaleError> {
    let (from_range_start, from_range_end) = from_config.numeric_interval_range()?;
    let (to_range_start, to_range_end) = to_config.numeric_interval_range()?;
    let from_origin = from_range_start + from_config.option_f64("range_offset", 0.0);
    let to_origin = to_range_start + to_config.option_f64("range_offset", 0.0);

    let from_span = t_from_end - t_from_start;
    let to_span = t_to_end - t_to_start;
    if from_span == 0.0 || to_span == 0.0 || !from_span.is_finite() || !to_span.is_finite() {
        return Err(AvengerScaleError::ScaleOperationNotSupported(
            "adjust with zero-span domain".to_string(),
        ));
    }
    let from_slope = (from_range_end - from_range_start) / from_span;
    let to_slope = (to_range_end - to_range_start) / to_span;
    if from_slope == 0.0 || !from_slope.is_finite() || !to_slope.is_finite() {
        return Err(AvengerScaleError::ScaleOperationNotSupported(
            "adjust with degenerate slope".to_string(),
        ));
    }
    let scale = to_slope / from_slope;
    let offset = to_origin + to_slope * (t_from_start - t_to_start) - scale * from_origin;
    if !scale.is_finite() || !offset.is_finite() {
        return Err(AvengerScaleError::ScaleOperationNotSupported(
            "adjust produced non-finite transform".to_string(),
        ));
    }
    Ok(LinearScaleAdjustment {
        scale: scale as f32,
        offset: offset as f32,
    })
}

/// Shared monotone 1D latitude transform used by cylindrical latitude scales.
trait LatTransform: ScaleImpl {
    fn forward(lat_deg: f64) -> f64;
    fn inverse(proj_y: f64) -> f64;
    fn max_lat() -> f64;
    fn default_domain() -> (f64, f64);
}

fn summarize_lat<T: LatTransform>(
    values: &ArrayRef,
    extents: Extents,
) -> Result<DomainSummary, AvengerScaleError> {
    let values = cast(values, &DataType::Float64)?;
    let max_lat = T::max_lat();
    // Summarize raw degrees (filtering beyond `max_lat`) so strictly monotone cylindrical
    // projections preserve exact domain endpoints without `forward`/`inverse` round-trip drift.
    let filtered = values
        .as_primitive::<Float64Type>()
        .unary::<_, Float64Type>(|lat| {
            if !lat.is_finite() || lat.abs() > max_lat {
                f64::NAN
            } else {
                lat
            }
        });
    fit::interval_summary(&filtered, extents)
}

fn fit_domain_lat<T: LatTransform>(
    scale: &T,
    config: &ScaleConfig,
    options: &DomainOptions,
    summary: &DomainSummary,
) -> Result<ScaleConfig, AvengerScaleError> {
    let options = options.interval()?;
    fit::fit_continuous(
        config,
        options,
        summary,
        fit::IntervalFit {
            nice: options.nice.map(NiceStep::Auto),
            zero: options.zero.then_some(0.0),
            pin: fit::coordinate_pin(options, |values| {
                scale.summarize(config, values, Extents::None)
            })?,
            single_value_span: fit::linear_single_value_span,
        },
        |lat| lat,
        T::default_domain(),
    )
}

fn scale_lat<T: LatTransform>(
    scale: &T,
    config: &ScaleConfig,
    values: &ArrayRef,
) -> Result<ArrayRef, AvengerScaleError> {
    if config.color_range().is_ok() {
        return scale_numeric_to_color(scale, config, values);
    }
    let (range_start, range_end) = config.numeric_interval_range()?;
    let (domain_start, domain_end) = config.numeric_interval_domain()?;
    let t_start = T::forward(domain_start);
    let t_end = T::forward(domain_end);
    let t_span = t_end - t_start;
    if t_span == 0.0
        || range_start == range_end
        || !t_span.is_finite()
        || range_start.is_nan()
        || range_end.is_nan()
    {
        return Ok(Arc::new(Float32Array::from(vec![
            range_start as f32;
            values.len()
        ])));
    }

    let range_offset = config.option_f64("range_offset", 0.0);
    let clamp = config.option_boolean("clamp", false);
    let round = config.option_boolean("round", false);

    let array = cast(values, &DataType::Float64)?;
    let array = array.as_primitive::<Float64Type>();
    let slope = (range_end - range_start) / t_span;
    let origin = range_start + range_offset;
    let (range_min, range_max) = if range_start <= range_end {
        (range_start, range_end)
    } else {
        (range_end, range_start)
    };

    let scaled: Float32Array = match (clamp, round) {
        (true, true) => unary(array, |v| {
            (origin + slope * (T::forward(v) - t_start))
                .clamp(range_min, range_max)
                .round() as f32
        }),
        (true, false) => unary(array, |v| {
            (origin + slope * (T::forward(v) - t_start)).clamp(range_min, range_max) as f32
        }),
        (false, true) => unary(array, |v| {
            (origin + slope * (T::forward(v) - t_start)).round() as f32
        }),
        (false, false) => unary(array, |v| (origin + slope * (T::forward(v) - t_start)) as f32),
    };
    Ok(Arc::new(scaled))
}

fn invert_lat_from_numeric<T: LatTransform>(
    config: &ScaleConfig,
    values: &ArrayRef,
) -> Result<ScalarOrArray<f64>, AvengerScaleError> {
    let (range_start, range_end) = config.numeric_interval_range()?;
    let (domain_start, domain_end) = config.numeric_interval_domain()?;
    let range_offset = config.option_f64("range_offset", 0.0);
    let clamp = config.option_boolean("clamp", false);

    let t_start = T::forward(domain_start);
    let t_end = T::forward(domain_end);
    let t_span = t_end - t_start;
    if t_span == 0.0
        || range_start == range_end
        || !t_span.is_finite()
        || range_start.is_nan()
        || range_end.is_nan()
    {
        return Ok(ScalarOrArray::new_array(vec![domain_start; values.len()]));
    }

    let array = cast(values, &DataType::Float64)?;
    let array = array.as_primitive::<Float64Type>();
    let inv_slope = t_span / (range_end - range_start);
    let (range_min, range_max) = if range_start <= range_end {
        (range_start, range_end)
    } else {
        (range_end, range_start)
    };

    Ok(ScalarOrArray::new_array(
        array
            .values()
            .iter()
            .map(|&v| {
                let p = if clamp {
                    (v - range_offset).clamp(range_min, range_max)
                } else {
                    v - range_offset
                };
                T::inverse(t_start + inv_slope * (p - range_start))
            })
            .collect(),
    ))
}

fn invert_lat<T: LatTransform>(
    config: &ScaleConfig,
    values: &ArrayRef,
) -> Result<ArrayRef, AvengerScaleError> {
    let float_values = cast(values, &DataType::Float64)?;
    let result = invert_lat_from_numeric::<T>(config, &float_values)?;
    match result.value() {
        ScalarOrArrayValue::Scalar(s) => {
            Ok(Arc::new(Float64Array::from(vec![*s; values.len()])) as ArrayRef)
        }
        ScalarOrArrayValue::Array(arr) => {
            Ok(Arc::new(Float64Array::from(arr.as_ref().clone())) as ArrayRef)
        }
    }
}

fn pan_lat<T: LatTransform>(
    config: &ScaleConfig,
    delta: f64,
) -> Result<ScaleConfig, AvengerScaleError> {
    let (domain_start, domain_end) = config.numeric_interval_domain()?;
    let t_start = T::forward(domain_start);
    let t_end = T::forward(domain_end);
    let t_max = T::forward(T::max_lat());
    let t_min = T::forward(-T::max_lat());
    let t_delta = (t_end - t_start) * delta;
    let new_start = T::inverse((t_start - t_delta).clamp(t_min, t_max));
    let new_end = T::inverse((t_end - t_delta).clamp(t_min, t_max));
    Ok(ScaleConfig {
        domain: Arc::new(Float64Array::from(vec![new_start, new_end])),
        ..config.clone()
    })
}

fn zoom_lat<T: LatTransform>(
    config: &ScaleConfig,
    anchor: f64,
    scale_factor: f64,
) -> Result<ScaleConfig, AvengerScaleError> {
    let (domain_start, domain_end) = config.numeric_interval_domain()?;
    let t_start = T::forward(domain_start);
    let t_end = T::forward(domain_end);
    let t_max = T::forward(T::max_lat());
    let t_min = T::forward(-T::max_lat());
    let t_anchor = t_start + anchor * (t_end - t_start);
    let new_start = T::inverse((t_anchor + (t_start - t_anchor) * scale_factor).clamp(t_min, t_max));
    let new_end = T::inverse((t_anchor + (t_end - t_anchor) * scale_factor).clamp(t_min, t_max));
    Ok(ScaleConfig {
        domain: Arc::new(Float64Array::from(vec![new_start, new_end])),
        ..config.clone()
    })
}

fn adjust_lat<T: LatTransform>(
    from_config: &ScaleConfig,
    to_config: &ScaleConfig,
) -> Result<LinearScaleAdjustment, AvengerScaleError> {
    check_affine_options(from_config, to_config)?;
    let (from_start, from_end) = from_config.numeric_interval_domain()?;
    let (to_start, to_end) = to_config.numeric_interval_domain()?;
    affine_adjust(
        T::forward(from_start),
        T::forward(from_end),
        from_config,
        T::forward(to_start),
        T::forward(to_end),
        to_config,
    )
}

fn ticks_lat(config: &ScaleConfig, count: Option<f64>) -> Result<ArrayRef, AvengerScaleError> {
    let (domain_start, domain_end) = config.numeric_interval_domain()?;
    Ok(array::tick_array(array::ticks(
        domain_start,
        domain_end,
        count.unwrap_or(10.0),
    )))
}

macro_rules! impl_lat_scale {
    ($name:ident, $scale_type:literal, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Serialize, Deserialize)]
        pub struct $name;

        impl $name {
            /// An unfitted scale onto `range`.
            pub fn unfitted(range: (f64, f64)) -> ConfiguredScale {
                Self::configured(Self::default_domain(), range).with_domain(no_domain())
            }

            pub fn configured(domain: (f64, f64), range: (f64, f64)) -> ConfiguredScale {
                ConfiguredScale {
                    scale_impl: Arc::new(Self),
                    config: ScaleConfig {
                        domain: Arc::new(Float64Array::from(vec![domain.0, domain.1])),
                        range: Arc::new(Float64Array::from(vec![range.0, range.1])),
                        options: default_lat_options(),
                        context: ScaleContext::default(),
                    },
                }
            }
        }

        #[typetag::serde(name = $scale_type)]
        impl ScaleImpl for $name {
            fn scale_type(&self) -> &'static str {
                $scale_type
            }

            fn summarize(
                &self,
                _config: &ScaleConfig,
                values: &ArrayRef,
                extents: Extents,
            ) -> Result<DomainSummary, AvengerScaleError> {
                summarize_lat::<Self>(values, extents)
            }

            fn fit_domain(
                &self,
                config: &ScaleConfig,
                options: &DomainOptions,
                summary: &DomainSummary,
            ) -> Result<ScaleConfig, AvengerScaleError> {
                fit_domain_lat(self, config, options, summary)
            }

            fn domain_kind(&self) -> DomainKind {
                DomainKind::Numeric
            }

            fn output_type(&self, range_type: &DataType) -> Result<DataType, AvengerScaleError> {
                super::color_or_numeric_output_type(self.scale_type(), range_type)
            }

            fn option_definitions(&self) -> &[OptionDefinition] {
                lat_option_definitions()
            }

            fn scale(
                &self,
                config: &ScaleConfig,
                values: &ArrayRef,
            ) -> Result<ArrayRef, AvengerScaleError> {
                scale_lat(self, config, values)
            }

            fn invert(
                &self,
                config: &ScaleConfig,
                values: &ArrayRef,
            ) -> Result<ArrayRef, AvengerScaleError> {
                invert_lat::<Self>(config, values)
            }

            fn invert_from_numeric(
                &self,
                config: &ScaleConfig,
                values: &ArrayRef,
            ) -> Result<ScalarOrArray<f64>, AvengerScaleError> {
                invert_lat_from_numeric::<Self>(config, values)
            }

            fn ticks(
                &self,
                config: &ScaleConfig,
                count: Option<f64>,
            ) -> Result<ArrayRef, AvengerScaleError> {
                ticks_lat(config, count)
            }

            fn pan(
                &self,
                config: &ScaleConfig,
                delta: f64,
            ) -> Result<ScaleConfig, AvengerScaleError> {
                pan_lat::<Self>(config, delta)
            }

            fn zoom(
                &self,
                config: &ScaleConfig,
                anchor: f64,
                scale_factor: f64,
            ) -> Result<ScaleConfig, AvengerScaleError> {
                zoom_lat::<Self>(config, anchor, scale_factor)
            }

            fn adjust(
                &self,
                from_config: &ScaleConfig,
                to_config: &ScaleConfig,
            ) -> Result<LinearScaleAdjustment, AvengerScaleError> {
                adjust_lat::<Self>(from_config, to_config)
            }
        }
    };
}

impl_lat_scale!(
    MercatorLatScale,
    "mercator_lat",
    "Web Mercator latitude scale mapping degrees in `(-90, 90)` through `ln(tan(π/4 + φ/2))`."
);

impl LatTransform for MercatorLatScale {
    fn forward(lat_deg: f64) -> f64 {
        if !lat_deg.is_finite() || lat_deg.abs() >= 90.0 {
            f64::NAN
        } else {
            (FRAC_PI_4 + 0.5 * lat_deg.to_radians()).tan().ln()
        }
    }

    fn inverse(proj_y: f64) -> f64 {
        (2.0 * proj_y.exp().atan() - FRAC_PI_2).to_degrees()
    }

    fn max_lat() -> f64 {
        MERCATOR_MAX_LAT
    }

    fn default_domain() -> (f64, f64) {
        (-MERCATOR_MAX_LAT, MERCATOR_MAX_LAT)
    }
}

impl_lat_scale!(
    MillerLatScale,
    "miller_lat",
    "Miller cylindrical latitude scale mapping degrees in `[-90, 90]` through `1.25 * ln(tan(π/4 + 0.4 * φ))`."
);

impl LatTransform for MillerLatScale {
    fn forward(lat_deg: f64) -> f64 {
        if !lat_deg.is_finite() || lat_deg.abs() > 90.0 {
            f64::NAN
        } else {
            1.25 * (FRAC_PI_4 + 0.4 * lat_deg.to_radians()).tan().ln()
        }
    }

    fn inverse(proj_y: f64) -> f64 {
        (2.5 * (0.8 * proj_y).exp().atan() - 0.625 * PI).to_degrees()
    }

    fn max_lat() -> f64 {
        90.0
    }

    fn default_domain() -> (f64, f64) {
        (-90.0, 90.0)
    }
}

impl_lat_scale!(
    SinLatScale,
    "sin_lat",
    "Cylindrical equal-area latitude scale mapping degrees in `[-90, 90]` through `sin(φ)`."
);

impl LatTransform for SinLatScale {
    fn forward(lat_deg: f64) -> f64 {
        if !lat_deg.is_finite() || lat_deg.abs() > 90.0 {
            f64::NAN
        } else {
            lat_deg.to_radians().sin()
        }
    }

    fn inverse(proj_y: f64) -> f64 {
        proj_y.clamp(-1.0, 1.0).asin().to_degrees()
    }

    fn max_lat() -> f64 {
        90.0
    }

    fn default_domain() -> (f64, f64) {
        (-90.0, 90.0)
    }
}

/// Cyclic wrapped longitude scale for unrotated cylindrical geo projections.
///
/// Input longitudes wrap into `[wrap_center - 180, wrap_center + 180]` (matching
/// `avenger-geo`'s antimeridian cut at `wrap_center = -rotate[0]`) before mapping linearly
/// onto the output range.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LongitudeScale;

fn effective_wrap_center(config: &ScaleConfig, domain_start: f64, domain_end: f64) -> f64 {
    if config.options.contains_key("wrap_center") {
        let center = config.option_f64("wrap_center", 0.0);
        if center.is_finite() {
            return center;
        }
    }
    0.5 * (domain_start + domain_end)
}

impl LongitudeScale {
    /// An unfitted longitude scale onto `range`.
    pub fn unfitted(range: (f64, f64)) -> ConfiguredScale {
        Self::configured((-180.0, 180.0), range).with_domain(no_domain())
    }

    pub fn configured(domain: (f64, f64), range: (f64, f64)) -> ConfiguredScale {
        Self::configured_wrapped(domain, range, 0.0)
    }

    pub fn configured_wrapped(
        domain: (f64, f64),
        range: (f64, f64),
        wrap_center: f64,
    ) -> ConfiguredScale {
        let mut options = default_lat_options();
        options.insert("wrap_center".to_string(), wrap_center.into());
        ConfiguredScale {
            scale_impl: Arc::new(Self),
            config: ScaleConfig {
                domain: Arc::new(Float64Array::from(vec![domain.0, domain.1])),
                range: Arc::new(Float64Array::from(vec![range.0, range.1])),
                options,
                context: ScaleContext::default(),
            },
        }
    }

    /// Compute an affine adjustment and optional periodic wrap transform from `from` to `to`.
    ///
    /// When `wrap_center` matches, no wrap adjustment is returned (`None`) and the affine
    /// transform is exact. When `wrap_center` changes (e.g. during `PanMode::Longitude` panning),
    /// the returned [`WrapAdjustment`] re-wraps adjusted pixel positions about the new central
    /// meridian.
    pub fn adjust_wrapped(
        from: &ConfiguredScale,
        to: &ConfiguredScale,
    ) -> Result<(LinearScaleAdjustment, Option<WrapAdjustment>), AvengerScaleError> {
        if from.scale_impl.scale_type() != "longitude" || to.scale_impl.scale_type() != "longitude"
        {
            return Err(AvengerScaleError::ScaleOperationNotSupported(format!(
                "adjust_wrapped between {} and {}",
                from.scale_impl.scale_type(),
                to.scale_impl.scale_type()
            )));
        }
        check_affine_options(&from.config, &to.config)?;
        let (from_start, from_end) = from.config.numeric_interval_domain()?;
        let (to_start, to_end) = to.config.numeric_interval_domain()?;
        let adj = affine_adjust(from_start, from_end, &from.config, to_start, to_end, &to.config)?;

        let from_center = effective_wrap_center(&from.config, from_start, from_end);
        let to_center = effective_wrap_center(&to.config, to_start, to_end);
        if from_center == to_center {
            return Ok((adj, None));
        }

        let (to_range_start, to_range_end) = to.config.numeric_interval_range()?;
        let to_origin = to_range_start + to.config.option_f64("range_offset", 0.0);
        let to_slope = (to_range_end - to_range_start) / (to_end - to_start);
        let wrap_center_px = to_origin + to_slope * (to_center - to_start);
        let wrap_period_px = (to_slope * 360.0).abs();
        if !wrap_center_px.is_finite() || !wrap_period_px.is_finite() || wrap_period_px <= 0.0 {
            return Err(AvengerScaleError::ScaleOperationNotSupported(
                "adjust_wrapped produced invalid wrap transform".to_string(),
            ));
        }
        Ok((
            adj,
            Some(WrapAdjustment {
                center: wrap_center_px as f32,
                period: wrap_period_px as f32,
            }),
        ))
    }
}

#[typetag::serde(name = "longitude")]
impl ScaleImpl for LongitudeScale {
    fn scale_type(&self) -> &'static str {
        "longitude"
    }

    fn summarize(
        &self,
        _config: &ScaleConfig,
        values: &ArrayRef,
        extents: Extents,
    ) -> Result<DomainSummary, AvengerScaleError> {
        let values = cast(values, &DataType::Float64)?;
        fit::interval_summary(values.as_primitive::<Float64Type>(), extents)
    }

    fn fit_domain(
        &self,
        config: &ScaleConfig,
        options: &DomainOptions,
        summary: &DomainSummary,
    ) -> Result<ScaleConfig, AvengerScaleError> {
        let options = options.interval()?;
        fit::fit_continuous(
            config,
            options,
            summary,
            fit::IntervalFit {
                nice: options.nice.map(NiceStep::Auto),
                zero: options.zero.then_some(0.0),
                pin: fit::coordinate_pin(options, |values| {
                    self.summarize(config, values, Extents::None)
                })?,
                single_value_span: fit::linear_single_value_span,
            },
            |v| v,
            (-180.0, 180.0),
        )
    }

    fn domain_kind(&self) -> DomainKind {
        DomainKind::Numeric
    }

    fn output_type(&self, range_type: &DataType) -> Result<DataType, AvengerScaleError> {
        super::color_or_numeric_output_type(self.scale_type(), range_type)
    }

    fn option_definitions(&self) -> &[OptionDefinition] {
        lazy_static! {
            static ref DEFINITIONS: Vec<OptionDefinition> = vec![
                OptionDefinition::optional("wrap_center", OptionConstraint::Float),
                OptionDefinition::optional("clamp", OptionConstraint::Boolean),
                OptionDefinition::optional("range_offset", OptionConstraint::Float),
                OptionDefinition::optional("round", OptionConstraint::Boolean),
                OptionDefinition::optional("default", OptionConstraint::Float),
            ];
        }
        &DEFINITIONS
    }

    fn scale(
        &self,
        config: &ScaleConfig,
        values: &ArrayRef,
    ) -> Result<ArrayRef, AvengerScaleError> {
        if config.color_range().is_ok() {
            return scale_numeric_to_color(self, config, values);
        }
        let (range_start, range_end) = config.numeric_interval_range()?;
        let (domain_start, domain_end) = config.numeric_interval_domain()?;
        if domain_start == domain_end
            || range_start == range_end
            || domain_start.is_nan()
            || domain_end.is_nan()
            || range_start.is_nan()
            || range_end.is_nan()
        {
            return Ok(Arc::new(Float32Array::from(vec![
                range_start as f32;
                values.len()
            ])));
        }

        let wrap_center = effective_wrap_center(config, domain_start, domain_end);
        let range_offset = config.option_f64("range_offset", 0.0);
        let clamp = config.option_boolean("clamp", false);
        let round = config.option_boolean("round", false);

        let array = cast(values, &DataType::Float64)?;
        let array = array.as_primitive::<Float64Type>();
        let slope = (range_end - range_start) / (domain_end - domain_start);
        let origin = range_start + range_offset;
        let (range_min, range_max) = if range_start <= range_end {
            (range_start, range_end)
        } else {
            (range_end, range_start)
        };

        let map = |v: f64| {
            let wrapped = wrap_center + wrap_degrees(v - wrap_center);
            origin + slope * (wrapped - domain_start)
        };

        let scaled: Float32Array = match (clamp, round) {
            (true, true) => unary(array, |v| map(v).clamp(range_min, range_max).round() as f32),
            (true, false) => unary(array, |v| map(v).clamp(range_min, range_max) as f32),
            (false, true) => unary(array, |v| map(v).round() as f32),
            (false, false) => unary(array, |v| map(v) as f32),
        };
        Ok(Arc::new(scaled))
    }

    fn invert(
        &self,
        config: &ScaleConfig,
        values: &ArrayRef,
    ) -> Result<ArrayRef, AvengerScaleError> {
        let float_values = cast(values, &DataType::Float64)?;
        let result = self.invert_from_numeric(config, &float_values)?;
        match result.value() {
            ScalarOrArrayValue::Scalar(s) => {
                Ok(Arc::new(Float64Array::from(vec![*s; values.len()])) as ArrayRef)
            }
            ScalarOrArrayValue::Array(arr) => {
                Ok(Arc::new(Float64Array::from(arr.as_ref().clone())) as ArrayRef)
            }
        }
    }

    fn invert_from_numeric(
        &self,
        config: &ScaleConfig,
        values: &ArrayRef,
    ) -> Result<ScalarOrArray<f64>, AvengerScaleError> {
        let (range_start, range_end) = config.numeric_interval_range()?;
        let (domain_start, domain_end) = config.numeric_interval_domain()?;
        let range_offset = config.option_f64("range_offset", 0.0);
        let clamp = config.option_boolean("clamp", false);

        if domain_start == domain_end
            || range_start == range_end
            || domain_start.is_nan()
            || domain_end.is_nan()
            || range_start.is_nan()
            || range_end.is_nan()
        {
            return Ok(ScalarOrArray::new_array(vec![
                wrap_degrees(domain_start);
                values.len()
            ]));
        }

        let array = cast(values, &DataType::Float64)?;
        let array = array.as_primitive::<Float64Type>();
        let inv_slope = (domain_end - domain_start) / (range_end - range_start);
        let (range_min, range_max) = if range_start <= range_end {
            (range_start, range_end)
        } else {
            (range_end, range_start)
        };

        Ok(ScalarOrArray::new_array(
            array
                .values()
                .iter()
                .map(|&v| {
                    let p = if clamp {
                        (v - range_offset).clamp(range_min, range_max)
                    } else {
                        v - range_offset
                    };
                    wrap_degrees(domain_start + inv_slope * (p - range_start))
                })
                .collect(),
        ))
    }

    fn ticks(
        &self,
        config: &ScaleConfig,
        count: Option<f64>,
    ) -> Result<ArrayRef, AvengerScaleError> {
        ticks_lat(config, count)
    }

    fn pan(&self, config: &ScaleConfig, delta: f64) -> Result<ScaleConfig, AvengerScaleError> {
        let (domain_start, domain_end) = config.numeric_interval_domain()?;
        let domain_delta = (domain_end - domain_start) * delta;
        Ok(ScaleConfig {
            domain: Arc::new(Float64Array::from(vec![
                domain_start - domain_delta,
                domain_end - domain_delta,
            ])),
            ..config.clone()
        })
    }

    fn zoom(
        &self,
        config: &ScaleConfig,
        anchor: f64,
        scale_factor: f64,
    ) -> Result<ScaleConfig, AvengerScaleError> {
        let (domain_start, domain_end) = config.numeric_interval_domain()?;
        let domain_anchor = domain_start + anchor * (domain_end - domain_start);
        let new_start = domain_anchor + (domain_start - domain_anchor) * scale_factor;
        let new_end = domain_anchor + (domain_end - domain_anchor) * scale_factor;
        Ok(ScaleConfig {
            domain: Arc::new(Float64Array::from(vec![new_start, new_end])),
            ..config.clone()
        })
    }

    fn adjust(
        &self,
        from_config: &ScaleConfig,
        to_config: &ScaleConfig,
    ) -> Result<LinearScaleAdjustment, AvengerScaleError> {
        check_affine_options(from_config, to_config)?;
        let (from_start, from_end) = from_config.numeric_interval_domain()?;
        let (to_start, to_end) = to_config.numeric_interval_domain()?;
        let from_center = effective_wrap_center(from_config, from_start, from_end);
        let to_center = effective_wrap_center(to_config, to_start, to_end);
        if from_center != to_center {
            return Err(AvengerScaleError::ScaleOperationNotSupported(
                "adjust across different wrap_center".to_string(),
            ));
        }
        affine_adjust(from_start, from_end, from_config, to_start, to_end, to_config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::datatypes::Float32Type;

    fn assert_close(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() <= eps, "expected {a} ≈ {b} (eps={eps})");
    }

    #[test]
    fn mercator_max_lat_matches_pi() {
        let exact = (2.0 * PI.exp().atan() - FRAC_PI_2).to_degrees();
        assert_close(MERCATOR_MAX_LAT, exact, 1e-12);
        assert_close(MercatorLatScale::forward(MERCATOR_MAX_LAT), PI, 1e-9);
        assert_close(MercatorLatScale::forward(-MERCATOR_MAX_LAT), -PI, 1e-9);
        assert!(MercatorLatScale::forward(90.0).is_nan());
        assert!(MercatorLatScale::forward(-90.0).is_nan());
    }

    #[test]
    fn latitude_scales_round_trip_and_adjust_match_rescale() {
        let lats: ArrayRef = Arc::new(Float64Array::from(vec![
            -75.0, -45.0, -10.0, 0.0, 15.0, 42.5, 70.0,
        ]));

        let pairs = [
            (
                MercatorLatScale::configured((80.0, -60.0), (0.0, 500.0)),
                MercatorLatScale::configured((65.0, 10.0), (40.0, 480.0))
                    .with_option("range_offset", 5.0),
            ),
            (
                MillerLatScale::configured((85.0, -85.0), (0.0, 400.0)),
                MillerLatScale::configured((60.0, -30.0), (20.0, 420.0))
                    .with_option("range_offset", -3.0),
            ),
            (
                SinLatScale::configured((90.0, -90.0), (0.0, 300.0)),
                SinLatScale::configured((50.0, -20.0), (10.0, 310.0))
                    .with_option("range_offset", 2.5),
            ),
        ];

        for (from, to) in pairs {
            let scaled = from.scale(&lats).unwrap();
            let scaled_f64: ArrayRef = Arc::new(Float64Array::from(
                scaled
                    .as_primitive::<Float32Type>()
                    .values()
                    .iter()
                    .map(|&v| f64::from(v))
                    .collect::<Vec<_>>(),
            ));
            let back = from.invert(&scaled_f64).unwrap();
            for i in 0..lats.len() {
                assert_close(
                    back.as_primitive::<Float64Type>().value(i),
                    lats.as_primitive::<Float64Type>().value(i),
                    1e-3,
                );
            }

            let adj = from.adjust(&to).unwrap();
            let expected = to.scale(&lats).unwrap();
            for i in 0..lats.len() {
                let p0 = scaled.as_primitive::<Float32Type>().value(i);
                let p1 = expected.as_primitive::<Float32Type>().value(i);
                assert_close(f64::from(adj.scale * p0 + adj.offset), f64::from(p1), 1e-3);
            }

            // Guards reject clamp, round, zero-span domains, and mismatched scale types.
            assert!(from
                .clone()
                .with_option("clamp", true)
                .adjust(&to)
                .is_err());
            assert!(from
                .adjust(&to.clone().with_option("round", true))
                .is_err());
        }

        assert!(MercatorLatScale::configured((10.0, 10.0), (0.0, 100.0))
            .adjust(&MercatorLatScale::configured((0.0, 10.0), (0.0, 100.0)))
            .is_err());
        assert!(MercatorLatScale::configured((0.0, 50.0), (0.0, 100.0))
            .adjust(&MillerLatScale::configured((0.0, 50.0), (0.0, 100.0)))
            .is_err());
    }

    #[test]
    fn longitude_scale_wraps_and_adjust_wrapped_matches_across_antimeridian() {
        let lons: ArrayRef = Arc::new(Float64Array::from(vec![
            -179.5, -140.0, -74.0, 0.0, 45.0, 139.7, 179.5,
        ]));

        let from = LongitudeScale::configured_wrapped((-180.0, 180.0), (0.0, 720.0), 0.0);
        let to_same = LongitudeScale::configured_wrapped((-90.0, 90.0), (0.0, 720.0), 0.0);
        let (adj_same, wrap_same) = LongitudeScale::adjust_wrapped(&from, &to_same).unwrap();
        assert!(wrap_same.is_none());
        let p0 = from.scale(&lons).unwrap();
        let p1_same = to_same.scale(&lons).unwrap();
        for i in 0..lons.len() {
            let actual = adj_same.scale * p0.as_primitive::<Float32Type>().value(i) + adj_same.offset;
            assert_close(
                f64::from(actual),
                f64::from(p1_same.as_primitive::<Float32Type>().value(i)),
                1e-3,
            );
        }

        // Shift wrap_center across the antimeridian (rotate[0] = 100 -> wrap_center = -100, and 180).
        for wrap_center in [-100.0, 180.0, 120.0] {
            let to = LongitudeScale::configured_wrapped(
                (wrap_center - 140.0, wrap_center + 140.0),
                (0.0, 720.0),
                wrap_center,
            );
            assert!(from.adjust(&to).is_err());
            let (adj, wrap) = LongitudeScale::adjust_wrapped(&from, &to).unwrap();
            let wrap = wrap.expect("changed wrap_center returns WrapAdjustment");
            let expected = to.scale(&lons).unwrap();
            for i in 0..lons.len() {
                let raw = adj.scale * p0.as_primitive::<Float32Type>().value(i) + adj.offset;
                let actual = wrap.apply(raw);
                let exp = expected.as_primitive::<Float32Type>().value(i);
                assert_close(f64::from(actual), f64::from(exp), 1e-2);
            }

            // Inversion wraps back to [-180, 180].
            let exp_f64: ArrayRef = Arc::new(Float64Array::from(
                expected
                    .as_primitive::<Float32Type>()
                    .values()
                    .iter()
                    .map(|&v| f64::from(v))
                    .collect::<Vec<_>>(),
            ));
            let back = to.invert(&exp_f64).unwrap();
            for i in 0..lons.len() {
                let got = back.as_primitive::<Float64Type>().value(i);
                assert!((-180.0..=180.0).contains(&got));
                let orig = lons.as_primitive::<Float64Type>().value(i);
                assert_close(wrap_degrees(got - orig), 0.0, 1e-3);
            }
        }
    }

    #[test]
    fn pan_and_zoom_keep_latitude_bounds_and_wrap_center() {
        let merc = MercatorLatScale::configured((60.0, -60.0), (0.0, 400.0));
        let panned = merc.clone().pan(10.0).unwrap();
        let (d0, d1) = panned.numeric_interval_domain().unwrap();
        assert!(d0 <= MERCATOR_MAX_LAT && d1 >= -MERCATOR_MAX_LAT);

        let zoomed = merc.zoom(0.5, 0.5).unwrap();
        let (z0, z1) = zoomed.numeric_interval_domain().unwrap();
        assert!(z0 < 60.0 && z1 > -60.0);

        let lon = LongitudeScale::configured_wrapped((-100.0, 100.0), (0.0, 400.0), -100.0);
        let lon_pan = lon.pan(0.25).unwrap();
        assert_eq!(lon_pan.config.option_f64("wrap_center", 0.0), -100.0);
    }

    #[test]
    fn longitude_scale_without_explicit_wrap_center_centers_on_domain_midpoint() {
        let scale = ConfiguredScale {
            scale_impl: Arc::new(LongitudeScale),
            config: ScaleConfig {
                domain: Arc::new(Float64Array::from(vec![140.0, 220.0])),
                range: Arc::new(Float64Array::from(vec![0.0, 80.0])),
                options: std::collections::HashMap::new(),
                context: ScaleContext::default(),
            },
        };
        let lons: ArrayRef = Arc::new(Float64Array::from(vec![175.0, -175.0]));
        let scaled = scale.scale(&lons).unwrap();
        let vals = scaled.as_primitive::<Float32Type>().values();
        // Domain midpoint is 180.0 -> range midpoint is 40.0; 175 -> 35, -175 (wraps to 185) -> 45.
        assert_close(f64::from(vals[0]), 35.0, 1e-4);
        assert_close(f64::from(vals[1]), 45.0, 1e-4);
    }

    #[test]
    fn mercator_summarize_ignores_polar_latitudes_beyond_max_lat() {
        let merc = MercatorLatScale::unfitted((0.0, 400.0));
        let lats: ArrayRef = Arc::new(Float64Array::from(vec![-89.0, -40.0, 40.0, 89.0]));
        let summary = merc
            .scale_impl
            .summarize(&merc.config, &lats, Extents::None)
            .unwrap();
        let fitted = merc
            .scale_impl
            .fit_domain(
                &merc.config,
                &DomainOptions::Interval(super::super::domain_summary::IntervalOptions {
                    zero: false,
                    nice: None,
                    ..Default::default()
                }),
                &summary,
            )
            .unwrap();
        let (d0, d1) = fitted.numeric_interval_domain().unwrap();
        assert_close(d0, -40.0, 1e-4);
        assert_close(d1, 40.0, 1e-4);
        assert!(d0.abs() <= MERCATOR_MAX_LAT && d1.abs() <= MERCATOR_MAX_LAT);
    }
}
