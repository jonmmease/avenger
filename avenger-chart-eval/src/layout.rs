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

mod controls;
use controls::Control;
pub(crate) use controls::Placed;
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
use avenger_guides::{
    axis::AxisPart, facet::FacetGuidePart, legend::ColorbarFloor, GuideSide, PartExtent,
};
use avenger_layout::{
    Direction, Distribute, Edges, Gap, HConcat, Layout, Leaf, Measure, Measured, Measurement,
    Placement, Position, Rect, Side, Size, Slab, SlabStack, SolveOptions, Tag, Track, VConcat,
    Wrap,
};
mod position;
use avenger_layout::{Flex, FlexItem, FlexWrap, Grid, GridSlot};
use avenger_scales::scales::ConfiguredScale;
use avenger_scenegraph::marks::{group::SceneGroup, mark::SceneMark};
use avenger_style::{Computed, ComputedStyle, ComputedStyles, Property};

use crate::{
    geo::GeoPlots,
    guides::{node_path, Guides, LegendGuide, FACET_PARTS},
    polar::Sector,
    state::{scale_name, Floor, Floors, ScaleIdentity, StripKey},
    style::{
        number as style_number,
        tree::{owner_path, StyleNodes},
    },
};

/// The floating child is solved separately, after the trigger has a position.
fn flow_children(layout: &proto::Layout) -> &[proto::Node] {
    if layout.action.as_ref().is_some_and(|a| a.popup) {
        &layout.children[..1]
    } else {
        &layout.children
    }
}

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
    /// The outer slot of a component in a host guide area.
    Control(usize),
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
    /// A placeholder slab holding the width or height of legends that disappeared on one side of
    /// a plot or container until the layout refits.
    LegendFloor(usize),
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
        alignment: usize,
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
            TagKey::Axis {
                group,
                alignment,
                part,
            } => write!(f, "axis {group} {alignment} {part}"),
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
    pub(crate) floors: &'a Floors,
    pub(crate) grids: &'a Grids,
    pub(crate) chart: &'a Chart,
    pub(crate) resolved: &'a Resolved<'a>,
    pub(crate) guides: &'a Guides,
    pub(crate) geo_plots: &'a GeoPlots,
    pub(crate) labels: &'a crate::boxes::Labels,
    pub(crate) nodes: &'a StyleNodes,
    pub(crate) styles: &'a ComputedStyles,
    /// The natural width and height of each plot that the discrete position scales with a `step`
    /// give it, which take the place of its `contain-intrinsic-size` along their directions.
    pub(crate) natural: &'a [[Option<f32>; 2]],
    /// The identity of each scale group that has one, which names the strips of its guides.
    pub(crate) identities: &'a [Option<ScaleIdentity>],
}

pub(crate) struct Panel {
    trigger: SlabId,
    owner: avenger_chart::resolve::Occurrence,
    layout: Layout<SlabId>,
    layer: usize,
}

/// A lowered chart: its layout, the ids of the slabs of its guides in tree order, the id of
/// each plot, concat, wrap, and empty cell, by its path, and the identity and the content key of
/// each strip that keeps a floor.
pub(crate) struct Lowered {
    panels: Vec<Panel>,
    pub(crate) order: HashMap<SlabId, usize>,
    /// Paint layers clipped to a host's original drawing frame.
    clips: HashMap<usize, usize>,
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
    pub(crate) controls: Vec<Control>,
}

/// The ids that the lowering hands out, with the tracks that take the sizes of their contents.
#[derive(Default)]
struct Ids {
    bounds: Vec<[Bounds; 2]>,
    order: HashMap<SlabId, usize>,
    layer: usize,
    next_layer: usize,
    clips: HashMap<usize, usize>,
    overlays: HashMap<String, Vec<avenger_layout::Overlay<SlabId>>>,
    warnings: Vec<crate::EvalWarning>,
    slabs: Vec<SlabId>,
    nodes: HashMap<String, SlabId>,
    count: usize,
    legend_floors: usize,
    /// The tracks that hold widget leaves or panels and no plot of their own, by their table,
    /// their direction, and their index.
    content: HashSet<(usize, usize, usize)>,
    strips: HashMap<SlabId, StripKey>,
    contents: HashMap<SlabId, String>,
    controls: Vec<Control>,
    error: Option<avenger_layout::LayoutError>,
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

    fn legend_floor(&mut self) -> SlabId {
        let id = SlabId::LegendFloor(self.legend_floors);
        self.legend_floors += 1;
        id
    }
}

/// A slab or a stack that a node hosts beyond its own guides.
enum Hosted {
    Slab(Slab<SlabId>),
    Stack(SlabStack<SlabId>),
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
            Some(Node::Component(c)) => {
                let mut inner = &c.children[0];
                while let Some(Node::Component(p)) = &inner.node {
                    inner = &p.children[0];
                }
                if matches!(inner.node, Some(Node::Text(_) | Node::Layout(_))) {
                    places.extend(tables.place(slot));
                }
                c.children.iter()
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
/// track. Intersect size limits only within each alignment.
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
        for alignment in &group.alignments {
            let plots = alignment.plots.iter().copied();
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
                    alignment.owner,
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
    let layout = lowering.node(lowering.chart.root(), "root", true, None, &mut ids);
    // Lower detached panels last. Their descendants share the chart's ids
    // and data but contribute no dimensions to the host.
    let mut panels = Vec::new();
    for b in &lowering.resolved.tree.boxes {
        let Node::Layout(p) = b.node else { continue };
        if !p.action.as_ref().is_some_and(|a| a.popup && !a.select_mode) {
            continue;
        }
        let Some(owner) = b.action_owner(&lowering.resolved.tree) else {
            continue;
        };
        let Some(&trigger) = ids.nodes.get(&b.path) else {
            continue;
        };
        // One layer between the host and the panel for covered widgets.
        ids.next_layer += 2;
        ids.layer = ids.next_layer;
        let layer = ids.layer;
        let slot = format!("{}.children[1]", b.path);
        let layout = lowering.node(&p.children[1], &slot, true, None, &mut ids);
        panels.push(Panel {
            trigger,
            owner,
            layout,
            layer,
        });
    }
    if let Some(error) = ids.error {
        return Err(error.into());
    }
    let mut items: Vec<_> = lowering
        .nodes
        .items
        .iter()
        .filter_map(|(path, &id)| {
            let style = &lowering.styles[id];
            if !lowering.styles.has_interactions()
                && !style.color(Property::Background).is_some_and(|c| c[3] > 0.)
                && style.keyword(Property::BorderStyle) == Some("none")
            {
                return None;
            }
            Some((id, *ids.nodes.get(path)?, format!("{path}/item")))
        })
        .collect();
    items.sort_unstable_by_key(|(id, _, _)| *id);
    Ok(Lowered {
        panels,
        order: ids.order,
        clips: ids.clips,
        layers: ids.next_layer,
        warnings: ids.warnings,
        items,
        layout,
        slabs: ids.slabs,
        nodes: ids.nodes,
        strips: ids.strips,
        contents: ids.contents,
        controls: ids.controls,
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
            .strip_prefix(if kind == "plot" {
                "controls["
            } else {
                "children["
            })?
            .strip_suffix(']')?
            .parse()
            .ok()?;
        node = match (&node.node, kind) {
            (Some(Node::Concat(concat)), "concat") => concat.children.get(index)?,
            (Some(Node::Component(p)), "component") => p.children.get(index)?,
            (Some(Node::Layout(p)), "layout") => p.children.get(index)?,
            (Some(Node::Plot(p)), "plot") => p.controls.get(index)?,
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
        let items = flow_children(layout)
            .iter()
            .enumerate()
            .filter_map(|(i, child)| {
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
            if item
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

fn flex_basis(style: &ComputedStyle, length: Property) -> Option<f32> {
    style
        .number(Property::FlexBasis)
        .or_else(|| style.number(length))
}

fn flex_item(child: Layout<SlabId>, style: &ComputedStyle, column: bool) -> FlexItem<SlabId> {
    let (basis, cross) = if column {
        (Property::Height, Direction::Horizontal)
    } else {
        (Property::Width, Direction::Vertical)
    };
    let child = sized(child, style, Some(cross));
    let (min, max) = if column {
        (Property::MinHeight, Property::MaxHeight)
    } else {
        (Property::MinWidth, Property::MaxWidth)
    };
    let mut item = FlexItem::new(position::relative(child, style))
        .grow(style_number(style, Property::FlexGrow))
        .shrink(style_number(style, Property::FlexShrink));
    if let Some(v) = flex_basis(style, basis) {
        item = item.basis(v);
    }
    if let Some(v) = style.number(min) {
        item = item.min(v);
    }
    if let Some(v) = style.number(max) {
        item = item.max(v);
    }
    if let Some(value) = style.keyword(Property::AlignSelf).filter(|v| *v != "auto") {
        item = item.align_self(alignment(Some(value)));
    }
    item
}

fn border(style: &ComputedStyle) -> Edges {
    let width = if style.keyword(Property::BorderStyle) == Some("none") {
        0.
    } else {
        style_number(style, Property::BorderWidth)
    };
    Edges {
        top: width,
        bottom: width,
        left: width,
        right: width,
    }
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

    fn axis_owner(&self, axis: &crate::guides::AxisGuide) -> &str {
        let alignment = &self.resolved.scales[axis.group].alignments[axis.alignment];
        owner_path(&self.nodes.nodes, &alignment.owner)
    }

    fn plot_area_style(&self, plot: usize) -> &ComputedStyle {
        &self.styles[self.nodes.plot_areas[plot]]
    }

    /// The computed style of the `plot` of the node at `path`.
    fn plot_style(&self, path: &str) -> &ComputedStyle {
        &self.styles[self.nodes.plot(path).plot]
    }

    /// A chain of components inherits the sizing behavior of its in-flow view.
    fn sizing_view<'n>(
        &self,
        mut node: &'n proto::Node,
        mut path: String,
        mut visit: impl FnMut(&str, &ComputedStyle),
    ) -> (Option<&'n Node>, String) {
        while let Some(Node::Component(c)) = &node.node {
            node = &c.children[0];
            path = node_path(node, &format!("{path}.children[0]"));
            let style = &self.styles[self.nodes.items[&path]];
            if style.is_hidden() || position::absolute(style) {
                return (None, path);
            }
            visit(&path, style);
        }
        (node.node.as_ref(), path)
    }

    /// The node in the slot `slot`, which is the root of its table when `table_root` holds.
    fn node(
        &self,
        node: &proto::Node,
        slot: &str,
        table_root: bool,
        item: Option<&ComputedStyle>,
        ids: &mut Ids,
    ) -> Layout<SlabId> {
        let path = node_path(node, slot);
        let parent = ids.layer;
        let outer = item.is_none()
            && node.guide.is_none()
            && matches!(node.node, Some(Node::Layout(_) | Node::Component(_)));
        let placement = item.or_else(|| outer.then(|| self.plot_style(&path)));
        if placement.is_some_and(|style| style.keyword(Property::Position) == Some("relative")) {
            ids.next_layer += 1;
            ids.layer = ids.next_layer;
        }
        let mut layout = self.in_flow(node, slot, table_root, ids);
        if let Some(controls) = ids.overlays.remove(&path) {
            for control in controls {
                layout = layout.overlay(control);
            }
        }
        let children = match &node.node {
            Some(Node::Layout(p)) => Some(flow_children(p)),
            Some(Node::Component(c)) => Some(c.children.as_slice()),
            _ => None,
        };
        let layout = if let Some(children) = children {
            let style = self.plot_style(&path);
            if !style.is_hidden()
                && (item.is_none() || style.keyword(Property::Position) != Some("static"))
            {
                self.attach(layout, children, &path, ids)
            } else {
                layout
            }
        } else {
            layout
        };
        let layout = if item.is_none()
            && node.guide.is_none()
            && matches!(node.node, Some(Node::Component(_)))
        {
            sized(layout, self.plot_style(&path), None)
        } else {
            layout
        };
        ids.layer = parent;
        // Direct layout children get the offset on their outer sizing
        // wrapper so percentages resolve against the actual parent.
        if outer {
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
            Node::Component(c) => {
                let style = self.plot_style(&path);
                if style.is_hidden() {
                    return Leaf::new().into();
                }
                let child = &c.children[0];
                let child_slot = format!("{path}.children[0]");
                let item = &self.styles[self.nodes.items[&node_path(child, &child_slot)]];
                // A hidden or positioned child contributes no dimensions to
                // its wrapper, even when the child has a definite size.
                let content = if item.is_hidden() || position::absolute(item) {
                    Leaf::new().into()
                } else {
                    let child = self.node(child, &child_slot, true, Some(item), ids);
                    position::relative(sized(child, item, None), item)
                };
                let grid = Grid::new([Track::auto()], [Track::auto()])
                    .independent_cells()
                    .id(ids.node(&path))
                    .padding(padding(style))
                    .border(border(style))
                    .child(GridSlot::new(0, 0), content);
                let fit: &[Direction] = if slot == "root" {
                    let (inner, key) = self.sizing_view(node, path.clone(), |_, _| {});
                    match inner {
                        Some(Node::Text(_)) => &[Direction::Horizontal, Direction::Vertical],
                        Some(Node::Layout(_)) if !self.grids.contains_key(&key) => {
                            if self.plot_style(&key).keyword(Property::FlexDirection)
                                == Some("column")
                            {
                                &[Direction::Horizontal]
                            } else {
                                &[Direction::Vertical]
                            }
                        }
                        _ => &[],
                    }
                } else {
                    &[]
                };
                boxed!(
                    grid,
                    fit.iter().copied().filter(|dir| {
                        let length = if *dir == Direction::Horizontal {
                            Property::Width
                        } else {
                            Property::Height
                        };
                        style.number(length).is_none()
                    })
                )
            }
            Node::Text(_) => {
                if self.plot_style(&path).is_hidden() {
                    return Leaf::new().into();
                }
                let size = self.labels[&path].size;
                // Keep the full advance for max-content. A definite box or
                // upper bound can be smaller than an unwrapped label.
                // An explicit min-width lets a flex item shrink its text
                // while preserving its natural advance for max-content.
                let style = self.plot_style(&path);
                let minimum = |natural: f32, size, max| {
                    natural
                        .min(style.number(size).unwrap_or(natural))
                        .min(style.number(max).unwrap_or(natural))
                };
                boxed!(
                    Leaf::new()
                        .padding(padding(style))
                        .border(border(style))
                        .id(ids.node(&path))
                        .min_width(minimum(
                            style
                                .number(Property::MinWidth)
                                .unwrap_or(size.width)
                                .min(size.width),
                            Property::Width,
                            Property::MaxWidth
                        ))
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
                if p.text_input.is_some() {
                    let size = crate::text_input::intrinsic_size(style);
                    return boxed!(
                        Leaf::new()
                            .padding(padding(style))
                            .border(border(style))
                            .id(ids.node(&path))
                            .min_width(
                                style
                                    .number(Property::MinWidth)
                                    .unwrap_or(size.width)
                                    .min(size.width),
                            )
                            .min_height(size.height)
                            .max_content(size),
                        [Direction::Horizontal, Direction::Vertical]
                    );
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
                            .border(border(style))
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
                            self.node(child, &slot, true, Some(item), ids)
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
                    Flex::wrap(FlexWrap::Greedy)
                } else {
                    Flex::row()
                }
                .id(ids.node(&path))
                .padding(padding(style))
                .border(border(style))
                .column_gap(style_number(style, Property::ColumnGap))
                .row_gap(style_number(style, Property::RowGap))
                .align_items(alignment(style.keyword(Property::AlignItems)))
                .justify_content(justify(Distribute::Start));
                let mut in_flow = false;
                for (i, child) in flow_children(p).iter().enumerate() {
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
                        self.node(child, &slot, true, Some(item), ids)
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
        let occupied: Vec<GuideSide> = sides.iter().map(|(side, _)| *side).collect();
        for (side, members) in sides {
            let stack = self.legend_stack(&members, SlabId::HeldLegend, path, ids);
            slabs.push((layout_side(side), Hosted::Stack(stack)));
        }
        for side in self.legend_floor_sides(path, &occupied, true) {
            let id = ids.legend_floor();
            let id = ids.slab(id);
            ids.strip(
                id,
                Some(StripKey::LegendSide {
                    holder: path.to_string(),
                    side,
                    held: true,
                }),
                None,
            );
            slabs.push((layout_side(side), Hosted::Slab(Slab::new().id(id))));
        }
        slabs.extend(self.control_slabs(path, ids));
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

    fn legend_floor_sides(
        &self,
        holder: &str,
        occupied: &[GuideSide],
        held: bool,
    ) -> Vec<GuideSide> {
        [
            GuideSide::Top,
            GuideSide::Bottom,
            GuideSide::Left,
            GuideSide::Right,
        ]
        .into_iter()
        .filter(|side| {
            !occupied.contains(side)
                && self.floors.strips.contains_key(&StripKey::LegendSide {
                    holder: holder.to_string(),
                    side: *side,
                    held,
                })
        })
        .collect()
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
                self.node(
                    child,
                    &format!("{path}.children[{index}]"),
                    panel,
                    None,
                    ids,
                )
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
            .map(|(index, child)| {
                self.node(child, &format!("{path}.children[{index}]"), true, None, ids)
            })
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
            if self.axis_owner(axis) != path {
                continue;
            }
            for (part, kind) in AXIS_RULE_PARTS.into_iter().enumerate() {
                if kind != Part::AxisTitle {
                    declare(
                        TagKey::Axis {
                            group: axis.group,
                            alignment: axis.alignment,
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
            let owner_rules = node_rules(self.chart, self.axis_owner(axis));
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
                            alignment: axis.alignment,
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
                if !path.starts_with(&format!("{}.", self.axis_owner(axis))) {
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

    /// The plot holds its axes nearest the marks, followed by its legend stacks
    /// and attribution. The outer slabs hold facets, shared legends, controls
    /// in declaration order and the title.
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
        // Plot-area lengths describe the drawing surface. The solver
        // measures any axes that also need space inside the plot box.
        let mut leaf = Leaf::new().id(id).content_bounds(
            Size::new(width.min, height.min),
            Size::new(width.max, height.max),
        );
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
        let mut intrinsic: [_; 2] =
            std::array::from_fn(|i| preferred[i].or(natural[i]).or(styled[i]));
        if let Some(host) = plot_ref.host {
            let outer = &self.resolved.tree.plots[host];
            let index = plot_ref.control_index.expect("a hosted plot has a control");
            let avenger_chart::resolve::ControlRef::View { node, slot, .. } =
                &outer.controls[index];
            let control = node_path(node, slot);
            let across = usize::from(!crate::guides::side(self.plot_style(&control)).is_vertical());
            intrinsic[across].get_or_insert(GUIDE_THICKNESS);
        }
        if intrinsic.iter().any(Option::is_some) {
            let [width, height] = intrinsic.map(|size| size.unwrap_or(0.0));
            leaf = leaf.max_content(Size::new(width, height));
        }
        for (side, slab) in self.axis_slabs(AxisHost::Plot(plot), &plot_guides.axes, ids) {
            leaf = leaf.slab(side, slab);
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
        let occupied: Vec<GuideSide> = stacks.iter().map(|(_, side, _)| *side).collect();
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
        for side in self.legend_floor_sides(&name, &occupied, false) {
            let id = ids.legend_floor();
            let id = ids.slab(id);
            ids.strip(
                id,
                Some(StripKey::LegendSide {
                    holder: name.clone(),
                    side,
                    held: false,
                }),
                None,
            );
            leaf = leaf.slab(layout_side(side), Slab::new().id(id).space());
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
        | SlabId::Control(_)
        | SlabId::Node(_)
        | SlabId::Graticule { .. }
        | SlabId::LegendFloor(_) => return None,
    })
}

/// The answers of a chart's guides to the layout.
pub(crate) struct Measurer<'a> {
    pub(crate) controls: &'a [Control],
    pub(crate) control_measurements: HashMap<usize, (f32, Measured<SlabId>)>,
    pub(crate) error: Option<avenger_layout::LayoutError>,
    pub(crate) guides: &'a Guides,
    pub(crate) geo_plots: &'a GeoPlots,
    /// The floor of each strip that has one, from [`strip_floors`], which holds during the
    /// solve, so an answer depends only on its id and its length.
    pub(crate) floors: &'a HashMap<SlabId, Floor>,
    /// The internal inset and thickness floor of each colorbar, from [`colorbar_floors`].
    pub(crate) colorbars: &'a HashMap<SlabId, ColorbarFloor>,
    /// Whether a floor raised an answer above what its content measures.
    pub(crate) raised: bool,
}

/// The floor that each strip of `lowered` answers with: its own floor, or for a strip that shares
/// its answers by a content key, the largest of the floors of the strips of the key, so the key
/// has one answer.
pub(crate) fn strip_floors(lowered: &Lowered, floors: &Floors) -> HashMap<SlabId, Floor> {
    held_strips(&lowered.slabs, &lowered.strips, &lowered.contents, floors)
}

fn held_strips(
    slabs: &[SlabId],
    strips: &HashMap<SlabId, StripKey>,
    contents: &HashMap<SlabId, String>,
    floors: &Floors,
) -> HashMap<SlabId, Floor> {
    if floors.strips.is_empty() {
        return HashMap::new();
    }
    let own = |id: &SlabId| {
        let key = strips.get(id)?;
        floors.strips.get(key).copied()
    };
    let mut shared: HashMap<&str, Floor> = HashMap::new();
    for (id, content) in contents {
        if let Some(floor) = own(id) {
            let entry = shared.entry(content.as_str()).or_default();
            *entry = entry.max(floor);
        }
    }
    let mut held = HashMap::new();
    for id in slabs {
        let floor = match contents.get(id) {
            Some(content) => shared.get(content.as_str()).copied(),
            None => own(id),
        };
        if let Some(floor) = floor {
            held.insert(*id, floor);
        }
    }
    held
}

/// The colorbar floor that each colorbar slab of `lowered` holds: its own floor, or for a strip
/// that shares its answers by a content key, the largest across the strips of the key.
pub(crate) fn colorbar_floors(
    lowered: &Lowered,
    floors: &Floors,
) -> HashMap<SlabId, ColorbarFloor> {
    held_colorbars(&lowered.slabs, &lowered.strips, &lowered.contents, floors)
}

fn held_colorbars(
    slabs: &[SlabId],
    strips: &HashMap<SlabId, StripKey>,
    contents: &HashMap<SlabId, String>,
    floors: &Floors,
) -> HashMap<SlabId, ColorbarFloor> {
    if floors.colorbars.is_empty() {
        return HashMap::new();
    }
    let own = |id: &SlabId| {
        let key = strips.get(id)?;
        floors.colorbars.get(key).copied()
    };
    let mut shared: HashMap<&str, ColorbarFloor> = HashMap::new();
    for (id, content) in contents {
        if let Some(floor) = own(id) {
            let entry = shared.entry(content.as_str()).or_default();
            *entry = entry.max(floor);
        }
    }
    let mut held = HashMap::new();
    for id in slabs {
        let floor = match contents.get(id) {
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
/// Return whether a control grew a floor hidden behind its cached host slab.
#[inline(never)]
pub(crate) fn grow_floors(
    floors: &mut Floors,
    guides: &Guides,
    lowered: &Lowered,
    measured: &Measured<SlabId>,
    placed: &Placed<'_>,
) -> bool {
    let mut control_grew = false;
    for (i, layout) in std::iter::once(measured)
        .chain(placed.controls())
        .enumerate()
    {
        for (id, measurement) in layout.measurements() {
            let Some(key) = lowered.strips.get(id) else {
                continue;
            };
            let answered = Floor {
                height: measurement.height.unwrap_or(0.0),
                width: measurement.width.unwrap_or(0.0),
                overhang: measurement.overhang,
            };
            match floors.strips.get_mut(key) {
                Some(floor) => {
                    let next = floor.max(answered);
                    control_grew |= i != 0 && next != *floor;
                    *floor = next;
                }
                None => {
                    floors.strips.insert(key.clone(), answered);
                    control_grew |= i != 0;
                }
            }
            if let (
                SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend),
                StripKey::Legend { holder, .. },
            ) = (id, key)
            {
                let side = guides.legends[*legend].side;
                let held = matches!(id, SlabId::HeldLegend(_));
                let side_key = StripKey::LegendSide {
                    holder: holder.clone(),
                    side,
                    held,
                };
                match floors.strips.get_mut(&side_key) {
                    Some(floor) => {
                        let next = floor.max(answered);
                        control_grew |= i != 0 && next != *floor;
                        *floor = next;
                    }
                    None => {
                        floors.strips.insert(side_key, answered);
                        control_grew |= i != 0;
                    }
                }
            }
        }
    }
    for id in &lowered.slabs {
        let (SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend)) = id else {
            continue;
        };
        let LegendGuide::Colorbar(colorbar) = &guides.legends[*legend].guide else {
            continue;
        };
        let (Some(key), Some(region), Some((side, offset))) = (
            lowered.strips.get(id),
            placed.representative(id),
            placement(guides, id),
        ) else {
            continue;
        };
        let rect = region.content;
        let slot = past_offset([rect.x, rect.y, rect.width, rect.height], side, offset);
        let length = if side.is_vertical() { slot[3] } else { slot[2] };
        let prev = floors.colorbars.get(key).copied().unwrap_or_default();
        let next = prev.max(colorbar.floor_at(length, prev));
        if next != prev {
            floors.colorbars.insert(key.clone(), next);
        }
    }
    let present: HashSet<&StripKey> = lowered.strips.values().collect();
    let live_legend_sides: HashSet<(&str, GuideSide, bool)> = lowered
        .slabs
        .iter()
        .filter_map(|id| match (id, lowered.strips.get(id)) {
            (
                SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend),
                Some(StripKey::Legend { holder, .. }),
            ) => Some((
                holder.as_str(),
                guides.legends[*legend].side,
                matches!(id, SlabId::HeldLegend(_)),
            )),
            _ => None,
        })
        .collect();
    let held_legend_holders: HashSet<&str> = present
        .iter()
        .filter_map(|key| match key {
            StripKey::LegendSide { holder, .. } => Some(holder.as_str()),
            _ => None,
        })
        .collect();
    floors.strips.retain(|key, _| match key {
        StripKey::LegendSide { holder, side, held } => {
            present.contains(key) || live_legend_sides.contains(&(holder.as_str(), *side, *held))
        }
        StripKey::Legend { holder, .. } => {
            present.contains(key) || held_legend_holders.contains(holder.as_str())
        }
        _ => present.contains(key),
    });
    floors.colorbars.retain(|key, _| match key {
        StripKey::Legend { holder, .. } => {
            present.contains(key) || held_legend_holders.contains(holder.as_str())
        }
        _ => present.contains(key),
    });
    control_grew
}

impl Measurer<'_> {
    fn extent(&self, id: &SlabId, length: f32) -> Option<PartExtent> {
        let guides = self.guides;
        // The labels of a graticule take the thickness that the graticule measures at any length.
        if let SlabId::Graticule { plot, side } = id {
            return Some(self.geo_plots.guide(*plot)?.labels[*side].1.clone());
        }
        let extent = match id {
            SlabId::Axis { axis, part, .. } => {
                guides.axes[*axis].axis.extent(AXIS_PARTS[*part], length)
            }
            SlabId::Legend { legend, .. } | SlabId::HeldLegend(legend) => {
                match &guides.legends[*legend].guide {
                    LegendGuide::Legend(legend) => legend.extent(length),
                    LegendGuide::Colorbar(colorbar) => {
                        let floor = self.colorbars.get(id).copied().unwrap_or_default();
                        colorbar.extent_with_floor(length, floor)
                    }
                }
            }
            SlabId::Title(index) => guides.titles[*index].title.extent(length),
            SlabId::Attribution(index) => guides.attributions[*index].attribution.extent(length),
            SlabId::Facet { facet, part } => guides.facets[*facet]
                .guide
                .extent(FACET_PARTS[*part], length),
            SlabId::Plot(_)
            | SlabId::Control(_)
            | SlabId::Node(_)
            | SlabId::Graticule { .. }
            | SlabId::LegendFloor(_) => return None,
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
            SlabId::Control(index) => self.control_measure(*index, width),
            SlabId::LegendFloor(_) => Some(Measurement::over(0.0, 0.0..=f32::INFINITY)),
            _ => self.extent(id, width).map(answer),
        };
        measured.map(|measurement| self.held(id, measurement, |floor| floor.height))
    }

    /// The thickness of a slab at its length.
    fn width(&mut self, id: &SlabId, height: f32) -> Option<Measurement> {
        let measured = match id {
            SlabId::Control(index) => self.control_measure(*index, height),
            SlabId::LegendFloor(_) => Some(Measurement::over(0.0, 0.0..=f32::INFINITY)),
            _ => self.extent(id, height).map(answer),
        };
        measured.map(|measurement| self.held(id, measurement, |floor| floor.width))
    }

    /// A legend's length with its entries on as few lines as its wrap allows, a widget's length
    /// along its side, and the preferred width of the widget of a leaf. A leaf has no preferred
    /// height, so it keeps the height that it needs at its width.
    fn max_content(&mut self, id: &SlabId, direction: Direction) -> Option<f32> {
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
#[inline(never)]
pub(crate) fn draw(
    guides: &Guides,
    lowered: &Lowered,
    solution: &Placed<'_>,
    floors: &Floors,
) -> Vec<(SlabId, SceneMark)> {
    let colorbars = colorbar_floors(lowered, floors);
    let mut drawn = HashSet::new();
    let mut marks = Vec::new();
    for id in &lowered.slabs {
        let (Some(region), Some((side, offset))) =
            (solution.representative(id), placement(guides, id))
        else {
            continue;
        };
        if !drawn.insert(region.path) {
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
                    LegendGuide::Colorbar(colorbar) => {
                        let floor = colorbars.get(id).copied().unwrap_or_default();
                        SceneGroup {
                            origin: colorbar.origin_with_floor(slot, floor),
                            ..colorbar.marks_with_floor(length, floor).group
                        }
                    }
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
            | SlabId::Control(_)
            | SlabId::Node(_)
            | SlabId::Graticule { .. }
            | SlabId::LegendFloor(_) => None,
        };
        marks.extend(group.map(|g| (*id, SceneMark::from(g))));
    }
    marks
}
