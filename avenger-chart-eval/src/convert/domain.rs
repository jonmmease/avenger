//! Where the domains of scales come from: explicit values, the producer's summaries, the data of
//! the layers, or the values of a selection, and how a summary or a data domain fits by the fit
//! fields of its scale. The domain of a widget fits by the same fit fields.

use std::collections::BTreeMap;

use arrow::{
    array::ArrayRef,
    compute::{cast, concat, kernels::cmp::lt},
};
use avenger_chart::{
    proto::{self, scale, selection_domain, CategorySort, Channel},
    resolve::{scale_channel, ScaleGroup},
    Chart, FitKind,
};
use avenger_scales::scales::domain_summary::{
    CategoryOptions, CategoryOrder, DomainOptions, DomainPin, DomainSummary, IntervalOptions,
};
use avenger_selection::SelectionState;

use super::selection::{domain_values, has_channel, SelectionValues};
use crate::{EvalError, EvalWarning};

type Result<T> = std::result::Result<T, EvalError>;

/// The warnings of the selection domains of `groups` whose selections in `states` have clauses
/// and none of them gives a range or a set through the domain's channel, so the domain takes its
/// fallback, as an initial clause written without its channel does.
pub(crate) fn selection_warnings(
    groups: &[ScaleGroup],
    states: &BTreeMap<String, SelectionState>,
) -> Vec<EvalWarning> {
    let mut warnings = Vec::new();
    for group in groups {
        let Some(scale::Domain::Selection(selection)) = &group.spec.domain else {
            continue;
        };
        let Some(state) = states.get(&selection.selection) else {
            continue;
        };
        let channel = Channel::try_from(selection.channel).unwrap_or_default();
        if state.clauses.is_empty() || has_channel(state, channel) {
            continue;
        }
        warnings.push(EvalWarning::Domain {
            path: format!("the {} scale", group.channel.field_name()),
            reason: format!(
                "the clauses of `{}` give no range or set through `{}`, so the domain of `{}` \
                 takes its fallback",
                selection.selection,
                channel.field_name(),
                group.channel.field_name()
            ),
        });
    }
    warnings
}

/// The `zero` and the `nice` that the interval fit of a scale takes where its spec leaves them
/// absent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FitDefaults {
    pub(crate) zero: bool,
    pub(crate) nice: Option<f64>,
}

impl FitDefaults {
    /// The tick count of nice ends when a fit gives none: the default nice ends of `x` and `y`,
    /// and `nice: true`.
    pub(crate) const NICE: f64 = 10.0;
}

/// Where a scale's domain comes from at one evaluation.
#[derive(Clone, Debug)]
pub(crate) enum DomainSource {
    /// A domain that the scale keeps at every size, from the spec or a selection, whose plot clips
    /// its marks.
    Explicit(ArrayRef),
    /// The producer's summaries, merged with the summaries of the data of the members of the group
    /// that `data` marks, one flag for each member, and the end of a selection's ranges that the
    /// fit pins when the ranges leave the other end open.
    Inferred {
        summaries: Vec<DomainSummary>,
        data: Vec<bool>,
        pin: Option<DomainPin<ArrayRef>>,
    },
}

/// The explicit domain `explicit` with the end that `pin` gives, in the type of `explicit`. An end
/// past the other end closes the domain at the pin, so the domain never runs backward.
fn pinned_explicit(explicit: &ArrayRef, pin: &DomainPin<ArrayRef>) -> Result<ArrayRef> {
    let (first, last) = (explicit.slice(0, 1), explicit.slice(explicit.len() - 1, 1));
    let typed = |end: &ArrayRef| cast(end, explicit.data_type());
    let (low, high) = match pin {
        DomainPin::Low(low) => {
            let low = typed(low)?;
            match lt(&last, &low)?.value(0) {
                true => (low.clone(), low),
                false => (low, last),
            }
        }
        DomainPin::High(high) => {
            let high = typed(high)?;
            match lt(&high, &first)?.value(0) {
                true => (high.clone(), high),
                false => (first, high),
            }
        }
        DomainPin::Mid(_) => unreachable!("a selection pins an end"),
    };
    Ok(concat(&[low.as_ref(), high.as_ref()])?)
}

/// The source of the domain of `group` at the selection states `states`.
pub(crate) fn source(
    chart: &Chart,
    group: &ScaleGroup,
    states: &BTreeMap<String, SelectionState>,
) -> Result<DomainSource> {
    let members = group.members.len();
    let inferred = || DomainSource::Inferred {
        summaries: (group.members.iter())
            // The second channel of a pair shares its first's summary.
            .filter(|member| scale_channel(member.channel) == member.channel)
            .filter_map(|member| member.summary.as_ref())
            .map(|summary| summary_of(chart, summary))
            .collect(),
        data: group
            .members
            .iter()
            .map(|member| member.summary.is_none())
            .collect(),
        pin: None,
    };
    Ok(match &group.spec.domain {
        Some(scale::Domain::Explicit(values)) => {
            DomainSource::Explicit(chart.list_elements(values))
        }
        Some(scale::Domain::Selection(selection)) => {
            let fallback = match &selection.fallback {
                Some(selection_domain::Fallback::Explicit(values)) => {
                    DomainSource::Explicit(chart.list_elements(values))
                }
                Some(selection_domain::Fallback::Summary(summary)) => DomainSource::Inferred {
                    summaries: vec![summary_of(chart, summary)],
                    data: vec![false; members],
                    pin: None,
                },
                // An unset fallback is the data domain.
                None => DomainSource::Inferred {
                    summaries: Vec::new(),
                    data: vec![true; members],
                    pin: None,
                },
            };
            let channel = Channel::try_from(selection.channel).unwrap_or_default();
            let values = match states.get(&selection.selection) {
                Some(state) => domain_values(state, channel)?,
                None => None,
            };
            match values {
                Some(SelectionValues::Set(values)) => DomainSource::Explicit(values),
                Some(SelectionValues::Range {
                    low: Some(low),
                    high: Some(high),
                }) => DomainSource::Explicit(concat(&[low.as_ref(), high.as_ref()])?),
                // A union of ranges open at opposite ends bounds neither end, so the
                // fallback gives both, as it does without a selection.
                Some(SelectionValues::Range {
                    low: None,
                    high: None,
                }) => fallback,
                // Ranges that leave one end open pin the other, and the fallback gives the
                // open end.
                Some(SelectionValues::Range { low, high }) => {
                    let pin = match (low, high) {
                        (Some(low), _) => DomainPin::Low(low),
                        (None, Some(high)) => DomainPin::High(high),
                        (None, None) => unreachable!("a range open at both ends falls back"),
                    };
                    match fallback {
                        DomainSource::Explicit(explicit) => {
                            DomainSource::Explicit(pinned_explicit(&explicit, &pin)?)
                        }
                        DomainSource::Inferred {
                            summaries, data, ..
                        } => DomainSource::Inferred {
                            summaries,
                            data,
                            pin: Some(pin),
                        },
                    }
                }
                None => fallback,
            }
        }
        Some(scale::Domain::Summary(_)) | None => inferred(),
    })
}

/// The producer's summary that `value` refers to, with the categories of a summary of lumps as
/// their keys, as the scale takes them.
fn summary_of(chart: &Chart, value: &proto::ValueRef) -> DomainSummary {
    crate::lumps::keyed_summary(raw_summary(chart, value))
}

/// The producer's summary that `value` refers to, as the producer gives it.
pub(crate) fn raw_summary(chart: &Chart, value: &proto::ValueRef) -> DomainSummary {
    DomainSummary::from_arrow(chart.value(value).as_ref(), 0)
        .expect("a valid chart's summary has the layout of its scale")
}

/// How a summary or a data domain of a scale or of a widget fits: the options of avenger-scales,
/// and the order of the spec's `sort`.
#[derive(Clone, Debug)]
pub(crate) struct Fit {
    pub(crate) options: DomainOptions,
    /// The order that the spec's `sort` gives, or `None` for the default order of the domain's
    /// kind.
    pub(crate) spec_order: Option<SpecOrder>,
}

/// The order of the categories that a spec's `sort` gives.
#[derive(Clone, Debug)]
pub(crate) enum SpecOrder {
    /// The categories of the data, ascending or descending, as the fit's options sort them.
    Sort(CategorySort),
    /// A preferred order: the listed categories that the domain holds come first, in the list's
    /// order, before the other categories, ascending. Listed categories without data are not in
    /// the domain, so the fit sorts ascending and then moves them.
    Preferred(ArrayRef),
}

impl Fit {
    /// This fit pinned at `pin`, a selection's end, in place of a pin of the spec: an interval fit
    /// pins, and a category fit keeps its options.
    pub(crate) fn pinned(mut self, pin: Option<DomainPin<ArrayRef>>) -> Self {
        if let (Some(pin), DomainOptions::Interval(options)) = (pin, &mut self.options) {
            options.pin = Some(pin);
        }
        self
    }

    /// Whether the fit pins a value, so the domain can exclude data and its plot clips.
    pub(crate) fn pins(&self) -> bool {
        matches!(&self.options, DomainOptions::Interval(options) if options.pin.is_some())
    }

    /// A fitted discrete domain in the preferred order, or `domain` without one.
    pub(crate) fn order(&self, domain: ArrayRef) -> Result<ArrayRef> {
        let Some(SpecOrder::Preferred(preferred)) = &self.spec_order else {
            return Ok(domain);
        };
        let keys = |values: &ArrayRef| -> Result<Vec<Vec<u8>>> {
            let converter = arrow::row::RowConverter::new(vec![arrow::row::SortField::new(
                values.data_type().clone(),
            )])?;
            let rows = converter.convert_columns(std::slice::from_ref(values))?;
            Ok(rows.iter().map(|row| row.as_ref().to_vec()).collect())
        };
        let preferred = arrow::compute::cast(preferred, domain.data_type())?;
        let (domain_keys, preferred_keys) = (keys(&domain)?, keys(&preferred)?);
        let mut indices: Vec<u32> = Vec::with_capacity(domain.len());
        for key in &preferred_keys {
            if let Some(index) = domain_keys.iter().position(|known| known == key) {
                if !indices.contains(&(index as u32)) {
                    indices.push(index as u32);
                }
            }
        }
        let first = indices.clone();
        indices.extend((0..domain.len() as u32).filter(|index| !first.contains(index)));
        Ok(arrow::compute::take(
            &domain,
            &arrow::array::UInt32Array::from(indices),
            None,
        )?)
    }
}

/// The fit fields of a scale or of the domain of a widget, which say how a summary or a data domain
/// fits: `zero`, `nice`, `pin`, and `domain_empty` fit an interval, and `sort` fits categories.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FitFields {
    pub(crate) zero: Option<bool>,
    pub(crate) nice: Option<Nice>,
    pub(crate) pin: Option<proto::DomainPin>,
    pub(crate) domain_empty: Option<proto::ValueRef>,
    pub(crate) sort: Option<Sort>,
}

/// The `nice` of the fit fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Nice {
    /// Whether the domain has nice ends, at the default count.
    Enabled(bool),
    /// The count of the values that nice ends round to.
    Count(f64),
}

/// The `sort` of the fit fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sort {
    /// The categories of the data, ascending or descending.
    Direction(CategorySort),
    /// A list of the categories that come first, in its order.
    Preferred(proto::ValueRef),
}

impl From<&proto::Scale> for FitFields {
    fn from(spec: &proto::Scale) -> Self {
        Self {
            zero: spec.zero,
            nice: spec.nice.map(|nice| match nice {
                scale::Nice::Enabled(enabled) => Nice::Enabled(enabled),
                scale::Nice::NiceCount(count) => Nice::Count(count),
            }),
            pin: spec.pin,
            domain_empty: spec.domain_empty,
            sort: spec.sort.map(|sort| match sort {
                scale::Sort::Direction(sort) => {
                    Sort::Direction(CategorySort::try_from(sort).unwrap_or_default())
                }
                scale::Sort::Preferred(preferred) => Sort::Preferred(preferred),
            }),
        }
    }
}

impl From<&proto::WidgetSummaryDomain> for FitFields {
    fn from(summary: &proto::WidgetSummaryDomain) -> Self {
        use proto::widget_summary_domain as domain;
        Self {
            zero: summary.zero,
            nice: summary.nice.map(|nice| match nice {
                domain::Nice::Enabled(enabled) => Nice::Enabled(enabled),
                domain::Nice::NiceCount(count) => Nice::Count(count),
            }),
            pin: summary.pin,
            domain_empty: summary.domain_empty,
            sort: summary.sort.map(|sort| match sort {
                domain::Sort::Direction(sort) => {
                    Sort::Direction(CategorySort::try_from(sort).unwrap_or_default())
                }
                domain::Sort::Preferred(preferred) => Sort::Preferred(preferred),
            }),
        }
    }
}

impl From<&proto::WidgetDataDomain> for FitFields {
    fn from(data: &proto::WidgetDataDomain) -> Self {
        use proto::widget_data_domain as domain;
        Self {
            zero: data.zero,
            nice: data.nice.map(|nice| match nice {
                domain::Nice::Enabled(enabled) => Nice::Enabled(enabled),
                domain::Nice::NiceCount(count) => Nice::Count(count),
            }),
            pin: data.pin,
            domain_empty: data.domain_empty,
            sort: data.sort.map(|sort| match sort {
                domain::Sort::Direction(sort) => {
                    Sort::Direction(CategorySort::try_from(sort).unwrap_or_default())
                }
                domain::Sort::Preferred(preferred) => Sort::Preferred(preferred),
            }),
        }
    }
}

impl FitFields {
    /// Whether a field that fits an interval is set.
    fn fits_interval(&self) -> bool {
        self.zero.is_some()
            || self.nice.is_some()
            || self.pin.is_some()
            || self.domain_empty.is_some()
    }

    /// The fit of an interval by these fields, with `defaults` where they leave `zero` and `nice`
    /// absent.
    pub(crate) fn interval(&self, chart: &Chart, defaults: FitDefaults) -> Fit {
        Fit {
            options: DomainOptions::Interval(interval_options(chart, self, defaults)),
            spec_order: None,
        }
    }

    /// The fit of categories by these fields.
    pub(crate) fn categories(&self, chart: &Chart) -> Fit {
        let (options, spec_order) = category_options(chart, self);
        Fit {
            options: DomainOptions::Categories(options),
            spec_order,
        }
    }
}

/// The fit of a summary or a data domain of `spec`, or of a selection domain's fallback: the
/// options of `kind`, the kind of fit of its type, with the fit fields of the spec.
pub(crate) fn domain_options(
    chart: &Chart,
    spec: &proto::Scale,
    kind: FitKind,
    defaults: FitDefaults,
) -> Fit {
    let fields = FitFields::from(spec);
    // The fit fields that the spec sets decide the kind of a custom scale's fit, and the kind of
    // its type otherwise, since a valid spec sets the fields of its type's kind.
    match kind {
        FitKind::Sample => Fit {
            options: DomainOptions::Sample,
            spec_order: None,
        },
        _ if fields.sort.is_some() || (kind == FitKind::Categories && !fields.fits_interval()) => {
            fields.categories(chart)
        }
        _ => fields.interval(chart, defaults),
    }
}

fn interval_options(chart: &Chart, fit: &FitFields, defaults: FitDefaults) -> IntervalOptions {
    let value = |value: &proto::ValueRef| chart.value(value).clone();
    // A pinned end holds, so a pinned fit takes no default zero.
    let zero = defaults.zero && fit.pin.is_none();
    IntervalOptions {
        zero: fit.zero.unwrap_or(zero),
        nice: match fit.nice {
            None => defaults.nice,
            Some(Nice::Enabled(nice)) => nice.then_some(FitDefaults::NICE),
            Some(Nice::Count(count)) => Some(count),
        },
        empty: (fit.domain_empty.as_ref()).map(|empty| chart.list_elements(empty)),
        pin: fit.pin.as_ref().map(|pin| {
            let pinned = value(pin.value.as_ref().expect("a valid pin has a value"));
            match pin.position() {
                proto::PinPosition::Low | proto::PinPosition::Unspecified => DomainPin::Low(pinned),
                proto::PinPosition::Mid => DomainPin::Mid(pinned),
                proto::PinPosition::High => DomainPin::High(pinned),
            }
        }),
    }
}

/// The category options of the sort of `fit`, and its preferred categories, which the fit moves
/// first after it sorts the categories ascending.
fn category_options(chart: &Chart, fit: &FitFields) -> (CategoryOptions, Option<SpecOrder>) {
    let spec_order = match &fit.sort {
        Some(Sort::Direction(sort)) => Some(SpecOrder::Sort(*sort)),
        Some(Sort::Preferred(preferred)) => {
            Some(SpecOrder::Preferred(chart.list_elements(preferred)))
        }
        None => None,
    };
    let order = match &spec_order {
        Some(SpecOrder::Sort(CategorySort::Descending)) => CategoryOrder::Descending,
        _ => CategoryOrder::Ascending,
    };
    (CategoryOptions { order }, spec_order)
}
