//! The app tools that serve the navigations and the tooltips that plots and layers declare.

use std::sync::Arc;

use arrow::{
    array::{Array, ArrayRef, AsArray, Float64Array},
    datatypes::{DataType, Float64Type},
};
#[cfg(feature = "geo")]
use avenger_app_tools::navigation::KeyedGeoPanZoom;
use avenger_app_tools::{
    navigation::KeyedPanZoom,
    tooltips::{FieldValues, InstanceTarget, TooltipAnchor, TooltipField, TooltipStyle, Tooltips},
};
use avenger_chart::{
    proto::{self, tool, Channel, NearestMetric},
    resolve::Identity,
    CoordKind,
};
use avenger_chart_eval::ScaleNavigation;
#[cfg(feature = "geo")]
use avenger_chart_eval::{ProjectionNavigation, ProjectionView};
use avenger_eventstream::stream::Rebuild;
#[cfg(feature = "geo")]
use avenger_geo::PanMode;
use avenger_geometry::query::Metric;
use avenger_layout::Rect;
use avenger_scales::scales::ConfiguredScale;
use avenger_selection::Condition;
use avenger_style::ColorScheme;

use crate::{
    state::{ChartAppState, ChartChange},
    CHART_SCENE, TOOLTIP_SCENE,
};

/// The label of a channel in the conditions that the app writes, such as `x`.
pub(crate) fn label(channel: Channel) -> Option<String> {
    Some(channel.field_name().to_string())
}

/// The tool of navigation, which pans and zooms the scales of the navigated channels of each plot
/// that declares a `Navigate`, through the plot's projection, keyed by the plot's identity. The x
/// and y of the tool are the plot's first and second positional dimensions. A scale whose domain
/// reads a selection has no view, so its navigation moves the selection: the plot's range of the
/// column that the channel records. A double click drops the views of the plot's scales, so they
/// fit again at each size, and the plot's ranges of the selections.
pub(crate) fn navigation() -> KeyedPanZoom<ChartAppState, Identity> {
    KeyedPanZoom::xy(
        CHART_SCENE,
        |state| {
            navigated(state, |state, index| {
                !state.plots[index].kind.navigated().is_empty()
            })
        },
        |state, plot| view_mut(state, plot, 0),
        |state, plot| view_mut(state, plot, 1),
    )
    .projection(|state, plot| {
        let (index, _) = navigation_of(state, plot)?;
        Some(state.plots[index].coords.projection().clone())
    })
    .with_home(|state, plot| {
        if let Some((index, navigate)) = navigation_of(state, plot) {
            let moved: Vec<Channel> = moves(state, index, navigate).collect();
            for channel in moved {
                match state.evaluator.domain_selection(index, channel) {
                    Some(name) => {
                        (state.moved).retain(|(own, moved, _)| (own, *moved) != (plot, channel));
                        state.write(&name, plot, Vec::new());
                    }
                    None => state.evaluator.clear_scale_view(index, channel),
                }
            }
            state.refit_at_home();
            state.navigating = false;
        }
        [None, None]
    })
    .bounds(|state, plot| scale_navigation(state, plot).map(|navigation| navigation.bounds))
    .min_span(|state, plot| scale_navigation(state, plot).map(|navigation| navigation.min_span))
    .hit_test(crate::events::tool_hit)
    .on_settle(|state, plot| {
        settled(state, plot);
        Rebuild::none()
    })
}

/// The index of the plot with `identity` in the last evaluation, and its navigation, when the
/// navigation is active in the chart's modes.
pub(crate) fn navigation_of<'a>(
    state: &'a ChartAppState,
    identity: &Identity,
) -> Option<(usize, &'a proto::Navigate)> {
    let declared =
        (state.declaring()).find(|declared| declared.plot_tools && declared.owner == identity)?;
    let navigate = declared
        .tools
        .iter()
        .find_map(|declared| match &declared.kind {
            Some(tool::Kind::Navigate(navigate)) if state.evaluator.is_active(&navigate.modes) => {
                Some(navigate)
            }
            _ => None,
        })?;
    Some((declared.index, navigate))
}

/// The channels that `navigate` moves in the plot at `index`: the navigated channels of its kind
/// that `navigate` names, or all of them when it names none.
fn moves<'a>(
    state: &ChartAppState,
    index: usize,
    navigate: &'a proto::Navigate,
) -> impl Iterator<Item = Channel> + 'a {
    let navigated = state.plots[index].kind.navigated();
    navigated.iter().copied().filter(|channel| {
        navigate.channels.is_empty() || navigate.channels.contains(&(*channel as i32))
    })
}

/// The channel of the positional dimension `dimension` of the plot at `index`.
fn dimension_channel(state: &ChartAppState, index: usize, dimension: usize) -> Channel {
    state.plots[index].kind.positions()[dimension]
}

/// The positional dimension of `channel` in the plot at `index`.
pub(crate) fn channel_dimension(
    state: &ChartAppState,
    index: usize,
    channel: Channel,
) -> Option<usize> {
    let positions = state.plots[index].kind.positions();
    positions.iter().position(|position| *position == channel)
}

/// The navigation of the scales of the positional dimensions of the plot with `identity`, from
/// their navigation limits.
fn scale_navigation(state: &ChartAppState, identity: &Identity) -> [ScaleNavigation; 2] {
    let index = navigation_of(state, identity).map(|(index, _)| index);
    [0, 1].map(|dimension| {
        (index.and_then(|index| {
            let channel = dimension_channel(state, index, dimension);
            state.evaluator.scale_navigation(index, channel)
        }))
        .unwrap_or_default()
    })
}

/// The rectangles of the plots that declare a navigation and that `accepts`, by their identities.
fn navigated(
    state: &ChartAppState,
    accepts: impl Fn(&ChartAppState, usize) -> bool,
) -> Vec<(Identity, Rect)> {
    (state.declaring())
        .filter(|declared| declared.plot_tools && accepts(state, declared.index))
        .filter_map(|declared| {
            navigation_of(state, declared.owner)?;
            let [x, y, w, h] = declared.plot.rect;
            declared.plot.input_bounds()?;
            Some((declared.owner.clone(), Rect::new(x, y, w, h)))
        })
        .collect()
}

/// The view of the scale of the positional dimension `dimension` of the plot with `identity`, when
/// its navigation moves the dimension's channel, or the scale that the navigation moves in place
/// of a scale whose domain reads a selection.
fn view_mut<'a>(
    state: &'a mut ChartAppState,
    identity: &Identity,
    dimension: usize,
) -> Option<&'a mut ConfiguredScale> {
    let (index, channel) = {
        let (index, navigate) = navigation_of(state, identity)?;
        let channel = dimension_channel(state, index, dimension);
        (moves(state, index, navigate).any(|moved| moved == channel)).then_some((index, channel))?
    };
    if state.evaluator.domain_selection(index, channel).is_none() {
        let view = state.evaluator.scale_view_mut(index, channel)?;
        state.navigating = true;
        return Some(view);
    }
    state.navigating = true;
    let position =
        (state.moved.iter()).position(|(own, moved, _)| (own, *moved) == (identity, channel));
    let position = match position {
        Some(position) => position,
        None => {
            let scale = state.plots[index].coords.scale(dimension)?.clone();
            state.moved.push((identity.clone(), channel, scale));
            state.moved.len() - 1
        }
    };
    Some(&mut state.moved[position].2)
}

/// Writes the scales that navigations moved in place of scales whose domains read a selection to
/// their selections, for the plot with `only`, or for every plot. A plot writes one clause to each
/// selection: the clause that it shows, with a range of the column that each moved channel records
/// in place of the conditions of that column. A navigation of `x` and `y` that read one selection
/// therefore keeps both ranges, and a navigation of `x` under a box of `x` and `y` keeps the range
/// of `y`.
pub(crate) fn write_moved(state: &mut ChartAppState, only: Option<&Identity>) {
    let (writing, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut state.moved)
        .into_iter()
        .partition(|(plot, _, _)| only.is_none_or(|only| only == plot));
    state.moved = kept;
    // The ranges of each plot and selection, in the order of the moves.
    let mut ranges: Vec<(Identity, String, Vec<Condition>)> = Vec::new();
    for (plot, channel, scale) in writing {
        let Some((index, shown)) = state.plot(&plot) else {
            continue;
        };
        let Some(dimension) = channel_dimension(state, index, channel) else {
            continue;
        };
        let unchanged = (shown.coords.scale(dimension))
            .is_some_and(|shown| shown.domain().as_ref() == scale.domain().as_ref());
        let evaluator = &state.evaluator;
        let (Some(name), Some(column), false) = (
            evaluator.domain_selection(index, channel),
            evaluator.selection_column(index, None, channel),
            unchanged,
        ) else {
            continue;
        };
        let range = Condition::Range {
            column,
            channel: label(channel),
            ends: scale.domain().clone(),
            exclude_start: false,
            exclude_end: false,
            cells: None,
        };
        match (ranges.iter_mut()).find(|(own, written, _)| *own == plot && *written == name) {
            Some((_, _, moved)) => moved.push(range),
            None => ranges.push((plot, name, vec![range])),
        }
    }
    for (plot, name, moved) in ranges {
        let shown = (state.clause(&name, &plot))
            .map(|clause| clause.conditions.clone())
            .unwrap_or_default();
        let mut conditions: Vec<Condition> = (shown.into_iter())
            .filter(|condition| !moved.iter().any(|range| shares_column(condition, range)))
            .collect();
        conditions.extend(moved);
        state.write(&name, &plot, conditions);
    }
}

/// Whether the conditions `a` and `b` check a column in common.
fn shares_column(a: &Condition, b: &Condition) -> bool {
    let b = b.columns();
    a.columns().iter().any(|column| b.contains(column))
}

/// Reports the settle of the navigation of the plot with `identity` in one change: the domain of
/// each scale that it moves, from the view or the fitted domain without one, and the selections of
/// its scales whose domains read a selection.
fn settled(state: &mut ChartAppState, identity: &Identity) {
    state.navigating = false;
    write_moved(state, Some(identity));
    let mut domains = Vec::new();
    let mut selections = Vec::new();
    if let Some((index, navigate)) = navigation_of(state, identity) {
        for channel in moves(state, index, navigate) {
            if let Some(name) = state.evaluator.domain_selection(index, channel) {
                selections.push(name);
                continue;
            }
            let Some(scale) = state.evaluator.scale_identity(index, channel) else {
                continue;
            };
            let shown = (state.evaluator.scale_view(index, channel))
                .or_else(|| state.evaluator.home_scale(index, channel));
            if let Some(shown) = shown {
                domains.push((scale.clone(), shown.domain().clone()));
            }
        }
    }
    for name in selections {
        state.touch(&name);
    }
    state.capture.mark_settled_plot(identity.clone());
    if !domains.is_empty() {
        for (plot_index, plot) in state.plots.iter().enumerate() {
            let shares_scale = plot.kind.positions().iter().any(|&channel| {
                state
                    .evaluator
                    .scale_identity(plot_index, channel)
                    .is_some_and(|scale| domains.iter().any(|(settled, _)| settled == scale))
            });
            if shares_scale {
                state.capture.mark_settled_plot(plot.identity.clone());
            }
        }
    }
    state.report(ChartChange {
        domains,
        settled: true,
        ..ChartChange::default()
    });
}

/// The tool of the navigation of geo plots, which pans and zooms the projection of each geo plot that
/// declares a `Navigate`, keyed by the plot's identity, by the navigation of its geo spec: in its
/// pan mode, or the projection's own, and within its zoom limits. A double click drops the view of
/// the projection, so it fits again at each size.
#[cfg(feature = "geo")]
pub(crate) fn geo_navigation() -> KeyedGeoPanZoom<ChartAppState, Identity> {
    KeyedGeoPanZoom::new(
        CHART_SCENE,
        |state| {
            navigated(state, |state, index| {
                let navigation = state.evaluator.projection_navigation(index);
                matches!(navigation, Some(ProjectionNavigation::Geo { .. }))
            })
        },
        |state, plot| {
            let index = navigation_of(state, plot)?.0;
            match state.evaluator.projection_view_mut(index)? {
                ProjectionView::Geo(projection) => {
                    state.navigating = true;
                    Some(projection)
                }
                _ => None,
            }
        },
        |state, plot| geo_navigation_of(state, plot).0,
    )
    .with_home(|state, plot| {
        if let Some((index, _)) = navigation_of(state, plot) {
            state.evaluator.clear_projection_view(index);
            state.refit_at_home();
            state.navigating = false;
        }
        None
    })
    .with_scale_limits(|state, plot, _| geo_navigation_of(state, plot).1)
    .hit_test(crate::events::tool_hit)
    .on_settle(|state, plot| {
        settled_projection(state, plot);
        Rebuild::none()
    })
}

/// The pan mode, and the smallest and the largest scale of the projection, of the geo plot with
/// `identity`, from the evaluator's navigation of its projection.
#[cfg(feature = "geo")]
fn geo_navigation_of(state: &ChartAppState, identity: &Identity) -> (PanMode, (f64, f64)) {
    let navigation = navigation_of(state, identity)
        .and_then(|(index, _)| state.evaluator.projection_navigation(index));
    match navigation {
        Some(ProjectionNavigation::Geo {
            pan_mode,
            min_scale,
            max_scale,
        }) => (
            pan_mode,
            (min_scale.unwrap_or(0.0), max_scale.unwrap_or(f64::INFINITY)),
        ),
        _ => (PanMode::Translate, (0.0, f64::INFINITY)),
    }
}

/// Reports the settle of the navigation of the geo plot with `identity` in one change: the
/// projection that it shows, from its view or its fit without one.
#[cfg(feature = "geo")]
fn settled_projection(state: &mut ChartAppState, identity: &Identity) {
    state.navigating = false;
    let mut projections = Vec::new();
    if let Some((index, _)) = navigation_of(state, identity) {
        let evaluator = &state.evaluator;
        let shown = evaluator
            .projection_view(index)
            .or_else(|| evaluator.home_projection(index));
        if let (Some(projection), Some(shown)) = (evaluator.projection_identity(index), shown) {
            projections.push((projection.clone(), shown));
        }
    }
    state.capture.mark_settled_plot(identity.clone());
    if let Some((settled, _)) = projections.first() {
        for (plot_index, plot) in state.plots.iter().enumerate() {
            let shares_projection = state
                .evaluator
                .projection_identity(plot_index)
                .is_some_and(|projection| projection == settled);
            if shares_projection {
                state.capture.mark_settled_plot(plot.identity.clone());
            }
        }
    }
    state.report(ChartChange {
        projections,
        settled: true,
        ..ChartChange::default()
    });
}

/// Syncs each active `Navigate` tool that declares a `selection` to the plot's current visible
/// viewport interval. Skips writing when the computed conditions match the last written clause
/// (within float tolerance) so chart refreshes such as datashade re-bins do not re-trigger
/// downstream queries unnecessarily.
pub(crate) fn sync_viewport_selections(state: &mut ChartAppState, settled: bool) -> Vec<String> {
    let pending: Vec<(Identity, String, Vec<Condition>)> = (state.declaring())
        .filter(|declared| declared.plot_tools)
        .filter_map(|declared| {
            let navigate = declared.tools.iter().find_map(|tool| match &tool.kind {
                Some(tool::Kind::Navigate(navigate))
                    if !navigate.selection.is_empty()
                        && state.evaluator.is_active(&navigate.modes) =>
                {
                    Some(navigate)
                }
                _ => None,
            })?;
            let index = declared.index;
            let plot = declared.plot;
            let coords = declared.coords;
            let channels: Vec<Channel> = match plot.kind {
                CoordKind::Geo => vec![Channel::Longitude, Channel::Latitude],
                CoordKind::Cartesian => moves(state, index, navigate).collect(),
                _ => return None,
            };
            let mut conditions = Vec::new();
            for channel in channels {
                let Some(dim) = channel_dimension(state, index, channel) else {
                    continue;
                };
                let Some(column) = state.evaluator.selection_column(index, None, channel) else {
                    continue;
                };
                let Some(scale) = coords.scale(dim) else {
                    continue;
                };
                let Ok((a, b)) = scale.numeric_interval_domain() else {
                    continue;
                };
                if !a.is_finite() || !b.is_finite() {
                    continue;
                }
                let condition = if coords.dimension(dim).period().is_some() {
                    let period = coords.dimension(dim).data_period().unwrap_or(360.0);
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    let (start, end) = if hi - lo >= period - 1e-9 {
                        (-period / 2.0, period / 2.0)
                    } else {
                        let wrap = |v: f64| (v + period / 2.0).rem_euclid(period) - period / 2.0;
                        let start = wrap(lo);
                        let mut end = wrap(hi);
                        if hi > lo && (end + period / 2.0).abs() <= 1e-9 {
                            end = period / 2.0;
                        }
                        (start, end)
                    };
                    Condition::CyclicRange {
                        column,
                        channel: label(channel),
                        start,
                        end,
                        period,
                        cells: None,
                    }
                } else {
                    let (lo, hi) = (a.min(b), a.max(b));
                    let ends: ArrayRef = if plot.kind == CoordKind::Geo {
                        Arc::new(Float64Array::from(vec![lo, hi]))
                    } else {
                        scale
                            .clone()
                            .with_domain_interval((lo, hi))
                            .domain()
                            .clone()
                    };
                    Condition::Range {
                        column,
                        channel: label(channel),
                        ends,
                        exclude_start: false,
                        exclude_end: false,
                        cells: None,
                    }
                };
                conditions.push(condition);
            }
            if conditions.is_empty() {
                return None;
            }
            for column in &navigate.scope {
                if let Some(value) = declared.owner.partition.get(column).cloned() {
                    conditions.push(Condition::values(column.clone(), None, value));
                }
            }
            Some((
                declared.owner.clone(),
                navigate.selection.clone(),
                conditions,
            ))
        })
        .collect();

    let active_keys: Vec<(Identity, String)> = pending
        .iter()
        .map(|(id, sel, _)| (id.clone(), sel.clone()))
        .collect();
    state
        .viewport_clauses
        .retain(|(key, _)| active_keys.contains(key));

    let mut written = Vec::new();
    for (identity, selection, conditions) in pending {
        let key = (identity.clone(), selection.clone());
        let unchanged = state
            .viewport_clauses
            .iter()
            .find(|(k, _)| *k == key)
            .is_some_and(|(_, prev)| conditions_approx_eq(prev, &conditions));
        if unchanged {
            continue;
        }
        state.write(&selection, &identity, conditions.clone());
        if let Some((_, prev)) = state.viewport_clauses.iter_mut().find(|(k, _)| *k == key) {
            *prev = conditions;
        } else {
            state.viewport_clauses.push((key, conditions));
        }
        if !written.iter().any(|name| name == &selection) {
            written.push(selection);
        }
    }
    if !written.is_empty() {
        state.report(ChartChange {
            settled,
            ..ChartChange::default()
        });
    }
    written
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

fn array_approx_eq(a: &ArrayRef, b: &ArrayRef) -> bool {
    if a.data_type() == &DataType::Float64 && b.data_type() == &DataType::Float64 {
        let a = a.as_primitive::<Float64Type>();
        let b = b.as_primitive::<Float64Type>();
        if a.len() != b.len() {
            return false;
        }
        return (0..a.len()).all(|i| match (a.is_null(i), b.is_null(i)) {
            (true, true) => true,
            (false, false) => approx_eq(a.value(i), b.value(i)),
            _ => false,
        });
    }
    a.to_data() == b.to_data()
}

fn conditions_approx_eq(a: &[Condition], b: &[Condition]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (
                Condition::Range {
                    column: c1,
                    channel: ch1,
                    ends: e1,
                    exclude_start: xs1,
                    exclude_end: xe1,
                    cells: None,
                },
                Condition::Range {
                    column: c2,
                    channel: ch2,
                    ends: e2,
                    exclude_start: xs2,
                    exclude_end: xe2,
                    cells: None,
                },
            ) => c1 == c2 && ch1 == ch2 && xs1 == xs2 && xe1 == xe2 && array_approx_eq(e1, e2),
            (
                Condition::CyclicRange {
                    column: c1,
                    channel: ch1,
                    start: s1,
                    end: e1,
                    period: p1,
                    cells: None,
                },
                Condition::CyclicRange {
                    column: c2,
                    channel: ch2,
                    start: s2,
                    end: e2,
                    period: p2,
                    cells: None,
                },
            ) => {
                c1 == c2
                    && ch1 == ch2
                    && approx_eq(*s1, *s2)
                    && approx_eq(*e1, *e2)
                    && approx_eq(*p1, *p2)
            }
            (
                Condition::Set {
                    columns: c1,
                    channels: ch1,
                    values: v1,
                    complement: cp1,
                },
                Condition::Set {
                    columns: c2,
                    channels: ch2,
                    values: v2,
                    complement: cp2,
                },
            ) => {
                c1 == c2
                    && ch1 == ch2
                    && cp1 == cp2
                    && v1.len() == v2.len()
                    && v1.iter().zip(v2).all(|(a, b)| a.to_data() == b.to_data())
            }
            _ => false,
        })
}

/// The tool of tooltips, which describes the instances of the marks of each plot and layer that
/// declares a `Tooltip` that is active in the chart's modes, on a scene above the chart. A layer's
/// tooltip describes its own marks. A tooltip without fields titles each column with the title of
/// the first encoding of its layer that reads it and sets one, as its axis or legend shows it.
pub(crate) fn tooltips() -> Tooltips<ChartAppState> {
    let style = |state: &ChartAppState| match state.preferences.color_scheme {
        ColorScheme::Light => TooltipStyle::default(),
        ColorScheme::Dark => TooltipStyle::dark(),
    };
    Tooltips::new(TOOLTIP_SCENE, 6)
        .style_of(style)
        .presenter(crate::tooltip::ChartTooltipPresenter)
        .suppress_when(|state| state.form.is_open() || state.popup.is_open())
        .refresh_when(ChartAppState::tooltip_needs_refresh)
        .on_clear(|state| state.clear_custom_tooltip())
        .targets(|state: &ChartAppState| {
            (state.declaring())
                .flat_map(|declared| {
                    let marks = declared.marks.clone();
                    let titles = declared.titles.clone();
                    let aliases = declared.aliases.clone();
                    let excluded: Vec<String> = declared
                        .tools
                        .iter()
                        .filter_map(|tool| match &tool.kind {
                            Some(tool::Kind::Tooltip(t)) => t.content.as_ref(),
                            _ => None,
                        })
                        .flat_map(|content| {
                            content
                                .captures
                                .iter()
                                .filter(|c| c.internal)
                                .map(|c| c.column.clone())
                        })
                        .collect();
                    (declared.tools.iter())
                        .filter_map(move |tool| match &tool.kind {
                            Some(tool::Kind::Tooltip(tooltip))
                                if state.evaluator.is_active(&tooltip.modes) =>
                            {
                                let mut target = target(tooltip).with_marks(marks.clone());
                                target = target.with_titles(titles.clone());
                                target = target.with_column_aliases(aliases.clone());
                                if let Some(content) = &tooltip.content {
                                    if let Some(tag) = state.custom_tooltip_tag(content) {
                                        target = target.with_tag(tag);
                                    }
                                } else if !excluded.is_empty() {
                                    target = target.with_excluded_columns(excluded.clone());
                                }
                                Some(target)
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        })
}

/// The target of `tooltip`, among the instances of every mark. The tooltip of an instance anchor
/// stands beside the instance, as one of the data anchor does.
fn target(tooltip: &proto::Tooltip) -> InstanceTarget {
    let mut target = match tooltip.nearest {
        true => {
            let metric = match NearestMetric::try_from(tooltip.metric) {
                Ok(NearestMetric::AlongX) => Metric::AlongX,
                Ok(NearestMetric::AlongY) => Metric::AlongY,
                _ => Metric::Euclidean,
            };
            InstanceTarget::nearest(tooltip.max_radius.unwrap_or(0.0)).with_metric(metric)
        }
        false => InstanceTarget::exact(),
    };
    if tooltip.anchor == proto::TooltipAnchor::Pointer as i32 {
        target = target.with_anchor(TooltipAnchor::Pointer);
    }
    if let Some(title) = &tooltip.title {
        let column = TooltipField::new(title.column.as_str());
        target = target.with_title(labeled(column, &title.format, &title.markup));
    }
    if !tooltip.fields.is_empty() {
        target = target.with_fields(tooltip.fields.iter().map(field));
    }
    if tooltip.hide_swatch {
        target = target.without_swatch();
    }
    // A lump's fields bind its values as its guides' labels do: the kept category or the Other
    // group's label as `value`, and `other`, `count`, and `weight`.
    target.with_values(FieldValues::new(avenger_chart_eval::lump_label_values))
}

fn field(declared: &proto::TooltipField) -> TooltipField {
    let mut field = TooltipField::new(declared.column.as_str());
    if let Some(title) = &declared.title {
        field = field.with_title(title.as_str());
    }
    labeled(field, &declared.format, &declared.markup)
}

/// `field`, whose value reads with the pattern `format` and the markup `markup`, each when it is
/// not empty.
fn labeled(mut field: TooltipField, format: &str, markup: &str) -> TooltipField {
    if !format.is_empty() {
        field = field.with_label_format(format);
    }
    if !markup.is_empty() {
        field = field.with_label(markup);
    }
    field
}
