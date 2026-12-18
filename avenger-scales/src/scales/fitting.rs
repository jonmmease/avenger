//! Scales whose domains fit the extent of their range.
//!
//! A [`FittingScale`] holds a configured scale, the [`Direction`] of its range, and, for a domain
//! that follows the data, the summary and the options that the domain fits. [`FittingScale::at`]
//! sets the range across an extent in that direction and fits the domain there, so an axis that a
//! layout measures at several lengths, and the marks that the plot draws at its final length, all
//! see the domain of their own length.
//!
//! ```
//! use avenger_scales::scales::domain_summary::{DomainOptions, Extents, IntervalOptions};
//! use avenger_scales::scales::fitting::{Direction, FittingScale};
//! use avenger_scales::scales::linear::LinearScale;
//! use std::sync::Arc;
//!
//! // Points at 0 and 10 that reach 5 px on each side.
//! let scale = LinearScale::unfitted((0.0, 1.0));
//! let values: arrow::array::ArrayRef = Arc::new(arrow::array::Float64Array::from(vec![0.0, 10.0]));
//! let summary = scale.summarize(&values, Extents::Constant { lower: 5.0, upper: 5.0 }).unwrap();
//! let fitting = FittingScale::new(scale, summary, DomainOptions::Interval(IntervalOptions::default()));
//! let narrow = fitting.at((0.0, 100.0)).unwrap().scale.numeric_interval_domain().unwrap();
//! let wide = fitting.at((0.0, 400.0)).unwrap().scale.numeric_interval_domain().unwrap();
//! // A longer range needs less room in data units for the same pixels.
//! assert!(narrow.0 < wide.0 && wide.1 < narrow.1);
//! // A y scale that runs up the plot starts its domain at the high end of the extent.
//! let up = fitting.with_direction(Direction::Reverse).at((0.0, 100.0)).unwrap().scale;
//! assert_eq!(up.numeric_interval_range().unwrap(), (100.0, 0.0));
//! ```

use crate::error::AvengerScaleError;
use crate::scales::domain_summary::{DomainFitError, DomainOptions, DomainSummary};
use crate::scales::ConfiguredScale;

/// Which end of an extent the start of a fitting scale's domain lies at.
///
/// The direction is relative to the extent, not to the screen. The positions of a Cartesian plot
/// are pixels from its top-left corner, so a y scale that runs up the plot is
/// [`Reverse`](Direction::Reverse).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Direction {
    /// The low end: a rightward x, a downward y, a clockwise theta, an outward radius.
    #[default]
    Forward,
    /// The high end: an upward y, a counterclockwise theta, an inward radius.
    Reverse,
}

/// The usable interval along a screen axis, before scale direction.
/// A positive inset that leaves no room collapses to the midpoint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelRange {
    pub start: f64,
    pub end: f64,
    pub collapsed: bool,
}

impl PixelRange {
    /// Inset a screen length equally from both ends.
    pub fn new(length: f32, inset: f32) -> Self {
        let length = f64::from(length);
        let start = f64::from(inset).min(length * 0.5);
        Self {
            start,
            end: length - start,
            collapsed: inset > 0.0 && start * 2.0 >= length,
        }
    }

    /// Apply the scale direction after reserving the margins.
    pub fn directed(self, direction: Direction) -> (f64, f64) {
        match direction {
            Direction::Forward => (self.start, self.end),
            Direction::Reverse => (self.end, self.start),
        }
    }
}

/// A scale whose domain fits the extent of its range, or keeps its configured domain.
#[derive(Debug, Clone)]
pub struct FittingScale {
    /// The scale as configured. Only [`FittingScale::at`] sets its range.
    scale: ConfiguredScale,
    direction: Direction,
    inset: f32,
    /// The summary that the domain fits, with its options, or `None` for a configured domain.
    fit: Option<(DomainSummary, DomainOptions)>,
}

/// A [`FittingScale`] at one extent.
#[derive(Debug, Clone)]
pub struct ScaleAt {
    /// The scale with its range set across the extent and its domain fitted there.
    pub scale: ConfiguredScale,
    /// Whether every mark fits inside the range. When no domain keeps the marks inside, the
    /// domain covers the values without room for the marks, and this is false.
    pub marks_fit: bool,
}

impl FittingScale {
    /// A [`Forward`](Direction::Forward) scale whose domain fits `summary` with `options` at each
    /// extent. The order of `scale`'s range has no effect.
    pub fn new(scale: ConfiguredScale, summary: DomainSummary, options: DomainOptions) -> Self {
        Self {
            scale,
            direction: Direction::Forward,
            inset: 0.,
            fit: Some((summary, options)),
        }
    }

    /// Reserve pixels at both ends of a screen axis. Abstract extents passed
    /// to `at` for domain inference are deliberately unaffected.
    pub fn with_inset(self, inset: f32) -> Self {
        Self { inset, ..self }
    }

    /// Space in pixels reserved at each end of the axis.
    pub fn inset(&self) -> f32 {
        self.inset
    }

    /// Usable pixels in an axis of the given length, before direction.
    pub fn pixel_range(&self, length: f32) -> PixelRange {
        PixelRange::new(length, self.inset)
    }

    /// Fit to a screen length, accounting for both end margins.
    pub fn at_pixels(&self, length: f32) -> Result<ScaleAt, AvengerScaleError> {
        let range = self.pixel_range(length);
        self.at((range.start, range.end))
    }

    /// Hold a view's domain while preserving the axis direction and inset.
    pub fn with_view(&self, view: &ConfiguredScale) -> Self {
        Self {
            scale: view.clone(),
            fit: None,
            ..*self
        }
    }

    /// This scale with `direction`.
    pub fn with_direction(self, direction: Direction) -> Self {
        Self { direction, ..self }
    }

    /// Which end of an extent the start of the domain lies at.
    pub fn direction(&self) -> Direction {
        self.direction
    }

    /// The scale as configured, before an extent sets its range. The order of its range does not
    /// orient a fit, which [`direction`](Self::direction) does.
    pub fn scale(&self) -> &ConfiguredScale {
        &self.scale
    }

    /// The summary that the domain fits, or `None` for a scale that keeps its configured domain.
    pub fn summary(&self) -> Option<&DomainSummary> {
        self.fit.as_ref().map(|(summary, _)| summary)
    }

    /// The scale with its range across `extent`, whose ends can come in either order, from the
    /// low end to the high end for a [`Forward`](Direction::Forward) scale and from the high end to
    /// the low end for a [`Reverse`](Direction::Reverse) scale. A scale with a summary fits its
    /// domain, or the clip padding of a band or point scale, to that range. An extent without
    /// length, such as the plot of a chart that its guides leave no room, has no room for the
    /// marks, so the domain fits the values alone and the marks do not fit.
    pub fn at(&self, extent: (f64, f64)) -> Result<ScaleAt, AvengerScaleError> {
        let (low, high) = (extent.0.min(extent.1), extent.0.max(extent.1));
        let range = match self.direction {
            Direction::Forward => (low, high),
            Direction::Reverse => (high, low),
        };
        let scale = self.scale.clone().with_range_interval(range);
        let Some((summary, options)) = &self.fit else {
            return Ok(ScaleAt {
                scale,
                marks_fit: true,
            });
        };
        // Without the marks' extents, any length fits the same domain, so a unit range fits it.
        let length = high - low;
        if length.is_nan() || length <= 0.0 {
            let unit = (scale.clone().with_range_interval((0.0, 1.0)))
                .fit_domain(options, &summary.without_extents())?;
            return Ok(ScaleAt {
                scale: unit.with_range_interval(range),
                marks_fit: false,
            });
        }
        match scale.clone().fit_domain(options, summary) {
            Ok(scale) => Ok(ScaleAt {
                scale,
                marks_fit: true,
            }),
            Err(AvengerScaleError::DomainFit(DomainFitError::Infeasible(_))) => Ok(ScaleAt {
                scale: scale.fit_domain(options, &summary.without_extents())?,
                marks_fit: false,
            }),
            Err(error) => Err(error),
        }
    }
}

/// A scale that keeps its configured domain at every extent, in the direction of its range:
/// [`Reverse`](Direction::Reverse) when the range decreases, and
/// [`Forward`](Direction::Forward) otherwise, including for a range that is not numeric.
impl From<ConfiguredScale> for FittingScale {
    fn from(scale: ConfiguredScale) -> Self {
        let direction = match scale.numeric_interval_range() {
            Ok((start, end)) if end < start => Direction::Reverse,
            _ => Direction::Forward,
        };
        Self {
            scale,
            direction,
            inset: 0.,
            fit: None,
        }
    }
}

/// A copy of `scale` that keeps its configured domain at every extent, in the direction of its
/// range.
impl From<&ConfiguredScale> for FittingScale {
    fn from(scale: &ConfiguredScale) -> Self {
        scale.clone().into()
    }
}
