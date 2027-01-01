//! The tools of the selections that plots and layers declare: boxes and lassos in the plots, which
//! each owner draws for the clauses that it shows, and clicks and lassos with keys that select
//! instances by their key columns. A layer's selection writes its own clauses and selects the
//! instances of its own marks. Boxes and lassos work through each plot's coordinates, so one brush serves
//! the plots of every coordinate system: a box is a rectangle in a Cartesian plot, an annular
//! sector in a polar plot, and with the `geo` feature, a box between two meridians and two
//! parallels on a geo plot, which selects a cyclic range of longitude, and a lasso on a geo plot selects the
//! places inside it.
//!
//! A box whose declaration has a `cell` selects whole cells of each dimension that it selects
//! from a scale: it writes the plot's grid with each range, snaps to the cells, and reports its
//! focus to the host while the pointer is over its plot.

use std::sync::Arc;

use arrow::{
    array::{Array, ArrayRef, AsArray, Float64Array, RecordBatch},
    compute::cast,
    datatypes::DataType,
};
use avenger_app::app::{Tool, ToolHandler, ToolInstall};
use avenger_app_tools::brushes::{
    BrushStyle, Brushes, Instances, Interval, KeyedIntervalBrush, KeyedLassoBrush, KeyedPointBrush,
    Lasso,
};
use avenger_chart::{
    proto::{self, select, tool, Channel},
    resolve::Identity,
};
use avenger_chart_eval::EvaluatedPlot;
use avenger_coords::PlotCoords;
use avenger_eventstream::{
    manager::SceneTrees,
    scene::{SceneGraphEvent, SceneGraphEventType},
    stream::{DebounceConfig, EventStreamConfig, Rebuild},
};
use avenger_layout::Rect;
use avenger_scales::{categories::CategoryIndex, scalar::Scalar};
use avenger_selection::{Condition, PixelGrid, PolygonCells};
use avenger_style::ColorScheme;

use crate::{
    state::{ChartAppState, ChartChange, FocusDimension, SelectionFocus},
    tools::label,
    BRUSH_SCENE, CHART_SCENE,
};

/// The area of a box or a lasso: the identity of its plot and the name of its selection.
type Area = (Identity, String);

/// What a declaration selects with.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    /// A box on the plot's first positional dimension, on its second, or on both: `x` and `y`,
    /// or `theta` and `radius`.
    Interval([bool; 2]),
    Points,
    /// A lasso that selects the rows inside its path, as a polygon of the plot's positional
    /// dimensions.
    Lasso,
    /// A lasso that selects the instances inside its path by its key columns.
    KeyedLasso,
}

/// The form of the selection that `declared` declares. A box covers the positional dimensions of
/// the plot whose channels it names, or both when it names none.
fn form(declared: &Declared) -> Form {
    match &declared.select.r#type {
        Some(select::Type::Point(_)) => Form::Points,
        Some(select::Type::Lasso(_)) if by(declared.select).is_some() => Form::KeyedLasso,
        Some(select::Type::Lasso(_)) => Form::Lasso,
        Some(select::Type::Interval(interval)) if !interval.channels.is_empty() => {
            let channels = dimensions(declared.plot);
            Form::Interval(channels.map(|channel| interval.channels.contains(&(channel as i32))))
        }
        Some(select::Type::Interval(_)) | None => Form::Interval([true, true]),
    }
}

/// What a click or a keyed lasso selects instances by.
enum By<'a> {
    /// The values of the channels of its tool.
    Channels(&'a [i32]),
    /// The keys of its layer.
    Keys,
}

/// What the selection of `select` selects instances by: a click through its channels, or by the
/// keys of its layer without them, and a lasso through its channels, or by the keys when it is
/// keyed. `None` for a box and for a lasso of rows.
fn by(select: &proto::Select) -> Option<By<'_>> {
    match &select.r#type {
        Some(select::Type::Point(points)) if points.channels.is_empty() => Some(By::Keys),
        Some(select::Type::Point(points)) => Some(By::Channels(&points.channels)),
        Some(select::Type::Lasso(lasso)) if !lasso.channels.is_empty() => {
            Some(By::Channels(&lasso.channels))
        }
        Some(select::Type::Lasso(lasso)) if lasso.keyed => Some(By::Keys),
        _ => None,
    }
}

/// The channels of the positional dimensions of `plot`, in the order of its projection.
fn dimensions(plot: &EvaluatedPlot) -> [Channel; 2] {
    let positions = plot.kind.positions();
    [positions[0], positions[1]]
}

/// A selection that a plot or a layer of the last evaluation declares.
struct Declared<'a> {
    index: usize,
    plot: &'a EvaluatedPlot,
    /// The position of its layer among the plot's layers, for a layer's selection, whose channels
    /// are those of that layer.
    layer: Option<usize>,
    /// The owner of its clauses: the plot, or the layer.
    identity: &'a Identity,
    /// The marks that it selects the instances of, and the coordinates of its positions.
    marks: Vec<String>,
    coords: &'a PlotCoords,
    select: &'a proto::Select,
    /// Whether it is active in the chart's modes, so that its brush takes presses. An inactive box
    /// or lasso still draws.
    active: bool,
}

fn declared(state: &ChartAppState) -> impl Iterator<Item = Declared<'_>> {
    state.declaring().flat_map(move |declaration| {
        let crate::state::Declared {
            index,
            plot,
            layer,
            owner,
            marks,
            coords,
            tools,
            ..
        } = declaration;
        tools
            .iter()
            .filter_map(move |declared| match &declared.kind {
                Some(tool::Kind::Select(select)) => Some(Declared {
                    index,
                    plot,
                    layer,
                    identity: owner,
                    marks: marks.clone(),
                    coords,
                    select,
                    active: state.evaluator.is_active(&select.modes),
                }),
                _ => None,
            })
            .collect::<Vec<_>>()
    })
}

/// The declaration of the selection of `area` whose form is `kind`.
fn declaration<'a>(
    state: &'a ChartAppState,
    (identity, name): &Area,
    kind: impl Fn(Form) -> bool,
) -> Option<Declared<'a>> {
    declared(state).find(|declared| {
        declared.identity == identity && declared.select.selection == *name && kind(form(declared))
    })
}

/// The conditions of the scope of a declaration: a set of the plot's value of each scope column.
fn scope(declared: &Declared) -> Vec<Condition> {
    (declared.select.scope.iter())
        .filter_map(|column| {
            let value = declared.identity.partition.get(column)?.clone();
            Some(Condition::values(column.clone(), None, value))
        })
        .collect()
}

/// The width of the cells that the box of `declared` selects whole: one pixel unless it declares
/// a width, and `None` for a cell of 0, whose box selects exact ranges.
fn cell(declared: &Declared) -> Option<f64> {
    match &declared.select.r#type {
        Some(select::Type::Interval(interval)) => {
            Some(interval.cell.unwrap_or(1.0)).filter(|cell| *cell > 0.0)
        }
        Some(select::Type::Lasso(lasso)) if by(declared.select).is_none() => {
            Some(lasso.cell.unwrap_or(1.0)).filter(|cell| *cell > 0.0)
        }
        _ => None,
    }
}

/// The grid of each dimension of the box of `declared` that selects cells: each dimension that
/// the box covers, whose scale has a numeric range, and that either does not wrap or uses a
/// wrapped longitude scale, with the plot's scale of the last evaluation.
fn grids(declared: &Declared, covers: [bool; 2]) -> [Option<PixelGrid>; 2] {
    let Some(cell) = cell(declared) else {
        return [None, None];
    };
    std::array::from_fn(|dimension| {
        let coords = declared.coords;
        if !covers[dimension] {
            return None;
        }
        let scale = coords.scale(dimension)?.clone();
        if coords.dimension(dimension).period().is_some()
            && scale.scale_impl.scale_type() != "longitude"
        {
            return None;
        }
        PixelGrid::new(scale, cell).ok()
    })
}

/// The focus that a press at `at` would start, when a brush takes presses there: the last area
/// there of a point selection or of a box that selects cells, as a brush takes the last area
/// under a press.
fn focus_at(state: &ChartAppState, at: [f32; 2], trees: &SceneTrees<'_>) -> Option<SelectionFocus> {
    let mut found = None;
    for (area, rect) in areas(state, Form::Points, true) {
        if rect.contains(at) && brush_hit(state, &area, at, trees) {
            found = focus_of(state, &area, Form::Points).or(found);
        }
    }
    for covers in [[true, false], [false, true], [true, true]] {
        for (area, rect) in areas(state, Form::Interval(covers), true) {
            if rect.contains(at) && brush_hit(state, &area, at, trees) {
                found = focus_of(state, &area, Form::Interval(covers)).or(found);
            }
        }
    }
    for (area, rect) in areas(state, Form::Lasso, true) {
        if rect.contains(at) && brush_hit(state, &area, at, trees) {
            found = focus_of(state, &area, Form::Lasso).or(found);
        }
    }
    found
}

/// The focus of the selection of `area` of the form `kind`: a point selection's keys, or each
/// dimension that a box of cells covers, when the box selects cells of all of them, with the
/// columns of the selection's scope.
fn focus_of(state: &ChartAppState, area: &Area, kind: Form) -> Option<SelectionFocus> {
    let declared = declaration(state, area, |form| form == kind)?;
    declared.plot.input_bounds()?;
    let mut dimensions: Vec<FocusDimension> = match kind {
        // The keys of a point selection identify single instances, a complement of lumps is no
        // set of cells, and the range of a span holds no cells, so only the channels that draw
        // neither lumps nor spans have a focus.
        Form::Points => {
            let through = matches!(by(declared.select), Some(By::Channels(_)));
            let keys = keys(state, &declared)?;
            let ranges = span_keys(state, &declared, &keys).contains(&true);
            if !through || ranges || lump_source(state, &declared).is_some() {
                return None;
            }
            (keys.into_iter())
                .map(|key| FocusDimension {
                    column: key.recorded,
                    channel: Channel::Unspecified,
                    grid: None,
                })
                .collect()
        }
        Form::Interval(covers) => {
            let channels = dimensions(declared.plot);
            let grids = grids(&declared, covers);
            let mut focused = Vec::new();
            for dimension in (0..2).filter(|&dimension| covers[dimension]) {
                let channel = channels[dimension];
                let column =
                    state
                        .evaluator
                        .selection_column(declared.index, declared.layer, channel)?;
                focused.push(FocusDimension {
                    column,
                    channel,
                    grid: Some(grids[dimension].clone()?),
                });
            }
            focused
        }
        Form::Lasso => {
            let channels = dimensions(declared.plot);
            let grids = grids(&declared, [true, true]);
            let mut focused = Vec::new();
            for dimension in 0..2 {
                let channel = channels[dimension];
                let column =
                    state
                        .evaluator
                        .selection_column(declared.index, declared.layer, channel)?;
                focused.push(FocusDimension {
                    column,
                    channel,
                    grid: Some(grids[dimension].clone()?),
                });
            }
            focused
        }
        Form::KeyedLasso => return None,
    };
    dimensions.extend(declared.select.scope.iter().map(|column| FocusDimension {
        column: column.clone(),
        channel: Channel::Unspecified,
        grid: None,
    }));
    Some(SelectionFocus {
        selection: declared.select.selection.clone(),
        owner: declared.identity.clone(),
        dimensions,
    })
}

/// Reports the focus of the focused selection again after an evaluation, when its grids
/// changed, or no focus when its plot no longer declares it.
pub(crate) fn refocus(state: &mut ChartAppState) {
    let Some(focused) = &state.focused else {
        return;
    };
    let area = (focused.owner.clone(), focused.selection.clone());
    let focus = [[true, false], [false, true], [true, true]]
        .map(Form::Interval)
        .into_iter()
        .chain([Form::Points, Form::Lasso])
        .find_map(|kind| focus_of(state, &area, kind));
    state.focus(focus);
}

/// The milliseconds that the pointer rests in a plot before the app reports the focus of the
/// plot's selection, so a pointer that crosses a plot starts no work of a host.
const REST: u64 = 150;

/// The tool that reports the focus of selections that can pre-aggregate: the selection of the
/// plot where the pointer rests or presses, from streams on the tooltips' scene, which is above
/// the brushes, so a press reports its focus before a brush takes it. A press that starts in a
/// plot holds the focus of the plot until its release, so a drag that leaves the plot keeps it,
/// and the release reports the focus of the place of the pointer. The streams handle each event
/// and pass it on.
pub(crate) struct Focus;

/// Whether a press that started on a focused selection holds the focus.
#[derive(Default)]
pub(crate) struct Held(bool);

#[async_trait::async_trait]
impl Tool<ChartAppState> for Focus {
    type State = Held;

    fn install(&self, tool: &mut ToolInstall<'_, ChartAppState, Held>) {
        let on = |types: &[SceneGraphEventType]| EventStreamConfig {
            types: types.to_vec(),
            ..Default::default()
        };
        let rest = EventStreamConfig {
            debounce: Some(DebounceConfig::new(REST)),
            ..on(&[SceneGraphEventType::CursorMoved])
        };
        tool.stream(BRUSH_SCENE, rest, FollowFocus::Rest);
        let press = on(&[SceneGraphEventType::MouseDown]);
        tool.stream(BRUSH_SCENE, press, FollowFocus::Press);
        let release = on(&[
            SceneGraphEventType::MouseUp,
            SceneGraphEventType::MouseCancel,
        ]);
        tool.stream(BRUSH_SCENE, release, FollowFocus::Release);
        let leave = on(&[SceneGraphEventType::CursorLeft]);
        tool.stream(BRUSH_SCENE, leave, FollowFocus::Leave);
    }
}

/// What the pointer did, which decides the focus.
enum FollowFocus {
    /// The pointer rested.
    Rest,
    Press,
    /// The press ended, at a release or a cancel.
    Release,
    /// The pointer left the chart.
    Leave,
}

#[async_trait::async_trait]
impl ToolHandler<ChartAppState, Held> for FollowFocus {
    async fn handle(
        &self,
        event: &SceneGraphEvent,
        state: &mut ChartAppState,
        held: &mut Held,
        trees: &SceneTrees<'_>,
    ) -> Rebuild {
        let under = event.position().and_then(|at| focus_at(state, at, trees));
        match self {
            FollowFocus::Rest if !held.0 => state.focus(under),
            FollowFocus::Leave if !held.0 => state.focus(None),
            FollowFocus::Rest | FollowFocus::Leave => {}
            FollowFocus::Press => {
                held.0 = under.is_some();
                state.focus(under);
            }
            FollowFocus::Release => {
                held.0 = false;
                state.focus(under);
            }
        }
        Rebuild::none()
    }
}

/// The tool of the selections, on a scene between the chart and its tooltips: a box brush for
/// each set of dimensions, a lasso brush, and a brush of lassos with a key, each for the
/// selections that are active in the chart's modes, which take presses, and for the others, which
/// only draw, and a point brush for the active point selections. An active box or lasso takes the
/// presses on its plot over the plot's navigation, which pans and zooms below it.
pub(crate) fn brushes() -> Brushes<ChartAppState> {
    let style = |state: &ChartAppState| match state.preferences.color_scheme {
        ColorScheme::Light => BrushStyle::default(),
        ColorScheme::Dark => BrushStyle::dark(),
    };
    let mut brushes = Brushes::new(BRUSH_SCENE, 1).style_of(style);
    for active in [false, true] {
        for covers in [[true, false], [false, true], [true, true]] {
            brushes = brushes.with(interval(covers, active));
        }
        brushes = brushes.with(lasso(active));
        brushes = brushes.with(keyed_lasso(active));
    }
    brushes.with(points())
}

/// The rectangles of the plots and layers that declare a selection of `kind` that is or is not
/// active in the chart's modes. A box or a lasso needs the plot's projection, and a dimension that it covers needs a
/// column that the plot records and a continuous scale, or no scale, as a geo plot's longitude has.
fn areas(state: &ChartAppState, kind: Form, active: bool) -> Vec<(Area, Rect)> {
    // A lasso, with a key or without, draws its path through both dimensions.
    let covers = match kind {
        Form::Interval(covers) => covers,
        Form::Lasso | Form::KeyedLasso => [true, true],
        Form::Points => [false, false],
    };
    let usable = |declared: &Declared, dimension: usize| {
        let channel = dimensions(declared.plot)[dimension];
        let recorded = state
            .evaluator
            .selection_column(declared.index, declared.layer, channel);
        let scale = declared.coords.scale(dimension);
        (recorded.is_some() || kind == Form::KeyedLasso)
            && scale.is_none_or(|scale| scale.numeric_interval_domain().is_ok())
    };
    declared(state)
        .filter(|declared| form(declared) == kind && declared.active == active)
        .filter(|declared| {
            (0..2).all(|dimension| !covers[dimension] || usable(declared, dimension))
        })
        .filter_map(|declared| {
            let [x, y, w, h] = declared.plot.rect;
            declared.plot.input_bounds()?;
            let area = (declared.identity.clone(), declared.select.selection.clone());
            Some((area, Rect::new(x, y, w, h)))
        })
        .collect()
}

fn brush_hit(state: &ChartAppState, area: &Area, at: [f32; 2], trees: &SceneTrees<'_>) -> bool {
    crate::events::tool_hit(state, &area.0, at, trees)
}

fn brush_clip(state: &ChartAppState, area: &Area) -> Option<Rect> {
    let (_, plot) = state.tool_plot(&area.0)?;
    plot.clip
}

/// The coordinates of the owner of `area`, which convert the data of its positional dimensions to
/// positions: its plot's, or its layer's.
fn coords(state: &ChartAppState, (identity, _): &Area) -> Option<PlotCoords> {
    Some(state.declared(identity)?.coords.clone())
}

/// Whether every row of the plot at `index` matches `condition`.
fn satisfied(state: &ChartAppState, index: usize, condition: &Condition) -> bool {
    state.evaluator.satisfies(index, condition).unwrap_or(false)
}

/// The brush of boxes on the dimensions that `covers`, for the boxes that are or are not active
/// in the chart's mode.
fn interval(covers: [bool; 2], active: bool) -> KeyedIntervalBrush<ChartAppState, Area> {
    let id = format!("box {covers:?} {active}");
    let brush = match covers {
        [true, false] => KeyedIntervalBrush::x(&id),
        [false, true] => KeyedIntervalBrush::y(&id),
        _ => KeyedIntervalBrush::xy(&id),
    };
    brush
        .areas(move |state| areas(state, Form::Interval(covers), active))
        .hit_test(brush_hit)
        .with_clip(brush_clip)
        .coords(coords)
        .cells(move |state, area| {
            let declared = declaration(state, area, |kind| kind == Form::Interval(covers));
            declared.map_or([None, None], |declared| {
                grids(&declared, covers).map(|grid| grid.map(|grid| grid.cell))
            })
        })
        .value(move |state, area| shown_interval(state, area, covers))
        .on_change(move |state, area, interval| {
            write_interval(state, area, covers, interval, false);
            Rebuild::scene(CHART_SCENE)
        })
        .on_settle(move |state, area, interval| {
            write_interval(state, area, covers, interval, true);
            Rebuild::tree(CHART_SCENE)
        })
        .active(move |_| active)
}

/// The box of the plot of `area` on the dimensions that `covers`: the ranges of the clause of the
/// selection that the plot shows, when each covered dimension records the column of one range, a
/// cyclic range along a dimension that wraps, and every other condition of the clause holds in
/// the plot.
fn shown_interval(state: &ChartAppState, area: &Area, covers: [bool; 2]) -> Option<Interval> {
    let (identity, name) = area;
    let owner = state.declared(identity)?;
    let (index, layer, plot, coords) = (owner.index, owner.layer, owner.plot, owner.coords);
    let conditions = &state.clause(name, identity)?.conditions;
    let channels = dimensions(plot);
    let recorded = |column: &str| {
        (0..2).find(|&dimension| {
            covers[dimension]
                && state
                    .evaluator
                    .selection_column(index, layer, channels[dimension])
                    .as_deref()
                    == Some(column)
        })
    };
    let mut ranges = [None; 2];
    for condition in conditions {
        match condition {
            Condition::Range { column, ends, .. } if recorded(column).is_some() => {
                let dimension = recorded(column)?;
                let [start, end] = match coords.scale(dimension) {
                    Some(scale) => {
                        let scale = scale.clone().with_domain(ends.clone());
                        let (start, end) = scale.numeric_interval_domain().ok()?;
                        [start, end]
                    }
                    None => <[f64; 2]>::try_from(numbers(ends)?).ok()?,
                };
                ranges[dimension] = Some([start.min(end), start.max(end)]);
            }
            Condition::CyclicRange {
                column, start, end, ..
            } if recorded(column).is_some() => {
                let dimension = recorded(column)?;
                // A cyclic range draws along a dimension that wraps.
                coords.dimension(dimension).period()?;
                ranges[dimension] = Some([*start, *end]);
            }
            _ if satisfied(state, index, condition) => {}
            _ => return None,
        }
    }
    (covers.iter().zip(&ranges))
        .all(|(covered, range)| !covered || range.is_some())
        .then_some(Interval {
            x: ranges[0],
            y: ranges[1],
        })
}

/// Writes the box of the plot of `area` to its selection, with the conditions of the scope, or no
/// clause without a box. Each covered dimension writes a range of the column that it
/// records, or a cyclic range along a dimension that wraps, whose period is the dimension's period
/// in data, such as the width of the domain of a scale of a whole circle or 360 degrees of
/// longitude. The types of a range's ends and the pixel grids come from the declared scale of the
/// dimension's channel, not from the coordinates.
fn write_interval(
    state: &mut ChartAppState,
    area: &Area,
    covers: [bool; 2],
    interval: Option<Interval>,
    settled: bool,
) {
    let conditions = interval.and_then(|interval| {
        let declared = declaration(state, area, |kind| matches!(kind, Form::Interval(_)))?;
        let plot = declared.plot;
        let channels = dimensions(plot);
        let grids = grids(&declared, covers);
        let coords = declared.coords.clone();
        let mut conditions = Vec::new();
        for (dimension, range) in [interval.x, interval.y].into_iter().enumerate() {
            let (true, Some([first, second])) = (covers[dimension], range) else {
                continue;
            };
            let channel = channels[dimension];
            let column =
                state
                    .evaluator
                    .selection_column(declared.index, declared.layer, channel)?;
            let scale = coords.scale(dimension);
            let wraps = coords.dimension(dimension).period().is_some();
            let condition = match (wraps, scale) {
                (true, _) => {
                    let period = coords.dimension(dimension).data_period()?;
                    Condition::CyclicRange {
                        column: column.clone(),
                        channel: label(channel),
                        start: first,
                        end: second,
                        period,
                        cells: grids[dimension]
                            .as_ref()
                            .and_then(|grid| grid.cyclic_span_between(first, second, period).ok()),
                    }
                }
                (false, Some(scale)) => Condition::Range {
                    column: column.clone(),
                    channel: label(channel),
                    ends: scale
                        .clone()
                        .with_domain_interval((first, second))
                        .domain()
                        .clone(),
                    exclude_start: false,
                    exclude_end: false,
                    cells: (grids[dimension].as_ref()).and_then(|grid| {
                        let [low, high] = coords
                            .dimension(dimension)
                            .positions_of([first, second])
                            .ok()?;
                        // The box covers whole cells, so each edge lies on a cell's edge.
                        grid.span_between(low, high).ok()
                    }),
                },
                (false, None) => Condition::Range {
                    column,
                    channel: label(channel),
                    ends: Arc::new(Float64Array::from(vec![first, second])),
                    exclude_start: false,
                    exclude_end: false,
                    cells: None,
                },
            };
            conditions.push(condition);
        }
        conditions.extend(scope(&declared));
        Some(conditions)
    });
    let (identity, name) = area;
    state.write(name, identity, conditions.unwrap_or_default());
    state.report(ChartChange {
        settled,
        ..ChartChange::default()
    });
}

/// The brush of lassos, for the lassos that are or are not active in the chart's modes.
fn lasso(active: bool) -> KeyedLassoBrush<ChartAppState, Area, ()> {
    KeyedLassoBrush::new(&format!("lasso {active}"))
        .areas(move |state| areas(state, Form::Lasso, active))
        .hit_test(brush_hit)
        .with_clip(brush_clip)
        .coords(coords)
        .value(|state, area| Lasso {
            polygons: shown_polygons(state, area).unwrap_or_default(),
            ids: Vec::new(),
        })
        .on_change(|state, area, lasso| {
            write_lasso(state, area, &lasso, false);
            Rebuild::scene(CHART_SCENE)
        })
        .on_settle(|state, area, lasso| {
            write_lasso(state, area, &lasso, true);
            Rebuild::tree(CHART_SCENE)
        })
        .active(move |_| active)
}

/// The polygons of the plot of `area`: those of the clause of the selection that the plot shows,
/// when its polygon condition checks the columns that the plot's positional dimensions record and
/// every other condition of the clause holds in the plot.
fn shown_polygons(state: &ChartAppState, area: &Area) -> Option<Vec<Vec<[f64; 2]>>> {
    let (identity, name) = area;
    let owner = state.declared(identity)?;
    let (index, layer, plot) = (owner.index, owner.layer, owner.plot);
    let columns =
        dimensions(plot).map(|channel| state.evaluator.selection_column(index, layer, channel));
    let mut polygons = Vec::new();
    for condition in &state.clause(name, identity)?.conditions {
        match condition {
            Condition::Polygon {
                x_column,
                y_column,
                polygons: shown,
                ..
            } if columns == [Some(x_column.clone()), Some(y_column.clone())] => {
                for (x, y) in shown {
                    polygons.push(vertices(x, y)?);
                }
            }
            _ if satisfied(state, index, condition) => {}
            _ => return None,
        }
    }
    Some(polygons)
}

/// The numbers of `values`, with `NaN` for a null.
fn numbers(values: &ArrayRef) -> Option<Vec<f64>> {
    let numbers = cast(values, &DataType::Float64).ok()?;
    let numbers = numbers.as_any().downcast_ref::<Float64Array>()?;
    Some(
        numbers
            .iter()
            .map(|value| value.unwrap_or(f64::NAN))
            .collect(),
    )
}

/// The vertices of the coordinates `x` and `y`.
fn vertices(x: &ArrayRef, y: &ArrayRef) -> Option<Vec<[f64; 2]>> {
    let (x, y) = (numbers(x)?, numbers(y)?);
    Some(x.into_iter().zip(y).map(|(x, y)| [x, y]).collect())
}

/// Writes the lasso of the plot of `area` to its selection: a polygon condition of its paths over
/// the columns that the plot's positional dimensions record, with the conditions of the scope.
fn write_lasso(state: &mut ChartAppState, area: &Area, lasso: &Lasso<()>, settled: bool) {
    let conditions = (|| {
        let declared = declaration(state, area, |kind| kind == Form::Lasso)?;
        let [x_column, y_column] = dimensions(declared.plot).map(|channel| {
            state
                .evaluator
                .selection_column(declared.index, declared.layer, channel)
        });
        let (x_column, y_column) = (x_column?, y_column?);
        if lasso.polygons.is_empty() {
            return None;
        }
        let polygons = (lasso.polygons.iter())
            .map(|polygon| {
                let coordinate = |axis: usize| -> ArrayRef {
                    Arc::new(Float64Array::from_iter_values(
                        polygon.iter().map(|vertex| vertex[axis]),
                    ))
                };
                (coordinate(0), coordinate(1))
            })
            .collect();
        let grids = grids(&declared, [true, true]);
        let cells = match grids {
            [Some(gx), Some(gy)] => {
                let pixel_polygons: Option<Vec<Vec<[f64; 2]>>> = lasso
                    .polygons
                    .iter()
                    .map(|polygon| {
                        polygon
                            .iter()
                            .map(|vertex| {
                                Some([
                                    declared.coords.dimension(0).position(vertex[0]).ok()?,
                                    declared.coords.dimension(1).position(vertex[1]).ok()?,
                                ])
                            })
                            .collect()
                    })
                    .collect();
                pixel_polygons.map(|paths| PolygonCells::cover([gx, gy], &paths))
            }
            _ => None,
        };
        let mut conditions = vec![Condition::Polygon {
            x_column,
            y_column,
            polygons,
            cells,
        }];
        conditions.extend(scope(&declared));
        Some(conditions)
    })();
    let (identity, name) = area;
    state.write(name, identity, conditions.unwrap_or_default());
    state.report(ChartChange {
        settled,
        ..ChartChange::default()
    });
}

/// A column that a point selection or a keyed lasso selects by: the column of the layer's table
/// whose value an instance holds, and the column that the selection's conditions name. A channel
/// draws the first and records the second, and a key is both.
#[derive(Clone, Debug, PartialEq)]
struct KeyColumn {
    drawn: String,
    recorded: String,
}

/// The columns of the point selection or the keyed lasso of `declared`: those of its channels, in
/// the layer of its tool, or the keys of that layer. `None` for another selection, for a channel
/// that the layer draws with no field, and for a layer without keys.
fn keys(state: &ChartAppState, declared: &Declared) -> Option<Vec<KeyColumn>> {
    let evaluator = &state.evaluator;
    match by(declared.select)? {
        By::Keys => {
            let keys = evaluator.layer_keys(declared.index, declared.layer)?;
            let keys = keys.into_iter().map(|key| KeyColumn {
                drawn: key.clone(),
                recorded: key,
            });
            Some(keys.collect()).filter(|keys: &Vec<_>| !keys.is_empty())
        }
        By::Channels(channels) => (channels.iter())
            .map(|channel| {
                let channel = Channel::try_from(*channel).unwrap_or_default();
                let (drawn, recorded) =
                    evaluator.channel_columns(declared.index, declared.layer, channel)?;
                Some(KeyColumn { drawn, recorded })
            })
            .collect(),
    }
}

/// The columns that the conditions of a selection by `keys` name.
fn condition_columns(keys: &[KeyColumn]) -> Vec<String> {
    keys.iter().map(|key| key.recorded.clone()).collect()
}

/// The rows that the layer of `declared` draws, with their columns of `keys`, or `None` when the
/// rows lack one, as they lack a key that is a partition column.
fn drawn_keys_of<'a>(
    state: &'a ChartAppState,
    declared: &Declared,
    keys: &[KeyColumn],
) -> Option<(&'a RecordBatch, Vec<ArrayRef>)> {
    let names: Vec<String> = keys.iter().map(|key| key.drawn.clone()).collect();
    let rows = (state.evaluator).drawn_rows(declared.index, declared.layer, &names)?;
    let columns = names.iter().map(|name| rows.column_by_name(name).cloned());
    Some((rows, columns.collect::<Option<_>>()?))
}

/// Whether each of `keys` draws a column that `kind` holds for, such as spans or lumps, in the
/// layer of `declared`.
fn keys_of_kind(
    state: &ChartAppState,
    declared: &Declared,
    keys: &[KeyColumn],
    kind: fn(&DataType) -> bool,
) -> Vec<bool> {
    match drawn_keys_of(state, declared, keys) {
        Some((_, columns)) => columns
            .iter()
            .map(|column| kind(column.data_type()))
            .collect(),
        None => vec![false; keys.len()],
    }
}

/// Whether each of `keys` draws spans, such as bins, in the layer of `declared`.
fn span_keys(state: &ChartAppState, declared: &Declared, keys: &[KeyColumn]) -> Vec<bool> {
    keys_of_kind(state, declared, keys, avenger_chart::span::is_span)
}

/// The range of the column `column` that `spans` cover together: the values from the least of
/// their starts to before the greatest of their ends. Spans apart leave no gap, so a selection
/// of spans is one range, whose ends are edges of spans.
fn span_range(column: &str, spans: &ArrayRef) -> Option<Condition> {
    let spans = spans.as_struct_opt()?;
    let options = |descending| {
        Some(arrow::compute::SortOptions {
            descending,
            nulls_first: false,
        })
    };
    let low = arrow::compute::sort(spans.column(0), options(false)).ok()?;
    let high = arrow::compute::sort(spans.column(1), options(true)).ok()?;
    let ends = arrow::compute::concat(&[&low.slice(0, 1), &high.slice(0, 1)]).ok()?;
    Some(Condition::Range {
        column: column.to_string(),
        channel: None,
        ends,
        exclude_start: false,
        exclude_end: true,
        cells: None,
    })
}

/// The tuples of the values of `keys` that the selection of `declared` holds when a key draws
/// spans: those of the rows that its layer draws that `conditions` select, as a restyle of the
/// layer tests them. So a range of several bins holds each of them, and a click with Shift on
/// one adds it to them or takes it out. `None` when no key draws spans.
fn span_tuples(
    state: &ChartAppState,
    declared: &Declared,
    keys: &[KeyColumn],
    conditions: &[Condition],
) -> Option<Vec<Vec<Scalar>>> {
    let (rows, columns) = drawn_keys_of(state, declared, keys)?;
    if !(columns.iter()).any(|column| avenger_chart::span::is_span(column.data_type())) {
        return None;
    }
    let held = state.evaluator.selects(rows, conditions).ok()?;
    let mut tuples: Vec<Vec<Scalar>> = Vec::new();
    for row in (0..rows.num_rows()).filter(|&row| held[row]) {
        let tuple: Option<Vec<Scalar>> = (columns.iter())
            .map(|column| Scalar::at(column.as_ref(), row).ok())
            .collect();
        if let Some(tuple) = tuple.filter(|tuple| !tuples.contains(tuple)) {
            tuples.push(tuple);
        }
    }
    Some(tuples)
}

/// The brush of the point selections, with an area for each plot and point selection that it
/// declares, in which a click selects the instances of the plot's marks by their values of the
/// key columns.
fn points() -> KeyedPointBrush<ChartAppState, Area, Vec<Scalar>> {
    KeyedPointBrush::new()
        .areas(|state| areas(state, Form::Points, true))
        .hit_test(brush_hit)
        .instances(|state, area| keyed_instances(state, area, Form::Points))
        .toggles(|state, area| {
            let declared = declaration(state, area, |form| form == Form::Points);
            declared.is_some_and(|declared| {
                matches!(&declared.select.r#type, Some(select::Type::Point(points)) if points.toggle)
            })
        })
        .value(points_of)
        .on_change(|state, area, values| {
            write_points(state, area, values);
            Rebuild::tree(CHART_SCENE)
        })
}

/// The instances of the marks of the plot of `area`, by the tuple of their values of the key
/// columns of its declaration of `kind`, a point selection or a lasso with keys, with the plot's
/// value of a key column that is a partition column.
fn keyed_instances(state: &ChartAppState, area: &Area, kind: Form) -> Instances<Vec<Scalar>> {
    let Some(declared) = declaration(state, area, |form| form == kind) else {
        return Instances::marks(Vec::<String>::new());
    };
    let keys: Vec<(String, Option<ArrayRef>)> = (keys(state, &declared).unwrap_or_default().iter())
        .map(|key| {
            let partition = declared.identity.partition.get(&key.drawn).cloned();
            (key.drawn.clone(), partition)
        })
        .collect();
    Instances::marks(declared.marks.clone()).id(move |datum| {
        (keys.iter())
            .map(|(key, partition)| match datum.rows.column_by_name(key) {
                // A lump is its key, its category or its Other group, whatever its weight.
                Some(column) => {
                    let column =
                        avenger_chart::lump::keys(column).unwrap_or_else(|| column.clone());
                    Scalar::at(column.as_ref(), datum.row).ok()
                }
                None => Some(Scalar(partition.clone()?)),
            })
            .collect()
    })
}

/// The column of lumps that the point selection of `declared` selects through, and the column
/// that its sets name in its place, when its channel draws lumps.
fn lump_source(state: &ChartAppState, declared: &Declared) -> Option<(String, String)> {
    if !matches!(by(declared.select), Some(By::Channels(_))) {
        return None;
    }
    let keys = keys(state, declared)?;
    let lumps = keys_of_kind(state, declared, &keys, avenger_chart::lump::is_lump);
    (keys.into_iter().zip(lumps))
        .find(|(_, lumps)| *lumps)
        .map(|(key, _)| (key.drawn, key.recorded))
}

/// The keys of the lumps of `key` that the plot of `declared` draws: the plot's kept categories
/// and its Other group.
fn drawn_keys(state: &ChartAppState, declared: &Declared, key: &str) -> Option<ArrayRef> {
    state
        .evaluator
        .drawn_lump_keys(declared.index, key)
        .ok()
        .flatten()
}

/// The keys of the lumps of `key` that a set of `values` of their source selects in the plot of
/// `declared`: the key of each kept value, and for a complement, the key of each kept category of
/// the plot outside `values` and the plot's Other group.
fn lump_tuples(
    state: &ChartAppState,
    declared: &Declared,
    key: &str,
    values: &ArrayRef,
    complement: bool,
) -> Vec<Vec<Scalar>> {
    let Some(drawn) = drawn_keys(state, declared, key) else {
        return Vec::new();
    };
    let tuple = |keys: &ArrayRef, row: usize| Some(vec![Scalar::try_from_array(keys, row).ok()?]);
    if complement {
        let Some(excluded) = avenger_chart::lump::kept_keys(drawn.data_type(), values) else {
            return Vec::new();
        };
        let Ok(positions) = CategoryIndex::new(&excluded).and_then(|index| index.positions(&drawn))
        else {
            return Vec::new();
        };
        return (positions.into_iter().enumerate())
            .filter(|(_, position)| position.is_none())
            .filter_map(|(row, _)| tuple(&drawn, row))
            .collect();
    }
    let Some(kept) = avenger_chart::lump::kept_keys(drawn.data_type(), values) else {
        return Vec::new();
    };
    (0..kept.len())
        .filter_map(|row| tuple(&kept, row))
        .collect()
}

/// The set over the source `source` of the lumps of `key` of the tuples of keys `tuples` in the
/// plot of `declared`: the value of each kept category, NULL for the NULL category, or when the
/// tuples hold the Other group, the complement of the plot's kept categories outside the tuples,
/// so the selection holds every value that the plot draws as Other and the kept categories of the
/// tuples. The complement of a lump that drops NULL leaves NULL out too.
fn lump_set(
    state: &ChartAppState,
    declared: &Declared,
    (key, source): (&str, &str),
    tuples: &[Vec<Scalar>],
) -> Option<Condition> {
    let drawn = drawn_keys(state, declared, key)?;
    let value_type = drawn.as_struct().column(0).data_type().clone();
    let is_other = |scalar: &Scalar| {
        avenger_chart::lump::others(&scalar.0).is_some_and(|others| others.value(0))
    };
    let values = |keys: Vec<&dyn Array>| match keys.is_empty() {
        true => Some(arrow::array::new_empty_array(&value_type)),
        false => arrow::compute::concat(&keys).ok(),
    };
    if !tuples.iter().any(|tuple| is_other(&tuple[0])) {
        let kept = (tuples.iter())
            .map(|tuple| tuple[0].0.as_struct().column(0).as_ref())
            .collect();
        return Some(Condition::values(source.to_string(), None, values(kept)?));
    }
    // The kept categories of the plot that the tuples do not hold.
    let selected = (tuples.iter())
        .map(|tuple| tuple[0].0.as_ref())
        .collect::<Vec<_>>();
    let selected = arrow::compute::concat(&selected).ok()?;
    let positions = (CategoryIndex::new(&selected).ok()?.positions(&drawn)).ok()?;
    let other = avenger_chart::lump::others(&drawn)?;
    let mut excluded = (0..drawn.len())
        .filter(|&row| !other.value(row) && positions[row].is_none())
        .map(|row| drawn.as_struct().column(0).slice(row, 1))
        .collect::<Vec<_>>();
    if state.evaluator.drops_null_lumps(declared.index, key) {
        excluded.push(arrow::array::new_null_array(&value_type, 1));
    }
    let excluded = values(excluded.iter().map(|value| value.as_ref()).collect())?;
    Condition::values(source.to_string(), None, excluded)
        .complement()
        .ok()
}

/// The tuples of key values that the selection of `area` holds for its plot.
fn points_of(state: &ChartAppState, area: &Area) -> Vec<Vec<Scalar>> {
    keys_of(state, area, Form::Points)
}

/// The tuples of values of the key columns of the declaration of `area` of `kind` that the
/// selection of `area` holds for its plot.
fn keys_of(state: &ChartAppState, area: &Area, kind: Form) -> Vec<Vec<Scalar>> {
    let (identity, name) = area;
    let Some(declared) = declaration(state, area, |form| form == kind) else {
        return Vec::new();
    };
    let Some(key_columns) = keys(state, &declared) else {
        return Vec::new();
    };
    let keys = condition_columns(&key_columns);
    let lumps = lump_source(state, &declared);
    let Some(clause) = state.clause(name, identity) else {
        return Vec::new();
    };
    if let Some(tuples) = span_tuples(state, &declared, &key_columns, &clause.conditions) {
        return tuples;
    }
    let mut tuples = Vec::new();
    for condition in &clause.conditions {
        match condition {
            Condition::Set {
                columns,
                values,
                complement,
                ..
            } if (lumps.as_ref())
                .is_some_and(|(_, source)| columns.as_slice() == [source.as_str()]) =>
            {
                let (key, _) = lumps.as_ref().expect("a lump source");
                tuples.extend(lump_tuples(state, &declared, key, &values[0], *complement));
            }
            Condition::Set {
                columns,
                values,
                complement: false,
                ..
            } if columns.as_slice() == keys => {
                let count = values.first().map_or(0, |list| list.len());
                tuples.extend((0..count).filter_map(|row| {
                    (values.iter())
                        .map(|list| Scalar::at(list.as_ref(), row).ok())
                        .collect::<Option<Vec<_>>>()
                }));
            }
            _ => {}
        }
    }
    tuples
}

/// Writes `tuples` to the selection of `area`, owned by its plot: a set of the tuples of values of
/// its key columns with the conditions of the scope, or no clause without tuples.
fn write_points(state: &mut ChartAppState, area: &Area, tuples: Vec<Vec<Scalar>>) {
    write_keys(state, area, Form::Points, tuples, true);
}

/// Writes `tuples` to the selection of the declaration of `area` of `kind`, owned by its plot: a
/// set of the tuples of values of its key columns with the conditions of the scope, or no clause
/// without tuples.
fn write_keys(
    state: &mut ChartAppState,
    area: &Area,
    kind: Form,
    tuples: Vec<Vec<Scalar>>,
    settled: bool,
) {
    let conditions = (|| {
        let declared = declaration(state, area, |form| form == kind)?;
        let key_columns = keys(state, &declared)?;
        let keys = condition_columns(&key_columns);
        if tuples.is_empty() {
            return None;
        }
        if let Some((key, source)) = lump_source(state, &declared) {
            let mut conditions = vec![lump_set(state, &declared, (&key, &source), &tuples)?];
            conditions.extend(scope(&declared));
            return Some(conditions);
        }
        // A range of the column of each key of spans, and one set of the other keys.
        let spans = span_keys(state, &declared, &key_columns);
        let mut conditions = Vec::new();
        let (mut columns, mut lists) = (Vec::new(), Vec::new());
        for (index, key) in keys.iter().enumerate() {
            let values = tuples.iter().map(|tuple| tuple[index].clone()).collect();
            let values = Scalar::iter_to_array(values).ok()?;
            match spans[index] {
                true => conditions.push(span_range(key, &values)?),
                false => {
                    columns.push(key.clone());
                    lists.push(values);
                }
            }
        }
        if !columns.is_empty() {
            let count = columns.len();
            conditions.push(Condition::set(columns, vec![None; count], lists).ok()?);
        }
        conditions.extend(scope(&declared));
        Some(conditions)
    })();
    let (identity, name) = area;
    state.write(name, identity, conditions.unwrap_or_default());
    state.report(ChartChange {
        settled,
        ..ChartChange::default()
    });
}

/// The brush of lassos with a key, for the lassos that are or are not active in the chart's modes,
/// which select the instances inside their paths by their values of the key columns.
fn keyed_lasso(active: bool) -> KeyedLassoBrush<ChartAppState, Area, Vec<Scalar>> {
    KeyedLassoBrush::new(&format!("keyed lasso {active}"))
        .areas(move |state| areas(state, Form::KeyedLasso, active))
        .hit_test(brush_hit)
        .with_clip(brush_clip)
        .coords(coords)
        .instances_in(|state, area| keyed_instances(state, area, Form::KeyedLasso))
        .value(shown_keyed_lasso)
        .on_change(|state, area, lasso| {
            write_keyed_lasso(state, area, lasso, false);
            Rebuild::scene(CHART_SCENE)
        })
        .on_settle(|state, area, lasso| {
            write_keyed_lasso(state, area, lasso, true);
            Rebuild::tree(CHART_SCENE)
        })
        .active(move |_| active)
}

/// The lasso of `area`: the keys that the selection holds for its plot, and the paths that wrote
/// them, while the plot's clause still holds those keys.
fn shown_keyed_lasso(state: &ChartAppState, area: &Area) -> Lasso<Vec<Scalar>> {
    let keys = keys_of(state, area, Form::KeyedLasso);
    let polygons = (state.lassos.iter())
        .find(|(own, lasso)| own == area && lasso.ids == keys)
        .map(|(_, lasso)| lasso.polygons.clone())
        .unwrap_or_default();
    Lasso {
        polygons,
        ids: keys,
    }
}

/// Writes the keys of the instances inside the lasso of `area` to its selection, and keeps the
/// lasso's paths with the keys that they wrote, so the paths stay drawn.
fn write_keyed_lasso(
    state: &mut ChartAppState,
    area: &Area,
    lasso: Lasso<Vec<Scalar>>,
    settled: bool,
) {
    let mut keys: Vec<Vec<Scalar>> = Vec::new();
    for key in lasso.ids {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    state.lassos.retain(|(own, _)| own != area);
    if !lasso.polygons.is_empty() {
        let kept = Lasso {
            polygons: lasso.polygons,
            ids: keys.clone(),
        };
        state.lassos.push((area.clone(), kept));
    }
    write_keys(state, area, Form::KeyedLasso, keys, settled);
}
