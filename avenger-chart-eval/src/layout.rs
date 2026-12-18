//! The lowering of a chart to an avenger-layout tree, the `Measure` that answers each slab with the
//! extent of its guide, and the drawing of each guide in the slab that represents it.
//!
//! A concat lowers to an `HConcat` or a `VConcat` on the tracks of its table, a wrap to a `Wrap` whose
//! children each start a table of their own, an empty child to a `Leaf` that keeps its track and
//! hosts the shared axes of the plots in its lanes, so they stand on the edge of a grid past it, and
//! a plot to a `Leaf` with a slab for each part of each axis nearest the plot, a stack of legends
//! for each owner of its legends, its attribution, and outermost the facets and the title that it
//! holds. A widget leaf lowers to a `Leaf` that fills the width of its cell and takes the height
//! that its widget needs at that width. A concat of widget leaves alone, a panel, is one cell of
//! the table around it and a table of its own, as the format's tables place it, and its tracks
//! take the sizes of their contents from its start. A track that holds widget leaves or panels,
//! and no plot that stands in that track alone, takes the size of its content. Each slab of a guide of a scale has a tag of its scale and its part, and the owner of the
//! scale declares the rule of the tag from its part rules, so the guides of a shared scale
//! collapse or merge. A concat or a wrap whose rule merges a legend holds it beyond its facets,
//! and the owner of a shared `x` or `y` whose plots stand in several tracks matches the lengths of
//! those tracks.
//!
//! A facet is a slab for its labels and a slab for its title on the node that holds it: the concat
//! with the facet, or each child of a wrap with a facet. The facets of a column collapse below the
//! innermost node that holds them all, which also matches the thickness of their labels, and the
//! titles of a wrap's facets merge on the wrap.
//!
//! A guide's computed `offset` widens its slab on the side of what is inside it, so the guide
//! stands that far from it.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
};

use avenger_chart::{
    proto::{self, node::Node, track, Channel, PartRuleKind},
    resolve::Resolved,
    table::{widgets_alone, Place, Tables},
    Chart,
};
use avenger_guides::{axis::AxisPart, facet::FacetGuidePart, GuideSide, PartExtent};
use avenger_layout::{
    Direction, Distribute, Edges, Gap, HConcat, Layout, Leaf, Measure, Measured, Measurement,
    Placement, Position, Rect, Side, Size, Slab, SlabStack, Solution, SolveOptions, Tag, Track,
    VConcat, Wrap,
};
mod position;
use avenger_layout::{Flex, FlexItem, FlexWrap, Grid, GridSlot};
use avenger_scales::scales::ConfiguredScale;
use avenger_scenegraph::marks::{group::SceneGroup, mark::SceneMark};
use avenger_style::{Computed, ComputedStyle, ComputedStyles, Property};
use avenger_typst_label::LabelEngine;

use crate::{
    geo::GeoPlots,
    guides::{node_path, Guides, LegendGuide, FACET_PARTS},
    polar::Sector,
    state::{scale_name, Floor, Floors, ScaleIdentity, StripKey},
    style::{
        number as style_number,
        tree::{owner_path, StyleNodes},
    },
    widgets::{PreparedWidget, WidgetPlace},
};

/// The parts of an axis, from the plot outward, which stand in a slab each.
pub(crate) const AXIS_PARTS: [AxisPart; 3] = [AxisPart::Ticks, AxisPart::Labels, AxisPart::Title];

/// A part that the part rules of a concat or a wrap keep, collapse, or merge, as the fields of
/// `PartRules` name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    AxisTicks,
    AxisLabels,
    AxisTitle,
    Legend,
    FacetLabels,
    FacetTitle,
    Attribution,
}

/// The parts of the format for the axis parts of [`AXIS_PARTS`], in their order.
const AXIS_RULE_PARTS: [Part; 3] = [Part::AxisTicks, Part::AxisLabels, Part::AxisTitle];

/// The parts of the format for the facet parts of [`FACET_PARTS`], in their order.
const FACET_RULE_PARTS: [Part; 2] = [Part::FacetLabels, Part::FacetTitle];

/// The id of a node of a chart's layout: a plot, a concat, a wrap, an empty cell, a widget leaf,
/// or a slab of one of the guides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SlabId {
    /// A plot, by its position in `Tree::plots`.
    Plot(usize),
    /// A part of an axis: what hosts it, the axis in `Guides::axes`, and the part in
    /// [`AXIS_PARTS`].
    Axis {
        host: AxisHost,
        axis: usize,
        part: usize,
    },
    /// A legend or a colorbar of a plot, by its position in `Guides::legends`.
    Legend { plot: usize, legend: usize },
    /// A legend or a colorbar that a concat or a wrap holds for the plots below it, because its
    /// rule merges the legend.
    HeldLegend(usize),
    /// A title, by its position in `Guides::titles`.
    Title(usize),
    /// An attribution, by its position in `Guides::attributions`.
    Attribution(usize),
    /// A part of a facet: the facet in `Guides::facets`, and the part in [`FACET_PARTS`].
    Facet { facet: usize, part: usize },
    /// A concat, a wrap, or an empty cell, by its order in the lowering, whose region places the
    /// labels of a facet.
    Node(usize),
    /// The labels of the graticule of a geo plot on one side: the plot, and the position of the
    /// side among the labeled sides of its `GeoGuide`.
    Graticule { plot: usize, side: usize },
    /// The drawing of a widget of plots, on the node that holds them: a concat, a wrap, or the one
    /// plot of the widget, by the widget's position among the prepared widgets.
    Widget(usize),
    /// A widget leaf, by the position of its widget among the prepared widgets.
    Leaf(usize),
}

/// What hosts the slabs of an axis: a plot that shows it, by its position in `Tree::plots`, or an
/// empty cell of a concat, by its number in `SlabId::Node`, in a lane of plots that show it, so a
/// collapsed axis stands at the edge of the lane past the cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AxisHost {
    Plot(usize),
    Empty(usize),
}

/// The key of a tag of the layout, which names the slabs that a rule acts on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TagKey {
    /// The ticks or the labels of the axes of a scale group, which draw one scale.
    Axis {
        group: usize,
        part: usize,
    },
    /// The titles of the axes at a position on a side of their plots, from the plot out, which
    /// collapse and merge wherever equal titles line up, whatever their scales.
    AxisTitle {
        position: usize,
    },
    /// The stack of the legends and colorbars of one owner on one side.
    Legends {
        owner: String,
        side: GuideSide,
    },
    /// The stack of the legends of the scales of one plot on one side.
    PlotLegends {
        plot: String,
        side: GuideSide,
    },
    /// A part of the facets of a column, or of a wrap's children.
    Facet {
        name: String,
        part: usize,
    },
    Attribution,
    /// The tracks whose lengths a shared position scale matches, in a direction.
    Track {
        direction: usize,
    },
}

impl fmt::Display for TagKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TagKey::Axis { group, part } => write!(f, "axis {group} {part}"),
            TagKey::AxisTitle { position } => write!(f, "axis title {position}"),
            TagKey::Legends { owner, side } => write!(f, "legends {owner} {side:?}"),
            TagKey::PlotLegends { plot, side } => write!(f, "plot legends {plot} {side:?}"),
            TagKey::Facet { name, part } => write!(f, "facet {name} {part}"),
            TagKey::Attribution => f.write_str("attribution"),
            TagKey::Track { direction } => write!(f, "track {direction}"),
        }
    }
}

impl From<TagKey> for Tag {
    fn from(key: TagKey) -> Self {
        Tag::from(key.to_string())
    }
}

/// The thickness of a guide without a `height`, on the top or the bottom, or a `width`, on the
/// left or the right.
const GUIDE_THICKNESS: f32 = 40.0;

/// Where a plot capped by `max-width` or `max-height` stands along its axis: centered by default
/// (`auto` or `center`), or at the start (`left`) or end (`right`).
fn plot_align(style: &ComputedStyle) -> Position {
    match style.keyword(Property::Align) {
        Some("left") => Position::Start,
        Some("right") => Position::End,
        _ => Position::Center,
    }
}

/// The side of the host that the guide `guide` stands on, the bottom when its `orient` is unset.
pub(crate) fn guide_side(guide: &proto::Plot) -> GuideSide {
    let side =
        (guide.guide.as_ref()).and_then(|placement| proto::Side::try_from(placement.orient).ok());
    match side {
        Some(proto::Side::Top) => GuideSide::Top,
        Some(proto::Side::Left) => GuideSide::Left,
        Some(proto::Side::Right) => GuideSide::Right,
        _ => GuideSide::Bottom,
    }
}

/// The size `thickness` across a guide on `side`: a width on the left or the right, and a height
/// on the top or the bottom.
fn across(side: GuideSide, thickness: f32) -> Size {
    match side.is_vertical() {
        true => Size::new(thickness, 0.0),
        false => Size::new(0.0, thickness),
    }
}

fn layout_side(side: GuideSide) -> Side {
    match side {
        GuideSide::Top => Side::Top,
        GuideSide::Bottom => Side::Bottom,
        GuideSide::Left => Side::Left,
        GuideSide::Right => Side::Right,
    }
}

/// The natural length of a discrete position scale whose step is `step` pixels: the step times the
/// length of its range in steps, with its paddings, or `None` for a continuous scale.
pub(crate) fn natural_length(scale: &ConfiguredScale, step: f32) -> Option<f32> {
    use avenger_scales::scales::{band, nested_band::NestedBandLayout, point};
    let config = &scale.config;
    let steps = match scale.scale_impl.scale_type() {
        "band" => band::steps(config),
        "point" => point::steps(config),
        "nested_band" => NestedBandLayout::from_config(config).ok()?.steps(),
        _ => return None,
    };
    (steps > 0.0).then_some(step * steps as f32)
}

/// The rule of a part among the plots of a concat or a wrap: its rule in `rules`, or the
/// default, which collapses the ticks and the labels of an axis and the labels and the title of a
/// facet, and merges the title of an axis, legends, colorbars, and attributions. A wrap merges the
/// titles of its children's facets by default, because each child has a label of its own.
fn rule(rules: Option<&proto::PartRules>, part: Part, wrap: bool) -> PartRuleKind {
    let set = rules.map_or(0, |rules| match part {
        Part::AxisTicks => rules.axis_ticks,
        Part::AxisLabels => rules.axis_labels,
        Part::AxisTitle => rules.axis_title,
        Part::Legend => rules.legend,
        Part::FacetLabels => rules.facet_labels,
        Part::FacetTitle => rules.facet_title,
        Part::Attribution => rules.attribution,
    });
    let set = PartRuleKind::try_from(set)
        .ok()
        .filter(|rule| *rule != PartRuleKind::Unspecified);
    match (set, part) {
        (Some(rule), _) => rule,
        (None, Part::FacetTitle) if wrap => PartRuleKind::Merge,
        (None, Part::AxisTicks | Part::AxisLabels | Part::FacetLabels | Part::FacetTitle) => {
            PartRuleKind::Collapse
        }
        (None, _) => PartRuleKind::Merge,
    }
}

/// What the lowering reads.
pub(crate) struct Lowering<'a> {
    pub(crate) grids: &'a Grids,
    pub(crate) chart: &'a Chart,
    pub(crate) resolved: &'a Resolved<'a>,
    pub(crate) guides: &'a Guides,
    pub(crate) geo_plots: &'a GeoPlots,
    pub(crate) widgets: &'a [PreparedWidget],
    pub(crate) labels: &'a crate::boxes::Labels,
    pub(crate) nodes: &'a StyleNodes,
    pub(crate) styles: &'a ComputedStyles,
    /// The natural width and height of each plot that the discrete position scales with a `step`
    /// give it, which take the place of its `contain-intrinsic-size` along their directions.
    pub(crate) natural: &'a [[Option<f32>; 2]],
    /// The identity of each scale group that has one, which names the strips of its guides.
    pub(crate) identities: &'a [Option<ScaleIdentity>],
}

/// A lowered chart: its layout, the ids of the slabs of its guides in tree order, the id of
/// each plot, concat, wrap, and empty cell, by its path, and the identity and the content key of
/// each strip that keeps a floor.
pub(crate) struct Lowered {
    pub(crate) order: HashMap<SlabId, usize>,
    pub(crate) warnings: Vec<crate::EvalWarning>,
    pub(crate) layers: usize,
    /// Placed item boxes in style tree order, so descendants paint after parents.
    pub(crate) items: Vec<(avenger_style::NodeId, SlabId, String)>,
    pub(crate) layout: Layout<SlabId>,
    pub(crate) slabs: Vec<SlabId>,
    pub(crate) nodes: HashMap<String, SlabId>,
    /// The identity of each strip that has one.
    pub(crate) strips: HashMap<SlabId, StripKey>,
    /// The content key of each strip that has one. The layout asks one answer for the strips of
    /// one key.
    pub(crate) contents: HashMap<SlabId, String>,
    /// The thickness and the offset of each guide plot that stands in a widget stack, by its plot
    /// index. Its slab spans its line, and the guide keeps its own thickness at the line's edge
    /// nearest its host, past its offset.
    pub(crate) stacked: HashMap<usize, (f32, f32)>,
}

/// The ids that the lowering hands out, with the tracks that take the sizes of their contents.
#[derive(Default)]
struct Ids {
    bounds: Vec<[Bounds; 2]>,
    order: HashMap<SlabId, usize>,
    layer: usize,
    next_layer: usize,
    warnings: Vec<crate::EvalWarning>,
    slabs: Vec<SlabId>,
    nodes: HashMap<String, SlabId>,
    count: usize,
    /// The tracks that hold widget leaves or panels and no plot of their own, by their table,
    /// their direction, and their index.
    content: HashSet<(usize, usize, usize)>,
    strips: HashMap<SlabId, StripKey>,
    contents: HashMap<SlabId, String>,
    stacked: HashMap<usize, (f32, f32)>,
}

impl Ids {
    fn slab(&mut self, id: SlabId) -> SlabId {
        self.order.insert(id, self.layer);
        self.slabs.push(id);
        id
    }

    /// Records the identity of the strip `id`, when it has one, and its content key.
    fn strip(&mut self, id: SlabId, key: Option<StripKey>, content: Option<&str>) {
        if let Some(key) = key {
            self.strips.insert(id, key);
        }
        if let Some(content) = content {
            self.contents.insert(id, content.to_string());
        }
    }

    fn node(&mut self, path: &str) -> SlabId {
        let id = SlabId::Node(self.count);
        self.count += 1;
        self.order.insert(id, self.layer);
        self.nodes.insert(path.to_string(), id);
        id
    }
}

/// A slab or a stack that a node hosts beyond its own guides.
enum Hosted {
    Slab(Slab<SlabId>),
    Stack(SlabStack<SlabId>),
}

/// A member of a stack of widgets: a widget by its index, or a guide plot by its index, with the
/// length that its view sets.
enum Member {
    Widget(usize),
    Guide(usize, f32),
}

/// A rule that a concat or a wrap declares for a tag.
enum Rule {
    Kind(PartRuleKind),
    /// A match of the tag.
    Match,
}

/// The tracks of the tables of `resolved` that hold widget leaves or panels and no plot of their
/// own: a plot that spans several tracks of a direction, such as a plot below a row of a panel and
/// a plot, sizes none of them.
fn content_tracks(chart: &Chart, resolved: &Resolved) -> HashSet<(usize, usize, usize)> {
    // The places of the widget leaves and of the panels below `node`, in the slot `slot`. A panel
    // sizes its own tracks, so the walk stops at it.
    fn widgets<'a>(
        node: &proto::Node,
        slot: &str,
        tables: &'a Tables,
        places: &mut Vec<&'a Place>,
    ) {
        let children = match &node.node {
            Some(Node::Layout(proto::Layout { children, .. })) => {
                places.extend(tables.place(slot));
                children.iter()
            }
            Some(Node::Text(_)) => {
                places.extend(tables.place(slot));
                return;
            }
            _ if widgets_alone([node]) => {
                places.extend(tables.place(slot));
                return;
            }
            Some(Node::Concat(concat)) => concat.children.iter(),
            Some(Node::Wrap(wrap)) => wrap.children.iter(),
            _ => return,
        };
        let path = node_path(node, slot);
        for (index, child) in children.enumerate() {
            widgets(child, &format!("{path}.children[{index}]"), tables, places);
        }
    }
    let mut places = Vec::new();
    widgets(chart.root(), "root", &resolved.tables, &mut places);
    let mut content = HashSet::new();
    for place in places {
        for direction in 0..2 {
            for index in place.tracks[direction].clone() {
                content.insert((place.table, direction, index));
            }
        }
    }
    let plots = (resolved.tree.plots.iter())
        .filter_map(|plot| resolved.tables.place(plot.path.strip_suffix(".plot")?));
    for place in plots {
        for direction in 0..2 {
            if place.tracks[direction].len() == 1 {
                content.remove(&(place.table, direction, place.tracks[direction].start));
            }
        }
    }
    content
}

/// The limits on one dimension of the drawing area after the cascade.
#[derive(Clone, Copy)]
struct Bounds {
    min: f32,
    max: f32,
}

impl Bounds {
    fn of(style: &ComputedStyle, size: Property, min: Property, max: Property) -> Self {
        if let Some(length) = style.number(size) {
            return Self {
                min: length,
                max: length,
            };
        }
        let min = style.number(min).unwrap_or_default();
        let max = style.number(max).unwrap_or(f32::INFINITY).max(min);
        Self { min, max }
    }
}

/// Matched tracks have the same span, but a plot can still be smaller than its
/// track. Apply the intersection of the limits to every user of a shared range.
fn plot_bounds(lowering: &Lowering) -> Result<Vec<[Bounds; 2]>, crate::EvalError> {
    use Property::*;
    let resolved = lowering.resolved;
    let mut bounds: Vec<_> = (0..resolved.tree.plots.len())
        .map(|plot| {
            let style = lowering.plot_area_style(plot);
            [
                Bounds::of(style, Width, MinWidth, MaxWidth),
                Bounds::of(style, Height, MinHeight, MaxHeight),
            ]
        })
        .collect();
    for group in &resolved.scales {
        let axis = match group.channel {
            Channel::X => 0,
            Channel::Y => 1,
            _ => continue,
        };
        let plots = group
            .members
            .iter()
            .map(|m| resolved.tree.layers[m.layer].plot);
        let Some(shared) = plots
            .clone()
            .map(|p| bounds[p][axis])
            .reduce(|a, b| Bounds {
                min: a.min.max(b.min),
                max: a.max.min(b.max),
            })
        else {
            continue;
        };
        if shared.min > shared.max {
            return Err(crate::EvalError::InvalidLayout(format!(
                "{}: plots sharing `{}` need a common {} but the minimum {} exceeds the maximum {}",
                group.owner,
                group.channel.field_name(),
                ["width", "height"][axis],
                shared.min,
                shared.max
            )));
        }
        for plot in plots {
            bounds[plot][axis] = shared;
        }
    }
    Ok(bounds)
}

/// The layout of a chart.
pub(crate) fn lower(lowering: &Lowering) -> Result<Lowered, crate::EvalError> {
    let mut ids = Ids {
        bounds: plot_bounds(lowering)?,
        content: content_tracks(lowering.chart, lowering.resolved),
        ..Ids::default()
    };
    let layout = lowering.node(lowering.chart.root(), "root", true, &mut ids);
    let mut items: Vec<_> = lowering
        .nodes
        .items
        .iter()
        .filter_map(|(path, &id)| {
            let style = &lowering.styles[id];
            if !style.color(Property::Background).is_some_and(|c| c[3] > 0.)
                && style.keyword(Property::BorderStyle) == Some("none")
            {
                return None;
            }
            Some((id, *ids.nodes.get(path)?, format!("{path}/item")))
        })
        .collect();
    items.sort_unstable_by_key(|(id, _, _)| *id);
    Ok(Lowered {
        order: ids.order,
        layers: ids.next_layer,
        warnings: ids.warnings,
        items,
        layout,
        slabs: ids.slabs,
        nodes: ids.nodes,
        strips: ids.strips,
        contents: ids.contents,
        stacked: ids.stacked,
    })
}

/// The node at the path `path` of a plot, a concat, a wrap, or an empty cell, such as
/// `root.concat.children[1].plot`.
fn node_at<'a>(chart: &'a Chart, path: &str) -> Option<&'a proto::Node> {
    let mut node = chart.root();
    let mut steps = path.split('.').skip(1).peekable();
    while let Some(kind) = steps.next() {
        let Some(step) = steps.next() else {
            return Some(node);
        };
        let index: usize = step
            .strip_prefix("children[")?
            .strip_suffix(']')?
            .parse()
            .ok()?;
        node = match (&node.node, kind) {
            (Some(Node::Concat(concat)), "concat") => concat.children.get(index)?,
            (Some(Node::Layout(p)), "layout") => p.children.get(index)?,
            (Some(Node::Wrap(wrap)), "wrap") => wrap.children.get(index)?,
            _ => return None,
        };
    }
    Some(node)
}

/// The part rules of the concat or the wrap at `path`, and whether it is a wrap, or `None` for
/// another node.
fn node_rules<'a>(chart: &'a Chart, path: &str) -> Option<(Option<&'a proto::PartRules>, bool)> {
    match &node_at(chart, path)?.node {
        Some(Node::Concat(concat)) => Some((concat.parts.as_ref(), false)),
        Some(Node::Wrap(wrap)) => Some((wrap.parts.as_ref(), true)),
        _ => None,
    }
}

/// Placement stays valid until a cascade or chart change invalidates the prepared layout.
pub(crate) type Grids = HashMap<String, GridPlan>;

pub(crate) struct GridPlan {
    columns: Vec<Track>,
    rows: Vec<Track>,
    cells: Vec<avenger_chart::grid::Cell>,
}

fn grid_tracks(style: &ComputedStyle, property: Property) -> Result<Vec<Track>, String> {
    let Computed::Sequence(tracks) = style.get(property) else {
        return Ok(vec![]);
    };
    if tracks.len() > avenger_chart::grid::MAX_TRACKS {
        return Err(format!("{} exceeds the grid track limit", property.name()));
    }
    tracks
        .iter()
        .map(|v| match v {
            Computed::Keyword("auto") => Ok(Track::auto()),
            Computed::Number(px) if px.is_finite() && *px >= 0. => Ok(Track::px(*px)),
            Computed::Fraction(fr) if fr.is_finite() && *fr > 0. => Ok(Track::fr(*fr)),
            _ => Err(format!("invalid track in {}", property.name())),
        })
        .collect()
}

fn grid_plan<'a>(
    style: &ComputedStyle,
    items: impl Iterator<Item = (usize, &'a ComputedStyle)>,
) -> Result<GridPlan, String> {
    let mut columns = grid_tracks(style, Property::GridTemplateColumns)?;
    if columns.is_empty() {
        columns.push(Track::auto());
    }
    let mut rows = grid_tracks(style, Property::GridTemplateRows)?;
    let items = items
        .map(|(index, item)| {
            // Oversized values must also fail on 32-bit hosts.
            let line = |prop| {
                item.integer(prop)
                    .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
            };
            avenger_chart::grid::Item {
                index,
                row: line(Property::GridRowStart),
                column: line(Property::GridColumnStart),
                rows: line(Property::GridRowEnd).unwrap_or(1),
                columns: line(Property::GridColumnEnd).unwrap_or(1),
            }
        })
        .collect::<Vec<_>>();
    let (cells, n) = avenger_chart::grid::place(
        columns.len(),
        (!rows.is_empty()).then_some(rows.len()),
        &items,
    )?;
    rows.resize(n.max(1), Track::auto());
    Ok(GridPlan {
        columns,
        rows,
        cells,
    })
}

/// Check only active declarations. A container query can switch modes,
/// change which axis supplies the bounds, or hide an entire subtree.
pub(crate) fn validate_layouts(
    chart: &Chart,
    tree: &avenger_style::StyleTree,
    nodes: &StyleNodes,
    styles: &ComputedStyles,
    host: &avenger_style::HostInputs,
) -> Result<Grids, crate::EvalError> {
    let mut grids = Grids::new();
    // Report the first invalid layout in style-tree order.
    let mut layouts = nodes
        .nodes
        .iter()
        .filter(|(path, _)| path.ends_with(".layout"))
        .collect::<Vec<_>>();
    layouts.sort_unstable_by_key(|(_, node)| node.plot);
    for (path, node) in layouts {
        if std::iter::successors(Some(node.plot), |&n| tree.parent(n))
            .any(|n| styles[n].is_hidden())
        {
            continue;
        }
        let style = &styles[node.plot];
        let column = style.keyword(Property::FlexDirection) == Some("column");
        let invalid = |reason: &str| {
            let dimension = |v: Option<f32>| v.map_or_else(|| "auto".into(), |n| n.to_string());
            crate::EvalError::InvalidLayout(format!(
                "{path} at {} × {}: {reason}",
                dimension(host.width),
                dimension(host.height)
            ))
        };
        let Some(Node::Layout(layout)) = node_at(chart, path).and_then(|node| node.node.as_ref())
        else {
            continue;
        };
        let items = layout.children.iter().enumerate().filter_map(|(i, child)| {
            let slot = format!("{path}.children[{i}]");
            let item = &styles[nodes.items[&node_path(child, &slot)]];
            (!position::absolute(item)
                && (!item.is_hidden() || child.item.as_ref().is_some_and(|p| p.reserve)))
            .then_some((i, item))
        });
        if style.keyword(Property::Display) == Some("grid") {
            grids.insert(
                path.clone(),
                grid_plan(style, items).map_err(|e| invalid(&e))?,
            );
            continue;
        }
        if column && style.keyword(Property::FlexWrap) == Some("wrap") {
            return Err(invalid("flex-wrap: wrap requires flex-direction: row"));
        }
        let (min, max) = if column {
            (Property::MinHeight, Property::MaxHeight)
        } else {
            (Property::MinWidth, Property::MaxWidth)
        };
        for (_, item) in items {
            if item.number(Property::FlexLength).is_none()
                && item
                    .number(min)
                    .zip(item.number(max))
                    .is_some_and(|(a, b)| a > b)
            {
                return Err(invalid(&format!("{} exceeds {}", min.name(), max.name())));
            }
        }
    }
    Ok(grids)
}

fn alignment(value: Option<&str>) -> Placement {
    match value {
        Some("center") => Placement::fit(Position::Center),
        Some("end") => Placement::fit(Position::End),
        Some("start") => Placement::fit(Position::Start),
        _ => Placement::stretch(Position::Start),
    }
}

/// A non-stretch alignment fits the entire child, including its guides.
/// Keep its internal placement and size limits on the child.
fn grid_item(
    child: Layout<SlabId>,
    parent: &ComputedStyle,
    item: &ComputedStyle,
) -> Layout<SlabId> {
    let child = sized(child, item, None);
    let align = |this, default| {
        item.keyword(this)
            .filter(|v| *v != "auto")
            .or_else(|| parent.keyword(default))
    };
    let x = align(Property::JustifySelf, Property::JustifyItems);
    let y = align(Property::AlignSelf, Property::AlignItems);
    if x == Some("stretch") && y == Some("stretch") {
        return position::relative(child, item);
    }
    let aligned = Grid::new([Track::auto()], [Track::auto()])
        .independent_cells()
        .place(Direction::Horizontal, alignment(x))
        .place(Direction::Vertical, alignment(y))
        .child(GridSlot::new(0, 0), child);
    position::relative(aligned.into(), item)
}

// Apply bounds outside the chart, keeping plot-area sizing independent.
fn sized(child: Layout<SlabId>, style: &ComputedStyle, cross: Option<Direction>) -> Layout<SlabId> {
    use Property::*;
    let bounds = |axis, size, min, max| {
        if cross.is_some_and(|c| c != axis) {
            return (None, None);
        }
        let low = style.number(min);
        let high = style.number(max).map(|v| v.max(low.unwrap_or(0.)));
        if let Some(v) = style.number(size) {
            let v = v.clamp(low.unwrap_or(0.), high.unwrap_or(f32::MAX));
            (Some(v), Some(v))
        } else {
            (low, high)
        }
    };
    let (w, x) = bounds(Direction::Horizontal, Width, MinWidth, MaxWidth);
    let (h, y) = bounds(Direction::Vertical, Height, MinHeight, MaxHeight);
    if [w, x, h, y].iter().all(Option::is_none) {
        return child;
    }
    let mut grid = Grid::new([Track::auto()], [Track::auto()]).independent_cells();
    if let Some(v) = w {
        grid = grid.min_width(v);
    }
    if let Some(v) = x {
        grid = grid.max_width(v);
    }
    if let Some(v) = h {
        grid = grid.min_height(v);
    }
    if let Some(v) = y {
        grid = grid.max_height(v);
    }
    grid.child(GridSlot::new(0, 0), child).into()
}

fn flex_item(child: Layout<SlabId>, style: &ComputedStyle, column: bool) -> FlexItem<SlabId> {
    let (basis, cross) = if column {
        (Property::Height, Direction::Horizontal)
    } else {
        (Property::Width, Direction::Vertical)
    };
    let child = sized(child, style, Some(cross));
    let mut item = FlexItem::new(position::relative(child, style));
    let (min, max) = if column {
        (Property::MinHeight, Property::MaxHeight)
    } else {
        (Property::MinWidth, Property::MaxWidth)
    };
    if let Some(length) = style.number(Property::FlexLength) {
        item = item.length(length);
    } else {
        item = item
            .grow(style_number(style, Property::FlexGrow))
            .shrink(style_number(style, Property::FlexShrink));
        if let Some(v) = style
            .number(Property::FlexBasis)
            .or_else(|| style.number(basis))
        {
            item = item.basis(v);
        }
        if let Some(v) = style.number(min) {
            item = item.min(v);
        }
        if let Some(v) = style.number(max) {
            item = item.max(v);
        }
    }
    if let Some(value) = style.keyword(Property::AlignSelf).filter(|v| *v != "auto") {
        item = item.align_self(alignment(Some(value)));
    }
    item
}

pub(crate) fn padding(style: &ComputedStyle) -> Edges {
    Edges {
        top: style_number(style, Property::PaddingTop),
        bottom: style_number(style, Property::PaddingBottom),
        left: style_number(style, Property::PaddingLeft),
        right: style_number(style, Property::PaddingRight),
    }
}

/// The layout track that a track of the format lowers to.
fn track(track: Option<&proto::Track>) -> Track {
    match track.and_then(|track| track.size.as_ref().map(|size| (size, track.max))) {
        Some((track::Size::Length(length), _)) => Track::px(*length),
        Some((track::Size::Fr(share), Some(max))) => Track::fr_max(*share, max),
        Some((track::Size::Fr(share), None)) => Track::fr(*share),
        None => Track::fr(1.0),
    }
}

fn distribute(value: i32) -> Option<Distribute> {
    match proto::Distribute::try_from(value) {
        Ok(proto::Distribute::Start) => Some(Distribute::Start),
        Ok(proto::Distribute::Center) => Some(Distribute::Center),
        Ok(proto::Distribute::End) => Some(Distribute::End),
        Ok(proto::Distribute::SpaceBetween) => Some(Distribute::SpaceBetween),
        Ok(proto::Distribute::SpaceAround) => Some(Distribute::SpaceAround),
        Ok(proto::Distribute::SpaceEvenly) => Some(Distribute::SpaceEvenly),
        _ => None,
    }
}

impl Lowering<'_> {
    /// The path of the node that owns the scale group `group`.
    fn owner(&self, group: usize) -> &str {
        owner_path(&self.nodes.nodes, &self.resolved.scales[group].owner)
    }

    /// The path of the node that holds the plots of the group of the widget `widget`, or `None`
    /// for a widget of a leaf, which draws in no guide area.
    fn widget_owner(&self, widget: usize) -> Option<&str> {
        let owner = self.widgets[widget].owner()?;
        Some(owner_path(&self.nodes.nodes, owner))
    }

    /// Records the strip `id` of the widget `widget`, by the id of the widget, and gives the
    /// content key of the strip.
    fn widget_strip(&self, widget: usize, id: SlabId, ids: &mut Ids) -> String {
        let content = format!("widget {widget}");
        let key = StripKey::Widget(self.widgets[widget].evaluated.id.clone());
        ids.strip(id, Some(key), Some(&content));
        content
    }

    /// The widgets `members` and the guide plots `guides` with their lengths, by their sides, in a
    /// stack on each side that wraps: the widgets first, then the guides, each at its length, apart
    /// by the largest offset among the widgets and the guides of the side along a line, and each
    /// line past the offset that its members' thickness holds, with the id of each widget from
    /// `id`. A guide takes its own thickness and stands at most at the length that its view sets.
    fn widget_stacks(
        &self,
        members: impl Iterator<Item = usize>,
        guides: impl Iterator<Item = (usize, f32)>,
        id: impl Fn(usize) -> SlabId,
        ids: &mut Ids,
    ) -> Vec<(Side, SlabStack<SlabId>)> {
        let members = (members.map(|widget| (self.widgets[widget].side, Member::Widget(widget))))
            .chain(guides.map(|(guide, length)| {
                let side = guide_side(self.resolved.tree.plots[guide].plot);
                (side, Member::Guide(guide, length))
            }));
        let mut sides: Vec<(GuideSide, Vec<Member>)> = Vec::new();
        for (side, member) in members {
            match sides.iter_mut().find(|(known, _)| *known == side) {
                Some((_, members)) => members.push(member),
                None => sides.push((side, vec![member])),
            }
        }
        sides
            .into_iter()
            .map(|(side, members)| {
                let gap = (members.iter())
                    .map(|member| match *member {
                        Member::Widget(widget) => self.widgets[widget].offset,
                        Member::Guide(guide, _) => self.guide_offset(guide),
                    })
                    .fold(0.0f32, f32::max);
                let slabs = members.iter().map(|member| match *member {
                    Member::Widget(widget) => {
                        let id = ids.slab(id(widget));
                        Slab::new()
                            .id(id)
                            .content_key(self.widget_strip(widget, id, ids))
                    }
                    Member::Guide(guide, length) => {
                        let thickness = self.guide_thickness(guide);
                        let offset = self.guide_offset(guide);
                        let id = ids.slab(SlabId::Plot(guide));
                        let path = &self.resolved.tree.plots[guide].path;
                        ids.nodes.insert(path.clone(), id);
                        ids.stacked.insert(guide, (thickness, offset));
                        Slab::new()
                            .id(id)
                            .min_size(across(side, thickness + offset))
                            .max_content(length)
                            .max_length(length)
                    }
                });
                let stack = SlabStack::new(slabs.collect::<Vec<_>>())
                    .tracks(Track::auto())
                    .gap(Gap::new(gap))
                    .wrap(Gap::new(0.0));
                (layout_side(side), stack)
            })
            .collect()
    }

    /// The thickness of the guide plot `guide` across its side: its height on the top or the
    /// bottom, and its width on the left or the right.
    fn guide_thickness(&self, guide: usize) -> f32 {
        self.guide_extent(guide, true).unwrap_or(GUIDE_THICKNESS)
    }

    /// The offset of the guide plot `guide` from what stands inside it and from its neighbors in
    /// its stack: the computed `offset` of the instance whose view it draws.
    fn guide_offset(&self, guide: usize) -> f32 {
        let layers = self.resolved.tree.layers.iter().enumerate();
        (layers.filter(|(_, layer)| layer.plot == guide))
            .find_map(|(index, _)| self.nodes.components[index])
            .and_then(|node| self.styles[node].number(Property::Offset))
            .unwrap_or(0.0)
            .max(0.0)
    }

    /// The length that the view of the guide plot `guide` sets along its side, its width on the
    /// top or the bottom and its height on the left or the right, or `None` for a guide that
    /// spans its plot's length.
    fn guide_length(&self, guide: usize) -> Option<f32> {
        self.guide_extent(guide, false)
    }

    /// The largest length that the view of the guide plot `guide` sets along its side, its
    /// `max-width` on the top or the bottom and its `max-height` on the left or the right, or
    /// `None` when unset (`none`).
    fn guide_max_length(&self, guide: usize) -> Option<f32> {
        let guide_ref = &self.resolved.tree.plots[guide];
        let property = match guide_side(guide_ref.plot).is_vertical() {
            true => Property::MaxHeight,
            false => Property::MaxWidth,
        };
        self.plot_area_style(guide).number(property)
    }

    /// Where a guide plot capped by `max-width` or `max-height` stands along its side: centered by
    /// default (`auto` or `center`), or at the start (`left`) or end (`right`).
    fn guide_align(&self, guide: usize) -> Position {
        plot_align(self.plot_area_style(guide))
    }

    /// The size that the view of the guide plot `guide` sets across its side when `across`
    /// holds, and along its side otherwise: its width when the two agree on the left or the
    /// right, and its height otherwise.
    fn guide_extent(&self, guide: usize, across: bool) -> Option<f32> {
        let guide_ref = &self.resolved.tree.plots[guide];
        let property = match guide_side(guide_ref.plot).is_vertical() == across {
            true => Property::Width,
            false => Property::Height,
        };
        self.plot_area_style(guide).number(property)
    }

    fn plot_area_style(&self, plot: usize) -> &ComputedStyle {
        &self.styles[self.nodes.plot_areas[plot]]
    }

    /// The computed style of the `plot` of the node at `path`.
    fn plot_style(&self, path: &str) -> &ComputedStyle {
        &self.styles[self.nodes.plot(path).plot]
    }

    /// The node in the slot `slot`, which is the root of its table when `table_root` holds.
    fn node(
        &self,
        node: &proto::Node,
        slot: &str,
        table_root: bool,
        ids: &mut Ids,
    ) -> Layout<SlabId> {
        let path = node_path(node, slot);
        let item = self.nodes.items.get(&path).map(|&i| &self.styles[i]);
        let parent = ids.layer;
        if item.is_some_and(|style| style.keyword(Property::Position) == Some("relative")) {
            ids.next_layer += 1;
            ids.layer = ids.next_layer;
        }
        let layout = self.in_flow(node, slot, table_root, ids);
        let layout = if let Some(Node::Layout(group)) = &node.node {
            let style = self.plot_style(&path);
            if !style.is_hidden()
                && (item.is_none() || style.keyword(Property::Position) != Some("static"))
            {
                self.attach(layout, group, &path, ids)
            } else {
                layout
            }
        } else {
            layout
        };
        ids.layer = parent;
        // Direct layout children get the offset on their outer sizing
        // wrapper so percentages resolve against the actual parent.
        if item.is_none() && matches!(node.node, Some(Node::Layout(_))) {
            position::relative(layout, self.plot_style(&path))
        } else {
            layout
        }
    }

    fn in_flow(
        &self,
        node: &proto::Node,
        slot: &str,
        table_root: bool,
        ids: &mut Ids,
    ) -> Layout<SlabId> {
        let path = node_path(node, slot);
        // A facet wrap hosts the strip on the child itself. Fit a standalone
        // control to its contents. Parents allocate nested slots explicitly.
        macro_rules! boxed {
            ($node:expr,$fit:expr) => {{
                let mut node = $node;
                if slot == "root" {
                    for direction in $fit {
                        node = node.place(direction, Placement::fit(Position::Start));
                    }
                }
                for (side, hosted) in self.host_slabs(&path, ids) {
                    node = match hosted {
                        Hosted::Slab(slab) => node.slab(side, slab),
                        Hosted::Stack(stack) => node.slab_stack(side, stack),
                    };
                }
                node.into()
            }};
        }
        match node.node.as_ref().expect("a valid node has a kind") {
            Node::Text(_) => {
                if self.plot_style(&path).is_hidden() {
                    return Leaf::new().into();
                }
                let size = self.labels[&path].size;
                // Keep the full advance for max-content. A definite box or
                // upper bound can be smaller than an unwrapped label.
                let style = self.plot_style(&path);
                let minimum = |natural: f32, size, max| {
                    natural
                        .min(style.number(size).unwrap_or(natural))
                        .min(style.number(max).unwrap_or(natural))
                };
                boxed!(
                    Leaf::new()
                        .id(ids.node(&path))
                        .min_width(minimum(size.width, Property::Width, Property::MaxWidth))
                        .min_height(minimum(size.height, Property::Height, Property::MaxHeight))
                        .max_content(size),
                    [Direction::Horizontal, Direction::Vertical]
                )
            }
            Node::Layout(p) => {
                let style = self.plot_style(&path);
                if style.is_hidden() {
                    return Leaf::new().into();
                }
                let justify = |default| match style.keyword(Property::JustifyContent) {
                    Some("start") => Distribute::Start,
                    Some("center") => Distribute::Center,
                    Some("end") => Distribute::End,
                    Some("space-between") => Distribute::SpaceBetween,
                    Some("space-around") => Distribute::SpaceAround,
                    Some("space-evenly") => Distribute::SpaceEvenly,
                    _ => default,
                };
                if let Some(plan) = self.grids.get(&path) {
                    let mut grid =
                        Grid::new(plan.columns.iter().cloned(), plan.rows.iter().cloned())
                            .independent_cells()
                            .id(ids.node(&path))
                            .padding(padding(style))
                            .column_gap(Gap::new(style_number(style, Property::ColumnGap)))
                            .row_gap(Gap::new(style_number(style, Property::RowGap)))
                            .distribute(Direction::Horizontal, justify(Distribute::Stretch));
                    for cell in &plan.cells {
                        let child = &p.children[cell.index];
                        let slot = format!("{path}.children[{}]", cell.index);
                        let item = &self.styles[self.nodes.items[&node_path(child, &slot)]];
                        let content = if item.is_hidden() {
                            Leaf::new().into()
                        } else {
                            self.node(child, &slot, true, ids)
                        };
                        let slot =
                            GridSlot::new(cell.column, cell.row).span(cell.columns, cell.rows);
                        grid = grid.child(slot, grid_item(content, style, item));
                    }
                    return boxed!(grid, []);
                }
                let column = style.keyword(Property::FlexDirection) == Some("column");
                let mut flex = if column {
                    Flex::column()
                } else if style.keyword(Property::FlexWrap) == Some("wrap") {
                    Flex::wrap(if style.keyword(Property::WrapMode) == Some("column") {
                        FlexWrap::OnePerLine
                    } else {
                        FlexWrap::Greedy
                    })
                } else {
                    Flex::row()
                }
                .id(ids.node(&path))
                .padding(padding(style))
                .column_gap(style_number(style, Property::ColumnGap))
                .row_gap(style_number(style, Property::RowGap))
                .align_items(alignment(style.keyword(Property::AlignItems)))
                .justify_content(justify(Distribute::Start));
                let mut in_flow = false;
                for (i, child) in p.children.iter().enumerate() {
                    let slot = format!("{path}.children[{i}]");
                    let item = &self.styles[self.nodes.items[&node_path(child, &slot)]];
                    if position::absolute(item) {
                        continue;
                    }
                    let content = if item.is_hidden() {
                        if !child.item.as_ref().is_some_and(|p| p.reserve) {
                            continue;
                        }
                        Leaf::new().into()
                    } else {
                        self.node(child, &slot, true, ids)
                    };
                    in_flow = true;
                    flex = flex.item(flex_item(content, item, column));
                }
                if !in_flow {
                    return boxed!(flex, []);
                }
                boxed!(
                    flex,
                    [if column {
                        Direction::Horizontal
                    } else {
                        Direction::Vertical
                    }]
                )
            }
            Node::Concat(concat) => self.concat(concat, slot, &path, table_root, ids),
            Node::Wrap(wrap) => self.wrap(wrap, &path, ids),
            Node::Plot(_) => {
                let plot = (self.resolved.tree.plots.iter())
                    .position(|plot| plot.path == path)
                    .expect("the tree has every plot");
                self.plot(plot, ids)
            }
            Node::Widget(_) => {
                let leaf = (self.resolved.tree.leaves.iter())
                    .position(|leaf| leaf.path == path)
                    .expect("the tree has every leaf");
                let widget = (self.widgets.iter()).position(
                    |widget| matches!(widget.place, WidgetPlace::Leaf(own) if own == leaf),
                );
                // A leaf whose widget does not draw keeps its place, as an empty cell does.
                let Some(widget) = widget else {
                    return Leaf::new().id(ids.node(&path)).into();
                };
                let id = ids.slab(SlabId::Leaf(widget));
                let content = self.widget_strip(widget, id, ids);
                let in_layout = self.nodes.items.contains_key(&path);
                ids.nodes.insert(path, id);
                // The leaf fills the width of its cell, from the top of the cell, at the height
                // that its widget needs at that width. An empty slab on each of its sides keeps
                // the guides of the plots beside it from merging past it.
                let mut leaf = Leaf::new()
                    .id(id)
                    .content_key(content)
                    .place(Direction::Vertical, Placement::fit(Position::Start));
                if let Some(width) = self.widgets[widget].width.filter(|_| !in_layout) {
                    leaf = leaf.min_width(width).max_width(width);
                }
                for side in Side::ALL {
                    leaf = leaf.slab(side, Slab::new());
                }
                leaf.into()
            }
            Node::Empty(_) => {
                let id = ids.node(&path);
                let SlabId::Node(cell) = id else {
                    unreachable!("a node's id is `SlabId::Node`");
                };
                let mut leaf = Leaf::new().id(id);
                let axes = self.empty_axes(slot, &path);
                for (side, slab) in self.axis_slabs(AxisHost::Empty(cell), &axes, ids) {
                    leaf = leaf.slab(side, slab);
                }
                for (side, hosted) in self.host_slabs(&path, ids) {
                    leaf = match hosted {
                        Hosted::Slab(slab) => leaf.slab(side, slab),
                        Hosted::Stack(stack) => leaf.slab_stack(side, stack),
                    };
                }
                leaf.into()
            }
        }
    }

    /// The slabs that the node at `path` hosts beyond its own guides: the facets that it holds,
    /// nearest first, the legends that it merges for the plots below it, and then its title, which
    /// runs along the whole side.
    fn host_slabs(&self, path: &str, ids: &mut Ids) -> Vec<(Side, Hosted)> {
        let mut slabs = Vec::new();
        for (index, facet) in self.guides.facets.iter().enumerate() {
            if facet.host != path {
                continue;
            }
            for (part, facet_part) in FACET_PARTS.into_iter().enumerate() {
                let id = ids.slab(SlabId::Facet { facet: index, part });
                let content = facet.guide.content_key(facet_part);
                let key = StripKey::Facet {
                    name: facet.name.clone(),
                    host: path.to_string(),
                    part,
                };
                ids.strip(id, Some(key), Some(&content));
                slabs.push((
                    layout_side(facet.side),
                    Hosted::Slab(
                        Slab::new()
                            .id(id)
                            .tag(TagKey::Facet {
                                name: facet.name.clone(),
                                part,
                            })
                            .content_key(content),
                    ),
                ));
            }
        }
        let mut sides: Vec<(GuideSide, Vec<usize>)> = Vec::new();
        for (index, legend) in self.guides.legends.iter().enumerate() {
            if self.owner(legend.group) != path || !self.held(index) {
                continue;
            }
            match sides.iter_mut().find(|(side, _)| *side == legend.side) {
                Some((_, members)) => members.push(index),
                None => sides.push((legend.side, vec![index])),
            }
        }
        for (side, members) in sides {
            let stack = self.legend_stack(&members, SlabId::HeldLegend, path, ids);
            slabs.push((layout_side(side), Hosted::Stack(stack)));
        }
        let held =
            (0..self.widgets.len()).filter(|&widget| self.widget_owner(widget) == Some(path));
        let plots = &self.resolved.tree.plots;
        let guides = (0..plots.len())
            .filter(|&guide| (plots[guide].host).is_some_and(|host| plots[host].path == path))
            .filter_map(|guide| Some((guide, self.guide_length(guide)?)));
        for (side, stack) in self.widget_stacks(held, guides, SlabId::Widget, ids) {
            slabs.push((side, Hosted::Stack(stack)));
        }
        if let Some(index) = self.guides.title_of.get(path) {
            let id = ids.slab(SlabId::Title(*index));
            ids.strip(id, Some(StripKey::Title(path.to_string())), None);
            slabs.push((
                layout_side(self.guides.titles[*index].side),
                Hosted::Slab(Slab::new().id(id).full()),
            ));
        }
        slabs
    }

    /// Whether the concat or the wrap that owns the scales of a legend holds it, because its rule
    /// merges the legend: one legend stands on the node for the plots below it.
    fn held(&self, legend: usize) -> bool {
        let legend = &self.guides.legends[legend];
        match node_rules(self.chart, self.owner(legend.group)) {
            Some((rules, wrap)) => rule(rules, Part::Legend, wrap) == PartRuleKind::Merge,
            None => false,
        }
    }

    /// A stack of the legends `members` along their side, apart by the largest offset among them,
    /// with the id of each from `id`. A legend takes the length that its entries need, and a
    /// colorbar shares the rest, up to its longest length. `holder` names what holds the stack: a
    /// plot by its name, or a concat or a wrap by its path.
    fn legend_stack(
        &self,
        members: &[usize],
        id: impl Fn(usize) -> SlabId,
        holder: &str,
        ids: &mut Ids,
    ) -> SlabStack<SlabId> {
        let mut slabs = Vec::new();
        let mut tracks = Vec::new();
        let mut gap: f32 = 0.0;
        for index in members {
            let legend = &self.guides.legends[*index];
            let id = ids.slab(id(*index));
            let content = format!("legend {index}");
            let key = self.identities[legend.group]
                .as_ref()
                .map(|identity| StripKey::Legend {
                    scale: scale_name(identity),
                    holder: holder.to_string(),
                });
            ids.strip(id, key, Some(&content));
            let mut slab = Slab::new().id(id).content_key(content);
            if let Some(length) = legend.max_length {
                slab = slab.max_length(length);
            }
            // A colorbar's track stops at its longest length, so the legends after it stand
            // beside its end.
            tracks.push(match (&legend.guide, legend.max_length) {
                (LegendGuide::Legend(_), _) => Track::auto(),
                (LegendGuide::Colorbar(_), Some(length)) => Track::fr_max(1.0, length),
                (LegendGuide::Colorbar(_), None) => Track::fr(1.0),
            });
            slabs.push(slab);
            gap = gap.max(legend.offset);
        }
        let key = (members.iter())
            .map(|index| index.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let mut stack = SlabStack::new(slabs)
            .gap(Gap::new(gap))
            .content_key(format!("legends {key}"));
        for (index, track) in tracks.into_iter().enumerate() {
            stack = stack.track(index, track);
        }
        stack
    }

    /// The gap between the children of the composition at `path`. With `clear`, the gap stands
    /// between a child and the guides of the child beside it, so the axis of a plot does not
    /// touch a widget leaf.
    fn gap(&self, path: &str, clear: bool) -> Gap {
        let style = self.plot_style(path);
        let row = style_number(style, Property::RowGap);
        let column = style_number(style, Property::ColumnGap);
        let gap = row.max(column);
        match clear {
            true => Gap::new(gap).clearance(gap),
            false => Gap::new(gap),
        }
    }

    fn concat(
        &self,
        concat: &proto::Concat,
        slot: &str,
        path: &str,
        table_root: bool,
        ids: &mut Ids,
    ) -> Layout<SlabId> {
        let id = ids.node(path);
        let along = match proto::Direction::try_from(concat.direction) {
            Ok(proto::Direction::Column) => 1,
            _ => 0,
        };
        // A panel, a concat of widget leaves alone, is one cell of the table around it and a
        // table of its own, as the tables of the format place it, so it shares no track with the
        // concat around it or with the panels inside it, and a panel of widgets beside a plot
        // keeps the sizes of its contents. An empty slab on each of its sides keeps the guides
        // of the plots beside it from merging past it.
        let panel = widgets_alone(&concat.children);
        let children: Vec<Layout<SlabId>> = (concat.children.iter().enumerate())
            .map(|(index, child)| {
                self.node(child, &format!("{path}.children[{index}]"), panel, ids)
            })
            .collect();
        // The widget leaves of a concat with plots stand apart from the guides of the plots.
        let beside = !panel && (concat.children.iter()).any(|child| widgets_alone([child]));
        let gap = self.gap(path, beside);
        let mut tracks = Vec::new();
        if panel {
            // Each child stands in one track of the panel's own table, with the size that the
            // table gives the track, or else the size of its content.
            for index in 0..concat.children.len() {
                let tables = &self.resolved.tables;
                let size = (tables.place(&format!("{path}.children[{index}]")))
                    .and_then(|place| tables.size(place.table, along, place.tracks[along].start));
                tracks.push((
                    index,
                    size.map_or_else(Track::auto, |size| track(Some(size))),
                ));
            }
        } else if let Some(place) = self.resolved.tables.place(slot) {
            // Each track that the concat spans, with the size that the table gives it and the tag
            // of a match, so every sequence of the table declares it alike. A track of widget
            // leaves or panels and no plot of its own takes the size of its content where the
            // table gives it none.
            for (offset, index) in place.tracks[along].clone().enumerate() {
                let size = self.resolved.tables.size(place.table, along, index);
                let matched = (self.resolved.matches.tracks).contains(&(place.table, along, index));
                let content = size.is_none() && ids.content.contains(&(place.table, along, index));
                if size.is_none() && !matched && !content {
                    continue;
                }
                let mut track = match content {
                    true => Track::auto(),
                    false => track(size),
                };
                if matched {
                    track = track.tag(TagKey::Track { direction: along });
                }
                tracks.push((offset, track));
            }
        }
        let rules = self.rules(path, concat.parts.as_ref(), false);
        let matched = self.matched(path);
        // Only the outermost sequence of a table sizes its tracks, so only it distributes. A panel
        // keeps its widgets at its start along its direction, and not apart over its length, and
        // a table keeps a track of the size of its widgets at that size, so the length that its
        // tracks leave stays after them.
        let declared = [
            distribute(concat.horizontal_distribute),
            distribute(concat.vertical_distribute),
        ];
        let table = self.resolved.tables.place(slot).map(|place| place.table);
        let sized_by_widgets = |direction: usize| {
            (ids.content.iter()).any(|(own, along, _)| Some(*own) == table && *along == direction)
        };
        let start = |direction: usize| {
            let widgets = match panel {
                true => direction == along,
                false => sized_by_widgets(direction),
            };
            declared[direction].or(widgets.then_some(Distribute::Start))
        };
        let distributions = match panel || table_root {
            true => [start(0), start(1)],
            false => [None, None],
        };
        let slabs = self.host_slabs(path, ids);
        macro_rules! sequence {
            ($sequence:expr) => {{
                let mut sequence = $sequence.id(id).gap(gap).share(!panel);
                if panel {
                    for side in Side::ALL {
                        sequence = sequence.slab(side, Slab::new());
                    }
                }
                for (index, track) in tracks {
                    sequence = sequence.track(index, track);
                }
                for (tag, rule) in rules {
                    sequence = match rule {
                        Rule::Kind(PartRuleKind::Collapse) => sequence.collapse_tag(tag),
                        Rule::Kind(PartRuleKind::Merge) => sequence.merge_tag(tag),
                        Rule::Match => sequence.match_tag(tag),
                        Rule::Kind(_) => sequence,
                    };
                }
                for tag in matched {
                    sequence = sequence.match_tag(tag);
                }
                for (direction, distribute) in [Direction::Horizontal, Direction::Vertical]
                    .into_iter()
                    .zip(distributions)
                {
                    if let Some(distribute) = distribute {
                        sequence = sequence.distribute(direction, distribute);
                    }
                }
                for (side, hosted) in slabs {
                    sequence = match hosted {
                        Hosted::Slab(slab) => sequence.slab(side, slab),
                        Hosted::Stack(stack) => sequence.slab_stack(side, stack),
                    };
                }
                sequence.into()
            }};
        }
        match along {
            0 => sequence!(HConcat::new(children)),
            _ => sequence!(VConcat::new(children)),
        }
    }

    /// A wrap, whose children each start a table of their own in one cell.
    fn wrap(&self, wrap: &proto::Wrap, path: &str, ids: &mut Ids) -> Layout<SlabId> {
        let id = ids.node(path);
        let children: Vec<Layout<SlabId>> = (wrap.children.iter().enumerate())
            .map(|(index, child)| self.node(child, &format!("{path}.children[{index}]"), true, ids))
            .collect();
        // The rows of a wrap of widget leaves alone take the heights of their contents, from the
        // top of the wrap.
        let panel = widgets_alone(&wrap.children);
        let style = self.plot_style(path);
        let mut node = Wrap::new(children)
            .id(id)
            .min_column(style.number(Property::MinColumnWidth).unwrap_or(0.0))
            .gap(self.gap(path, false));
        if let Computed::Number(columns) = style.get(Property::MaxColumns) {
            node = node.max_columns(*columns as usize);
        }
        match (&wrap.row_height, panel) {
            (Some(row), _) => node = node.rows(track(Some(row))),
            (None, true) => node = node.rows(Track::auto()),
            (None, false) => {}
        }
        let start = panel.then_some(Distribute::Start);
        if let Some(distribute) = distribute(wrap.distribute).or(start) {
            node = node.distribute(distribute);
        }
        let rules = self.rules(path, wrap.parts.as_ref(), true);
        for (tag, rule) in rules {
            node = match rule {
                Rule::Kind(PartRuleKind::Collapse) => node.collapse_tag(tag),
                Rule::Kind(PartRuleKind::Merge) => node.merge_tag(tag),
                Rule::Match => node.match_tag(tag),
                Rule::Kind(_) => node,
            };
        }
        for tag in self.matched(path) {
            node = node.match_tag(tag);
        }
        for (side, hosted) in self.host_slabs(path, ids) {
            node = match hosted {
                Hosted::Slab(slab) => node.slab(side, slab),
                Hosted::Stack(stack) => node.slab_stack(side, stack),
            };
        }
        node.into()
    }

    /// The tags of the tracks whose lengths the node at `path` matches.
    fn matched(&self, path: &str) -> Vec<TagKey> {
        (self.resolved.matches.owners.iter())
            .filter(|(owner, _)| owner_path(&self.nodes.nodes, owner) == path)
            .map(|(_, direction)| TagKey::Track {
                direction: *direction,
            })
            .collect()
    }

    /// The rules that the concat or the wrap at `path` declares: those of the parts of the guides
    /// of the scales that it owns and of the facets that it owns, and of the axis titles and the
    /// attributions of the plots below it. It matches the thickness of the labels of the facets
    /// that it owns, so the titles beyond facets with and without a rule line up.
    fn rules(
        &self,
        path: &str,
        rules: Option<&proto::PartRules>,
        wrap: bool,
    ) -> Vec<(TagKey, Rule)> {
        // Each tag with at most one rule of a kind and one match, in the order of their names.
        let mut declared: BTreeMap<(String, bool), (TagKey, Rule)> = BTreeMap::new();
        let mut declare = |tag: TagKey, matched: bool, rule: Rule| {
            declared.insert((tag.to_string(), matched), (tag, rule));
        };
        for axis in &self.guides.axes {
            if self.owner(axis.group) != path {
                continue;
            }
            for (part, kind) in AXIS_RULE_PARTS.into_iter().enumerate() {
                if kind != Part::AxisTitle {
                    declare(
                        TagKey::Axis {
                            group: axis.group,
                            part,
                        },
                        false,
                        Rule::Kind(rule(rules, kind, wrap)),
                    );
                }
            }
        }
        for position in 0..self.title_positions() {
            declare(
                TagKey::AxisTitle { position },
                false,
                Rule::Kind(rule(rules, Part::AxisTitle, wrap)),
            );
        }
        for (index, legend) in self.guides.legends.iter().enumerate() {
            if self.owner(legend.group) == path && !self.held(index) {
                declare(
                    TagKey::Legends {
                        owner: path.to_string(),
                        side: legend.side,
                    },
                    false,
                    Rule::Kind(rule(rules, Part::Legend, wrap)),
                );
            }
        }
        for facet in &self.guides.facets {
            if facet.owner != path {
                continue;
            }
            for (part, kind) in FACET_RULE_PARTS.into_iter().enumerate() {
                let tag = TagKey::Facet {
                    name: facet.name.clone(),
                    part,
                };
                declare(tag, false, Rule::Kind(rule(rules, kind, facet.wrap)));
            }
            let labels = TagKey::Facet {
                name: facet.name.clone(),
                part: 0,
            };
            declare(labels, true, Rule::Match);
        }
        declare(
            TagKey::Attribution,
            false,
            Rule::Kind(rule(rules, Part::Attribution, wrap)),
        );
        declared.into_values().collect()
    }

    /// The most axes on one side of a plot, which is the number of axis title tags.
    fn title_positions(&self) -> usize {
        (self.guides.plots.iter())
            .flat_map(|plot| (plot.axes.iter()).map(|&axis| self.position(&plot.axes, axis) + 1))
            .max()
            .unwrap_or(0)
    }

    /// The position of the axis `axis` among the axes `axes` of a plot on its side, from the plot
    /// out.
    fn position(&self, axes: &[usize], axis: usize) -> usize {
        let side = self.guides.axes[axis].side;
        (axes.iter())
            .take_while(|&&other| other != axis)
            .filter(|&&other| self.guides.axes[other].side == side)
            .count()
    }

    /// The slabs of the parts of the axes `axes` on `host`, with the tags that their owners' rules
    /// act on. An empty cell hosts only the parts that its owner's rule collapses or merges, so a
    /// collapsed part can stand at the edge of its lane past the cell, and a merged part keeps
    /// one run.
    fn axis_slabs(
        &self,
        host: AxisHost,
        axes: &[usize],
        ids: &mut Ids,
    ) -> Vec<(Side, Slab<SlabId>)> {
        let mut slabs = Vec::new();
        let host_name = match host {
            AxisHost::Plot(plot) => self.resolved.tree.plots[plot].identity.name(),
            AxisHost::Empty(cell) => format!("empty {cell}"),
        };
        for &axis_index in axes {
            let axis = &self.guides.axes[axis_index];
            let owner_rules = node_rules(self.chart, self.owner(axis.group));
            for (part, kind) in AXIS_RULE_PARTS.into_iter().enumerate() {
                if let AxisHost::Empty(_) = host {
                    let shared = owner_rules
                        .is_some_and(|(rules, wrap)| rule(rules, kind, wrap) != PartRuleKind::Keep);
                    if !shared {
                        continue;
                    }
                }
                let id = ids.slab(SlabId::Axis {
                    host,
                    axis: axis_index,
                    part,
                });
                let (tag, key) = match kind {
                    Part::AxisTitle => (
                        TagKey::AxisTitle {
                            position: self.position(axes, axis_index),
                        },
                        format!("axis title {}", axis.title_key),
                    ),
                    _ => (
                        TagKey::Axis {
                            group: axis.group,
                            part,
                        },
                        format!("axis {axis_index} {part} {}", axis.revision),
                    ),
                };
                let strip = self.identities[axis.group]
                    .as_ref()
                    .map(|identity| StripKey::Axis {
                        scale: scale_name(identity),
                        host: host_name.clone(),
                        part,
                    });
                ids.strip(id, strip, Some(&key));
                slabs.push((
                    layout_side(axis.side),
                    Slab::new().id(id).tag(tag).content_key(key),
                ));
            }
        }
        slabs
    }

    /// The axes whose slabs the empty cell at `path`, in the slot `slot`, hosts: the axes of the
    /// scales that a concat or a wrap holding the cell owns, which a plot in the cell's lane across
    /// the axis's side shows: its column of its table for an axis at the top or the bottom, and
    /// its row for an axis at the left or the right.
    fn empty_axes(&self, slot: &str, path: &str) -> Vec<usize> {
        let Some(place) = self.empty_place(slot) else {
            return Vec::new();
        };
        let plots = &self.resolved.tree.plots;
        (0..self.guides.axes.len())
            .filter(|&index| {
                let axis = &self.guides.axes[index];
                if !path.starts_with(&format!("{}.", self.owner(axis.group))) {
                    return false;
                }
                let lane = usize::from(axis.side.is_vertical());
                (plots.iter().enumerate()).any(|(plot, plot_ref)| {
                    self.guides.plots[plot].axes.contains(&index)
                        && (plot_ref.path.strip_suffix(".plot"))
                            .and_then(|slot| self.resolved.tables.place(slot))
                            .is_some_and(|other| {
                                other.table == place.table
                                    && other.tracks[lane] == place.tracks[lane]
                            })
                })
            })
            .collect()
    }

    /// The place in its table of the empty cell in the slot `slot` of a concat, which the tables
    /// leave out: the track after its siblings before it along the concat, and the first track of
    /// the concat across it. `None` for an empty cell of a wrap, whose children each start a
    /// table, and of a panel, whose own table holds no plot.
    fn empty_place(&self, slot: &str) -> Option<Place> {
        let (parent, index) = slot.rsplit_once(".children[")?;
        let index: usize = index.strip_suffix(']')?.parse().ok()?;
        let Some(Node::Concat(concat)) = &node_at(self.chart, parent)?.node else {
            return None;
        };
        if widgets_alone(&concat.children) {
            return None;
        }
        let concat_place = self
            .resolved
            .tables
            .place(parent.strip_suffix(".concat")?)?;
        let along = match proto::Direction::try_from(concat.direction) {
            Ok(proto::Direction::Column) => 1,
            _ => 0,
        };
        let mut start = concat_place.tracks[along].start;
        for sibling in 0..index {
            start = match self
                .resolved
                .tables
                .place(&format!("{parent}.children[{sibling}]"))
            {
                Some(place) => place.tracks[along].end,
                None => start + 1,
            };
        }
        let mut tracks = concat_place.tracks.clone();
        tracks[along] = start..start + 1;
        tracks[1 - along] = tracks[1 - along].start..tracks[1 - along].start + 1;
        Some(Place {
            table: concat_place.table,
            tracks,
        })
    }

    /// The leaf of a plot with its guides: the slabs of its axes nearest the plot, then the guide
    /// plots without a length, then a stack of the legends and colorbars of each owner and part
    /// on each side that has some, then its attribution, and the facets, the stacks of widgets
    /// and guide plots with a length, and the title that it holds, outermost.
    fn plot(&self, plot: usize, ids: &mut Ids) -> Layout<SlabId> {
        let guides = self.guides;
        let plot_guides = &guides.plots[plot];
        let plot_ref = &self.resolved.tree.plots[plot];
        // The name of the plot, which the identities of its strips hold.
        let name = plot_ref.identity.name();
        let id = SlabId::Plot(plot);
        ids.order.insert(id, ids.layer);
        ids.nodes.insert(plot_ref.path.clone(), id);
        let style = self.plot_area_style(plot);
        let [width, height] = ids.bounds[plot];
        let mut leaf = Leaf::new()
            .id(id)
            .min_width(width.min)
            .max_width(width.max)
            .min_height(height.min)
            .max_height(height.max);
        if width.max.is_finite() && style.number(Property::Width).is_none() {
            leaf = leaf.place(Direction::Horizontal, Placement::stretch(plot_align(style)));
        }
        // A polar plot keeps the aspect of its sector. With aspect-ratio: auto,
        // a geo plot fits its projection and a canvas uses its view box to size
        // a free axis. The canvas fits the drawing itself when both axes are fixed.
        let geo = self.geo_plots.guide(plot);
        let view = match &plot_ref.plot.coord {
            Some(avenger_chart::proto::plot::Coord::Canvas(canvas)) => {
                canvas.options.as_ref().and_then(|options| options.bounds())
            }
            _ => None,
        };
        // Only an explicit preference that survives the cascade overrides
        // a view box or a discrete scale's natural step size.
        let styled = [
            Property::ContainIntrinsicWidth,
            Property::ContainIntrinsicHeight,
        ]
        .map(|property| style.number(property));
        let preferred = [
            plot_ref.plot.preferred_width.and(styled[0]),
            plot_ref.plot.preferred_height.and(styled[1]),
        ];
        leaf = match (
            Sector::of_plot(plot_ref.plot),
            style.get(Property::AspectRatio),
        ) {
            (Some(sector), _) => leaf.aspect(sector.aspect()),
            (None, Computed::Ratio(ratio)) => leaf.aspect(*ratio),
            (None, Computed::Keyword("auto")) => {
                if let Some([_, _, w, h]) = view {
                    // The view box sizes each free axis unless that axis
                    // has an explicit preference in the cascade.
                    let ratio = (w / h) as f32;
                    match (preferred[0].is_some(), preferred[1].is_some()) {
                        (false, false) => leaf.natural_aspect(ratio),
                        (false, true) => leaf.natural_aspect_for(Direction::Horizontal, ratio),
                        (true, false) => leaf.natural_aspect_for(Direction::Vertical, ratio),
                        (true, true) => leaf,
                    }
                } else if let Some(ratio) = geo.and_then(|geo| geo.aspect) {
                    leaf.aspect(ratio)
                } else {
                    leaf
                }
            }
            _ => leaf,
        };
        for (side, (guide_side, _)) in geo.into_iter().flat_map(|geo| &geo.labels).enumerate() {
            let id = ids.slab(SlabId::Graticule { plot, side });
            let key = StripKey::Graticule {
                plot: name.clone(),
                side: *guide_side,
            };
            ids.strip(id, Some(key), None);
            leaf = leaf.slab(layout_side(*guide_side), Slab::new().id(id));
        }
        // The computed `contain-intrinsic-size` is the size that the plot counts at in a chart that
        // takes its natural size, which a host's size or the chart's size stretches.
        let natural = view
            .map(|[_, _, w, h]| [Some(w as f32), Some(h as f32)])
            .unwrap_or(self.natural[plot]);
        let intrinsic: [_; 2] = std::array::from_fn(|i| preferred[i].or(natural[i]).or(styled[i]));
        if intrinsic.iter().any(Option::is_some) {
            let [width, height] = intrinsic.map(|size| size.unwrap_or(0.0));
            leaf = leaf.max_content(Size::new(width, height));
        }
        for (side, slab) in self.axis_slabs(AxisHost::Plot(plot), &plot_guides.axes, ids) {
            leaf = leaf.slab(side, slab);
        }
        // Each guide of the plot whose view sets no length along its side stands past its axes on
        // its side, along the plot's length, at its own thickness. A guide with a length stands
        // in the stack of the plot's widgets on its side, which `host_slabs` adds.
        for (guide, guide_ref) in self.resolved.tree.plots.iter().enumerate() {
            if guide_ref.host != Some(plot) || self.guide_length(guide).is_some() {
                continue;
            }
            let side = guide_side(guide_ref.plot);
            let thickness = self.guide_thickness(guide);
            let offset = self.guide_offset(guide);
            let id = ids.slab(SlabId::Plot(guide));
            ids.nodes.insert(guide_ref.path.clone(), id);
            ids.stacked.insert(guide, (thickness, offset));
            let mut slab = Slab::new()
                .id(id)
                .min_size(across(side, thickness + offset))
                .space();
            if let Some(max_length) = self.guide_max_length(guide) {
                slab = slab
                    .max_length(max_length)
                    .place(Placement::stretch(self.guide_align(guide)));
            }
            leaf = leaf.slab(layout_side(side), slab);
        }
        // The legends of the scales that the plot owns stand in one stack on each side, and those
        // of each node that owns a scale of the plot and keeps or collapses its legends stand in a
        // stack for each side and part, which follows the node's rule for the part.
        let mut stacks: Vec<(TagKey, GuideSide, Vec<usize>)> = Vec::new();
        for &legend_index in &plot_guides.legends {
            if self.held(legend_index) {
                continue;
            }
            let legend = &guides.legends[legend_index];
            let owner = self.owner(legend.group);
            let tag = match owner == plot_ref.path {
                true => TagKey::PlotLegends {
                    plot: plot_ref.path.clone(),
                    side: legend.side,
                },
                false => TagKey::Legends {
                    owner: owner.to_string(),
                    side: legend.side,
                },
            };
            match stacks.iter_mut().find(|(known, _, _)| *known == tag) {
                Some((_, _, members)) => members.push(legend_index),
                None => stacks.push((tag, legend.side, vec![legend_index])),
            }
        }
        // The legends run along the space of the plot, so beside a plot that keeps its aspect they
        // may pass its short side rather than squeeze and widen as the plot shrinks.
        for (tag, side, members) in stacks {
            let stack = self
                .legend_stack(
                    &members,
                    |legend| SlabId::Legend { plot, legend },
                    &name,
                    ids,
                )
                .tag(tag)
                .space();
            leaf = leaf.slab_stack(layout_side(side), stack);
        }
        if let Some(index) = plot_guides.attribution {
            let attribution = &guides.attributions[index];
            let id = ids.slab(SlabId::Attribution(index));
            let content = attribution.attribution.content_key();
            let key = StripKey::Attribution(name.clone());
            ids.strip(id, Some(key), Some(&content));
            leaf = leaf.slab(
                layout_side(attribution.side),
                Slab::new()
                    .id(id)
                    .tag(TagKey::Attribution)
                    .content_key(content),
            );
        }
        for (side, hosted) in self.host_slabs(&plot_ref.path, ids) {
            leaf = match hosted {
                Hosted::Slab(slab) => leaf.slab(side, slab),
                Hosted::Stack(stack) => leaf.slab_stack(side, stack),
            };
        }
        leaf.into()
    }
}

/// The options of the solve: the size of each dimension that the host or the chart gives, and the
/// max-content size of the others, inside the chart's computed padding.
pub(crate) fn solve_options(size: [Option<f32>; 2], chart: &ComputedStyle) -> SolveOptions {
    let padding = |property| style_number(chart, property);
    SolveOptions {
        width: size[0],
        height: size[1],
        padding: Edges {
            top: padding(Property::PaddingTop),
            right: padding(Property::PaddingRight),
            bottom: padding(Property::PaddingBottom),
            left: padding(Property::PaddingLeft),
        },
        ..SolveOptions::default()
    }
}

/// The side of the guide of a slab, and its offset from what stands inside it.
fn placement(guides: &Guides, id: &SlabId) -> Option<(GuideSide, f32)> {
    Some(match id {
        SlabId::Axis { axis, part, .. } => {
            let axis = &guides.axes[*axis];
            (axis.side, if *part == 0 { axis.offset } else { 0.0 })
        }
        SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend) => {
            let legend = &guides.legends[*legend];
            (legend.side, legend.offset)
        }
        SlabId::Title(index) => {
            let title = &guides.titles[*index];
            (title.side, title.offset)
        }
        SlabId::Attribution(index) => {
            let attribution = &guides.attributions[*index];
            (attribution.side, attribution.offset)
        }
        SlabId::Facet { facet, .. } => (guides.facets[*facet].side, 0.0),
        SlabId::Plot(_)
        | SlabId::Node(_)
        | SlabId::Graticule { .. }
        | SlabId::Widget(_)
        | SlabId::Leaf(_) => return None,
    })
}

/// The answers of a chart's guides to the layout.
pub(crate) struct Measurer<'a> {
    pub(crate) guides: &'a Guides,
    pub(crate) geo_plots: &'a GeoPlots,
    pub(crate) widgets: &'a [PreparedWidget],
    /// The label engine, which measures the widgets of leaves at the widths of their cells.
    pub(crate) engine: &'a LabelEngine,
    /// The floor of each strip that has one, from [`strip_floors`], which holds during the
    /// solve, so an answer depends only on its id and its length.
    pub(crate) floors: &'a HashMap<SlabId, Floor>,
    /// Whether a floor raised an answer above what its content measures.
    pub(crate) raised: bool,
}

/// The floor that each strip of `lowered` answers with: its own floor, or for a strip that shares
/// its answers by a content key, the largest of the floors of the strips of the key, so the key
/// has one answer.
pub(crate) fn strip_floors(lowered: &Lowered, floors: &Floors) -> HashMap<SlabId, Floor> {
    let own = |id: &SlabId| {
        let key = lowered.strips.get(id)?;
        floors.strips.get(key).copied()
    };
    let mut shared: HashMap<&str, Floor> = HashMap::new();
    for (id, content) in &lowered.contents {
        if let Some(floor) = own(id) {
            let entry = shared.entry(content.as_str()).or_default();
            *entry = entry.max(floor);
        }
    }
    let mut held = HashMap::new();
    for id in &lowered.slabs {
        let floor = match lowered.contents.get(id) {
            Some(content) => shared.get(content.as_str()).copied(),
            None => own(id),
        };
        if let Some(floor) = floor {
            held.insert(*id, floor);
        }
    }
    held
}

/// Whether the solution of `measured` counts an answer below the floor of its strip in `floors`.
/// A fresh answer never does. An answer that the layout kept from before the floor grew can, so
/// the solve then asks every answer again.
pub(crate) fn below_floors(floors: &HashMap<SlabId, Floor>, measured: &Measured<SlabId>) -> bool {
    const TOLERANCE: f32 = 1e-3;
    let below =
        |answer: Option<f32>, floor: f32| answer.is_some_and(|answer| answer < floor - TOLERANCE);
    measured.measurements().any(|(id, measurement)| {
        let Some(floor) = floors.get(id) else {
            return false;
        };
        // The layout asks no size of a strip that a rule collapsed or merged into another, and
        // counts no overhang for it.
        let asked = measurement.height.is_some() || measurement.width.is_some();
        let overhang = |end: usize| below(Some(measurement.overhang[end]), floor.overhang[end]);
        below(measurement.height, floor.height)
            || below(measurement.width, floor.width)
            || (asked && (overhang(0) || overhang(1)))
    })
}

/// Grows the floor of each strip of `lowered` to the answers that the solution of `measured`
/// counts for it, and removes the floors of the strips that the chart no longer has.
pub(crate) fn grow_floors(floors: &mut Floors, lowered: &Lowered, measured: &Measured<SlabId>) {
    for (id, measurement) in measured.measurements() {
        let Some(key) = lowered.strips.get(id) else {
            continue;
        };
        let answered = Floor {
            height: measurement.height.unwrap_or(0.0),
            width: measurement.width.unwrap_or(0.0),
            overhang: measurement.overhang,
        };
        match floors.strips.get_mut(key) {
            Some(floor) => *floor = floor.max(answered),
            None => {
                floors.strips.insert(key.clone(), answered);
            }
        }
    }
    let present: HashSet<&StripKey> = lowered.strips.values().collect();
    floors.strips.retain(|key, _| present.contains(key));
}

impl Measurer<'_> {
    fn extent(&self, id: &SlabId, length: f32) -> Option<PartExtent> {
        let guides = self.guides;
        // The labels of a graticule take the thickness that the graticule measures at any length.
        if let SlabId::Graticule { plot, side } = id {
            return Some(self.geo_plots.guide(*plot)?.labels[*side].1.clone());
        }
        // A widget takes its thickness at any length, with its offset.
        if let SlabId::Widget(widget) = id {
            let widget = &self.widgets[*widget];
            return Some(PartExtent {
                thickness: widget.extent()[1] + widget.offset,
                overhang: [0.0, 0.0],
                holds: 0.0..=f32::INFINITY,
            });
        }
        let extent = match id {
            SlabId::Axis { axis, part, .. } => {
                guides.axes[*axis].axis.extent(AXIS_PARTS[*part], length)
            }
            SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend) => {
                match &guides.legends[*legend].guide {
                    LegendGuide::Legend(legend) => legend.extent(length),
                    LegendGuide::Colorbar(colorbar) => colorbar.extent(length),
                }
            }
            SlabId::Title(index) => guides.titles[*index].title.extent(length),
            SlabId::Attribution(index) => guides.attributions[*index].attribution.extent(length),
            SlabId::Facet { facet, part } => guides.facets[*facet]
                .guide
                .extent(FACET_PARTS[*part], length),
            SlabId::Plot(_)
            | SlabId::Node(_)
            | SlabId::Graticule { .. }
            | SlabId::Widget(_)
            | SlabId::Leaf(_) => return None,
        };
        let (_, offset) = placement(guides, id)?;
        Some(PartExtent {
            thickness: extent.thickness + offset,
            ..extent
        })
    }
}

fn answer(extent: PartExtent) -> Measurement {
    Measurement::over(extent.thickness, extent.holds).with_overhang(extent.overhang)
}

impl Measurer<'_> {
    /// `measurement` at no less than the floor of `id`: its size at the floor that `size` reads,
    /// and its overhang at the floor of each end.
    fn held(
        &mut self,
        id: &SlabId,
        mut measurement: Measurement,
        size: impl Fn(&Floor) -> f32,
    ) -> Measurement {
        if let Some(floor) = self.floors.get(id) {
            let measured = measurement.clone();
            measurement.size = measurement.size.max(size(floor));
            for (end, least) in floor.overhang.into_iter().enumerate() {
                measurement.overhang[end] = measurement.overhang[end].max(least);
            }
            self.raised |= measurement != measured;
        }
        measurement
    }
}

impl Measure<SlabId> for Measurer<'_> {
    /// The height that the widget of a leaf needs at the width of its cell, and the thickness of
    /// a slab at its length.
    fn height(&mut self, id: &SlabId, width: f32) -> Option<Measurement> {
        let measured = match id {
            SlabId::Leaf(widget) => Some(self.widgets[*widget].height(self.engine, width)),
            _ => self.extent(id, width).map(answer),
        };
        measured.map(|measurement| self.held(id, measurement, |floor| floor.height))
    }

    /// The least width of the widget of a leaf without a `width`, and the thickness of a slab at
    /// its length.
    fn width(&mut self, id: &SlabId, height: f32) -> Option<Measurement> {
        let measured = match id {
            SlabId::Leaf(widget) => {
                let widget = &self.widgets[*widget];
                match widget.width {
                    Some(_) => None,
                    None => Some(widget.min_width(self.engine, height)),
                }
            }
            _ => self.extent(id, height).map(answer),
        };
        measured.map(|measurement| self.held(id, measurement, |floor| floor.width))
    }

    /// A legend's length with its entries on as few lines as its wrap allows, a widget's length
    /// along its side, and the preferred width of the widget of a leaf. A leaf has no preferred
    /// height, so it keeps the height that it needs at its width.
    fn max_content(&mut self, id: &SlabId, direction: Direction) -> Option<f32> {
        if let SlabId::Leaf(widget) = id {
            let [width, _] = self.widgets[*widget].preferred;
            return (direction == Direction::Horizontal).then_some(width);
        }
        if let SlabId::Widget(widget) = id {
            let widget = &self.widgets[*widget];
            let along = match widget.side.is_vertical() {
                true => Direction::Vertical,
                false => Direction::Horizontal,
            };
            return (direction == along).then_some(widget.extent()[0]);
        }
        let (SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend)) = id else {
            return None;
        };
        let slot = &self.guides.legends[*legend];
        let LegendGuide::Legend(legend) = &slot.guide else {
            return None;
        };
        let along = match slot.side.is_vertical() {
            true => Direction::Vertical,
            false => Direction::Horizontal,
        };
        (direction == along).then(|| legend.max_content())
    }
}

/// The part of `rect` of the thickness `thickness` across the side `side`, `offset` from the edge
/// of `rect` nearest what stands inside it, or all of `rect` past the offset when it is thinner.
pub(crate) fn nearest_edge(rect: Rect, side: GuideSide, thickness: f32, offset: f32) -> Rect {
    let [x, y, width, height] =
        past_offset([rect.x, rect.y, rect.width, rect.height], side, offset);
    let (width, height) = (width.max(0.0), height.max(0.0));
    match side {
        GuideSide::Top => {
            let thick = height.min(thickness);
            Rect::new(x, y + height - thick, width, thick)
        }
        GuideSide::Bottom => Rect::new(x, y, width, height.min(thickness)),
        GuideSide::Left => {
            let thick = width.min(thickness);
            Rect::new(x + width - thick, y, thick, height)
        }
        GuideSide::Right => Rect::new(x, y, width.min(thickness), height),
    }
}

/// `slot` without the offset on its side nearest what stands inside it.
fn past_offset(slot: [f32; 4], side: GuideSide, offset: f32) -> [f32; 4] {
    let [x, y, width, height] = slot;
    match side {
        GuideSide::Right => [x + offset, y, width - offset, height],
        GuideSide::Left => [x, y, width - offset, height],
        GuideSide::Bottom => [x, y + offset, width, height - offset],
        GuideSide::Top => [x, y, width, height - offset],
    }
}

/// The guides of a chart, each drawn once, in the slab that represents its slabs.
pub(crate) fn draw(
    guides: &Guides,
    lowered: &Lowered,
    solution: &Solution<SlabId>,
) -> Vec<(SlabId, SceneMark)> {
    let mut drawn = HashSet::new();
    let mut marks = Vec::new();
    for id in &lowered.slabs {
        let (Some(region), Some((side, offset))) =
            (solution.representative(id), placement(guides, id))
        else {
            continue;
        };
        if !drawn.insert(region.path.clone()) {
            continue;
        }
        let rect = region.content;
        let slot = past_offset([rect.x, rect.y, rect.width, rect.height], side, offset);
        let length = match side.is_vertical() {
            true => slot[3],
            false => slot[2],
        };
        let group = match id {
            SlabId::Axis { axis, part, .. } => {
                let axis = &guides.axes[*axis].axis;
                (axis.part(AXIS_PARTS[*part], length)).map(|group| SceneGroup {
                    origin: axis.origin(slot),
                    ..group
                })
            }
            SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend) => {
                Some(match &guides.legends[*legend].guide {
                    LegendGuide::Legend(legend) => SceneGroup {
                        origin: legend.origin(slot),
                        ..legend.marks(length).group
                    },
                    LegendGuide::Colorbar(colorbar) => SceneGroup {
                        origin: colorbar.origin(slot),
                        ..colorbar.marks(length).group
                    },
                })
            }
            SlabId::Title(index) => {
                let title = &guides.titles[*index].title;
                (title.part(length)).map(|group| SceneGroup {
                    origin: title.origin(slot),
                    ..group
                })
            }
            SlabId::Attribution(index) => {
                let attribution = &guides.attributions[*index].attribution;
                (attribution.part(length)).map(|group| SceneGroup {
                    origin: attribution.origin(slot),
                    ..group
                })
            }
            SlabId::Facet { facet, part } => {
                // The slab that draws the labels labels the children of its own facet, which line
                // up with those of the facets that it stands for.
                let facet = match &region.id {
                    Some(SlabId::Facet { facet, .. }) => *facet,
                    _ => *facet,
                };
                let facet_slot = &guides.facets[facet];
                let guide = &facet_slot.guide;
                let group = match FACET_PARTS[*part] {
                    FacetGuidePart::Labels => {
                        let bands: Option<Vec<[f32; 2]>> = (facet_slot.children.iter())
                            .map(|child| {
                                let child = solution.region(lowered.nodes.get(child)?)?.content;
                                Some(match side.is_vertical() {
                                    true => [child.y - rect.y, child.y + child.height - rect.y],
                                    false => [child.x - rect.x, child.x + child.width - rect.x],
                                })
                            })
                            .collect();
                        bands.and_then(|bands| guide.labels(&bands))
                    }
                    FacetGuidePart::Title => guide.title(length),
                };
                group.map(|group| SceneGroup {
                    origin: guide.origin(slot),
                    ..group
                })
            }
            SlabId::Plot(_)
            | SlabId::Node(_)
            | SlabId::Graticule { .. }
            | SlabId::Widget(_)
            | SlabId::Leaf(_) => None,
        };
        marks.extend(group.map(|g| (*id, SceneMark::from(g))));
    }
    marks
}

/// Each widget that draws, with the rectangle of its drawing, in tree order: the slab of a widget
/// of a guide area, past the widget's offset, and the box of a leaf.
pub(crate) fn widget_slots(
    widgets: &[PreparedWidget],
    lowered: &Lowered,
    solution: &Solution<SlabId>,
) -> Vec<(usize, [f32; 4])> {
    (lowered.slabs.iter())
        .filter_map(|id| {
            let rect = solution.region(id)?.content;
            let slot = [rect.x, rect.y, rect.width, rect.height];
            match id {
                SlabId::Widget(widget) => {
                    let side = widgets[*widget].side;
                    Some((*widget, past_offset(slot, side, widgets[*widget].offset)))
                }
                SlabId::Leaf(widget) => Some((*widget, slot)),
                _ => None,
            }
        })
        .collect()
}
