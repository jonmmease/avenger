//! Cartesian scales share a domain. Only plots with the same geometry
//! can also share a configured pixel range.

use std::collections::BTreeMap;

use super::{Inputs, Position, Prepared, Result, ScaleView};
use crate::{
    layout::{self, Lowering},
    EvalWarning,
};
use avenger_chart::{proto::Channel, resolve::Resolved, FitKind};
use avenger_scales::scales::fitting::PixelRange;
use avenger_scales::scales::ConfiguredScale;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DomainSource {
    /// Each axis can fit at its own length.
    Local,
    /// Unequal spans require the same fitted domain on every axis.
    Shared,
    /// A user controls the domain until reset.
    View,
}

/// The shortest usable range represents the group. The usual aligned case
/// needs one configured scale, regardless of the number of layers or plots.
#[derive(Clone)]
pub(super) struct PlotScales {
    pub(super) common: ConfiguredScale,
    local: BTreeMap<usize, ConfiguredScale>,
    source: DomainSource,
}

impl PlotScales {
    pub(super) fn new(common: ConfiguredScale) -> Self {
        Self {
            common,
            local: BTreeMap::new(),
            source: DomainSource::Local,
        }
    }

    pub(super) fn at(&self, plot: usize) -> &ConfiguredScale {
        self.local.get(&plot).unwrap_or(&self.common)
    }

    /// Clearing a view takes effect immediately, before the next draw.
    pub(super) fn home(&self, position: &Position, plot: Option<usize>) -> Option<ConfiguredScale> {
        let local = plot.map_or(&self.common, |plot| self.at(plot));
        if self.source == DomainSource::View {
            let range = self.common.numeric_interval_range().ok()?;
            let fit = position.fitting.at(range).ok()?;
            Some(fit.scale.with_range(local.range().clone()))
        } else {
            // The local scale also owns the clip padding of bands and points.
            Some(local.clone())
        }
    }
}

pub(super) fn cartesian(
    resolved: &Resolved,
    prepared: &Prepared,
    kinds: &[FitKind],
    sizes: &[Option<[f32; 2]>],
    views: &BTreeMap<usize, ScaleView>,
    warnings: &mut Vec<EvalWarning>,
) -> Result<Vec<Option<PlotScales>>> {
    let mut positions = vec![None; resolved.scales.len()];
    for (index, group) in resolved.scales.iter().enumerate() {
        let dimension = match group.channel {
            Channel::X => 0,
            Channel::Y => 1,
            _ => continue,
        };
        let Some(position) = &prepared.positions[index] else {
            continue;
        };
        let fitting = &position.fitting;
        let ranges = group
            .alignments
            .iter()
            .flat_map(|a| &a.plots)
            .filter_map(|&plot| {
                let length = sizes[plot]?[dimension];
                let inset = resolved.tree.plots[plot].inset(group.channel);
                Some((plot, PixelRange::new(length, inset)))
            });
        // A collapsed plot still needs coordinates. It only supplies the
        // fallback fit when none of the visible plots have room for marks.
        let span = |range: PixelRange| range.end - range.start;
        let Some((shortest, range)) = ranges.clone().min_by(|(a, x), (b, y)| {
            (span(*y) > 0.)
                .cmp(&(span(*x) > 0.))
                .then_with(|| span(*x).total_cmp(&span(*y)))
                .then(a.cmp(b))
        }) else {
            continue;
        };
        let held = views.get(&index);
        let common = if let Some(view) = held {
            view.scale
                .clone()
                .with_range_interval(range.directed(fitting.direction()))
        } else {
            let at = fitting.at((range.start, range.end))?;
            if !range.collapsed && !at.marks_fit {
                warnings.push(EvalWarning::Fit {
                    path: resolved.tree.plots[shortest].path.clone(),
                    reason: format!(
                        "the plot is too small along `{}` for the reach of its marks",
                        group.channel.field_name()
                    ),
                });
            }
            at.scale
        };
        let mut scales = PlotScales::new(common);
        if held.is_some() {
            scales.source = DomainSource::View;
        }
        for (plot, local) in ranges {
            if local == range {
                continue;
            }
            let scale = if kinds[index] == FitKind::Categories {
                // Clip padding depends on length even with fixed categories.
                fitting.at((local.start, local.end))?.scale
            } else {
                if held.is_none() && fitting.summary().is_some() && span(local) != span(range) {
                    scales.source = DomainSource::Shared;
                }
                scales
                    .common
                    .clone()
                    .with_range_interval(local.directed(fitting.direction()))
            };
            scales.local.insert(plot, scale);
        }
        positions[index] = Some(scales);
    }
    Ok(positions)
}

/// An axis can fit at its own length unless navigation or a shorter
/// sibling fixes its domain. A changed domain invalidates its measured slabs.
pub(super) fn update_axes(
    inputs: &Inputs,
    prepared: &mut Prepared,
    revision: &mut u64,
    fits: &[Option<PlotScales>],
) -> Result<bool> {
    let resolved = inputs.resolved;
    let mut changed = false;
    for axis in &mut prepared.guides.axes {
        let index = axis.group;
        let Some(position) = &prepared.positions[index] else {
            continue;
        };
        // A previous shared fit estimates the next solve. A cleared
        // navigation view must release its axis before the first solve.
        let view = inputs
            .state
            .views
            .get(&index)
            .map(|v| &v.scale)
            .or_else(|| {
                let fit = fits.get(index)?.as_ref()?;
                (fit.source == DomainSource::Shared).then_some(&fit.common)
            });
        if axis.view.as_deref() == view.map(|scale| scale.domain().as_ref()) {
            continue;
        }
        let group = &resolved.scales[index];
        let plot = group.alignments[axis.alignment].plots[0];
        let inset = resolved.tree.plots[plot].inset(group.channel);
        let fitting = position.fitting.clone().with_inset(inset);
        *revision += 1;
        axis.set_view(view, &fitting, *revision, inputs.engine)?;
        changed = true;
    }
    if changed {
        prepared.lowered = layout::lower(&Lowering {
            tree: inputs.tree,
            floors: &inputs.state.floors,
            grids: &prepared.grids,
            labels: &prepared.labels,
            engine: inputs.engine,
            chart: inputs.chart,
            resolved,
            guides: &prepared.guides,
            geo_plots: &prepared.geo_plots,
            widgets: &prepared.widgets,
            nodes: inputs.nodes,
            styles: inputs.styles,
            natural: &prepared.natural,
            identities: inputs.identities,
        })?;
    }
    Ok(changed)
}
