//! The preparation of a chart, which reads it once, and its evaluation at a size.

mod interaction;
pub use interaction::{Hit, InteractionScene};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use arrow::{
    array::{ArrayRef, RecordBatch},
    datatypes::DataType,
};
use avenger_chart::{
    layer::{CoordKind, LayerRef, MarkMessage},
    proto::{encoding, node::Node, plot::Coord, Channel},
    resolve::{scale_channel, Identity, Layer, PlotFacet, PlotRef, Resolved},
    Chart, FitKind,
};
use avenger_color::ColorOrGradient;
use avenger_coords::PlotCoords;
use avenger_geometry::data::SceneData;
use avenger_layout::{Measured, PathStep, RegionKind, Size};
use avenger_scales::scales::{fitting::Direction, ConfiguredScale};
use avenger_scenegraph::{
    marks::{
        group::{Clip, SceneGroup},
        mark::SceneMark,
        rect::SceneRectMark,
    },
    scene_graph::SceneGraph,
};
use avenger_selection::{Condition, SelectionState};
use avenger_style::{Cascade, ComputedStyle, ComputedStyles, HostInputs, Property, StyleTree};
use avenger_typst_label::LabelEngine;

use crate::convert::domain::FitDefaults;
use crate::{
    boxes::{focus_ring, FocusRing},
    convert::{scale::fit_kind, selection},
    encode::{self, at, LayerRows},
    fit::{self, FitInputs, MemberValues, Position},
    geo::{self, GeoInputs, GeoPlots, ProjectionNavigation, ProjectionView},
    guides::{self, GuideInputs, Guides},
    layout::{self, Lowered, Lowering, Measurer, SlabId},
    marks,
    polar::{self, PolarInputs, Polars},
    reach::{self, Reach},
    state::{
        self, Carried, Carry, EvaluationState, Fit, Floors, ProjectionIdentity, ScaleIdentity,
        ScaleNavigation, ScaleView, UpdateOptions,
    },
    style::tree::{self, StyleNodes},
    style::{color as style_color, number as style_number},
    EvalError, EvalWarning, Registry,
};

mod positions;
use positions::PlotScales;

type Result<T> = std::result::Result<T, EvalError>;

/// How far past the right edge of its canvas a part of a layout reaches before it overflows, in
/// pixels, which the snapping of the layout stays below.
const OVERFLOW_TOLERANCE: f32 = 0.5;

/// Prefer the space below the trigger, then the larger side. When neither
/// side can show a usable panel, let the viewport cover the trigger.
pub(crate) fn popup_span(
    top: f32,
    bottom: f32,
    height: f32,
    desired: f32,
    minimum: f32,
) -> (f32, f32) {
    let below = (height - bottom).max(0.);
    if below.max(top) < minimum {
        let size = desired.min(height);
        (bottom.min(height - size).max(0.), size)
    } else if below >= desired || below >= top {
        (bottom, below.min(desired))
    } else {
        let size = top.min(desired);
        (top - size, size)
    }
}

/// The app requests one out-of-flow subtree by its trigger occurrence.
pub struct PanelRequest {
    pub owner: avenger_chart::resolve::Occurrence,
    pub viewport: [f32; 2],
    pub scroll: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct PanelFrame {
    pub rect: avenger_layout::Rect,
    pub scroll: f32,
    pub max_scroll: f32,
    pub layer: usize,
}

/// A laid-out element whose outer size, optional coordinate `plot_area`, and optional plot layer
/// domains can be reported on `type = 'viewport'` events.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatedViewport {
    /// Qualified element id (for example `frame`, `host`, or `treemap_1.frame`).
    pub id: String,
    /// Scope panel key matching `EvaluatedBox::panel` and `EvaluatedPlot::panel`.
    pub panel: Option<Vec<u8>>,
    /// Content width (layouts) or outer chart width (plots) in CSS logical pixels.
    pub width: f32,
    /// Content height (layouts) or outer chart height (plots) in CSS logical pixels.
    pub height: f32,
    /// Drawable coordinate plot-area `[width, height]` in CSS logical pixels, or `None` for
    /// non-coordinate layouts.
    pub plot_area: Option<[f32; 2]>,
    /// Index into `EvaluatedChart::plots` for plot layers so capture reads matching domains.
    pub plot_index: Option<usize>,
}

/// A chart evaluated at one size: its scene, the rows behind its marks, its plots, and the
/// warnings of preparing and evaluating it.
pub struct EvaluatedChart {
    pub panel: Option<PanelFrame>,
    pub interaction: Option<InteractionScene>,
    pub scene: SceneGraph,
    /// The rows of each mark's table that draw its instances, by the mark's name.
    pub data: SceneData,
    pub plots: Vec<EvaluatedPlot>,
    pub boxes: Vec<crate::boxes::EvaluatedBox>,
    pub viewports: Vec<EvaluatedViewport>,
    pub warnings: Vec<EvalWarning>,
}

/// A plot of an evaluation: its name and identity, its rectangle in the scene, its coordinates,
/// and its layers.
#[derive(Clone, Debug)]
pub struct EvaluatedPlot {
    pub traversal: usize,
    /// Panel of the enclosing repeated call, independent of inner facets.
    pub panel: Option<Vec<u8>>,
    pub focus_tools: Vec<FocusTool>,
    /// The structural path, including any enclosing layouts and positioned items.
    pub path: String,
    /// A positioned drawing with neither interactive layers nor tools.
    pub pass_through: bool,
    /// Drawing priority across overlay boundaries.
    pub order: usize,
    pub clip: Option<avenger_layout::Rect>,
    /// The name of its identity, or its node path when its node has no id, which names its group
    /// in the scene.
    pub name: String,
    /// The identity of its node: its id, or its path when it has none, and its partition.
    pub identity: Identity,
    /// The kind of its coordinate system, whose positions its coordinates take.
    pub kind: CoordKind,
    /// Its left, top, width, and height in the scene.
    pub rect: [f32; 4],
    /// The projection between its pixels, from its top left, and the positions of `x` and `y`,
    /// with the scales of its first `x` and its first `y`.
    pub coords: PlotCoords,
    /// Its layers, in the order that they draw.
    pub layers: Vec<EvaluatedLayer>,
    /// Visible SQL tools by qualified instance and panel, independent of mark rows.
    pub visible_tools: Vec<String>,
    /// The facets around it, from the root: the `id` and the column of each concat and wrap above
    /// it that has a facet and an `id`. The partition of its identity holds the value of each
    /// column.
    pub facets: Vec<PlotFacet>,
}

impl EvaluatedPlot {
    /// Plot-local bounds for pointer input. A canvas excludes its gutters.
    pub fn input_bounds(&self) -> Option<[[f32; 2]; 2]> {
        if self.rect[2] <= 0. || self.rect[3] <= 0. {
            return None;
        }
        let [mut low, mut high] = match self.kind {
            CoordKind::Canvas | CoordKind::Cartesian => self.coords.projection().bounds()?,
            _ => [[0., 0.], [self.rect[2], self.rect[3]]],
        };
        if let Some(clip) = self.clip {
            for (i, (start, end)) in [(clip.x, clip.right()), (clip.y, clip.bottom())]
                .into_iter()
                .enumerate()
            {
                low[i] = low[i].max(start - self.rect[i]);
                high[i] = high[i].min(end - self.rect[i]);
                if low[i] >= high[i] {
                    return None;
                }
            }
        }
        Some([low, high])
    }
}

/// A binding can change while its public id and panel stay the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusDefinition {
    Component(Option<String>, String),
    Tool(Option<String>, String),
}

/// A focusable tool on this plot. Its layers can also participate in nested tools.
#[derive(Clone, Debug)]
pub struct FocusTool {
    pub definition: FocusDefinition,
    pub owner: avenger_chart::resolve::Occurrence,
    pub layers: Vec<usize>,
    pub ring: Option<FocusRing>,
}

/// A layer of a plot of an evaluation: its path, the names of its marks, and its coordinates.
#[derive(Clone, Debug)]
pub struct EvaluatedLayer {
    /// Its path in the chart, such as `root.plot.cartesian.layers[0]`.
    pub path: String,
    /// The identity of the layer: its id, or its path when it has none, and its partition.
    pub identity: Identity,
    /// The names of its marks with rows in `EvaluatedChart::data`, in the order that they draw.
    pub marks: Vec<String>,
    /// An enclosing SQL tool is hidden. Keep the layer index and scales stable.
    pub suppressed: bool,
    /// The name of the mark function that draws its mark, such as `mark_symbol`.
    pub mark_function: String,
    /// The path of its roles from the root, such as `["boxplot", "outliers"]`, as the resolved
    /// tree gives it.
    pub roles: Vec<String>,
    /// The coordinates of the plot with the scales of the layer's `x` and `y`, which differ from
    /// the plot's for a layer with an independent scale.
    pub coords: PlotCoords,
}

/// What the evaluator derives from the computed styles, at no size: the scales, the reach of the
/// marks, the guides, and the layout.
struct Prepared {
    grids: layout::Grids,
    /// The position scale of each position group, by its position in `Resolved::scales`.
    positions: Vec<Option<Position>>,
    /// The scale of each other group, by its position in `Resolved::scales`.
    scales: Vec<Option<ConfiguredScale>>,
    /// The reach of each drawn row of each layer.
    reach: Vec<Option<Vec<Reach>>>,
    guides: Guides,
    polars: Polars,
    geo_plots: GeoPlots,
    /// The natural width and height of each plot, which a lowering after a view takes again.
    natural: Vec<[Option<f32>; 2]>,
    labels: crate::boxes::Labels,
    lowered: Lowered,
    warnings: Vec<EvalWarning>,
}

/// A scale of a chart as an evaluation draws it: its identity, its kind of fit, which says whether
/// its domain is an interval or categories, the scale, and the plots whose layers it scales.
#[derive(Clone, Debug)]
pub struct EvaluatedScale {
    pub identity: ScaleIdentity,
    pub kind: FitKind,
    pub scale: ConfiguredScale,
    /// The indices of the plots whose layers go through the scale, in tree order.
    pub plots: Vec<usize>,
}

/// How far the width that a host gives the chart stands from the width that
/// [`ChartEvaluator::min_size`] answered when the host follows that answer, in pixels: a host
/// rounds the width up, and stays at a width that the answer drifts from by a little.
const FOLLOWED_WIDTH: f32 = 8.0;

/// A chart evaluated as a detached tooltip body: its measured size, passive interior marks, and
/// computed root surface styling from `Element::Tooltip`.
pub struct EvaluatedTooltip {
    pub size: [f32; 2],
    pub marks: Vec<SceneMark>,
    pub fill: [f32; 4],
    pub stroke: [f32; 4],
    pub stroke_width: f32,
    pub corner_radius: f32,
}

/// A chart prepared for evaluation at any size: its resolved models, its style tree, its drawn rows
/// and selection states, and what the computed styles of the last host inputs give.
///
/// The computed styles are computed again only when the host's preferences or theme change, or
/// when a resize changes the outcome of a condition. The scales, the guides, and the layout follow
/// the styles, and a resize within a breakpoint only solves the layout and fits the position
/// scales again.
pub struct ChartEvaluator {
    root: avenger_style::Element,
    chart: Chart,
    cascade: Arc<Cascade>,
    engine: LabelEngine,
    registry: Registry,
    tree: StyleTree,
    nodes: StyleNodes,
    /// The rows of each layer that draw an instance, by its position in the tree's layers.
    drawn: Vec<RecordBatch>,
    /// The kind of fit of each scale group, by its position in `Resolved::scales`.
    kinds: Vec<FitKind>,
    styles: Option<ComputedStyles>,
    prepared: Option<Prepared>,
    measured: Option<Measured<SlabId>>,
    warnings: Vec<EvalWarning>,
    /// The identity of each scale group that has one, by its position in `Resolved::scales`.
    identities: Vec<Option<ScaleIdentity>>,
    /// The identity of each projection group that has one, by its position in
    /// `Resolved::projections`.
    projection_identities: Vec<Option<ProjectionIdentity>>,
    /// The first scale group of each channel of each plot, by plot.
    plot_groups: Vec<BTreeMap<Channel, usize>>,
    /// The selections, the views, and the carried fits, which the evaluations of the chart share
    /// and an update carries to a new chart.
    state: EvaluationState,
    /// The last revision of an axis, which each new view of an axis takes the next of.
    revision: u64,
    /// The size of each visible plot at the last evaluation.
    sizes: Vec<Option<[f32; 2]>>,
    /// Position ranges from the last solve, indexed by scale group.
    fitted: Vec<Option<PlotScales>>,
    /// Whether a floor raised an answer that the layout keeps for its next solves, above what
    /// the content of its strip measures.
    raised: bool,
    /// Whether the next solve asks every answer again, and reuses none that the layout kept: the
    /// layout refitted, and a floor that it had raised a kept answer.
    asks_again: bool,
    /// The size of the last evaluation: the width and the height that the host or the chart
    /// gave. Another size refits the layout.
    given: Option<[Option<f32>; 2]>,
    /// The width that [`ChartEvaluator::min_size`] answered since the last evaluation. A host
    /// that then gives the chart that width follows the chart, so the layout holds.
    asked_width: Option<f32>,
    draws_text_inputs: bool,
    /// The image resolver of the host, which loads the tiles of geo plots.
    #[cfg(feature = "geo")]
    resolver: Option<Arc<dyn avenger_image::ImageResolver>>,
    /// Content-keyed cached shaded `RgbaImage`s per layer, carried across `install()`.
    raster_cache: Vec<Option<crate::raster::CachedRasterLayer>>,
    carry_raster_cache: std::collections::HashMap<u64, Vec<crate::raster::CachedRaster>>,
    /// Cached base symbol marks per layer for affine `LinearScaleAdjustment` pan/zoom reuse.
    symbol_cache: Vec<Option<crate::marks::CachedSymbolLayer>>,
    /// Cached base symbol marks per orthogonal geo layer for affine/wrapped pan/zoom reuse.
    geo_symbol_cache: Vec<Option<crate::geo::CachedGeoSymbolLayer>>,
    selection_revision: u64,
}

/// A chart prepared to install in a [`ChartEvaluator`]: its resolved models, its style tree, the
/// rows of its layers that draw an instance, and the initial clauses of its selections. They depend
/// only on the chart, the label engine, and the registry, so a chart prepares on any thread, such
/// as for an update off the render loop, and [`ChartEvaluator::install`] only installs it.
pub struct PreparedChart {
    chart: Chart,
    tree: StyleTree,
    nodes: StyleNodes,
    drawn: Vec<RecordBatch>,
    kinds: Vec<FitKind>,
    states: BTreeMap<String, SelectionState>,
    warnings: Vec<EvalWarning>,
    identities: Vec<Option<ScaleIdentity>>,
    projection_identities: Vec<Option<ProjectionIdentity>>,
    plot_groups: Vec<BTreeMap<Channel, usize>>,
}

impl PreparedChart {
    /// Prepares `chart` with `engine` and the custom scales of `registry`, the label engine and the
    /// registry of the evaluator that installs it. It fails for an empty chart, which this version
    /// of the evaluator does not draw, and for a chart with a geo plot without the `geo` feature.
    pub fn new(chart: Chart, engine: &LabelEngine, registry: &Registry) -> Result<Self> {
        Self::new_with_root(avenger_style::Element::Chart, chart, engine, registry)
    }

    fn new_with_root(
        root: avenger_style::Element,
        chart: Chart,
        engine: &LabelEngine,
        registry: &Registry,
    ) -> Result<Self> {
        if matches!(chart.root().node, Some(Node::Empty(_))) {
            return Err(EvalError::Unsupported("an empty chart".into()));
        }
        crate::convert::format::check(&chart, engine)?;
        let states = selection::states(&chart)?;
        let (tree, nodes, drawn, kinds, warnings, identities, projection_identities, plot_groups) = {
            let resolved = chart.resolve();
            for plot in &resolved.tree.plots {
                if let (Some(Coord::Geo(_)), false) = (plot.plot.coord.as_ref(), geo::SUPPORTED) {
                    return Err(EvalError::Unsupported(
                        "a geo plot without the `geo` feature".into(),
                    ));
                }
            }
            // Require the grouped columns, even on a view with no plots.
            // Descendants may introduce additional facet columns.
            let layer_views = resolved.tree.plots.iter().flat_map(|plot| {
                resolved.tree.layers[plot.layers.clone()]
                    .iter()
                    .flat_map(move |layer| {
                        layer
                            .layer
                            .scopes()
                            .iter()
                            .map(move |s| (&plot.path, &plot.partition, s))
                    })
            });
            let boxes = resolved.tree.boxes.iter().filter_map(|b| {
                Some((
                    &b.path,
                    &resolved.tree.partitions[&b.path],
                    match b.node {
                        avenger_chart::proto::node::Node::Component(c) => c.scope.as_ref()?,
                        _ => return None,
                    },
                ))
            });
            for (path, partition, scope) in layer_views.chain(boxes) {
                let keys = &scope.panel_columns;
                if keys.iter().any(|key| !partition.contains_key(key)) {
                    return Err(avenger_chart::ChartError::Invalid {
                            path: path.clone(),
                            reason: format!(
                                "Repeated instance `{}` needs a facet for each GROUP BY column ({}). Use facet_wrap, facet_row or facet_column with the original column names",
                                scope.id, keys.join(", ")
                            ),
                        }.into());
                }
            }
            let kinds = (resolved.scales.iter())
                .map(|group| fit_kind(&group.spec, registry))
                .collect::<Result<Vec<_>>>()?;
            let (tree, nodes, mut warnings) =
                tree::build_with_root(root, &chart, &resolved, &kinds);
            // The position channels of each layer whose scale fits categories.
            let mut categorical: Vec<Vec<Channel>> = vec![Vec::new(); resolved.tree.layers.len()];
            for (group, kind) in resolved.scales.iter().zip(&kinds) {
                if *kind == FitKind::Categories {
                    for member in &group.members {
                        categorical[member.layer].push(member.channel);
                    }
                }
            }
            let drawn = (resolved.tree.layers.iter().zip(&categorical))
                .map(|(layer, categorical)| {
                    encode::drawn_rows(&chart, layer.mark, layer.table, categorical)
                })
                .collect::<Result<Vec<_>>>()?;
            warnings.extend(crate::convert::domain::selection_warnings(
                &resolved.scales,
                &states,
            ));
            (
                tree,
                nodes,
                drawn,
                kinds,
                warnings,
                state::scale_identities(&resolved),
                state::projection_identities(&resolved),
                state::plot_groups(&resolved),
            )
        };
        Ok(Self {
            chart,
            tree,
            nodes,
            drawn,
            kinds,
            states,
            warnings,
            identities,
            projection_identities,
            plot_groups,
        })
    }

    /// The chart that the preparation prepared.
    pub fn chart(&self) -> &Chart {
        &self.chart
    }
}

impl ChartEvaluator {
    /// Prepares `chart` with the cascade of its style table, a label engine, and the custom scales
    /// of `registry`, as [`PreparedChart::new`] does, with the initial clauses of its selections
    /// and the initial values of its variables.
    pub fn new(
        chart: Chart,
        cascade: Arc<Cascade>,
        engine: LabelEngine,
        registry: Registry,
    ) -> Result<Self> {
        Self::from_prepared(
            avenger_style::Element::Chart,
            PreparedChart::new(chart, &engine, &registry)?,
            cascade,
            engine,
            registry,
        )
    }

    /// Prepares a detached passive tooltip chart rooted at `Element::Tooltip`.
    pub fn new_tooltip(
        chart: Chart,
        cascade: Arc<Cascade>,
        engine: LabelEngine,
        registry: Registry,
    ) -> Result<Self> {
        Self::from_prepared(
            avenger_style::Element::Tooltip,
            PreparedChart::new_with_root(
                avenger_style::Element::Tooltip,
                chart,
                &engine,
                &registry,
            )?,
            cascade,
            engine,
            registry,
        )
    }

    fn from_prepared(
        root: avenger_style::Element,
        prepared: PreparedChart,
        cascade: Arc<Cascade>,
        engine: LabelEngine,
        registry: Registry,
    ) -> Result<Self> {
        let PreparedChart {
            chart,
            tree,
            nodes,
            drawn,
            kinds,
            states,
            warnings,
            identities,
            projection_identities,
            plot_groups,
        } = prepared;
        Ok(Self {
            root,
            chart,
            cascade,
            engine,
            registry,
            tree,
            nodes,
            drawn,
            kinds,
            styles: None,
            prepared: None,
            measured: None,
            warnings,
            identities,
            projection_identities,
            plot_groups,
            state: EvaluationState {
                selections: states,
                ..EvaluationState::default()
            },
            revision: 0,
            sizes: Vec::new(),
            fitted: Vec::new(),
            raised: false,
            asks_again: false,
            given: None,
            asked_width: None,
            draws_text_inputs: true,
            #[cfg(feature = "geo")]
            resolver: None,
            raster_cache: Vec::new(),
            carry_raster_cache: std::collections::HashMap::new(),
            symbol_cache: Vec::new(),
            geo_symbol_cache: Vec::new(),
            selection_revision: 0,
        })
    }

    /// The cascade of the evaluator's stylesheet table.
    pub fn cascade(&self) -> &Arc<Cascade> {
        &self.cascade
    }

    /// The custom scale registry of the evaluator.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The image resolver of the host, when configured for geo plots.
    #[cfg(feature = "geo")]
    pub fn image_resolver(&self) -> Option<&Arc<dyn avenger_image::ImageResolver>> {
        self.resolver.as_ref()
    }

    /// Loads the tiles of the chart's geo plots through `resolver`, the image resolver of the host.
    #[cfg(feature = "geo")]
    pub fn set_image_resolver(&mut self, resolver: Arc<dyn avenger_image::ImageResolver>) {
        self.resolver = Some(resolver);
        self.prepared = None;
    }

    /// The chart that the evaluator draws.
    pub fn chart(&self) -> &Chart {
        &self.chart
    }

    /// Replaces the cascade of the style table, such as after an edit of a stylesheet. The styles
    /// compute again at the next evaluation unless `cascade` is the cascade that the evaluator
    /// holds.
    pub fn set_cascade(&mut self, cascade: Arc<Cascade>) {
        if !Arc::ptr_eq(&self.cascade, &cascade) {
            self.cascade = cascade;
            self.styles = None;
            self.prepared = None;
            self.measured = None;
            self.refit_layout();
        }
    }

    pub fn set_draws_text_inputs(&mut self, draws: bool) {
        self.draws_text_inputs = draws;
    }

    pub fn engine(&self) -> &LabelEngine {
        &self.engine
    }

    /// The style tree of the chart, whose nodes stand for its parts.
    pub fn style_tree(&self) -> &StyleTree {
        &self.tree
    }

    /// The warnings of preparing the chart, such as style fields whose text is not a value of
    /// their property.
    pub fn warnings(&self) -> &[EvalWarning] {
        &self.warnings
    }

    /// The computed styles of the chart's style tree for `host`, computed again only when the
    /// host's preferences or theme change, or when a resize changes the outcome of a condition.
    pub fn styles(&mut self, host: &HostInputs) -> &ComputedStyles {
        self.restyle(host);
        self.styles.as_ref().expect("the styles are computed")
    }

    /// Computes the styles for `host` when they are stale, and then drops what they gave.
    fn restyle(&mut self, host: &HostInputs) {
        let stale = (self.styles.as_ref()).is_none_or(|styles| styles.needs_update(host));
        if stale {
            // New preferences of the reader can change the size of every label, so the layout
            // refits. A size that changes the outcome of a condition is a resize, at which the
            // host refits the layout, and an update that installed another style tree is none.
            let same = |styles: &ComputedStyles| *styles.preferences() == host.preferences;
            if !self.styles.as_ref().is_none_or(same) {
                self.refit_layout();
            }
            self.styles = Some(self.cascade.compute(&self.tree, host));
            self.prepared = None;
            self.measured = None;
        }
    }

    /// Refits the layout when `host` gives the chart another size than the last evaluation had: a
    /// strip that wraps takes another thickness at another length. A width that the chart asked
    /// for is not another size. A host that scrolls gives the chart the width of
    /// [`ChartEvaluator::min_size`], which grows when a strip grows, and a refit at that width
    /// would shrink the other strips.
    fn resize(&mut self, host: &HostInputs) {
        let message = self.chart.message();
        let size = [host.width.or(message.width), host.height.or(message.height)];
        let asked = self.asked_width.take();
        let Some(last) = self.given.replace(size) else {
            return;
        };
        let followed = (asked.zip(size[0]))
            .is_some_and(|(asked, width)| (width - asked).abs() < FOLLOWED_WIDTH);
        if (size[0] != last[0] && !followed) || size[1] != last[1] {
            self.refit_layout();
        }
    }

    /// Evaluates the chart for `host`: at the host's size, at the chart's `width` and `height` in
    /// a dimension where the host gives none, and at the chart's natural size in a dimension
    /// without either.
    pub fn evaluate(&mut self, host: &HostInputs) -> Result<EvaluatedChart> {
        self.evaluate_with(host, Chart::resolve)
    }

    fn evaluate_with(
        &mut self,
        host: &HostInputs,
        resolve: fn(&Chart) -> Resolved<'_>,
    ) -> Result<EvaluatedChart> {
        self.evaluate_panel(host, resolve, None)
    }

    /// Include one popup without changing the chart's own measurements.
    pub fn evaluate_popup(
        &mut self,
        host: &HostInputs,
        panel: &PanelRequest,
    ) -> Result<EvaluatedChart> {
        self.evaluate_panel(host, Chart::resolve, Some(panel))
    }

    /// Evaluate a detached passive tooltip chart at its natural size, constraining width to
    /// `max_size[0]` when overflowing and clipping any residual overflow to `max_size`.
    pub fn evaluate_tooltip(
        &mut self,
        host: &HostInputs,
        max_size: [f32; 2],
    ) -> Result<EvaluatedTooltip> {
        let natural_host = HostInputs {
            width: None,
            height: None,
            preferences: host.preferences.clone(),
            theme: host.theme.clone(),
        };
        let mut evaluated = self.evaluate(&natural_host)?;
        if max_size[0] > 0.0 && evaluated.scene.width > max_size[0] {
            evaluated = self.evaluate(&HostInputs {
                width: Some(max_size[0]),
                ..natural_host
            })?;
        }
        let width = evaluated.scene.width.min(max_size[0].max(1.0));
        let height = evaluated.scene.height.min(max_size[1].max(1.0));
        let mut marks = evaluated.scene.marks;
        set_passive(&mut marks);
        if evaluated.scene.width > width + OVERFLOW_TOLERANCE
            || evaluated.scene.height > height + OVERFLOW_TOLERANCE
        {
            marks = vec![SceneGroup {
                name: "tooltip_clip".to_string(),
                interactive: Some(false),
                clip: Clip::Rect {
                    x: 0.0,
                    y: 0.0,
                    width,
                    height,
                },
                marks,
                ..Default::default()
            }
            .into()];
        }
        let root_style = &self.styles.as_ref().expect("the styles are computed")[self.nodes.chart];
        let fill = style_color(root_style, Property::Background);
        let (stroke, stroke_width) = match root_style.keyword(Property::BorderStyle) {
            Some(line) if line != "none" => {
                let w = style_number(root_style, Property::BorderWidth);
                let c = root_style.color(Property::BorderColor).unwrap_or([0.0; 4]);
                if w > 0.0 && c[3] > 0.0 {
                    (c, w)
                } else {
                    ([0.0; 4], 0.0)
                }
            }
            _ => ([0.0; 4], 0.0),
        };
        let corner_radius = style_number(root_style, Property::BorderRadius);
        Ok(EvaluatedTooltip {
            size: [width, height],
            marks,
            fill,
            stroke,
            stroke_width,
            corner_radius,
        })
    }

    fn evaluate_panel(
        &mut self,
        host: &HostInputs,
        resolve: fn(&Chart) -> Resolved<'_>,
        panel: Option<&PanelRequest>,
    ) -> Result<EvaluatedChart> {
        self.state.views.retain(|_, view| view.moved());
        self.resize(host);
        self.restyle(host);
        let styles = self.styles.as_ref().expect("the styles are computed");
        let chart = &self.chart;
        let resolved = resolve(chart);
        let inputs = &Inputs {
            chart,
            resolved: &resolved,
            nodes: &self.nodes,
            drawn: &self.drawn,
            styles,
            registry: &self.registry,
            engine: &self.engine,
            state: &self.state,
            kinds: &self.kinds,
            identities: &self.identities,
        };
        if self.prepared.is_none() {
            let grids = layout::validate_layouts(chart, &self.tree, &self.nodes, styles, host)?;
            #[allow(unused_mut)]
            let mut prepared = prepare(inputs, grids)?;
            #[cfg(feature = "geo")]
            if let Some(resolver) = &self.resolver {
                prepared.geo_plots.set_image_resolver(resolver.clone())?;
            }
            self.prepared = Some(prepared);
            self.fitted.clear();
            self.symbol_cache.clear();
            self.geo_symbol_cache.clear();
            park_raster_cache(&mut self.raster_cache, &mut self.carry_raster_cache);
            // The guides of a chart that prepared again are other guides under the same content
            // keys, as after new clauses of a selection that a domain reads, so the layout asks
            // every answer again.
            self.measured = None;
        }
        let message = chart.message();
        let size = [host.width.or(message.width), host.height.or(message.height)];
        let options = layout::solve_options(size, &styles[self.nodes.chart]);
        let mut kept = match std::mem::take(&mut self.asks_again) {
            true => None,
            false => self.measured.take(),
        };
        let prepared = self.prepared.as_mut().expect("the chart is prepared");
        let mut changed =
            positions::update_axes(inputs, prepared, &mut self.revision, &self.fitted)?;
        // A different shared domain can change labels, which in turn can
        // change the shortest span. Bound that feedback even for tick cycles.
        const MAX_REFITS: usize = 3;
        let mut retries = 0;
        let mut measured;
        let (solution, rects, sizes, mut positions, mut warnings) = loop {
            // The floors hold during the solve, and grow to its answers after it.
            let floors = layout::strip_floors(&prepared.lowered, &self.state.floors);
            let colorbar_floors = layout::colorbar_floors(&prepared.lowered, &self.state.floors);
            let mut measurer = Measurer {
                controls: &prepared.lowered.controls,
                control_measurements: Default::default(),
                error: None,
                guides: &prepared.guides,
                geo_plots: &prepared.geo_plots,
                floors: &floors,
                colorbars: &colorbar_floors,
                raised: false,
            };
            let layout = &prepared.lowered.layout;
            let mut reused = kept.is_some();
            // A kept layout solves again at another size. A layout that lowered again is another
            // layout, which reuses the answers of the contents that it still has.
            measured = match (kept, size) {
                (Some(mut measured), [Some(width), Some(height)])
                    if !changed
                        && measured.options().width.is_some()
                        && measured.options().height.is_some() =>
                {
                    measured.remeasure(Size::new(width, height), &mut measurer)?;
                    measured
                }
                (Some(previous), _) => {
                    layout.measure_reusing(&previous, &options, &mut measurer)?
                }
                (None, _) => layout.measure(&options, &mut measurer)?,
            };
            measurer.check_controls()?;
            // An answer that the layout kept from before a floor grew can stand below the floor.
            if reused && layout::below_floors(&floors, &measured) {
                measurer.raised = false;
                measured = layout.measure(&options, &mut measurer)?;
                measurer.check_controls()?;
                reused = false;
            }
            // The host may pass this natural size straight back as a fixed viewport.
            // At a fixed width the axes can reserve more space, wrapping a control
            // onto another row. Include that row in the height we give the host.
            if size == [None, None] && !prepared.lowered.controls.is_empty() {
                let width = measured.solution().size().width;
                let at_width =
                    layout::solve_options([Some(width), None], &styles[self.nodes.chart]);
                measured = layout.measure_reusing(&measured, &at_width, &mut measurer)?;
                measurer.check_controls()?;
            }
            let mut solution =
                layout::Placed::new(measured.solution(), &prepared.lowered, &mut measurer)?;
            if let Some(request) = panel {
                solution.place_panel(&prepared.lowered, &mut measurer, request)?;
            }
            let raised = measurer.raised;
            // Hidden plots retain their indices but have no range to fit.
            let (rects, sizes): (Vec<_>, Vec<_>) = (0..resolved.tree.plots.len())
                .map(|plot| {
                    let rect = solution
                        .region(&SlabId::Plot(plot))
                        .map(|region| region.content);
                    (rect.unwrap_or_default(), rect.map(|r| [r.width, r.height]))
                })
                .unzip();
            let mut warnings = self.warnings.clone();
            warnings.extend(styles.warnings().iter().cloned().map(EvalWarning::Style));
            warnings.extend(prepared.warnings.iter().cloned());
            warnings.extend(prepared.lowered.warnings.iter().cloned());
            let positions = positions::cartesian(
                &resolved,
                prepared,
                &self.kinds,
                &sizes,
                &self.state.views,
                &mut warnings,
            )?;
            changed = positions::update_axes(inputs, prepared, &mut self.revision, &positions)?;
            if changed && retries < MAX_REFITS {
                retries += 1;
                kept = Some(measured);
                continue;
            }
            // The host caches only the thickness of each control. Its local
            // strips are invisible to below_floors on the next resize.
            self.asks_again |= layout::grow_floors(
                &mut self.state.floors,
                &prepared.guides,
                &prepared.lowered,
                &measured,
                &solution,
            );
            self.raised = (reused && self.raised) || raised;
            // The last axis update also governs paint at the solve limit.
            self.asks_again |= changed;
            if changed || solution.stopped_at_limit() {
                warnings.push(EvalWarning::Fit {
                    path: "root".to_string(),
                    reason: "the layout stopped at its limit of solves, so its parts may not fit"
                        .to_string(),
                });
            }

            break (solution, rects, sizes, positions, warnings);
        };
        let prepared = self.prepared.as_ref().expect("the chart is prepared");
        let canvas = measured.solution().size();
        for (&group, view) in &mut self.state.views {
            if view.start.is_some() {
                continue;
            }
            // Restoration at collapse defers the comparison with home until
            // any member has a positive span for the combined mark extents.
            if let (Some(fit), Some(position)) = (&positions[group], &prepared.positions[group]) {
                let range = fit.common.numeric_interval_range()?;
                if range.0 != range.1 {
                    view.start = Some(position.fitting.at(range)?.scale.domain().clone());
                }
            }
        }
        // Each polar plot fits its circle at its size, and the scales of `theta` and `radius` take
        // their ranges at its frame, which the plots of a shared scale share.
        let polar_fits = prepared.polars.fit(
            &sizes,
            &|plot| resolved.tree.plots[plot].identity.name(),
            &mut self.state.floors.circles,
            &mut warnings,
        )?;
        let geo_fits =
            prepared
                .geo_plots
                .fit(&sizes, &mut self.state.projections, &mut warnings)?;
        for fit in polar_fits.values() {
            for (group, scale) in [&fit.theta, &fit.radius].into_iter().flatten() {
                positions[*group].get_or_insert_with(|| PlotScales::new(scale.clone()));
            }
        }

        let dynamic = styles.has_interactions();
        let mut interaction = dynamic.then(|| {
            InteractionScene::new(self, &resolved, styles, host, &prepared.lowered, &solution)
        });
        let mut marks: Vec<SceneMark> = Vec::new();
        if self.root != avenger_style::Element::Tooltip {
            marks.extend(backdrop(
                "background",
                &styles[self.nodes.chart],
                [0.0, 0.0, canvas.width, canvas.height],
                dynamic,
                BorderPaint::Centered,
            ));
        }
        let mut parts = Vec::new();
        for (id, key, name) in &prepared.lowered.items {
            if let Some(region) = solution.region(key) {
                let r = region.boxed;
                parts.extend(
                    backdrop(
                        name,
                        &styles[*id],
                        [r.x, r.y, r.width, r.height],
                        dynamic,
                        BorderPaint::Inside,
                    )
                    .into_iter()
                    .map(|mark| (*key, mark)),
                );
            }
        }
        let mut data = SceneData::new();
        let sources = crate::convert::selection::sources(&resolved);
        self.raster_cache
            .resize_with(resolved.tree.layers.len(), || None);
        self.symbol_cache
            .resize_with(resolved.tree.layers.len(), || None);
        self.geo_symbol_cache
            .resize_with(resolved.tree.layers.len(), || None);
        let mut plots = Vec::with_capacity(resolved.tree.plots.len());
        let hidden_tool =
            |chain: &[avenger_style::NodeId]| chain.iter().any(|node| styles[*node].is_hidden());
        for (plot_index, plot_ref) in resolved.tree.plots.iter().enumerate() {
            // Tool declarations and view state refer to stable plot indices. Keep
            // the index without exposing a layer, drawing or input surface.
            if sizes[plot_index].is_none() {
                plots.push(EvaluatedPlot {
                    path: plot_ref.path.clone(),
                    name: plot_ref.name.clone(),
                    identity: plot_ref.identity.clone(),
                    kind: plot_ref.kind,
                    rect: [0.; 4],
                    coords: PlotCoords::cartesian([0., 0.], [None, None]),
                    layers: Vec::new(),
                    traversal: plot_ref.traversal,
                    panel: None,
                    focus_tools: Vec::new(),
                    visible_tools: Vec::new(),
                    facets: plot_ref.facets(),
                    pass_through: false,
                    order: 0,
                    clip: None,
                });
                continue;
            }
            let rect = rects[plot_index];
            let plot_size = [rect.width, rect.height];
            let cartesian = avenger_coords::CartesianProjection::new(plot_size)
                .with_insets([Channel::X, Channel::Y].map(|c| plot_ref.inset(c)));
            let collapsed = cartesian.collapsed();
            if collapsed {
                for (channel, range) in [Channel::X, Channel::Y].into_iter().zip(cartesian.ranges())
                {
                    if range.collapsed {
                        warnings.push(EvalWarning::Fit {
                            path: plot_ref.path.clone(),
                            reason: format!(
                                "inset_{} leaves no space for the scale",
                                channel.field_name()
                            ),
                        });
                    }
                }
            }
            let canvas_fit = match &plot_ref.plot.coord {
                Some(Coord::Canvas(plot)) => Some(avenger_coords::CanvasProjection::new(
                    plot_size,
                    plot.options.as_ref().and_then(|options| options.bounds()),
                )),
                _ => None,
            };
            let canvas_coords = canvas_fit.map(|fit| PlotCoords::new(Arc::new(fit), [None, None]));
            let ([dx, dy], drawing_size) = canvas_fit
                .map(|fit| fit.frame())
                .unwrap_or(([0., 0.], plot_size));
            let in_plot = |group: &avenger_chart::resolve::ScaleGroup| {
                (group.members.iter())
                    .any(|member| resolved.tree.layers[member.layer].plot == plot_index)
            };
            let polar_fit = polar_fits.get(&plot_index);
            let geo_fit = geo_fits.get(&plot_index);
            let clip = match (polar_fit, geo_fit) {
                (Some(fit), _) => fit.clip,
                (_, Some(fit)) => fit.clip(),
                _ => (resolved.scales.iter().zip(&prepared.positions).enumerate()).any(
                    |(index, (group, position))| {
                        in_plot(group)
                            && (position.as_ref().is_some_and(|p| p.clip)
                                || self.state.views.contains_key(&index))
                    },
                ),
            };
            let mut plot_marks: Vec<SceneMark> = match (polar_fit, geo_fit) {
                (Some(fit), _) => prepared.polars.backdrop(fit),
                (_, Some(fit)) => prepared
                    .geo_plots
                    .backdrop(plot_index, fit, &mut warnings)?,
                _ if collapsed => Vec::new(),
                _ => (prepared.guides.plots[plot_index].axes.iter())
                    .map(|axis| &prepared.guides.axes[*axis])
                    .filter(|axis| axis.grid)
                    .map(|axis| axis.axis.grid(plot_size).into())
                    .collect(),
            };
            let mut interactive_plot = !plot_ref.plot.tools.is_empty();
            let mut layers = Vec::with_capacity(plot_ref.layers.len());
            for index in plot_ref.layers.clone() {
                let layer = &resolved.tree.layers[index];
                let mut rows = LayerRows {
                    canvas: canvas_fit,
                    chart,
                    layer: layer.layer,
                    mark: layer.mark,
                    style: &styles[self.nodes.marks[index]],
                    styles,
                    node: self.nodes.marks[index],
                    variants: self.nodes.variants[index],
                    table: self.drawn[index].clone(),
                    partition: &layer.partition,
                    scales: layer_scales(&resolved, index, &positions, &prepared.scales),
                    masks: BTreeMap::new(),
                    kinds: layer_kinds(&resolved, index, &self.kinds),
                    engine: &self.engine,
                    size: drawing_size,
                    name: format!("{}/{}", plot_ref.name, layer.position),
                };
                // A mark at places on a geo plot draws the rows whose places the projection keeps.
                // Orthogonal geo symbol layers skip viewport culling so GPU buffers stay cached.
                let ortho_geo_scales = match layer.layer {
                    LayerRef::Geo(geo_layer)
                        if matches!(
                            geo_layer.mark,
                            Some(avenger_chart::proto::geo_layer::Mark::Symbol(_))
                        ) =>
                    {
                        geo_fit.and_then(|fit| fit.orthogonal_scales())
                    }
                    _ => None,
                };
                let mut points = None;
                let located = if ortho_geo_scales.is_some() {
                    None
                } else {
                    geo_fit.map(|fit| fit.locate(&rows)).transpose()?
                };
                if let Some((kept, located)) = located.flatten() {
                    if kept.len() != rows.len() {
                        rows.table = rows.rows(&kept)?;
                    }
                    points = Some(located);
                }
                rows.masks = encode::masks(
                    &rows,
                    &self.state.selections,
                    &sources,
                    &owners(plot_ref, layer),
                    &layer.path,
                    &mut warnings,
                )?;
                // A layer whose `mark` node computes `display: none` draws nothing and has no rows to
                // hit, and its values still fit its scales, so hiding it rescales no other layer.
                let suppressed = hidden_tool(&self.nodes.tools[index]);
                let hidden = suppressed
                    || rows.style.is_hidden()
                    || collapsed
                    || canvas_fit.is_some_and(|fit| fit.scale() == 0.);
                if let Some(reason) = marks::image_warning(&rows)?.filter(|_| !hidden) {
                    warnings.push(EvalWarning::NotDrawn {
                        path: layer.path.clone(),
                        reason,
                    });
                }
                if let Some(reason) = rows.size_warning()?.filter(|_| !hidden) {
                    warnings.push(EvalWarning::NotDrawn {
                        path: layer.path.clone(),
                        reason,
                    });
                }
                let mut names = Vec::new();
                let drawn = match (hidden, layer.layer, polar_fit) {
                    (true, _, _) => Vec::new(),
                    (false, LayerRef::Canvas(layer), _) => marks::canvas(
                        &rows,
                        layer.mark.as_ref().expect("a valid layer has a mark"),
                    )?,
                    (false, LayerRef::Cartesian(cartesian), _) => {
                        let mark = cartesian.mark.as_ref().expect("a valid layer has a mark");
                        match mark {
                            avenger_chart::proto::cartesian_layer::Mark::Raster(raster) => {
                                crate::raster::rasters_cached(
                                    &rows,
                                    raster,
                                    &mut self.raster_cache[index],
                                    &mut self.carry_raster_cache,
                                    crate::raster::RasterSelections {
                                        states: &self.state.selections,
                                        owners: &owners(plot_ref, layer),
                                        sources: &sources,
                                        path: &layer.path,
                                        warnings: &mut warnings,
                                    },
                                )?
                            }
                            avenger_chart::proto::cartesian_layer::Mark::Symbol(_) => {
                                marks::symbols_cached(
                                    &rows,
                                    &mut self.symbol_cache[index],
                                    self.selection_revision,
                                )?
                            }
                            _ => marks::marks(&rows, mark)?,
                        }
                    }
                    (false, LayerRef::Polar(layer), Some(fit)) => {
                        let mark = layer.mark.as_ref().expect("a valid layer has a mark");
                        polar::marks(&rows, mark, fit)?
                    }
                    (false, LayerRef::Geo(layer), _) => {
                        let mark = layer.mark.as_ref().expect("a valid layer has a mark");
                        let fit = geo_fit.expect("a geo plot fits its projection");
                        if let avenger_chart::proto::geo_layer::Mark::Raster(raster) = mark {
                            geo::rasters_cached(
                                &rows,
                                raster,
                                fit,
                                &mut self.raster_cache[index],
                                &mut self.carry_raster_cache,
                                crate::raster::RasterSelections {
                                    states: &self.state.selections,
                                    owners: &owners(plot_ref, &resolved.tree.layers[index]),
                                    sources: &sources,
                                    path: &resolved.tree.layers[index].path,
                                    warnings: &mut warnings,
                                },
                            )?
                        } else if let Some(scales) = ortho_geo_scales {
                            geo::symbols_cached(
                                &rows,
                                fit,
                                scales,
                                &mut self.geo_symbol_cache[index],
                                self.selection_revision,
                            )?
                        } else {
                            geo::marks(&rows, mark, fit, points)?
                        }
                    }
                    _ => unreachable!("a plot draws the layers of its coordinate system"),
                };
                if let Some(css) = interaction.as_mut().filter(|_| !drawn.is_empty()) {
                    css.layer(
                        &rows,
                        layer,
                        prepared
                            .lowered
                            .order
                            .get(&SlabId::Plot(plot_index))
                            .copied()
                            .unwrap_or_default(),
                        &drawn,
                    )?;
                }
                let interactive = layer.layer.interactive();
                interactive_plot |= !suppressed && (interactive || !layer.layer.tools().is_empty());
                for mut drawn in drawn {
                    let name = drawn.mark.mark_name().to_string();
                    data.insert(name.clone(), Arc::new(drawn.rows));
                    names.push(name);
                    // The pointer passes through the marks of a layer that is not interactive.
                    if !interactive {
                        drawn.mark.set_interactive(false);
                    }
                    plot_marks.push(drawn.mark);
                }
                if !hidden {
                    let reach = prepared.reach[index].as_deref();
                    summary_reach(&rows, &resolved, index, reach, &layer.path, &mut warnings)?;
                }
                let coords = match (canvas_coords.as_ref(), polar_fit, geo_fit) {
                    (Some(coords), _, _) => coords.clone(),
                    (_, Some(fit), _) => fit.coords(),
                    (_, _, Some(fit)) => fit.coords(),
                    _ => {
                        let [x, y] = [Channel::X, Channel::Y].map(|channel| {
                            (resolved.scales.iter().enumerate())
                                .find(|(_, group)| {
                                    (group.members.iter()).any(|member| {
                                        member.layer == index && member.channel == channel
                                    })
                                })
                                .and_then(|(group, _)| {
                                    positions[group].as_ref().map(|s| s.at(plot_index).clone())
                                })
                        });
                        PlotCoords::new(Arc::new(cartesian), [x, y])
                    }
                };
                layers.push(EvaluatedLayer {
                    path: layer.path.clone(),
                    identity: layer.identity.clone(),
                    marks: names,
                    suppressed,
                    mark_function: layer.mark.function_name(),
                    roles: layer.roles.clone(),
                    coords,
                });
            }
            let coords = match (canvas_coords.as_ref(), polar_fit, geo_fit) {
                (Some(coords), _, _) => coords.clone(),
                (_, Some(fit), _) => {
                    plot_marks.extend(prepared.polars.overlay(fit));
                    fit.coords()
                }
                (_, _, Some(fit)) => fit.coords(),
                _ => {
                    let [x, y] = [Channel::X, Channel::Y].map(|channel| {
                        (resolved.scales.iter().enumerate())
                            .find(|(_, group)| group.channel == channel && in_plot(group))
                            .and_then(|(group, _)| {
                                positions[group].as_ref().map(|s| s.at(plot_index).clone())
                            })
                    });
                    PlotCoords::new(Arc::new(cartesian), [x, y])
                }
            };
            // The background and the border of every plot draw its box, and a geo plot's
            // `sphere` draws its sphere. A guide draws as a control, without a border.
            let id = SlabId::Plot(plot_index);
            parts.extend(
                backdrop(
                    &format!("{}/background", plot_ref.name),
                    &styles[self.nodes.plot_areas[plot_index]],
                    [rect.x, rect.y, rect.width, rect.height],
                    dynamic,
                    if plot_ref.host.is_none() {
                        BorderPaint::Centered
                    } else {
                        BorderPaint::None
                    },
                )
                .into_iter()
                .map(|mark| (id, mark)),
            );
            parts.push((
                id,
                SceneGroup {
                    name: plot_ref.name.clone(),
                    origin: [rect.x + dx, rect.y + dy],
                    clip: match clip || canvas_fit.is_some() {
                        true => Clip::Rect {
                            x: 0.0,
                            y: 0.0,
                            width: drawing_size[0],
                            height: drawing_size[1],
                        },
                        false => Clip::None,
                    },
                    marks: plot_marks,
                    ..Default::default()
                }
                .into(),
            ));
            let order = prepared.lowered.order.get(&id).copied().unwrap_or_default();
            let mut visible_tools = Vec::new();
            let mut focus_tools = Vec::new();
            for tool in &self.nodes.tool_keys[plot_index] {
                if hidden_tool(&tool.chain) {
                    continue;
                }
                visible_tools.push(avenger_chart::events::tool_key(
                    &tool.owner.id,
                    tool.owner.panel.as_deref(),
                ));
                if tool.focus == avenger_chart::proto::Focus::None {
                    continue;
                }
                let node = *tool.chain.last().expect("a tool has a style node");
                let ring = (tool.focus == avenger_chart::proto::Focus::Ring)
                    .then(|| focus_ring(&styles[node]))
                    .filter(|r| r.width > 0.);
                focus_tools.push(FocusTool {
                    definition: tool.definition.clone(),
                    owner: tool.owner.clone(),
                    layers: tool.layers.clone(),
                    ring,
                });
            }
            plots.push(EvaluatedPlot {
                path: plot_ref.path.clone(),
                pass_through: order > 0 && !interactive_plot,
                order,
                clip: prepared.lowered.clip(id, &resolved, &solution),
                name: plot_ref.name.clone(),
                identity: plot_ref.identity.clone(),
                kind: plot_ref.kind,
                rect: [rect.x, rect.y, rect.width, rect.height],
                coords,
                layers,
                traversal: plot_ref.traversal,
                // The grouped call can be a tool attached directly to the plot.
                // Its input key omits the extra facets inside that call.
                panel: avenger_chart::resolve::scope_panel(
                    plot_ref.components.iter().copied().chain(
                        plot_ref
                            .layers
                            .clone()
                            .flat_map(|i| resolved.tree.layers[i].layer.scopes()),
                    ),
                    &plot_ref.partition,
                ),
                visible_tools,
                focus_tools,
                facets: plot_ref.facets(),
            });
        }
        parts.extend(layout::draw(
            &prepared.guides,
            &prepared.lowered,
            &solution,
            &self.state.floors,
        ));
        // The labels of each graticule, in their slabs.
        for id in &prepared.lowered.slabs {
            let SlabId::Graticule { plot, side } = *id else {
                continue;
            };
            let (Some(region), Some(fit), Some(guide)) = (
                solution.region(id),
                geo_fits.get(&plot),
                prepared.geo_plots.guide(plot),
            ) else {
                continue;
            };
            let rect = region.content;
            let slot = [rect.x, rect.y, rect.width, rect.height];
            let labels = prepared
                .geo_plots
                .labels(plot, fit, guide.labels[side].0, slot);
            parts.extend(labels.map(|label| (*id, SceneMark::from(label))));
        }
        let popup = crate::listbox::open_styles(&self.nodes, &self.tree, &self.cascade, host);
        let (boxes, mut viewports) = crate::boxes::draw(
            popup.as_ref(),
            &self.engine,
            self.draws_text_inputs,
            chart,
            &resolved,
            &prepared.labels,
            &prepared.lowered,
            &solution,
            &self.nodes,
            styles,
            &mut parts,
        );
        for (plot_index, plot) in plots.iter().enumerate() {
            if plot.layers.is_empty() {
                continue;
            }
            let outer = solution
                .region(&SlabId::Plot(plot_index))
                .map_or([plot.rect[2], plot.rect[3]], |region| {
                    [region.boxed.width, region.boxed.height]
                });
            let plot_area = plot.input_bounds().map_or([0.0, 0.0], |[low, high]| {
                [(high[0] - low[0]).max(0.0), (high[1] - low[1]).max(0.0)]
            });
            let panel = plot
                .panel
                .clone()
                .or_else(|| (!plot.facets.is_empty()).then(|| plot.identity.panel_key()));
            for layer in &plot.layers {
                if layer.suppressed {
                    continue;
                }
                let Some(id) = layer.identity.given_id() else {
                    continue;
                };
                viewports.push(EvaluatedViewport {
                    id: id.to_owned(),
                    panel: panel.clone(),
                    width: outer[0].max(0.0),
                    height: outer[1].max(0.0),
                    plot_area: Some(plot_area),
                    plot_index: Some(plot_index),
                });
            }
        }
        // Each positioned subtree gets the same local range (-2 through +1)
        // for backgrounds, marks and axes.
        let lowered = &prepared.lowered;
        if lowered.layers == 0 {
            marks.extend(parts.into_iter().map(|(_, mark)| mark));
        } else {
            for (id, mark) in parts {
                let order = lowered.order.get(&id).copied().unwrap_or_default();
                let clip = lowered.clip(id, &resolved, &solution);
                marks.push(avenger_geometry::place_mark(mark, order as i32 * 4, clip));
            }
        }
        // Interact flattens scenes for export. Keep the complete chart below
        // the live focus-ring scenes even after layer sorting.
        if solution.panel.is_some() {
            let offset = -((lowered.layers + 1) as i32) * 4;
            marks = marks
                .into_iter()
                .map(|m| avenger_geometry::place_mark(m, offset, None))
                .collect();
        }
        let panel = solution.panel;
        self.measured = Some(measured);
        self.sizes = sizes;
        self.fitted = positions;
        self.carry_raster_cache.clear();
        if let Some(css) = &mut interaction {
            css.finish(&plots, &data, &marks);
        }
        Ok(EvaluatedChart {
            panel,
            interaction,
            scene: SceneGraph {
                marks,
                width: canvas.width,
                height: canvas.height,
                origin: [0.0, 0.0],
            },
            data,
            plots,
            boxes,
            viewports,
            warnings,
        })
    }
}

/// The state of an evaluation: the clauses of the selections, the views of scales and
/// projections, and the installation of a new chart, which carries them.
impl ChartEvaluator {
    /// Installs `prepared` in place of the chart, and carries the state of the old chart by
    /// `options`: the fitted domains of its scales and projections, the views of pans and zooms of
    /// scales of the same type and fields,
    /// the clauses of its selections, as they stand at the installation, the value of each
    /// variable that the new chart declares with the same type, in place of its initial value,
    /// the modes that a
    /// widget or the host turned on or off, which stand while the new chart declares them, and
    /// the floors of the layout, by the identities of its strips. A scale carries over
    /// when the new chart has a scale with its identity and its kind of fit, and a projection when
    /// the new chart has a projection with its identity. The new chart keeps the computed styles
    /// of the old one when their style trees are equal.
    pub fn install(&mut self, prepared: PreparedChart, options: &UpdateOptions) -> Result<()> {
        let PreparedChart {
            chart,
            tree,
            nodes,
            drawn,
            kinds,
            states,
            warnings,
            identities,
            projection_identities,
            plot_groups,
        } = prepared;
        // Refitting a chart with no moved views or selections needs neither
        // tree. Resolve each at most once if a carried value needs it.
        let new_resolved = std::cell::LazyCell::new(|| chart.resolve());
        let old_resolved = std::cell::LazyCell::new(|| self.chart.resolve());
        let mut views = BTreeMap::new();
        let mut carried = BTreeMap::new();
        for (index, identity) in identities.iter().enumerate() {
            let Some(identity) = identity else {
                continue;
            };
            let Some(old_index) =
                (self.identities.iter()).position(|own| own.as_ref() == Some(identity))
            else {
                continue;
            };
            if self.kinds[old_index] != kinds[index] {
                continue;
            }
            if let Some(view) = self.state.views.get(&old_index) {
                // Only carry a moved view across compatible fields.
                if options.keeps_views()
                    && view.moved()
                    && Self::viewable(&new_resolved.scales[index], kinds[index])
                    && state::same_values(&old_resolved, old_index, &new_resolved, index)
                {
                    views.insert(index, view.clone());
                }
            }
            let fit = options.scale_fit(identity);
            if fit == Fit::Refit {
                continue;
            }
            let group = &new_resolved.scales[index];
            if state::selection_domain(&group.spec) || state::explicit_domain(&group.spec) {
                continue;
            }
            // The fit carries the scale of the old chart as it was last prepared, or the scale
            // that the old chart carried in turn.
            let old =
                self.prepared
                    .as_ref()
                    .and_then(|prepared| match group.is_position() {
                        true => (prepared.positions[old_index].clone())
                            .map(|position| Carried::Position(fit, position)),
                        false => (prepared.scales[old_index].clone())
                            .map(|scale| Carried::Scale(fit, scale)),
                    });
            if let Some(old) = old.or_else(|| self.state.carried.get(&old_index).cloned()) {
                carried.insert(index, old);
            }
        }
        let projections = self.carry_projections(&projection_identities, options);
        let states = carry_states(
            &self.state.selections,
            states,
            || (clause_owners(&old_resolved), clause_owners(&new_resolved)),
            options,
        );
        drop(old_resolved);
        drop(new_resolved);
        // An equal style tree keeps the computed styles, which the same cascade computed.
        if tree != self.tree {
            self.styles = None;
        }
        self.chart = chart;
        self.tree = tree;
        self.nodes = nodes;
        self.drawn = drawn;
        self.kinds = kinds;
        self.warnings = warnings;
        self.identities = identities;
        self.projection_identities = projection_identities;
        self.plot_groups = plot_groups;
        self.state = EvaluationState {
            selections: states,
            views,
            carried,
            projections,
            modes: std::mem::take(&mut self.state.modes),
            floors: match options.holds_layout() {
                true => std::mem::take(&mut self.state.floors),
                false => Floors::default(),
            },
        };
        self.prepared = None;
        self.measured = None;
        self.sizes.clear();
        self.fitted.clear();
        self.symbol_cache.clear();
        self.geo_symbol_cache.clear();
        park_raster_cache(&mut self.raster_cache, &mut self.carry_raster_cache);
        Ok(())
    }

    /// The views and the carried fits of the projections of a new chart with
    /// `projection_identities`, by `options`.
    #[cfg(feature = "geo")]
    fn carry_projections(
        &self,
        projection_identities: &[Option<ProjectionIdentity>],
        options: &UpdateOptions,
    ) -> geo::ProjectionState {
        let mut state = geo::ProjectionState::default();
        for (index, identity) in projection_identities.iter().enumerate() {
            let Some(identity) = identity else {
                continue;
            };
            let Some(old_index) =
                (self.projection_identities.iter()).position(|own| own.as_ref() == Some(identity))
            else {
                continue;
            };
            if let (true, Some(view)) = (
                options.keeps_views(),
                self.state.projections.views.get(&old_index),
            ) {
                state.views.insert(index, view.carried());
            }
            let fit = options.projection_fit(identity);
            let summary = (self.prepared.as_ref())
                .and_then(|prepared| prepared.geo_plots.data_summary(old_index))
                .or_else(|| {
                    (self.state.projections.carried.get(&old_index)).map(|(_, summary)| *summary)
                });
            if let (Fit::Keep | Fit::Extend, Some(summary)) = (fit, summary) {
                state.carried.insert(index, (fit, summary));
            }
        }
        state
    }

    #[cfg(not(feature = "geo"))]
    fn carry_projections(
        &self,
        _projection_identities: &[Option<ProjectionIdentity>],
        _options: &UpdateOptions,
    ) -> geo::ProjectionState {
        geo::ProjectionState::default()
    }

    /// Refits the layout: at the next evaluation, each strip around the plots takes the size of
    /// its content, as in a chart that is evaluated for the first time. Between refits the layout
    /// holds: a strip takes at least the largest size that it took, so the plots move only when a
    /// strip needs more room than it ever had. Another size, a new cascade, and new preferences
    /// of the reader refit the layout, and an update refits it with
    /// [`Layout::Refit`](crate::Layout::Refit). A host refits it when it gives the chart another
    /// host theme.
    pub fn refit_layout(&mut self) {
        self.state.floors = Floors::default();
        self.asks_again |= self.raised;
    }

    /// The states of the evaluator's selections, by name.
    pub fn selections(&self) -> &BTreeMap<String, SelectionState> {
        &self.state.selections
    }

    /// Replaces the states of the evaluator's selections. The conditional values of encodings take
    /// them at the next evaluation, and the scales whose domains read a selection fit again.
    /// Base shaded rasters stay cached across selection changes; `raster.rs` applies spatial and
    /// row-level `opacity` restyles in memory.
    pub fn set_selections(&mut self, states: BTreeMap<String, SelectionState>) {
        self.state.selections = states;
        self.selection_revision = self.selection_revision.wrapping_add(1);
        let resolved = self.chart.resolve();
        if (resolved.scales.iter()).any(|group| state::selection_domain(&group.spec)) {
            self.prepared = None;
        }
    }

    /// The size that a chart of widget leaves alone lays out at for `host`: the width of the host,
    /// or the chart's `width`, or else the preferred width of its widgets, and the height that its
    /// widgets need at that width, whatever the height of the host. `None` for a chart with a
    /// plot, which takes the size that its host gives it. A host that gives the chart the height
    /// of its content, such as an element of a page, reads the size after each evaluation.
    pub fn content_size(&mut self, _host: &HostInputs) -> Result<Option<[f32; 2]>> {
        Ok(None)
    }

    /// Whether the layout of the last evaluation reaches past the right edge of its canvas: a
    /// plot, a guide, or a widget ends beyond the width that the host or the chart gave. `false`
    /// before the first evaluation. A host that scrolls then gives the chart the width of
    /// [`ChartEvaluator::min_size`].
    pub fn overflows_width(&self) -> bool {
        let Some(measured) = &self.measured else {
            return false;
        };
        let solution = measured.solution();
        let width = solution.size().width;
        solution.regions().any(|region| {
            let rect = match region.kind {
                RegionKind::Leaf => region.content,
                RegionKind::Slab { .. } => region.slot,
                _ => return false,
            };
            let overlay = (region.path.iter()).any(|step| matches!(step, PathStep::Overlay(_)));
            !overlay && rect.right() > width + OVERFLOW_TOLERANCE
        })
    }

    /// The smallest size at which the layout of the last evaluation keeps each of its parts at
    /// its minimum, with the measurements of that evaluation: the narrowest width that holds the
    /// plots of a fixed width, the columns of a wrap at their minimum, and the guides, and the
    /// height at that width. A narrower host makes the chart reach past its canvas. `None` before
    /// the first evaluation. It solves the layout once more, without measuring. A host that gives
    /// the chart about that width at its next evaluation follows the chart, so the layout holds
    /// there and does not refit as at another size.
    pub fn min_size(&mut self) -> Result<Option<[f32; 2]>> {
        let Some(measured) = &self.measured else {
            return Ok(None);
        };
        let size = measured.min_size()?;
        self.asked_width = Some(size.width);
        Ok(Some([size.width, size.height]))
    }

    /// The names of the chart's modes that are on, in the chart's order: one mode of each group,
    /// the first until a mode widget or [`ChartEvaluator::set_mode`] turns on another, and each
    /// toggle that is on.
    pub fn modes(&self) -> Vec<&str> {
        (self.chart.message().modes.iter())
            .map(|mode| mode.name.as_str())
            .filter(|name| self.is_on(name))
            .collect()
    }

    /// Whether the chart's mode `name` is on. A mode that the chart does not declare is off.
    pub fn is_on(&self, name: &str) -> bool {
        let modes = &self.chart.message().modes;
        let Some(mode) = modes.iter().find(|mode| mode.name == name) else {
            return false;
        };
        let set = |mode: &avenger_chart::proto::Mode| self.state.modes.get(&mode.name).copied();
        if mode.group.is_empty() {
            return set(mode).unwrap_or(mode.on);
        }
        let mut group = modes.iter().filter(|other| other.group == mode.group);
        let first = group.clone().next();
        let on = group.find(|other| set(other) == Some(true)).or(first);
        on.is_some_and(|on| on.name == name)
    }

    /// Turns the chart's mode `name` on or off. Turning on a mode of a group turns off the other
    /// modes of the group, and turning one off does nothing, since a mode of each group is on. A
    /// mode that the chart does not declare keeps its state until a chart that declares it is
    /// installed.
    pub fn set_mode(&mut self, name: impl Into<String>, on: bool) {
        let name = name.into();
        let modes = &self.chart.message().modes;
        let group = (modes.iter())
            .find(|mode| mode.name == name)
            .map(|mode| mode.group.as_str())
            .filter(|group| !group.is_empty());
        match (group, on) {
            (Some(_), false) => {}
            (Some(group), true) => {
                for mode in modes.iter().filter(|mode| mode.group == group) {
                    self.state.modes.remove(&mode.name);
                }
                self.state.modes.insert(name, true);
            }
            (None, on) => {
                self.state.modes.insert(name, on);
            }
        }
    }

    /// Whether a tool that names `modes` is active: while one of them is on, or always when it
    /// names none, as in a chart without modes.
    pub fn is_active(&self, modes: &[String]) -> bool {
        modes.is_empty() || modes.iter().any(|name| self.is_on(name))
    }

    /// The first scale group of `channel` of the plot at index `plot`.
    fn plot_group(&self, plot: usize, channel: Channel) -> Option<usize> {
        self.plot_groups.get(plot)?.get(&channel).copied()
    }

    /// The width and the height of the plot at index `plot` at the last evaluation.
    fn plot_size(&self, plot: usize) -> Option<[f32; 2]> {
        *self.sizes.get(plot)?
    }

    /// The fitted scale of `channel` of the plot at index `plot` at its size at the last
    /// evaluation, without its view, which a navigation returns to.
    pub fn home_scale(&self, plot: usize, channel: Channel) -> Option<ConfiguredScale> {
        let group = self.plot_group(plot, channel)?;
        self.plot_size(plot)?;
        let fit = self.fitted.get(group)?.as_ref()?;
        let position = self.prepared.as_ref()?.positions[group].as_ref()?;
        fit.home(position, Some(plot))
    }

    /// The view of the scale of `channel`, `x` or `y`, of the plot at index `plot` of the
    /// evaluation, to move, as a pan or a zoom does. A scale without a view takes its fitted scale
    /// at the plot's size at the last evaluation as its view, and the next evaluation drops a view
    /// that still has the domain that it started from, so reading a view, as a press does, leaves
    /// the scale fitting. A plot's first scale of the channel has a view when it is continuous and
    /// its domain does not read a selection, and the plot has been evaluated, and otherwise this
    /// is `None`.
    pub fn scale_view_mut(
        &mut self,
        plot: usize,
        channel: Channel,
    ) -> Option<&mut ConfiguredScale> {
        let group = self.plot_group(plot, channel)?;
        let resolved = self.chart.resolve();
        let plot_ref = &resolved.tree.plots[plot];
        let projection = avenger_coords::CartesianProjection::new(self.plot_size(plot)?)
            .with_insets([Channel::X, Channel::Y].map(|c| plot_ref.inset(c)));
        if projection.collapsed() {
            return None;
        }
        // Consecutive events can target different plots before another draw.
        let local = self.fitted.get(group)?.as_ref()?.at(plot);
        let (start, end) = local.numeric_interval_range().ok()?;
        if start == end {
            return None;
        }
        let range = local.range().clone();
        if !Self::viewable(&resolved.scales[group], self.kinds[group]) {
            return None;
        }
        let view = self.group_view_mut(group)?;
        view.config.range = range;
        Some(view)
    }

    fn viewable(group: &avenger_chart::resolve::ScaleGroup, kind: FitKind) -> bool {
        group.is_navigated() && kind == FitKind::Interval && !state::selection_domain(&group.spec)
    }

    /// Restoring a saved domain can reach the group even while all plots are hidden.
    fn group_view_mut(&mut self, group: usize) -> Option<&mut ConfiguredScale> {
        if !self.state.views.contains_key(&group) {
            let position = self.prepared.as_ref()?.positions[group].as_ref()?;
            let (scale, start) = match self.fitted.get(group)? {
                Some(fit) => {
                    let scale = fit.home(position, None)?;
                    let (low, high) = scale.numeric_interval_range().ok()?;
                    let start = (low != high).then(|| scale.domain().clone());
                    (scale, start)
                }
                None => (position.fitting.scale().clone(), None),
            };
            self.state.views.insert(group, ScaleView { scale, start });
        }
        Some(&mut self.state.views.get_mut(&group)?.scale)
    }

    /// Removes the view of the scale of `channel` of the plot at index `plot`, so that the scale
    /// fits its domain again.
    pub fn clear_scale_view(&mut self, plot: usize, channel: Channel) {
        if let Some(group) = self.plot_group(plot, channel) {
            self.state.views.remove(&group);
        }
    }

    /// The domain of each scale view that a navigation moved, by the identity of its scale, as a
    /// host saves the views to restore them on a chart of the same structure. A scale without an
    /// identity has no entry.
    pub fn scale_views(&self) -> Vec<(ScaleIdentity, ArrayRef)> {
        (self.state.views.iter())
            .filter(|(_, view)| view.moved())
            .filter_map(|(group, view)| {
                let identity = self.identities.get(*group)?.clone()?;
                Some((identity, view.scale.domain().clone()))
            })
            .collect()
    }

    /// Sets the view of the scale with `identity` to show `domain`, as a pan or a zoom leaves it,
    /// such as to restore a saved view. It returns whether the chart has a scale of the identity
    /// that a navigation can move, which a plot of it evaluated at least once. A view of the
    /// domain that the scale fits shows the fit, since the next evaluation drops a view that did
    /// not move.
    pub fn set_scale_view(&mut self, identity: &ScaleIdentity, domain: ArrayRef) -> bool {
        let Some(group) = (self.identities.iter()).position(|own| own.as_ref() == Some(identity))
        else {
            return false;
        };
        if !Self::viewable(&self.chart.resolve().scales[group], self.kinds[group])
            || !self
                .plot_groups
                .iter()
                .any(|channels| channels.values().any(|&g| g == group))
        {
            return false;
        }
        let Some(view) = self.group_view_mut(group) else {
            return false;
        };
        *view = view.clone().with_domain(domain);
        true
    }

    /// Removes every scale view, so that each scale fits its domain again, as a double click
    /// returns a plot's scales to their fit.
    pub fn clear_scale_views(&mut self) {
        self.state.views.clear();
    }

    /// Whether the chart shows a view: a scale view that moved, or a view of a projection. A chart
    /// that shows none shows the fit of each scale and each projection, as a double click that
    /// returned its last plot home leaves it.
    pub fn shows_views(&self) -> bool {
        let scales = self.state.views.values().any(|view| view.moved());
        #[cfg(feature = "geo")]
        let projections = !self.state.projections.views.is_empty();
        #[cfg(not(feature = "geo"))]
        let projections = false;
        scales || projections
    }

    /// The shared view with the range of `plot`. A hidden plot has no pixel range.
    pub fn scale_view(&self, plot: usize, channel: Channel) -> Option<ConfiguredScale> {
        let group = self.plot_group(plot, channel)?;
        self.plot_size(plot)?;
        let view = &self.state.views.get(&group)?.scale;
        let local = self.fitted.get(group)?.as_ref()?.at(plot);
        Some(view.clone().with_range(local.range().clone()))
    }

    /// The identity of the scale of `channel` of the plot at index `plot`, when it has one.
    pub fn scale_identity(&self, plot: usize, channel: Channel) -> Option<&ScaleIdentity> {
        self.identities
            .get(self.plot_group(plot, channel)?)?
            .as_ref()
    }

    /// Each scale of the chart at the last evaluation, in the order of its scale groups, as it
    /// draws. A Cartesian group reports its shortest usable range. Read the evaluated
    /// plot's coordinates for its own pixel mapping. The result omits groups without
    /// an identity or a visible scale.
    pub fn scales(&self) -> Vec<EvaluatedScale> {
        let Some(prepared) = self.prepared.as_ref() else {
            return Vec::new();
        };
        let resolved = self.chart.resolve();
        (resolved.scales.iter().enumerate())
            .filter_map(|(group, spec)| {
                let identity = self.identities.get(group)?.clone()?;
                let mut plots: Vec<usize> = (spec.members.iter())
                    .map(|member| resolved.tree.layers[member.layer].plot)
                    .collect();
                plots.sort_unstable();
                plots.dedup();
                let scale = match &prepared.positions[group] {
                    Some(position) => {
                        let fit = self.fitted.get(group)?.as_ref()?;
                        match self.state.views.get(&group) {
                            Some(view) => view.scale.clone().with_range(fit.common.range().clone()),
                            None => fit.home(position, None)?,
                        }
                    }
                    None => prepared.scales.get(group)?.clone()?,
                };
                Some(EvaluatedScale {
                    identity,
                    kind: self.kinds[group],
                    scale,
                    plots,
                })
            })
            .collect()
    }

    /// The selection whose clauses give the domain of the scale of `channel` of the plot at index
    /// `plot`, when its domain reads a selection. A navigation of such a scale moves the
    /// selection, because the scale has no view.
    pub fn domain_selection(&self, plot: usize, channel: Channel) -> Option<String> {
        let group = self.plot_group(plot, channel)?;
        let resolved = self.chart.resolve();
        match resolved.scales[group].spec.domain.as_ref()? {
            avenger_chart::proto::scale::Domain::Selection(selection) => {
                Some(selection.selection.clone())
            }
            _ => None,
        }
    }

    /// The column that a selection through `channel` records, for a tool of the plot at index
    /// `plot`, or of its layer at the position `layer`: the selection field of the encoding of
    /// the channel, or its encoded column. A tool of the plot takes the first of its layers that
    /// draws the channel with a field, and a valid chart's layers record one column there.
    pub fn selection_column(
        &self,
        plot: usize,
        layer: Option<usize>,
        channel: Channel,
    ) -> Option<String> {
        self.channel_columns(plot, layer, channel)
            .map(|(_, recorded)| recorded)
    }

    /// The column that `channel` draws and the column that a selection through it records, as
    /// [`selection_column`](Self::selection_column) gives the second, for a tool of the plot at
    /// index `plot`, or of its layer at the position `layer`.
    pub fn channel_columns(
        &self,
        plot: usize,
        layer: Option<usize>,
        channel: Channel,
    ) -> Option<(String, String)> {
        let resolved = self.chart.resolve();
        let plot_ref = resolved.tree.plots.get(plot)?;
        let layers = &resolved.tree.layers[plot_ref.layers.clone()];
        let layers = match layer {
            Some(position) => std::slice::from_ref(layers.get(position)?),
            None => layers,
        };
        let column_of = |layer: &avenger_chart::resolve::Layer<'_>| {
            let encoding = layer.mark.encoding(channel)?;
            let column = match encoding.kind.as_ref()? {
                encoding::Kind::DirectField(column) | encoding::Kind::ScaledField(column) => {
                    column.clone()
                }
                _ => return None,
            };
            let recorded = match encoding.selection_field.as_str() {
                "" => column.clone(),
                field => field.to_string(),
            };
            Some((column, recorded))
        };
        if layer.is_none() {
            if let Some(found) = layers
                .iter()
                .filter(|layer| layer.layer.interactive())
                .find_map(column_of)
            {
                return Some(found);
            }
        }
        layers.iter().find_map(column_of)
    }

    /// The keys of the instances that a tool selects, for a tool of the plot at index `plot`, or
    /// of its layer at the position `layer`: the columns that identify one instance of the
    /// layer's mark. A tool of the plot takes those of its first layer, and the layers of a valid
    /// chart with a keyed tool of the plot name the same keys.
    pub fn layer_keys(&self, plot: usize, layer: Option<usize>) -> Option<Vec<String>> {
        let resolved = self.chart.resolve();
        let plot_ref = resolved.tree.plots.get(plot)?;
        let layers = &resolved.tree.layers[plot_ref.layers.clone()];
        let layer = layers.get(layer.unwrap_or(0))?;
        Some(layer.layer.keys().to_vec())
    }

    /// The rows that a layer draws, for a tool of the plot at index `plot`, or of its layer at the
    /// position `layer`: those of the first such layer whose rows hold each of `columns`.
    pub fn drawn_rows(
        &self,
        plot: usize,
        layer: Option<usize>,
        columns: &[String],
    ) -> Option<&RecordBatch> {
        let resolved = self.chart.resolve();
        let layers = resolved.tree.plots.get(plot)?.layers.clone();
        let layers = match layer {
            Some(position) => {
                let index = layers.start + position;
                index..(index + 1).min(layers.end)
            }
            None => layers,
        };
        (layers.into_iter())
            .filter_map(|index| self.drawn.get(index))
            .find(|rows| (columns.iter()).all(|column| rows.column_by_name(column).is_some()))
    }

    /// Whether each of `rows`, the rows that a layer of the chart draws, is in a selection whose
    /// clause holds `conditions`, as a restyle of the layer tests them: through the lumps and the
    /// spans that the rows hold in place of columns. A condition of a column that the rows lack,
    /// such as a partition column of a scope, holds for each row.
    pub fn selects(&self, rows: &RecordBatch, conditions: &[Condition]) -> Result<Vec<bool>> {
        use crate::convert::selection;
        let sources = selection::sources(&self.chart.resolve());
        let mut held = vec![true; rows.num_rows()];
        for condition in conditions {
            for condition in selection::through(condition, &sources, rows)? {
                let columns: Option<Vec<ArrayRef>> = (condition.columns().into_iter())
                    .map(|name| {
                        (rows.column_by_name(name).cloned())
                            .or_else(|| selection::lump_keys(name, rows))
                            .or_else(|| selection::span_edges(name, rows))
                    })
                    .collect();
                let Some(columns) = columns else {
                    continue;
                };
                let matched = condition.matches(&columns)?;
                for (held, row) in held.iter_mut().zip(0..) {
                    *held &= matched.value(row);
                }
            }
        }
        Ok(held)
    }

    /// The distinct keys of the lumps of the column `column` that the layers of the plot at index
    /// `plot` draw, a struct of each lump's `value` and `other`, in their first order, or `None`
    /// when no layer of the plot draws a column of lumps of that name. A point selection over the
    /// lumps reads the plot's kept categories and its Other group from them.
    pub fn drawn_lump_keys(&self, plot: usize, column: &str) -> Result<Option<ArrayRef>> {
        let resolved = self.chart.resolve();
        let Some(plot_ref) = resolved.tree.plots.get(plot) else {
            return Ok(None);
        };
        let keys: Vec<ArrayRef> = (plot_ref.layers.clone())
            .filter_map(|index| {
                avenger_chart::lump::keys(self.drawn[index].column_by_name(column)?)
            })
            .collect();
        if keys.is_empty() {
            return Ok(None);
        }
        let keys: Vec<&dyn arrow::array::Array> = keys.iter().map(|keys| keys.as_ref()).collect();
        let keys = arrow::compute::concat(&keys)?;
        Ok(Some(avenger_scales::categories::distinct(&keys)?))
    }

    /// Whether a layer of the plot at index `plot` holds a NULL lump of the column `column`, the
    /// row of a NULL category that the lump drops, which the layer does not draw. A point
    /// selection over the lumps leaves NULL out of the Other group that a click selects.
    pub fn drops_null_lumps(&self, plot: usize, column: &str) -> bool {
        let resolved = self.chart.resolve();
        let Some(plot_ref) = resolved.tree.plots.get(plot) else {
            return false;
        };
        (plot_ref.layers.clone()).any(|index| {
            (resolved.tree.layers[index].table.column_by_name(column)).is_some_and(|column| {
                avenger_chart::lump::is_lump(column.data_type()) && column.null_count() > 0
            })
        })
    }

    /// Whether every row that the layers of the plot at index `plot` draw matches `condition`,
    /// with the partition values of the layers. A plot shows a clause of a selection when it draws
    /// some of its conditions and every other condition holds there. A layer without a column of
    /// the condition matches none of it.
    pub fn satisfies(&self, plot: usize, condition: &Condition) -> Result<bool> {
        let resolved = self.chart.resolve();
        let Some(plot_ref) = resolved.tree.plots.get(plot) else {
            return Ok(false);
        };
        let sources = crate::convert::selection::lump_sources(&resolved);
        for index in plot_ref.layers.clone() {
            let layer = &resolved.tree.layers[index];
            let table = &self.drawn[index];
            let condition = &crate::convert::selection::through_lumps(condition, &sources, table)?;
            let columns: Option<Vec<ArrayRef>> = (condition.columns().into_iter())
                .map(|name| match table.column_by_name(name) {
                    Some(column) => Some(column.clone()),
                    None => {
                        if let Some(keys) = crate::convert::selection::lump_keys(name, table) {
                            return Some(keys);
                        }
                        let value = layer.partition.get(name)?;
                        let rows = arrow::array::UInt32Array::from(vec![0; table.num_rows()]);
                        arrow::compute::take(value, &rows, None).ok()
                    }
                })
                .collect();
            let Some(columns) = columns else {
                return Ok(false);
            };
            if condition.matches(&columns)?.false_count() > 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The navigation of the scale of `channel` of the plot at index `plot`, from the scale's
    /// navigation limits, at the plot's size at the last evaluation: the bounds that its domain
    /// stays inside, with the fitted domain in place of data bounds, and its smallest width, in the
    /// numeric values of the scale. A scale whose domain reads a selection has no data bounds,
    /// because its fitted domain is the selection. This is `None` for a plot without a scale of the
    /// channel.
    pub fn scale_navigation(&self, plot: usize, channel: Channel) -> Option<ScaleNavigation> {
        use avenger_chart::proto::navigation_limits::Bounds;
        let group = self.plot_group(plot, channel)?;
        let resolved = self.chart.resolve();
        let spec = &resolved.scales[group].spec;
        let Some(limits) = &spec.navigation else {
            return Some(ScaleNavigation::default());
        };
        let bounds = match &limits.bounds {
            Some(Bounds::Data(_)) if !state::selection_domain(spec) => self
                .home_scale(plot, channel)
                .and_then(|home| home.numeric_interval_domain().ok())
                .map(|(start, end)| [start.min(end), start.max(end)]),
            Some(Bounds::Extent(extent)) => Some([extent.low, extent.high]),
            Some(Bounds::Data(_)) | None => None,
        };
        Some(ScaleNavigation {
            bounds,
            min_span: limits.min_span,
        })
    }

    /// The view of the projection of the plot at index `plot` of the evaluation, to move, as a pan
    /// or a zoom does. A projection without a view takes its fitted projection at the plot's size
    /// at the last evaluation as its view. The plots of the projection show the view, scaled and
    /// moved with their fitted view as they resize, and clip their marks. This is `None` for a
    /// plot without a projection, such as a Cartesian plot, or that has not been evaluated.
    pub fn projection_view_mut(&mut self, plot: usize) -> Option<&mut ProjectionView> {
        let size = self.plot_size(plot)?;
        let prepared = self.prepared.as_ref()?;
        prepared
            .geo_plots
            .view_mut(&mut self.state.projections, plot, size)
    }

    /// Removes the view of the projection of the plot at index `plot`, so that it fits again.
    pub fn clear_projection_view(&mut self, plot: usize) {
        if let Some(prepared) = &self.prepared {
            prepared
                .geo_plots
                .clear_view(&mut self.state.projections, plot);
        }
    }

    /// The current shared view in the coordinates of `plot`, when it has one.
    pub fn projection_view(&self, plot: usize) -> Option<ProjectionView> {
        self.prepared
            .as_ref()?
            .geo_plots
            .view(&self.state.projections, plot, self.plot_size(plot)?)
    }

    /// The fitted projection of the plot at index `plot` at its size at the last evaluation,
    /// without its view, which a navigation returns to.
    pub fn home_projection(&self, plot: usize) -> Option<ProjectionView> {
        self.prepared
            .as_ref()?
            .geo_plots
            .home(plot, self.plot_size(plot)?)
    }

    /// The identity of the projection of the plot at index `plot`, when it has one.
    pub fn projection_identity(&self, plot: usize) -> Option<&ProjectionIdentity> {
        let group = self.prepared.as_ref()?.geo_plots.group_of(plot)?;
        self.projection_identities.get(group)?.as_ref()
    }

    /// The navigation of the projection of the plot at index `plot`, from the specs of its
    /// coordinate system, at the plot's size at the last evaluation. This is `None` for a plot
    /// without a projection.
    pub fn projection_navigation(&self, plot: usize) -> Option<ProjectionNavigation> {
        self.prepared
            .as_ref()?
            .geo_plots
            .navigation(plot, self.plot_size(plot)?)
    }
}

/// The local plot, layer and node identities that can own clauses.
fn clause_owners(resolved: &Resolved) -> BTreeSet<String> {
    (resolved.tree.identities())
        .filter_map(|(identity, _)| identity.given_id().map(String::from))
        .collect()
}

/// Carry selection states across chart updates. Resolve owner IDs only for retained local
/// clauses. A clause of a selection that is not global carries unless its owner was a plot,
/// a layer, a node, or a widget of the old chart and is none of the new chart, which could not
/// draw or clear it. So the clause of an owner outside both charts carries, such as the clause of
/// another chart of a document, which a host set.
fn carry_states(
    states: &BTreeMap<String, SelectionState>,
    initial: BTreeMap<String, SelectionState>,
    owners: impl FnOnce() -> (BTreeSet<String>, BTreeSet<String>),
    options: &UpdateOptions,
) -> BTreeMap<String, SelectionState> {
    let owners = std::cell::LazyCell::new(owners);
    let mut carried = initial;
    for (name, state) in states {
        if matches!(options.carry_for(name), Carry::Reset) {
            continue;
        }
        let mut kept = state.clone();
        if kept.resolution != avenger_selection::Resolution::Global {
            kept.clauses.retain(|clause| {
                let (old, new) = &*owners;
                !old.contains(&clause.owner) || new.contains(&clause.owner)
            });
        }
        carried.insert(name.clone(), kept);
    }
    carried
}

/// What preparing a chart's scales, guides, and layout reads.
struct Inputs<'a> {
    chart: &'a Chart,
    resolved: &'a Resolved<'a>,
    nodes: &'a StyleNodes,
    styles: &'a ComputedStyles,
    registry: &'a Registry,
    engine: &'a LabelEngine,
    /// The selections whose clauses the encodings read, and the carried fits of the scales and
    /// the projections.
    state: &'a EvaluationState,
    drawn: &'a [RecordBatch],
    kinds: &'a [FitKind],
    /// The identity of each scale group that has one, which names the strips of its guides.
    identities: &'a [Option<ScaleIdentity>],
}

/// The scales, the reach of the marks, the guides, and the layout of a chart at its computed
/// styles. The non-position scales fit first, without a size, so that the reach of each mark takes
/// them, and the position scales fit their domains to the values with the reach of their marks.
fn prepare(inputs: &Inputs, grids: layout::Grids) -> Result<Prepared> {
    let Inputs {
        chart,
        resolved,
        nodes,
        styles,
        registry,
        engine,
        state,
        drawn,
        kinds,
        identities,
    } = *inputs;
    let EvaluationState {
        selections: states,
        carried,
        projections,
        ..
    } = state;
    let groups = &resolved.scales;
    let layers = &resolved.tree.layers;
    let fit_inputs = FitInputs {
        chart,
        registry,
        states,
    };
    let mut warnings = Vec::new();
    // A member that fits no scale gives its scale no values.
    let values_of = |member: &avenger_chart::resolve::Member, kind: FitKind| {
        if !member.fits {
            return Ok(None);
        }
        member_values(
            chart,
            layers[member.layer].layer,
            layers[member.layer].mark,
            member.channel,
            &drawn[member.layer],
            kind,
        )
    };

    // The lumps of each group whose members read columns of lumps, which order its categories
    // and label its guides.
    let lumps = (groups.iter().enumerate())
        .map(|(index, group)| {
            let kind = kinds[index];
            let mut values = (group.members.iter())
                .map(|member| Ok(values_of(member, kind)?.map(|values| (values, None))))
                .collect::<Result<Vec<Option<MemberValues>>>>()?;
            // A producer's summary of lumps holds the weights of categories that the rows may not.
            values.extend(
                (group.members.iter())
                    .filter(|member| member.fits)
                    .filter_map(|member| member.summary.as_ref())
                    .map(|summary| {
                        let summary = crate::convert::domain::raw_summary(chart, summary);
                        crate::lumps::summary_lumps(&summary).map(|lumps| (lumps, None))
                    }),
            );
            crate::lumps::Lumps::of(&values)
        })
        .collect::<Result<Vec<_>>>()?;

    let mut scales: Vec<Option<ConfiguredScale>> = vec![None; groups.len()];
    for (index, group) in groups.iter().enumerate() {
        if group.is_position() {
            continue;
        }
        let kind = kinds[index];
        let values = (group.members.iter())
            .map(|member| values_of(member, kind))
            .collect::<Result<Vec<Option<ArrayRef>>>>()?;
        let scale = fit::non_position(
            &fit_inputs,
            group,
            fit_defaults(resolved, index, kinds),
            &styles[nodes.scales[index]],
            styles,
            &values,
            lumps[index].as_ref(),
            &mut warnings,
        )?;
        scales[index] = Some(match carried.get(&index) {
            Some(Carried::Scale(fit, old)) => state::carry_scale(kinds[index], *fit, old, &scale)?,
            _ => scale,
        });
    }

    // The rows of each layer at no size, with the non-position scales.
    let no_positions = vec![None; groups.len()];
    let unsized_rows = |index: usize| {
        let layer = &layers[index];
        LayerRows {
            canvas: None,
            chart,
            layer: layer.layer,
            mark: layer.mark,
            style: &styles[nodes.marks[index]],
            styles,
            node: nodes.marks[index],
            variants: nodes.variants[index],
            table: drawn[index].clone(),
            partition: &layer.partition,
            scales: layer_scales(resolved, index, &no_positions, &scales),
            masks: BTreeMap::new(),
            kinds: layer_kinds(resolved, index, kinds),
            engine,
            size: [0.0, 0.0],
            name: String::new(),
        }
    };
    let reach = (0..layers.len())
        .map(|index| reach::reach(&unsized_rows(index)))
        .collect::<Result<Vec<_>>>()?;

    let mut positions: Vec<Option<Position>> = vec![None; groups.len()];
    for (index, group) in groups.iter().enumerate() {
        if !group.is_position() {
            continue;
        }
        // The domain of `x` or `y` fits the reach of the marks of its own rows, toward its lower
        // values and its higher ones, which depend on the direction of the scale along the plot.
        // The reach of the marks of a polar plot is in pixels across the plot, which its outer
        // radius takes instead.
        let along_plot = matches!(group.channel, Channel::X | Channel::Y);
        let reversed = match group.channel {
            Channel::Y => fit::direction(group, kinds[index]) == Direction::Forward,
            _ => fit::direction(group, kinds[index]) == Direction::Reverse,
        };
        let mut values: Vec<Option<MemberValues>> = Vec::with_capacity(group.members.len());
        for member in &group.members {
            let Some(member_values) = values_of(member, kinds[index])? else {
                values.push(None);
                continue;
            };
            if outer_level(layers[member.layer].mark, member.channel, &member_values) {
                values.push(None);
                continue;
            }
            // The values hold each source of the encoding for every row, one source after
            // another, so each source's values take the reach of their rows.
            let along = match &reach[member.layer] {
                Some(reach)
                    if along_plot
                        && !reach.is_empty()
                        && member_values.len() % reach.len() == 0
                        && member.summary.is_none() =>
                {
                    let sources = member_values.len() / reach.len();
                    let inset = resolved.tree.plots[resolved.tree.layers[member.layer].plot]
                        .inset(group.channel);
                    let (low, high) = reach::along(reach, group.channel, reversed, inset);
                    Some((low.repeat(sources), high.repeat(sources)))
                }
                _ => None,
            };
            values.push(Some((member_values, along)));
        }
        let position = fit::position(
            &fit_inputs,
            group,
            fit_defaults(resolved, index, kinds),
            &styles[nodes.scales[index]],
            &values,
            lumps[index].as_ref(),
            polar::wraps(resolved, group),
        )?;
        let position = match carried.get(&index) {
            Some(Carried::Position(fit, old)) => state::carry_position(
                chart,
                group,
                kinds[index],
                *fit,
                old,
                &position,
                fit_defaults(resolved, index, kinds),
            )?,
            _ => position,
        };
        positions[index] = Some(position);
    }
    let polars = Polars::prepare(
        &PolarInputs {
            chart,
            resolved,
            nodes,
            styles,
            engine,
            positions: &positions,
            lumps: &lumps,
        },
        unsized_rows,
        &reach,
    )?;
    let geo_plots = GeoPlots::prepare(
        &GeoInputs {
            resolved,
            nodes,
            styles,
            engine,
        },
        unsized_rows,
        &reach,
        projections,
    )?;

    let fittings: Vec<_> = (positions.iter())
        .map(|position| position.as_ref().map(|position| position.fitting.clone()))
        .collect();
    let guides = guides::guides(&GuideInputs {
        chart,
        resolved,
        nodes,
        styles,
        engine,
        positions: &fittings,
        scales: &scales,
        kinds,
        lumps: &lumps,
    })?;
    // A discrete position scale with a `step` gives each plot of its layers a natural length along
    // its channel.
    let mut natural: Vec<[Option<f32>; 2]> = vec![[None, None]; resolved.tree.plots.len()];
    for (index, group) in groups.iter().enumerate() {
        let Some(position) = &positions[index] else {
            continue;
        };
        let slot = match group.channel {
            Channel::X => 0,
            Channel::Y => 1,
            _ => continue,
        };
        let Some(step) = styles[nodes.scales[index]].number(Property::Step) else {
            continue;
        };
        let Ok(at) = position.fitting.at((0.0, 1.0)) else {
            continue;
        };
        let Some(length) = layout::natural_length(&at.scale, step) else {
            continue;
        };
        for &index in group.alignments.iter().flat_map(|a| &a.plots) {
            let length = length + 2. * resolved.tree.plots[index].inset(group.channel);
            let plot = &mut natural[index][slot];
            *plot = Some(plot.map_or(length, |known: f32| known.max(length)));
        }
    }
    let labels = crate::boxes::labels(resolved, chart, nodes, styles, engine)?;
    let lowered = layout::lower(&Lowering {
        floors: &state.floors,
        grids: &grids,
        labels: &labels,
        chart,
        resolved,
        guides: &guides,
        geo_plots: &geo_plots,
        nodes,
        styles,
        natural: &natural,
        identities,
    })?;
    Ok(Prepared {
        grids,
        positions,
        scales,
        reach,
        guides,
        polars,
        geo_plots,
        natural,
        labels,
        lowered,
        warnings,
    })
}

/// Whether the encoding of `channel` of `mark` places its marks at an outer level of a nested
/// band scale, whose `values` name only their groups, so they add no values to the fit of the
/// scale's domain.
fn outer_level(mark: &dyn MarkMessage, channel: Channel, values: &ArrayRef) -> bool {
    let level = (mark.encoding(scale_channel(channel))).and_then(|encoding| encoding.band_level);
    match (level, values.data_type()) {
        (Some(level), DataType::Struct(fields)) => (level as usize) + 1 < fields.len(),
        _ => false,
    }
}

/// The values of the encoding of `channel` of `mark` that go through its scale: the scaled column in
/// `table` or the scaled constant of its value and of each of its conditional values, in order, as
/// the type of the first. A conditional value can be the only source of the scale, as a gray
/// constant whose selected rows take the scale of a column.
fn member_values(
    chart: &Chart,
    layer: avenger_chart::layer::LayerRef,
    mark: &dyn MarkMessage,
    channel: Channel,
    table: &RecordBatch,
    kind: FitKind,
) -> Result<Option<ArrayRef>> {
    use avenger_chart::proto::conditional_value;
    let Some(encoding) = mark.encoding(channel) else {
        return Ok(None);
    };
    match layer {
        avenger_chart::layer::LayerRef::Cartesian(cartesian) => {
            if let Some(avenger_chart::proto::cartesian_layer::Mark::Raster(raster_spec)) =
                cartesian.mark.as_ref()
            {
                return raster_member_values(
                    chart,
                    crate::raster::RasterSpec::from_cartesian(raster_spec),
                    mark,
                    channel,
                    encoding,
                    table,
                    kind,
                );
            }
        }
        avenger_chart::layer::LayerRef::Geo(geo) => {
            if let Some(avenger_chart::proto::geo_layer::Mark::Raster(raster_spec)) =
                geo.mark.as_ref()
            {
                return raster_member_values(
                    chart,
                    crate::raster::RasterSpec::from_geo(raster_spec),
                    mark,
                    channel,
                    encoding,
                    table,
                    kind,
                );
            }
        }
        _ => {}
    }
    let base = match encoding.kind.as_ref() {
        Some(encoding::Kind::ScaledField(name)) => (table.column_by_name(name))
            .map(|column| avenger_chart::span::channel_values(column, channel)),
        Some(encoding::Kind::ScaledValue(value)) => Some(chart.value(value).clone()),
        Some(encoding::Kind::DirectField(_) | encoding::Kind::DirectValue(_)) | None => None,
    };
    let conditionals = (encoding.conditional.iter()).filter_map(|conditional| {
        match conditional.kind.as_ref()? {
            conditional_value::Kind::ScaledField(name) => table.column_by_name(name).cloned(),
            conditional_value::Kind::ScaledValue(value) => Some(chart.value(value).clone()),
            conditional_value::Kind::DirectField(_) | conditional_value::Kind::DirectValue(_) => {
                None
            }
        }
    });
    let sources: Vec<ArrayRef> = base.into_iter().chain(conditionals).collect();
    let Some(first) = sources.first() else {
        return Ok(None);
    };
    if sources.len() == 1 {
        return Ok(Some(first.clone()));
    }
    let data_type = first.data_type().clone();
    let sources = (sources.iter())
        .map(|source| arrow::compute::cast(source, &data_type))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let sources: Vec<&dyn arrow::array::Array> =
        sources.iter().map(|source| source.as_ref()).collect();
    Ok(Some(arrow::compute::concat(&sources)?))
}

/// Extracts numeric values (or `[min, max]` bounds for `FitKind::Interval`) from a list column,
/// keeping finite values matching `keep`.
fn numeric_list_values(
    list_col: &ArrayRef,
    kind: FitKind,
    keep: impl Fn(f64) -> bool,
) -> Result<Option<ArrayRef>> {
    use arrow::array::Float64Array;
    use avenger_chart::raster;

    let is_numeric =
        raster::list_element_type(list_col.data_type()).is_some_and(|t| t.is_numeric());
    if kind == FitKind::Interval && is_numeric {
        let mut min_val = f64::INFINITY;
        let mut max_val = f64::NEG_INFINITY;
        let mut found = false;
        for row in 0..list_col.len() {
            let Some(slice) = raster::list_row(list_col, row) else {
                continue;
            };
            crate::raster::for_each_numeric_cell(&slice, |_, v| {
                if v.is_finite() && keep(v) {
                    if v < min_val {
                        min_val = v;
                    }
                    if v > max_val {
                        max_val = v;
                    }
                    found = true;
                }
            })?;
        }
        let bounds = if found {
            vec![min_val, max_val]
        } else {
            Vec::new()
        };
        return Ok(Some(Arc::new(Float64Array::from(bounds))));
    }
    let Some(flat) = raster::flatten_list(list_col) else {
        return Ok(None);
    };
    if flat.data_type().is_numeric() {
        let mut filtered = Vec::new();
        crate::raster::for_each_numeric_cell(&flat, |_, v| {
            if v.is_finite() && keep(v) {
                filtered.push(v);
            }
        })?;
        return Ok(Some(Arc::new(Float64Array::from(filtered))));
    }
    Ok(Some(flat))
}

/// Extracts scale-fitting values for a `RasterMark`:
/// - `x`/`x2`/`y`/`y2`: unpacks `Raster2D` domain endpoints (or 2-element domain lists), swapping
///   `x`↔`y` when `transpose` is true.
/// - `fill`/`color` when array-valued: flattens cell values across non-null rows, dropping `0.0`
///   when `zero_transparent` is true.
/// - `opacity` when array-valued: in categorical mode (scalar `fill`/`color`), sums positive
///   finite weights per pixel within each grid and returns positive totals; otherwise flattens
///   positive finite cell values across rows.
#[inline(never)]
fn park_raster_cache(
    raster_cache: &mut Vec<Option<crate::raster::CachedRasterLayer>>,
    carry: &mut std::collections::HashMap<u64, Vec<crate::raster::CachedRaster>>,
) {
    for entry in raster_cache.drain(..).flatten() {
        carry.insert(entry.content_key, entry.rasters);
    }
}

fn raster_member_values(
    chart: &Chart,
    spec: crate::raster::RasterSpec,
    mark: &dyn MarkMessage,
    channel: Channel,
    encoding: &avenger_chart::proto::Encoding,
    table: &RecordBatch,
    kind: FitKind,
) -> Result<Option<ArrayRef>> {
    use arrow::array::Float64Array;
    use avenger_chart::raster;
    let transpose = spec.transpose;
    match channel {
        Channel::X | Channel::X2 | Channel::Y | Channel::Y2 => {
            if let Some(name) = raster::field_name(encoding) {
                if let Some(col) = table.column_by_name(name) {
                    let effective = raster::effective_axis_channel(channel, transpose);
                    if let Some(vals) = raster::domain_values(col, effective) {
                        return Ok(Some(vals));
                    }
                }
            }
        }
        Channel::Fill | Channel::Color => {
            if let Some(name) = raster::field_name(encoding) {
                if let Some(col) = table.column_by_name(name) {
                    if let Some(list_col) = raster::values_list(col) {
                        let is_log = matches!(
                            encoding.scale.as_ref().and_then(|s| s.r#type.as_ref()),
                            Some(avenger_chart::proto::scale::Type::Log(_))
                        );
                        let zero_transparent = spec.zero_transparent;
                        if !zero_transparent && !is_log && kind != FitKind::Interval {
                            return Ok(raster::flatten_list(&list_col));
                        }
                        return numeric_list_values(&list_col, kind, |v| {
                            !(zero_transparent && v == 0.0 || is_log && v <= 0.0)
                        });
                    }
                }
            }
        }
        Channel::Weight => {
            if let Some(name) = raster::field_name(encoding) {
                if let Some(col) = table.column_by_name(name) {
                    if let Some(list_col) = raster::values_list(col) {
                        if raster::is_categorical_mode(mark, table) {
                            let totals = raster_categorical_totals(
                                chart,
                                spec,
                                mark,
                                table,
                                &list_col,
                                kind == FitKind::Interval,
                            )?;
                            return Ok(Some(Arc::new(Float64Array::from(totals))));
                        }
                        return numeric_list_values(&list_col, kind, |v| v > 0.0);
                    }
                }
            }
        }
        _ => {}
    }
    // Fallback for scalar encodings (e.g., categorical `fill`/`color` or scalar `x`/`x2`).
    let base = match encoding.kind.as_ref() {
        Some(encoding::Kind::ScaledField(name)) => table
            .column_by_name(name)
            .map(|col| avenger_chart::span::channel_values(col, channel)),
        Some(encoding::Kind::ScaledValue(value)) => Some(chart.value(value).clone()),
        Some(encoding::Kind::DirectField(_) | encoding::Kind::DirectValue(_)) | None => None,
    };
    Ok(base)
}

/// Groups categorical raster rows by their grid geometry `(x, x2, y, y2, width, height)` and
/// returns all strictly positive summed pixel weights across rows in each grid.
fn raster_categorical_totals(
    chart: &Chart,
    spec: crate::raster::RasterSpec,
    mark: &dyn MarkMessage,
    table: &RecordBatch,
    list_col: &ArrayRef,
    interval_only: bool,
) -> Result<Vec<f64>> {
    use avenger_chart::raster;
    let transpose = spec.transpose;
    let num_rows = table.num_rows();

    let Some((widths, heights)) = crate::raster::raster_dimensions(chart, mark, table)? else {
        return Ok(Vec::new());
    };
    let [cx, cx2, cy, cy2] = if spec.geo {
        [
            Channel::Longitude,
            Channel::Longitude2,
            Channel::Latitude,
            Channel::Latitude2,
        ]
    } else {
        [Channel::X, Channel::X2, Channel::Y, Channel::Y2]
    };
    let (Some(x0_bits), Some(x1_bits), Some(y0_bits), Some(y1_bits)) = (
        crate::raster::raster_bound_bits(chart, mark, table, transpose, cx)?,
        crate::raster::raster_bound_bits(chart, mark, table, transpose, cx2)?,
        crate::raster::raster_bound_bits(chart, mark, table, transpose, cy)?,
        crate::raster::raster_bound_bits(chart, mark, table, transpose, cy2)?,
    ) else {
        return Ok(Vec::new());
    };

    type RasterGridKey = (u64, u64, u64, u64, usize, usize);
    let mut groups: std::collections::BTreeMap<RasterGridKey, Vec<f64>> =
        std::collections::BTreeMap::new();
    for row in 0..num_rows {
        let (Some(w), Some(h)) = (
            widths.get(row).copied().flatten(),
            heights.get(row).copied().flatten(),
        ) else {
            continue;
        };
        if w <= 0 || h <= 0 {
            continue;
        }
        let (w, h) = (w as usize, h as usize);
        let Some(slice) = raster::list_row(list_col, row) else {
            continue;
        };
        if slice.len() != w * h || !slice.data_type().is_numeric() {
            continue;
        }
        let (Some(x0), Some(x1), Some(y0), Some(y1)) =
            (x0_bits[row], x1_bits[row], y0_bits[row], y1_bits[row])
        else {
            continue;
        };
        let entry = groups
            .entry((x0, x1, y0, y1, w, h))
            .or_insert_with(|| vec![0.0; w * h]);
        crate::raster::for_each_numeric_cell(&slice, |idx, v| {
            if v.is_finite() && v > 0.0 {
                entry[idx] += v;
            }
        })?;
    }
    if interval_only {
        let mut min_pos = f64::INFINITY;
        let mut max_pos = f64::NEG_INFINITY;
        let mut found = false;
        for group in groups.into_values() {
            for v in group {
                if v > 0.0 {
                    if v < min_pos {
                        min_pos = v;
                    }
                    if v > max_pos {
                        max_pos = v;
                    }
                    found = true;
                }
            }
        }
        return Ok(if found {
            vec![min_pos, max_pos]
        } else {
            Vec::new()
        });
    }
    let mut totals = Vec::new();
    for group in groups.into_values() {
        for v in group {
            if v > 0.0 {
                totals.push(v);
            }
        }
    }
    Ok(totals)
}

/// The scales of the channels of the layer `layer`: the position scales of `positions` and the
/// other scales of `scales`, by the groups of its encodings.
fn layer_scales<'a>(
    resolved: &Resolved,
    layer: usize,
    positions: &'a [Option<PlotScales>],
    scales: &'a [Option<ConfiguredScale>],
) -> BTreeMap<Channel, &'a ConfiguredScale> {
    let mut channels = BTreeMap::new();
    for (index, group) in resolved.scales.iter().enumerate() {
        let Some(scale) = positions[index]
            .as_ref()
            .map(|s| s.at(resolved.tree.layers[layer].plot))
            .or(scales[index].as_ref())
        else {
            continue;
        };
        for member in group.members.iter().filter(|member| member.layer == layer) {
            channels.insert(member.channel, scale);
        }
    }
    channels
}

/// The `zero` and the `nice` that the scale group `index` takes where its spec leaves them absent.
/// A quantitative `x`, `y`, or `size` scale contains zero when one of its members asks for it:
/// every member except the key of a bar, an area, or a line, along which the marks stand at their
/// values. A log or a time scale, or a selection domain, contains no zero by default. A
/// quantitative `x` or `y` scale has nice ends at a count of 10. The key of bars of bins takes
/// neither.
pub(crate) fn fit_defaults(resolved: &Resolved, index: usize, kinds: &[FitKind]) -> FitDefaults {
    use avenger_chart::proto::scale::{Domain, Type};
    let group = &resolved.scales[index];
    let scale_type = group.spec.r#type.as_ref();
    let linear = matches!(
        scale_type,
        Some(Type::Linear(_) | Type::Pow(_) | Type::Symlog(_))
    );
    let quantitative = linear || matches!(scale_type, Some(Type::Log(_)));
    let selection = matches!(group.spec.domain, Some(Domain::Selection(_)));
    let asks = |member: &avenger_chart::resolve::Member| {
        let layer = &resolved.tree.layers[member.layer];
        let layer_kinds = layer_kinds(resolved, member.layer, kinds);
        let continuous = |channel| layer_kinds.get(&channel) == Some(&FitKind::Interval);
        crate::bins::key_channel(layer, continuous) != Some(scale_channel(member.channel))
    };
    // The key of bars of bins spans from the least start to the greatest end, without zero or
    // nice ends, so the outer edges meet the ends of the plot.
    if crate::bins::edges(resolved, index, kinds).is_some() {
        return FitDefaults::default();
    }
    let zero = linear
        && !selection
        && matches!(group.channel, Channel::X | Channel::Y | Channel::Size)
        && (group.members.iter()).any(|member| member.fits && asks(member));
    let nice = (quantitative && matches!(group.channel, Channel::X | Channel::Y))
        .then_some(FitDefaults::NICE);
    FitDefaults { zero, nice }
}

/// The kind of fit of the scale of each channel of the layer `layer`, by the groups of its
/// encodings.
fn layer_kinds(resolved: &Resolved, layer: usize, kinds: &[FitKind]) -> BTreeMap<Channel, FitKind> {
    let mut channels = BTreeMap::new();
    for (group, kind) in resolved.scales.iter().zip(kinds) {
        for member in group.members.iter().filter(|member| member.layer == layer) {
            channels.insert(member.channel, *kind);
        }
    }
    channels
}

/// The owners of the rows of a layer: the ids of the layer and of its plot.
fn owners(plot: &PlotRef, layer: &Layer) -> Vec<String> {
    [&layer.identity, &plot.identity]
        .into_iter()
        .filter_map(|identity| identity.given_id().map(String::from))
        .collect()
}

/// Warns when a mark of the layer `layer`, whose position scale takes the producer's summary for
/// the layer, reaches past the edges of its plot at the fitted domain: the summary did not hold the
/// reach of the drawn marks.
fn summary_reach(
    rows: &LayerRows,
    resolved: &Resolved,
    layer: usize,
    reach: Option<&[Reach]>,
    path: &str,
    warnings: &mut Vec<EvalWarning>,
) -> Result<()> {
    let Some(reach) = reach else {
        return Ok(());
    };
    for group in &resolved.scales {
        let summarized = (group.members.iter()).any(|member| {
            member.layer == layer && member.channel == group.channel && member.summary.is_some()
        });
        let (length, low, high) = match group.channel {
            Channel::X => (rows.size[0], 0, 1),
            Channel::Y => (rows.size[1], 2, 3),
            _ => continue,
        };
        if !summarized || !rows.has(group.channel) {
            continue;
        }
        let values = rows.position(group.channel)?;
        let outside = (0..rows.len()).any(|row| {
            let position = at(&values, row);
            position - reach[row][low] < -0.5 || position + reach[row][high] > length + 0.5
        });
        if outside {
            warnings.push(EvalWarning::Fit {
                path: path.to_string(),
                reason: format!(
                    "a mark along `{}` reaches past the edge of its plot at the domain of the \
                     producer's summary",
                    group.channel.field_name()
                ),
            });
        }
    }
    Ok(())
}

/// The z-index of the backgrounds of the chart and the plot: renderers order a scene's marks by
/// z-index across the whole scene, and the grid of an axis stands at -1, behind the data.
const BACKGROUND_ZINDEX: i32 = -2;

enum BorderPaint {
    None,
    Centered,
    Inside,
}

/// Paint the background and border behind the grid. Drawing areas use a
/// centered stroke. CSS boxes reserve space for the border inside their bounds.
fn backdrop(
    name: &str,
    style: &ComputedStyle,
    rect: [f32; 4],
    dynamic: bool,
    paint: BorderPaint,
) -> Option<SceneMark> {
    let fill = style_color(style, Property::Background);
    let width = style_number(style, Property::BorderWidth);
    let border = (style.keyword(Property::BorderStyle))
        .filter(|_| !matches!(paint, BorderPaint::None))
        .is_some_and(|line| line != "none")
        .then(|| style.color(Property::BorderColor))
        .flatten()
        .filter(|color| width > 0.0 && (dynamic || color[3] > 0.0));
    if !dynamic && fill[3] == 0.0 && border.is_none() {
        return None;
    }
    let [x, y, width_, height] = rect;
    let inside = matches!(paint, BorderPaint::Inside);
    let width = if inside {
        width.min(width_).min(height)
    } else {
        width
    };
    let inset = if border.is_some() && inside {
        0.5 * width
    } else {
        0.
    };
    let (x, y, width_, height) = (
        x + inset,
        y + inset,
        width_ - 2. * inset,
        height - 2. * inset,
    );
    Some(
        SceneRectMark {
            name: name.to_string(),
            interactive: Some(false),
            len: 1,
            x: x.into(),
            y: y.into(),
            width: Some(width_.into()),
            height: Some(height.into()),
            fill: ColorOrGradient::Color(fill).into(),
            stroke: ColorOrGradient::Color(border.unwrap_or([0.0; 4])).into(),
            stroke_width: match border {
                Some(_) => width.into(),
                None => 0.0.into(),
            },
            corner_radius: (style_number(style, Property::BorderRadius) - inset)
                .max(0.)
                .into(),
            zindex: Some(BACKGROUND_ZINDEX),
            ..Default::default()
        }
        .into(),
    )
}

/// Recursively mark every node in a detached tooltip scene as noninteractive.
fn set_passive(marks: &mut [SceneMark]) {
    for mark in marks {
        match mark {
            SceneMark::Arc(m) => m.interactive = Some(false),
            SceneMark::Area(m) => m.interactive = Some(false),
            SceneMark::Path(m) => m.interactive = Some(false),
            SceneMark::Symbol(m) => m.interactive = Some(false),
            SceneMark::Line(m) => m.interactive = Some(false),
            SceneMark::Trail(m) => m.interactive = Some(false),
            SceneMark::Rect(m) => m.interactive = Some(false),
            SceneMark::Rule(m) => m.interactive = Some(false),
            SceneMark::Text(m) => Arc::make_mut(m).interactive = Some(false),
            SceneMark::Image(m) => Arc::make_mut(m).interactive = Some(false),
            SceneMark::MeshImage(m) => Arc::make_mut(m).interactive = Some(false),
            SceneMark::Group(g) => {
                g.interactive = Some(false);
                set_passive(&mut g.marks);
            }
        }
    }
}

#[cfg(test)]
mod tests;
