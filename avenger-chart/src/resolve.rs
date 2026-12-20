//! The models of a chart's tree that renderers read: its plots and layers with their identities
//! and partitions, the grouping of their channels into scales, and the grouping of their geo plots
//! into projections.
//!
//! The sharing rules of plots, concats, and wraps and the share families of specs decide which
//! channels share a scale, and the specs of each group merge by the agreement rule of `Scale`, and
//! their axes and legends by the rule of `Encoding.axis`.

use std::collections::{BTreeMap, HashMap};

use arrow::{
    array::{ArrayRef, RecordBatch},
    util::display::{ArrayFormatter, FormatOptions},
};

use crate::{
    layer::{CoordKind, LayerRef, MarkMessage},
    merge,
    proto::{self, node::Node, plot::Coord, scale, Channel, Sharing},
    table::{self, Matches, Tables},
    validate::{is_position, value_key},
    Chart, ChartError,
};

type Result<T> = std::result::Result<T, ChartError>;

/// The identity of a plot, a layer, or a concat, a wrap, an axis, a legend, or a facet with an
/// id: its id, or the path of a plot or a layer without one, and its partition, the values that
/// apply to every layer and empty cell below it. All of them share one namespace, and two with one
/// identity are a conflict, so an identity names one part of a chart, and a part of a new chart
/// with the same identity stands for the same part. An identity by an id holds whatever the place
/// of its part in the tree, and an identity by a path holds while the tree keeps its structure.
#[derive(Clone, Debug)]
pub struct Identity {
    /// The id, or the path of a plot or a layer without one.
    pub id: Id,
    /// The partition, by column.
    pub partition: BTreeMap<String, ArrayRef>,
}

/// What names a part in its identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Id {
    /// The id that the chart gives the part.
    Given(String),
    /// The path of a plot or a layer without an id, such as `root.concat.children[1].plot`, which
    /// names it by its place in the tree. The cells of a facet take `children[*]` for their index,
    /// because their partitions tell them apart, so a cell keeps its identity when the facet gains
    /// or loses other cells.
    Path(String),
}

/// Identities are equal when their ids and the types and values of their partitions are.
impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Identity {
    /// The identity of the id `id` and the partition `partition`.
    pub fn given(id: impl Into<String>, partition: BTreeMap<String, ArrayRef>) -> Self {
        Self {
            id: Id::Given(id.into()),
            partition,
        }
    }

    /// The id that the chart gives the part, or `None` for a part that its path names.
    pub fn given_id(&self) -> Option<&str> {
        match &self.id {
            Id::Given(id) => Some(id),
            Id::Path(_) => None,
        }
    }

    /// The identity, when the chart gives its part an id, as a selection's clause names its owner.
    pub fn named(&self) -> Option<&Self> {
        self.given_id().map(|_| self)
    }

    /// The id or the path.
    fn label(&self) -> &str {
        match &self.id {
            Id::Given(id) | Id::Path(id) => id,
        }
    }

    /// The name of the identity: its id or its path, with its partition values after it in
    /// brackets when it has any, such as `panel[era=1990s, genre=Drama]`.
    pub fn name(&self) -> String {
        if self.partition.is_empty() {
            return self.label().to_string();
        }
        let values: Vec<String> = (self.partition.iter())
            .map(|(column, value)| {
                let value = ArrayFormatter::try_new(value.as_ref(), &FormatOptions::default())
                    .map_or_else(
                        |_| "?".to_string(),
                        |formatter| formatter.value(0).to_string(),
                    );
                let column = column.strip_prefix("\0key:").unwrap_or(column);
                format!("{column}={value}")
            })
            .collect();
        format!("{}[{}]", self.label(), values.join(", "))
    }

    /// Grouped component events carry the typed panel key independently of the mark id.
    pub fn panel_key(&self) -> Vec<u8> {
        Self::given("", self.partition.clone()).key()
    }

    /// The key of the identity, equal exactly for equal identities.
    pub(crate) fn key(&self) -> Vec<u8> {
        // An id and a path differ in their first byte, so they never share a key.
        let mut key = match &self.id {
            Id::Given(_) => vec![1],
            Id::Path(_) => vec![2],
        };
        key.extend_from_slice(self.label().as_bytes());
        for (column, value) in &self.partition {
            key.push(0);
            key.extend_from_slice(column.as_bytes());
            key.push(0);
            key.extend(value_key(value).unwrap_or_default());
        }
        key
    }
}

/// A concat or a wrap above a plot, which shares or separates each channel among its children.
#[derive(Clone)]
pub(crate) struct Ancestor<'a> {
    pub(crate) path: String,
    pub(crate) node: &'a Node,
}

/// One item in a host's declaration order. Compound views share one slot.
pub enum ControlRef<'a> {
    Widget(&'a proto::Widget),
    View {
        slot: String,
        node: &'a proto::Node,
        placement: &'a proto::Guide,
    },
}

/// A plot of a chart, by its place in the tree.
pub struct PlotRef<'a> {
    pub traversal: usize,
    /// Its path, such as `root.concat.children[1].plot`.
    pub path: String,
    pub plot: &'a proto::Plot,
    pub components: Vec<&'a proto::Scope>,
    /// The kind of its coordinate system.
    pub kind: CoordKind,
    /// The name of its identity, or its path when it has no id. The plots of a chart have
    /// different names.
    pub name: String,
    /// Its identity: its id, or its path when it has none, and its partition.
    pub identity: Identity,
    /// Its partition: the values that apply to every layer of the plot.
    pub partition: BTreeMap<String, ArrayRef>,
    /// The indices of its layers in the layers of the tree.
    pub layers: std::ops::Range<usize>,
    /// The concats and the wraps above the plot, from the root.
    pub(crate) ancestors: Vec<Ancestor<'a>>,
    /// Scale sharing stops at the root of the hosted view.
    sharing_start: usize,
    /// For a guide, the position of its host in the plots of the tree, the plot whose guide area
    /// it draws in, as `Plot.controls` of the format describes.
    pub host: Option<usize>,
    /// Index of this control in its host's ordered controls.
    pub control_index: Option<usize>,
    pub controls: Vec<ControlRef<'a>>,
}

/// A facet around a plot: a concat or a wrap above the plot that has a facet and an `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlotFacet {
    /// The `id` of the concat or the wrap.
    pub id: String,
    /// The partition column of the facet, whose value the partition of the plot holds.
    pub column: String,
}

impl PlotRef<'_> {
    /// A requested scale stays local when the host has no matching channel.
    pub(crate) fn scale_host(&self, tree: &Tree<'_>, channel: Channel) -> Option<usize> {
        let host = self.host?;
        let ControlRef::View { placement, .. } = &tree.plots[host].controls[self.control_index?]
        else {
            return None;
        };
        (placement.inherit_scales.contains(&(channel as i32))
            && tree.plots[host].layers.clone().any(|i| {
                tree.layers[i]
                    .mark
                    .encodings()
                    .any(|(c, e)| c == channel && e.scale.is_some())
            }))
        .then_some(host)
    }

    /// The margin reserved at each end of a Cartesian position scale.
    pub fn inset(&self, channel: Channel) -> f32 {
        match &self.plot.coord {
            Some(Coord::Cartesian(plot)) => plot
                .options
                .as_ref()
                .and_then(|options| match channel {
                    Channel::X => options.inset_x,
                    Channel::Y => options.inset_y,
                    _ => None,
                })
                .unwrap_or_default(),
            _ => 0.,
        }
    }

    /// The facets around the plot, from the root: each concat and each wrap above it that has a
    /// facet and an `id`. A facet without an `id` is not among them.
    pub fn facets(&self) -> Vec<PlotFacet> {
        (self.ancestors.iter())
            .filter_map(|ancestor| match ancestor.node {
                Node::Concat(proto::Concat { id, facet, .. })
                | Node::Wrap(proto::Wrap { id, facet, .. }) => {
                    let facet = facet.as_ref()?;
                    (!id.is_empty()).then(|| PlotFacet {
                        id: id.clone(),
                        column: facet.column.clone(),
                    })
                }
                _ => None,
            })
            .collect()
    }
}

/// A layer of a chart, by its place in the tree.
pub struct Layer<'a> {
    /// Its path, such as `root.plot.cartesian.layers[0]`.
    pub path: String,
    pub layer: LayerRef<'a>,
    pub mark: &'a dyn MarkMessage,
    pub table: &'a RecordBatch,
    /// The index of its plot in the plots of the tree.
    pub plot: usize,
    /// Its position among the layers of its plot, which draw in order.
    pub position: usize,
    /// Its identity: its id, or its path when it has none, and its partition.
    pub identity: Identity,
    /// Its partition: the values that its ancestors, its plot, and the layer declare.
    pub partition: BTreeMap<String, ArrayRef>,
    /// The path of its roles, from the root: the roles of the concats and the wraps above its
    /// plot, the plot's role, the roles that overlays moved to the layer, and the layer's own
    /// role, without the empty ones.
    pub roles: Vec<String>,
}

/// A concat, a wrap, a widget leaf, or a facet of a chart with an id.
pub struct NodeRef {
    pub path: String,
    pub identity: Identity,
}

/// A widget leaf of a chart, by its place in the tree.
pub struct LeafRef<'a> {
    /// Its path, such as `root.concat.children[1].widget`.
    pub path: String,
    pub leaf: &'a proto::WidgetNode,
    /// Its partition: the values that its ancestors declare.
    pub partition: BTreeMap<String, ArrayRef>,
}

/// Where a chart declares a widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WidgetSite {
    /// A plot, by its position in `Tree::plots`, which declares the widget in `Plot.controls`.
    Plot(usize),
    /// A widget leaf, by its position in `Tree::leaves`.
    Leaf(usize),
}

/// A declaration of a widget: a widget of a plot or of a leaf.
pub struct WidgetRef<'a> {
    pub traversal: usize,
    pub panel: Option<Vec<u8>>,
    pub site: WidgetSite,
    /// The position of the widget among the widgets of its plot, and 0 for a leaf.
    pub index: usize,
    /// Its path, such as `root.plot.controls[0]` or `root.concat.children[1].widget.widget`.
    pub path: String,
    pub widget: &'a proto::Widget,
    /// Physical widget identity for editor state and hit testing.
    pub id: String,
    /// Panels of one writer share its name, even when each draws a separate leaf.
    pub(crate) writer: String,
    /// Component that exposes this editor to focus events.
    delegate: Option<String>,
}

/// A logical control. Only the columns of repeated calls identify an occurrence.
/// Facets inside a call add plot partitions without adding controls.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Occurrence {
    pub id: String,
    pub panel: Option<Vec<u8>>,
}

impl Occurrence {
    pub fn of<'a>(
        scopes: impl Iterator<Item = &'a proto::Scope> + Clone,
        partition: &BTreeMap<String, ArrayRef>,
    ) -> Self {
        let panel = scope_panel(scopes.clone(), partition);
        let id = scopes.map(|s| s.id.as_str()).collect::<Vec<_>>().join(".");
        Self { id, panel }
    }
}

pub fn scope_panel<'a>(
    scopes: impl Iterator<Item = &'a proto::Scope>,
    partition: &BTreeMap<String, ArrayRef>,
) -> Option<Vec<u8>> {
    let panel: BTreeMap<_, _> = scopes
        .flat_map(|s| &s.panel_columns)
        .filter_map(|col| partition.get(col).map(|v| (col.clone(), v.clone())))
        .collect();
    (!panel.is_empty()).then(|| Identity::given("", panel).panel_key())
}

/// A label or layout box in composition order. A focusable view can stand
/// before the first plot, between plots or after the last one.
pub struct BoxRef<'a> {
    pub path: String,
    pub node: &'a Node,
    pub components: Vec<&'a proto::Scope>,
    pub traversal: usize,
    pub target: Option<usize>,
}

impl BoxRef<'_> {
    /// Like a component, a button belongs to the repeated call, independently
    /// of any additional facet columns in its visual content.
    pub fn action_owner(&self, tree: &Tree<'_>) -> Option<Occurrence> {
        let Node::Layout(layout) = self.node else {
            return None;
        };
        if layout
            .action
            .as_ref()
            .map(|a| a.disabled)
            .or_else(|| layout.listbox.as_ref().map(|l| l.disabled))?
        {
            return None;
        }
        Some(Occurrence {
            id: tree.nodes[self.target?].identity.given_id()?.to_owned(),
            panel: scope_panel(
                self.components.iter().copied(),
                &tree.partitions[&self.path],
            ),
        })
    }
}

/// The plots, the layers, the widget leaves, and the identified concats, wraps, and facets of a
/// chart, in tree order.
pub struct Tree<'a> {
    pub boxes: Vec<BoxRef<'a>>,
    pub plots: Vec<PlotRef<'a>>,
    pub layers: Vec<Layer<'a>>,
    /// The widget leaves.
    pub leaves: Vec<LeafRef<'a>>,
    /// The declarations of widgets: those of each plot, and the widget of each leaf.
    pub widgets: Vec<WidgetRef<'a>>,
    /// The concats, the wraps, and the widget leaves with ids.
    pub nodes: Vec<NodeRef>,
    /// The facets with ids, each with the partition of its concat or wrap.
    pub facets: Vec<NodeRef>,
    /// The partition of each node, by its path, such as `root.concat.children[1].plot`: the
    /// values that apply to every layer and empty cell below it.
    pub partitions: HashMap<String, BTreeMap<String, ArrayRef>>,
}

impl<'a> Tree<'a> {
    /// The tree of `chart`, a chart whose messages are each valid. It fails for a layer or an
    /// empty cell that gets two different values of one partition column, and for two plots,
    /// layers, concats, wraps, or facets with one identity.
    pub(crate) fn new(chart: &'a Chart) -> Result<Self> {
        let mut walk = Walk {
            chart,
            ancestors: Vec::new(),
            target_keys: HashMap::new(),
            control: None,
            tree: Tree {
                boxes: Vec::new(),
                plots: Vec::new(),
                layers: Vec::new(),
                leaves: Vec::new(),
                widgets: Vec::new(),
                nodes: Vec::new(),
                facets: Vec::new(),
                partitions: HashMap::new(),
            },
        };
        walk.node(
            chart.root(),
            "root".to_string(),
            "root".to_string(),
            &BTreeMap::new(),
        )?;
        let tree = walk.tree;
        unique(tree.identities())?;
        Ok(tree)
    }

    /// The identities of the plots, the layers, and the concats, the wraps, the widget leaves, and
    /// the facets with ids, with their paths.
    pub fn identities(&self) -> impl Iterator<Item = (&Identity, &str)> {
        (self.plots.iter())
            .map(|plot| (&plot.identity, plot.path.as_str()))
            .chain((self.layers.iter()).map(|layer| (&layer.identity, layer.path.as_str())))
            .chain(
                (self.nodes.iter().chain(&self.facets))
                    .map(|node| (&node.identity, node.path.as_str())),
            )
    }

    /// The path of the node that declares a widget at `site`: its plot or its leaf.
    pub fn site_path(&self, site: WidgetSite) -> &str {
        match site {
            WidgetSite::Plot(plot) => &self.plots[plot].path,
            WidgetSite::Leaf(leaf) => &self.leaves[leaf].path,
        }
    }

    /// The path of the widget at `index` among the widgets of `site`.
    pub fn widget_path(&self, site: WidgetSite, index: usize) -> String {
        match site {
            WidgetSite::Leaf(_) => format!("{}.widget", self.site_path(site)),
            _ => format!("{}.controls[{index}]", self.site_path(site)),
        }
    }
}

/// Fails for two of `identities` that are equal, naming both by their paths.
fn unique<'a>(identities: impl IntoIterator<Item = (&'a Identity, &'a str)>) -> Result<()> {
    let mut seen: HashMap<Vec<u8>, &str> = HashMap::new();
    for (identity, path) in identities {
        if let Some(first) = seen.insert(identity.key(), path) {
            return Err(ChartError::invalid(
                path,
                format!(
                    "`{first}` and `{path}` have one id and one partition, `{}`, which is a conflict",
                    identity.name()
                ),
            ));
        }
    }
    Ok(())
}

/// A walk over the nodes of a chart, which collects its plots, its layers, and its identified
/// nodes, and the partition of each.
struct Walk<'a> {
    chart: &'a Chart,
    ancestors: Vec<Ancestor<'a>>,
    control: Option<(usize, usize)>,
    target_keys: HashMap<String, Vec<(String, arrow::datatypes::DataType)>>,
    tree: Tree<'a>,
}

impl<'a> Walk<'a> {
    fn components(&self) -> impl Iterator<Item = &'a proto::Scope> + '_ {
        self.ancestors.iter().filter_map(|a| match a.node {
            Node::Component(c) => c.scope.as_ref(),
            _ => None,
        })
    }

    fn qualify(&self, id: &str) -> String {
        self.components()
            .map(|c| c.id.as_str())
            .chain((!id.is_empty()).then_some(id))
            .collect::<Vec<_>>()
            .join(".")
    }

    // All three kinds of node share one pre-order, independent of their paint order.
    fn traversal(&self) -> usize {
        self.tree.plots.len() + self.tree.boxes.len() + self.tree.widgets.len()
    }

    fn widget_id(id: &str, panel: Option<&[u8]>) -> String {
        let Some(panel) = panel else {
            return id.to_owned();
        };
        // Widget state is keyed by a string. Preserve the typed panel key,
        // including the distinction between null, strings and numbers.
        use std::fmt::Write;
        let mut key = id.to_owned();
        key.push('[');
        for b in panel {
            write!(key, "{b:02x}").unwrap();
        }
        key.push(']');
        key
    }

    /// `partition` with `values` added, failing for a column that it holds with another value.
    fn add(
        &self,
        partition: &BTreeMap<String, ArrayRef>,
        values: &[proto::PartitionValue],
        path: &str,
    ) -> Result<BTreeMap<String, ArrayRef>> {
        let mut partition = partition.clone();
        for value in values {
            let array = self.chart.partition_value(value).clone();
            match partition.get(&value.column) {
                Some(known) if known.as_ref() != array.as_ref() => {
                    return Err(ChartError::invalid(
                        format!("{path}.partition"),
                        format!(
                            "the column `{}` gets two different values from this node and its ancestors, which is a conflict",
                            value.column
                        ),
                    ))
                }
                _ => {
                    partition.insert(value.column.clone(), array);
                }
            }
        }
        Ok(partition)
    }

    /// Visits `plot` at `path`, whose identities take the path `place`, with the partition of its
    /// ancestors,
    /// and returns the partitions of its layers.
    fn plot(
        &mut self,
        plot: &'a proto::Plot,
        path: String,
        place: String,
        inherited: &BTreeMap<String, ArrayRef>,
    ) -> Result<Vec<BTreeMap<String, ArrayRef>>> {
        let own = self.add(inherited, &plot.partition, &path)?;
        let kind = CoordKind::of(plot).expect("a valid plot has a coordinate system");
        let index = self.tree.plots.len();
        let start = self.tree.layers.len();
        let coord = kind.field();
        let mut leaves = Vec::new();
        for (position, layer) in LayerRef::of(plot).into_iter().enumerate() {
            let layer_path = format!("{path}.{coord}.layers[{position}]");
            let partition = self.add(&own, layer.partition(), &layer_path)?;
            let scope_path = self.qualify(&layer.scope_path());
            let identity = Identity {
                id: match (layer.id(), scope_path.as_str()) {
                    ("", _) => Id::Path(format!("{place}.{coord}.layers[{position}]")),
                    (id, "") => Id::Given(id.to_string()),
                    (id, scopes) => Id::Given(format!("{scopes}.{id}")),
                },
                partition: partition.clone(),
            };
            leaves.push(partition.clone());
            let ancestors = self.ancestors.iter().map(|ancestor| match ancestor.node {
                Node::Concat(concat) => concat.role.as_str(),
                Node::Layout(p) => p.role.as_str(),
                Node::Wrap(wrap) => wrap.role.as_str(),
                _ => "",
            });
            let roles = (ancestors.chain([plot.role.as_str()]))
                .chain(layer.overlay_roles().iter().map(String::as_str))
                .chain([layer.role()])
                .filter(|role| !role.is_empty())
                .map(str::to_string)
                .collect();
            self.tree.layers.push(Layer {
                path: layer_path,
                layer,
                mark: layer.mark().expect("a valid layer has a mark"),
                table: self
                    .chart
                    .table(layer.table().expect("a valid layer has a table")),
                plot: index,
                position,
                identity,
                partition,
                roles,
            });
        }
        let partition = common(&leaves).unwrap_or(own);
        self.tree.partitions.insert(path.clone(), partition.clone());
        let identity = Identity {
            id: match plot.id.as_str() {
                "" => Id::Path(place.clone()),
                id => Id::Given(self.qualify(id)),
            },
            partition: partition.clone(),
        };
        self.tree.plots.push(PlotRef {
            traversal: self.traversal(),
            name: identity.name(),
            path: path.clone(),
            plot,
            components: self.components().collect(),
            kind,
            identity,
            partition: partition.clone(),
            layers: start..self.tree.layers.len(),
            ancestors: self.ancestors.clone(),
            sharing_start: self
                .control
                .map_or(0, |(host, _)| self.tree.plots[host].ancestors.len()),
            host: self.control.map(|c| c.0),
            control_index: self.control.map(|c| c.1),
            controls: Vec::new(),
        });
        for (position, node) in plot.controls.iter().enumerate() {
            let slot = format!("{path}.controls[{position}]");
            let control = if let Some(Node::Widget(leaf)) = &node.node {
                let widget = leaf.widget.as_ref().expect("validated widget");
                let writer = self.qualify(&widget.id);
                let panel = scope_panel(self.components(), &partition);
                self.tree.widgets.push(WidgetRef {
                    site: WidgetSite::Plot(index),
                    delegate: None,
                    index: position,
                    path: slot,
                    widget,
                    id: Self::widget_id(&writer, panel.as_deref()),
                    traversal: self.traversal(),
                    panel,
                    writer,
                });
                ControlRef::Widget(widget)
            } else {
                let placement = node.guide.as_ref().expect("validated control");
                self.control = Some((index, position));
                self.node(
                    node,
                    slot.clone(),
                    format!("{place}.controls[{position}]"),
                    &partition,
                )?;
                self.control = None;
                ControlRef::View {
                    slot,
                    node,
                    placement,
                }
            };
            self.tree.plots[index].controls.push(control);
        }
        Ok(leaves)
    }

    /// Visits `node` at `path`, whose identities take the path `place`, with the partition of its
    /// ancestors, and returns the partitions of the layers and the empty cells below it.
    fn node(
        &mut self,
        node: &'a proto::Node,
        path: String,
        place: String,
        inherited: &BTreeMap<String, ArrayRef>,
    ) -> Result<Vec<BTreeMap<String, ArrayRef>>> {
        match node.node.as_ref().expect("a valid node has a kind") {
            Node::Plot(plot) => self.plot(
                plot,
                format!("{path}.plot"),
                format!("{place}.plot"),
                inherited,
            ),
            Node::Empty(empty) => {
                let path = format!("{path}.empty");
                let partition = self.add(inherited, &empty.partition, &path)?;
                self.tree.partitions.insert(path, partition.clone());
                Ok(vec![partition])
            }
            // A widget leaf holds its place as an empty cell does, with the partition of its
            // ancestors, so no ancestor takes a value that the leaf does not hold.
            Node::Widget(leaf) => {
                let path = format!("{path}.widget");
                let partition = inherited.clone();
                self.tree.partitions.insert(path.clone(), partition.clone());
                if let Some(widget) = &leaf.widget {
                    let writer = self.qualify(&widget.id);
                    let panel = scope_panel(self.components(), &partition);
                    let delegate = self
                        .components()
                        .last()
                        .filter(|s| s.focus() == proto::Focus::Delegated)
                        .map(|_| self.qualify(""));
                    self.tree.widgets.push(WidgetRef {
                        delegate,
                        site: WidgetSite::Leaf(self.tree.leaves.len()),
                        index: 0,
                        path: format!("{path}.widget"),
                        widget,
                        id: Self::widget_id(&writer, panel.as_deref()),
                        traversal: self.traversal(),
                        panel,
                        writer,
                    });
                }
                self.tree.leaves.push(LeafRef {
                    path,
                    leaf,
                    partition: partition.clone(),
                });
                Ok(vec![partition])
            }
            Node::Text(text) => {
                let path = format!("{path}.text");
                self.tree.boxes.push(BoxRef {
                    path: path.clone(),
                    node: node.node.as_ref().unwrap(),
                    components: self.components().collect(),
                    traversal: self.traversal(),
                    target: None,
                });
                let partition = self.add(inherited, &text.partition, &path)?;
                self.tree.partitions.insert(path.clone(), partition.clone());
                if !text.id.is_empty() {
                    self.tree.nodes.push(NodeRef {
                        path,
                        identity: Identity::given(self.qualify(&text.id), partition.clone()),
                    });
                }
                Ok(vec![partition])
            }
            container => {
                let (kind, id, children, partition, facet) = match container {
                    Node::Concat(p) => {
                        ("concat", &p.id, &p.children, &p.partition, p.facet.as_ref())
                    }
                    Node::Wrap(p) => ("wrap", &p.id, &p.children, &p.partition, p.facet.as_ref()),
                    Node::Component(c) => (
                        "component",
                        &c.scope.as_ref().unwrap().id,
                        &c.children,
                        &c.partition,
                        None,
                    ),
                    Node::Layout(p) => ("layout", &p.id, &p.children, &p.partition, None),
                    _ => unreachable!(),
                };
                let path = format!("{path}.{kind}");
                let place = format!("{place}.{kind}");
                let own = self.add(inherited, partition, &path)?;
                let box_index = self.tree.boxes.len();
                if matches!(container, Node::Component(_) | Node::Layout(_)) {
                    self.tree.boxes.push(BoxRef {
                        path: path.clone(),
                        node: container,
                        components: self.components().collect(),
                        traversal: self.traversal(),
                        target: None,
                    });
                }
                self.ancestors.push(Ancestor {
                    path: path.clone(),
                    node: node.node.as_ref().expect("the node has a kind"),
                });
                let mut leaves = Vec::new();
                for (index, child) in children.iter().enumerate() {
                    let child_place = match facet {
                        Some(_) => format!("{place}.children[*]"),
                        None => format!("{place}.children[{index}]"),
                    };
                    let child_path = format!("{path}.children[{index}]");
                    leaves.extend(self.node(child, child_path, child_place, &own)?);
                }
                self.ancestors.pop();
                // A concat or a wrap without children holds its place as an empty cell does.
                if children.is_empty() {
                    leaves.push(own.clone());
                }
                let partition = common(&leaves).expect("the node has a leaf");
                self.tree.partitions.insert(path.clone(), partition.clone());
                if let Some(facet) = facet {
                    if !facet.id.is_empty() {
                        self.tree.facets.push(NodeRef {
                            path: format!("{path}.facet"),
                            identity: Identity::given(self.qualify(&facet.id), partition.clone()),
                        });
                    }
                }
                if !id.is_empty() {
                    let mut partition = partition;
                    if let Node::Layout(panel) = container {
                        if panel.interactive() {
                            self.tree.boxes[box_index].target = Some(self.tree.nodes.len());
                        }
                        let schema = panel
                            .key_values
                            .iter()
                            .map(|key| {
                                let val = self.chart.partition_value(key);
                                partition.insert(format!("\0key:{}", key.column), val.clone());
                                (key.column.clone(), val.data_type().clone())
                            })
                            .collect::<Vec<_>>();
                        if self
                            .target_keys
                            .insert(self.qualify(id), schema.clone())
                            .is_some_and(|old| old != schema)
                        {
                            return Err(ChartError::invalid(
                                &path,
                                format!(
                                    "layout `{id}` needs the same keys and types at each occurrence"
                                ),
                            ));
                        }
                    }
                    self.tree.nodes.push(NodeRef {
                        path,
                        identity: Identity::given(self.qualify(id), partition),
                    });
                }
                Ok(leaves)
            }
        }
    }
}

/// The values that every one of `partitions` holds, or `None` for no partitions.
fn common(partitions: &[BTreeMap<String, ArrayRef>]) -> Option<BTreeMap<String, ArrayRef>> {
    let (first, rest) = partitions.split_first()?;
    let mut shared = first.clone();
    shared.retain(|column, value| {
        rest.iter().all(|partition| {
            partition
                .get(column)
                .is_some_and(|other| other.as_ref() == value.as_ref())
        })
    });
    Some(shared)
}

include!(concat!(env!("OUT_DIR"), "/resolve_channels.rs"));

/// The sharing of the scale of `channel` among the children of `node`, a concat or a wrap: its
/// rule, or the default of its kind. A concat or a wrap shares every channel with a facet, and
/// without one, every channel but `x`, `y`, `theta`, and `radius`.
pub(crate) fn sharing(node: &Node, channel: Channel) -> Sharing {
    let (resolve, facet) = match node {
        Node::Concat(concat) => (concat.resolve.as_ref(), concat.facet.is_some()),
        Node::Wrap(wrap) => (wrap.resolve.as_ref(), wrap.facet.is_some()),
        Node::Plot(plot) => return rule(plot.resolve.as_ref(), channel).unwrap_or(Sharing::Shared),
        Node::Component(_) | Node::Empty(_) | Node::Widget(_) | Node::Text(_) => {
            return Sharing::Shared
        }
        Node::Layout(_) => return Sharing::Independent,
    };
    let default = match channel {
        Channel::X | Channel::Y | Channel::Theta | Channel::Radius if !facet => {
            Sharing::Independent
        }
        _ => Sharing::Shared,
    };
    rule(resolve, channel).unwrap_or(default)
}

/// The sharing that `resolve` sets for the scale of `channel`, or `None` when it sets none.
fn rule(resolve: Option<&proto::Resolve>, channel: Channel) -> Option<Sharing> {
    match Sharing::try_from(resolve_sharing(resolve?, channel)) {
        Ok(sharing @ (Sharing::Shared | Sharing::Independent)) => Some(sharing),
        _ => None,
    }
}

/// The sharing of the projections of the geo plots below `node`, a concat or a wrap, among its
/// children: its rule, or with a facet one projection and without one, one for each child.
pub(crate) fn projection_sharing(node: &Node) -> Sharing {
    let (resolve, facet) = match node {
        Node::Concat(concat) => (concat.resolve.as_ref(), concat.facet.is_some()),
        Node::Wrap(wrap) => (wrap.resolve.as_ref(), wrap.facet.is_some()),
        Node::Plot(_) | Node::Component(_) | Node::Empty(_) | Node::Widget(_) | Node::Text(_) => {
            return Sharing::Shared
        }
        Node::Layout(_) => return Sharing::Independent,
    };
    match Sharing::try_from(resolve.map_or(0, |resolve| resolve.projection)) {
        Ok(sharing @ (Sharing::Shared | Sharing::Independent)) => sharing,
        _ if facet => Sharing::Shared,
        _ => Sharing::Independent,
    }
}

/// The first channel of the pair whose second channel is `channel`, or `channel` itself: the
/// channel whose scale `channel` goes through.
pub fn scale_channel(channel: Channel) -> Channel {
    match channel {
        Channel::X2 => Channel::X,
        Channel::Y2 => Channel::Y,
        Channel::Theta2 => Channel::Theta,
        Channel::Radius2 => Channel::Radius,
        Channel::Longitude2 => Channel::Longitude,
        Channel::Latitude2 => Channel::Latitude,
        other => other,
    }
}

// A named family can join scales only inside the same direct child of a layout.
fn family_scope<'a>(plot: &'a PlotRef) -> &'a str {
    let mut child = plot.path.as_str();
    for ancestor in plot.ancestors[plot.sharing_start..].iter().rev() {
        if matches!(ancestor.node, Node::Layout(_)) {
            return child;
        }
        child = &ancestor.path;
    }
    if plot.host.is_some() {
        child
    } else {
        "root"
    }
}

/// The path of the node at which the layer shares the scale of `channel`: its plot when the plot
/// shares it among its layers, then its outermost ancestor up to which each ancestor shares it
/// among its children. An inner independent rule therefore wins over an outer shared rule.
fn scope<'a>(tree: &'a Tree, layer: &'a Layer, channel: Channel) -> &'a str {
    let plot = &tree.plots[layer.plot];
    if rule(plot.plot.resolve.as_ref(), channel).unwrap_or(Sharing::Shared) != Sharing::Shared {
        return &layer.path;
    }
    let mut scope = plot.path.as_str();
    for ancestor in plot.ancestors[plot.sharing_start..].iter().rev() {
        if sharing(ancestor.node, channel) != Sharing::Shared {
            break;
        }
        scope = &ancestor.path;
    }
    scope
}

/// The non-positional channels for which a control can borrow a host scale.
pub fn inheritable_channels() -> impl Iterator<Item = Channel> {
    RESOLVE_CHANNELS.into_iter().filter(|&c| !is_position(c))
}

/// The innermost node that holds the nodes at `a` and `b`, by their paths.
pub(crate) fn common_path(a: &str, b: &str) -> String {
    let a: Vec<&str> = a.split('.').collect();
    let b: Vec<&str> = b.split('.').collect();
    (a.iter())
        .zip(&b)
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| *a)
        .collect::<Vec<_>>()
        .join(".")
}

/// Plots that must align along one position channel. The owner coordinates
/// their tracks and axes, even when the domain has a wider scope.
pub struct Alignment {
    pub owner: String,
    /// Distinct indices into `Tree::plots`, in tree order.
    pub plots: Vec<usize>,
}

/// One scale: the encodings that go through it, with the second channels of their pairs, and its
/// spec, axis, and legend, which merge those of its encodings.
pub struct ScaleGroup {
    /// The channel of the scale, the first channel of a pair.
    pub channel: Channel,
    /// The spec of the scale, which merges the specs of its encodings. Its domain is the domain of
    /// the first encoding, which for summary and data domains holds the merged fit, and each member
    /// holds its own summary.
    pub spec: proto::Scale,
    /// The axis of the scale, which merges the axes of its encodings, as `Encoding.axis`
    /// describes.
    pub axis: Option<proto::Axis>,
    /// The legend of the scale, which merges the legends of its encodings.
    pub legend: Option<proto::Legend>,
    /// The encodings of the scale, in tree order, with the second channel of a pair after its
    /// first.
    pub members: Vec<Member>,
    /// Physical alignment within this domain. Empty for non-position scales.
    pub alignments: Vec<Alignment>,
    /// The path of the node that owns the scale: the innermost node that holds every layer of
    /// the scale, which declares the rules of its axis or legend.
    pub owner: String,
    /// The kind of the coordinate system of the plots of a position scale.
    pub kind: Option<CoordKind>,
}

impl ScaleGroup {
    /// The first member whose values take part in the domain of the scale, whose layer chooses
    /// what the scale's kind and its guide follow: a layer that fits no scale never leads a group
    /// that another layer fits.
    pub fn lead(&self) -> &Member {
        (self.members.iter())
            .find(|member| member.fits)
            .unwrap_or(&self.members[0])
    }

    /// The identity of the scale's axis or legend, when it has an id: the id, with the partition
    /// values that every layer of the scale shares.
    pub fn axis_or_legend_identity(&self, tree: &Tree) -> Option<Identity> {
        let (id, _) = axis_or_legend_id(self.axis.as_ref(), self.legend.as_ref())?;
        let partitions: Vec<BTreeMap<String, ArrayRef>> = (self.members.iter())
            .map(|member| tree.layers[member.layer].partition.clone())
            .collect();
        let plot = &tree.plots[tree.layers[self.lead().layer].plot];
        // A shared guide belongs to the common enclosing instance. Changing
        // which card leads the scale must not rename the guide.
        let name = plot
            .components
            .iter()
            .enumerate()
            .take_while(|(depth, scope)| {
                self.members.iter().all(|member| {
                    let other = &tree.plots[tree.layers[member.layer].plot];
                    other
                        .components
                        .get(*depth)
                        .is_some_and(|s| s.id == scope.id)
                })
            })
            .map(|(_, s)| s.id.as_str())
            .chain([id])
            .collect::<Vec<_>>()
            .join(".");
        Some(Identity::given(
            name,
            common(&partitions).unwrap_or_default(),
        ))
    }

    /// The path of the axis or the legend of the first encoding that gives it its id, such as
    /// `root.plot.cartesian.layers[0].bar.x.axis`.
    fn axis_or_legend_path(&self, tree: &Tree) -> String {
        let (id, _) = axis_or_legend_id(self.axis.as_ref(), self.legend.as_ref()).unwrap();
        (self.members.iter())
            .find_map(|member| {
                let layer = &tree.layers[member.layer];
                let encoding = layer.mark.encoding(member.channel)?;
                let (found, field) =
                    axis_or_legend_id(encoding.axis.as_ref(), encoding.legend.as_ref())?;
                (found == id).then(|| {
                    format!(
                        "{}.{}.{}.{field}",
                        layer.path,
                        layer.mark.name(),
                        member.channel.field_name(),
                    )
                })
            })
            .unwrap_or_else(|| self.owner.clone())
    }

    /// Whether the scale is a position scale, which fits at the length of its plot.
    pub fn is_position(&self) -> bool {
        is_position(self.channel)
    }

    /// Whether the scale runs along a side of its plots, such as `x` of a Cartesian plot.
    pub fn is_edge(&self) -> bool {
        (self.kind).is_some_and(|kind| kind.edges().contains(&self.channel))
    }

    /// Whether a navigation moves the scale, such as `x` of a Cartesian plot.
    pub fn is_navigated(&self) -> bool {
        (self.kind).is_some_and(|kind| kind.navigated().contains(&self.channel))
    }
}

/// The id of an axis or a legend, when it has one, with the name of the field that holds it.
fn axis_or_legend_id<'a>(
    axis: Option<&'a proto::Axis>,
    legend: Option<&'a proto::Legend>,
) -> Option<(&'a str, &'static str)> {
    let (id, field) = match (axis, legend) {
        (Some(axis), _) => (&axis.id, "axis"),
        (None, Some(legend)) => (&legend.id, "legend"),
        (None, None) => return None,
    };
    (!id.is_empty()).then_some((id.as_str(), field))
}

/// An encoding of a scale group: the channel of a layer, and where its part of the domain comes
/// from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    /// The index of the layer in the layers of the tree.
    pub layer: usize,
    pub channel: Channel,
    /// The producer's summary when the domain of the layer's spec is a summary, which covers the
    /// values of both channels of a pair.
    pub summary: Option<proto::ValueRef>,
    /// Whether the member's values take part in the domain of the scale: false for a layer that
    /// fits no scale in a group that another layer fits.
    pub fits: bool,
}

fn find(parents: &mut [usize], entry: usize) -> usize {
    let mut root = entry;
    while parents[root] != root {
        root = parents[root];
    }
    let mut entry = entry;
    while parents[entry] != root {
        let next = parents[entry];
        parents[entry] = root;
        entry = next;
    }
    root
}

/// Joins the entries with equal keys, by union-find.
fn join<K: std::hash::Hash + Eq>(keys: &[Vec<K>]) -> Vec<usize> {
    let mut parents: Vec<usize> = (0..keys.len()).collect();
    let mut first: HashMap<&K, usize> = HashMap::new();
    for (index, keys) in keys.iter().enumerate() {
        for key in keys {
            match first.get(key) {
                Some(&other) => {
                    let (a, b) = (find(&mut parents, other), find(&mut parents, index));
                    parents[a.max(b)] = a.min(b);
                }
                None => {
                    first.insert(key, index);
                }
            }
        }
    }
    (0..keys.len())
        .map(|index| find(&mut parents, index))
        .collect()
}

/// The scale groups of the layers of `tree`. The encodings of one channel whose layers share it
/// at one node, or whose specs name one share family, are one group, which the second channels of
/// their pairs join. The specs, the axes, and the legends of each group must agree, and an error
/// names the channel and the two layers whose encodings disagree.
pub(crate) fn groups(chart: &Chart, tree: &Tree) -> Result<Vec<ScaleGroup>> {
    struct Entry<'a> {
        layer: usize,
        channel: Channel,
        encoding: &'a proto::Encoding,
        spec: &'a proto::Scale,
    }
    let mut entries: Vec<Entry> = Vec::new();
    // Resolve hosts first. A consumer contributes no family, spec, domain
    // summary or guide, even when its local declaration differs from the host.
    let mut consumers = Vec::new();
    let mut keys: Vec<Vec<(Channel, &str, &str)>> = Vec::new();
    for (index, layer) in tree.layers.iter().enumerate() {
        for (channel, encoding) in layer.mark.encodings() {
            if let Some(spec) = &encoding.scale {
                let plot = &tree.plots[layer.plot];
                if let Some(host) = plot.scale_host(tree, channel) {
                    consumers.push((host, index, channel));
                    continue;
                }
                let mut entry_keys = vec![(channel, "", scope(tree, layer, channel))];
                if !spec.family.is_empty() {
                    entry_keys.push((
                        channel,
                        family_scope(&tree.plots[layer.plot]),
                        spec.family.as_str(),
                    ));
                }
                keys.push(entry_keys);
                entries.push(Entry {
                    layer: index,
                    channel,
                    encoding,
                    spec,
                });
            }
        }
    }
    let roots = join(&keys);
    let same = |a: proto::ValueRef, b: proto::ValueRef| {
        chart.value(&a).as_ref() == chart.value(&b).as_ref()
    };
    // Merges the spec, the axis, and the legend of `entry` into those of a group.
    let merge_into = |entry: &Entry,
                      spec: &mut proto::Scale,
                      axis: &mut Option<proto::Axis>,
                      legend: &mut Option<proto::Legend>| {
        merge::merge(spec, entry.spec, &same)?;
        merge::merge_guides(axis, legend, entry.encoding, &same)
    };
    // The error of `entry`, which disagrees with what the entries `merged` of its group merged
    // for `reason`: the earliest of them whose own spec or guides disagree with it names the
    // pair.
    let disagreement = |entry: &Entry, merged: &[usize], reason: merge::Disagreement| {
        let (earlier, reason) = (merged.iter())
            .map(|&earlier| &entries[earlier])
            .find_map(|earlier| {
                let mut spec = earlier.spec.clone();
                let mut axis = earlier.encoding.axis.clone();
                let mut legend = earlier.encoding.legend.clone();
                (merge_into(entry, &mut spec, &mut axis, &mut legend).err())
                    .map(|reason| (earlier, reason))
            })
            .unwrap_or((&entries[merged[0]], reason));
        let path = &tree.layers[entry.layer].path;
        ChartError::invalid(
            path.clone(),
            format!(
                "the `{}` encodings of `{}` and `{path}` share a scale and {reason}",
                entry.channel.field_name(),
                tree.layers[earlier.layer].path,
            ),
        )
    };
    let mut groups: Vec<ScaleGroup> = Vec::new();
    let mut group_of: HashMap<usize, usize> = HashMap::new();
    let mut entries_of: Vec<Vec<usize>> = Vec::new();
    // Whether a layer that fits the scale of each group is among its members.
    let mut fitted: Vec<bool> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let layer = &tree.layers[entry.layer];
        let summary = match &entry.spec.domain {
            Some(scale::Domain::Summary(summary)) => Some(*summary),
            _ => None,
        };
        let fits = !layer.layer.fits_no_scale();
        let member = Member {
            layer: entry.layer,
            channel: entry.channel,
            summary,
            fits,
        };
        let group = match group_of.get(&roots[index]) {
            // A layer that fits no scale stands on the scale of the other layers of its group,
            // whose spec, axis, and legend it takes without merging its own. The specs of a group
            // that only such layers encode merge after the walk.
            Some(&group) if !fits => {
                let merged = &mut groups[group];
                merged.owner = common_path(&merged.owner, &layer.path);
                merged.members.push(member);
                entries_of[group].push(index);
                group
            }
            // The first layer that fits the scale gives its spec, its axis, and its legend.
            Some(&group) if !fitted[group] => {
                let merged = &mut groups[group];
                merged.spec = entry.spec.clone();
                merged.axis = entry.encoding.axis.clone();
                merged.legend = entry.encoding.legend.clone();
                merged.owner = common_path(&merged.owner, &layer.path);
                merged.members.push(member);
                entries_of[group].clear();
                entries_of[group].push(index);
                fitted[group] = true;
                group
            }
            Some(&group) => {
                let merged = &mut groups[group];
                if let Err(reason) = merge_into(
                    entry,
                    &mut merged.spec,
                    &mut merged.axis,
                    &mut merged.legend,
                ) {
                    return Err(disagreement(entry, &entries_of[group], reason));
                }
                merged.owner = common_path(&merged.owner, &layer.path);
                merged.members.push(member);
                entries_of[group].push(index);
                group
            }
            None => {
                groups.push(ScaleGroup {
                    channel: entry.channel,
                    spec: entry.spec.clone(),
                    axis: entry.encoding.axis.clone(),
                    legend: entry.encoding.legend.clone(),
                    members: vec![member],
                    alignments: Vec::new(),
                    owner: layer.path.clone(),
                    kind: is_position(entry.channel).then(|| tree.plots[layer.plot].kind),
                });
                entries_of.push(vec![index]);
                fitted.push(fits);
                group_of.insert(roots[index], groups.len() - 1);
                groups.len() - 1
            }
        };
        // The second channel of the pair follows its first.
        for (channel, _) in layer.mark.encodings() {
            if channel != entry.channel && scale_channel(channel) == entry.channel {
                groups[group].members.push(Member {
                    layer: entry.layer,
                    channel,
                    summary,
                    fits,
                });
            }
        }
    }
    // A group that only layers that fit no scale encode merges their specs, axes, and legends,
    // and fits their values, since no other layer gives it a domain.
    for ((group, fitted), merged) in (groups.iter_mut()).zip(fitted).zip(&entries_of) {
        if fitted {
            continue;
        }
        (group.members.iter_mut()).for_each(|member| member.fits = true);
        for (position, &index) in merged.iter().enumerate().skip(1) {
            let entry = &entries[index];
            if let Err(reason) =
                merge_into(entry, &mut group.spec, &mut group.axis, &mut group.legend)
            {
                return Err(disagreement(entry, &merged[..position], reason));
            }
        }
    }
    for (host, layer, channel) in consumers {
        let mut candidates = groups.iter_mut().filter(|g| {
            g.channel == channel && g.members.iter().any(|m| tree.layers[m.layer].plot == host)
        });
        let group = candidates.next().expect("host encoding has a scale");
        let reader = &tree.layers[layer];
        let mut component = tree.plots[reader.plot]
            .components
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>()
            .join(".");
        if component.is_empty() {
            component.clone_from(&reader.path);
        }
        if candidates.next().is_some() {
            return Err(ChartError::invalid(
                tree.layers[layer].path.clone(),
                format!(
                    "component `{}` cannot inherit `{}` from a host with multiple independent scales. Share the host scale or remove the channel from `inherit_scales`",
                    component,channel.field_name()
                ),
            ));
        }
        group.members.push(Member {
            layer,
            channel,
            summary: None,
            fits: false,
        });
    }
    // Resolve alignment after inherited members join. A wrap can span
    // several tables while all its plots still share one set of tracks.
    for group in groups.iter_mut().filter(|g| g.is_position()) {
        let mut plots: Vec<_> = group
            .members
            .iter()
            .map(|m| tree.layers[m.layer].plot)
            .collect();
        plots.sort_unstable();
        plots.dedup();
        group.alignments = if matches!(group.channel, Channel::X | Channel::Y) {
            alignments(tree, &plots, &group.owner)
        } else {
            vec![Alignment {
                owner: group.owner.clone(),
                plots,
            }]
        };
    }
    Ok(groups)
}

/// Component boxes contain independent tables. Within each table the
/// innermost common concat or wrap owns track matching and axis collapse.
pub(crate) fn alignments(tree: &Tree, plots: &[usize], owner: &str) -> Vec<Alignment> {
    let mut sets = BTreeMap::<_, Vec<_>>::new();
    for &index in plots {
        let plot = &tree.plots[index];
        let boundary = plot.ancestors.iter().rev().find(|a| {
            matches!(a.node, Node::Component(_))
                && (a.path == owner
                    || a.path
                        .strip_prefix(owner)
                        .is_some_and(|rest| rest.starts_with('.')))
        });
        sets.entry(boundary.map(|a| &a.path))
            .or_default()
            .push(index);
    }
    sets.into_iter()
        .map(|(boundary, plots)| {
            let owner = if boundary.is_none() {
                owner.to_owned()
            } else {
                plots
                    .iter()
                    .skip(1)
                    .fold(tree.plots[plots[0]].path.clone(), |owner, &i| {
                        common_path(&owner, &tree.plots[i].path)
                    })
            };
            Alignment { owner, plots }
        })
        .collect()
}

/// Geo plots fitting the same data and sharing one navigable view.
pub struct ProjectionGroup<'a> {
    /// The options of the first plot, whose projection, graticule, sphere, tiles, aspect, and
    /// navigation every plot of the group has.
    pub spec: &'a proto::Geo,
    /// The geo plots, by their index in the plots of the tree, in tree order.
    pub plots: Vec<usize>,
    /// The path of the innermost node that holds every plot of the group.
    pub owner: String,
}

/// The options of a geo plot.
fn geo_options<'a>(plot: &PlotRef<'a>) -> &'a proto::Geo {
    match plot.plot.coord.as_ref() {
        Some(Coord::Geo(geo)) => (geo.options.as_ref()).expect("a valid geo plot has options"),
        _ => panic!("the plot is a geo plot"),
    }
}

/// The projections of the geo plots of `tree`. The geo plots that share their projection at one
/// node, or whose options name one share family, share one projection, and their projections, their
/// graticules, their spheres, their tiles, their aspects, and their navigation must be equal,
/// because they show one view.
pub(crate) fn projections<'a>(tree: &Tree<'a>) -> Result<Vec<ProjectionGroup<'a>>> {
    let geo_plots: Vec<usize> = (0..tree.plots.len())
        .filter(|plot| tree.plots[*plot].kind == CoordKind::Geo)
        .collect();
    let keys: Vec<Vec<(&str, &str)>> = (geo_plots.iter())
        .map(|plot| {
            let plot = &tree.plots[*plot];
            let mut scope = plot.path.as_str();
            for ancestor in plot.ancestors[plot.sharing_start..].iter().rev() {
                if projection_sharing(ancestor.node) != Sharing::Shared {
                    break;
                }
                scope = &ancestor.path;
            }
            let mut keys = vec![("", scope)];
            let family = geo_options(plot).family.as_str();
            if !family.is_empty() {
                keys.push((family_scope(plot), family));
            }
            keys
        })
        .collect();
    let roots = join(&keys);
    let mut groups: Vec<ProjectionGroup> = Vec::new();
    let mut group_of: HashMap<usize, usize> = HashMap::new();
    for (index, plot) in geo_plots.iter().enumerate() {
        let path = &tree.plots[*plot].path;
        let geo = geo_options(&tree.plots[*plot]);
        match group_of.get(&roots[index]) {
            Some(&group) => {
                let group = &mut groups[group];
                let (a, b) = (group.spec, geo);
                let differs = [
                    (a.projection != b.projection, "projections"),
                    (a.graticule != b.graticule, "graticules"),
                    (a.sphere != b.sphere, "spheres"),
                    (a.tiles != b.tiles, "tiles"),
                    (a.aspect_ratio != b.aspect_ratio, "aspect ratios"),
                    (a.navigation != b.navigation, "navigations"),
                ]
                .into_iter()
                .find_map(|(differs, what)| differs.then_some(what));
                if let Some(what) = differs {
                    return Err(ChartError::invalid(
                        path.clone(),
                        format!(
                            "the geo plots `{}` and `{path}` share a projection, so they show one view, and their {what} differ",
                            tree.plots[group.plots[0]].path
                        ),
                    ));
                }
                group.owner = common_path(&group.owner, path);
                group.plots.push(*plot);
            }
            None => {
                groups.push(ProjectionGroup {
                    spec: geo,
                    plots: vec![*plot],
                    owner: path.clone(),
                });
                group_of.insert(roots[index], groups.len() - 1);
            }
        }
    }
    Ok(groups)
}

/// The angles and the inner radius of a polar plot, with their defaults.
fn circle(plot: &proto::Plot) -> Option<[f32; 3]> {
    match plot.coord.as_ref()? {
        Coord::Polar(polar) => Some(polar_circle(&polar.options.unwrap_or_default())),
        _ => None,
    }
}

/// The start angle, the end angle, and the inner radius of polar options, with their defaults: a
/// whole circle from the top, without a hole.
pub(crate) fn polar_circle(polar: &proto::Polar) -> [f32; 3] {
    let start = polar.start_angle.unwrap_or(0.0);
    [
        start,
        polar.end_angle.unwrap_or(start + 360.0),
        polar.inner_radius.unwrap_or(0.0),
    ]
}

/// The models of a chart that a renderer reads: the tree of its plots and layers, its scales, its
/// projections, and the tables of tracks of its concats and wraps.
pub struct Resolved<'a> {
    /// The plots, the layers, and the identified nodes, in tree order.
    pub tree: Tree<'a>,
    /// The scales: the encodings that share each scale, with the spec that merges their specs.
    pub scales: Vec<ScaleGroup>,
    /// The geo plots that share each projection.
    pub projections: Vec<ProjectionGroup<'a>>,
    /// The place of each node in its table of tracks, and the size of each track.
    pub tables: Tables,
    /// The tracks whose lengths the plots of shared position scales and projections match.
    pub matches: Matches,
    /// The widgets: the declarations of each id, which are one widget, with the declaration that
    /// merges theirs.
    pub widgets: Vec<WidgetGroup>,
}

/// The models of `chart`, whose messages are each valid, from its tree. It fails for a chart whose
/// shared scales, projections, or tracks conflict, for an axis or a legend whose identity is
/// another part's, and for a widget whose id is the id of another part.
pub(crate) fn resolve_tree<'a>(chart: &'a Chart, tree: Tree<'a>) -> Result<Resolved<'a>> {
    let scales = groups(chart, &tree)?;
    check_groups(&tree, &scales)?;
    let guides: Vec<(Identity, String)> = (scales.iter())
        .filter_map(|group| {
            let identity = group.axis_or_legend_identity(&tree)?;
            let path = group.axis_or_legend_path(&tree);
            Some((identity, path))
        })
        .collect();
    unique(
        tree.identities().chain(
            guides
                .iter()
                .map(|(identity, path)| (identity, path.as_str())),
        ),
    )?;
    let projections = projections(&tree)?;
    let widgets = widgets(chart, &tree)?;
    // The id of a widget is the id of no other part, whatever the partition of the part. The
    // declarations of one widget on several plots are one widget, so they are no conflict.
    for declaration in &tree.widgets {
        let mut parts = tree.identities().chain(
            guides
                .iter()
                .map(|(identity, path)| (identity, path.as_str())),
        );
        let named =
            parts.find(|(identity, _)| identity.given_id() == Some(declaration.writer.as_str()));
        if let Some((_, path)) = named {
            return Err(ChartError::invalid(
                format!("{}.id", declaration.path),
                format!(
                    "the id `{}` of the widget is the id of `{path}`, and an id names one part \
                     of a chart{}",
                    declaration.writer,
                    declaration.widget.default_id_hint()
                ),
            ));
        }
    }
    let tables = table::tables(chart)?;
    let matches = table::matches(&tree, &scales, &projections, &tables)?;
    Ok(Resolved {
        tree,
        scales,
        projections,
        tables,
        matches,
        widgets,
    })
}

/// Checks the rules of shared scales: each Cartesian plot has at most two scales of `x` and of `y`,
/// one for the axis on each side, and each polar plot one scale of `theta` and one of `radius`; the
/// polar plots of a shared `theta` or `radius` draw one part of a circle; and the plots that share
/// `x` or `y` and fix their lengths along it fix equal lengths.
pub(crate) fn check_groups(tree: &Tree, groups: &[ScaleGroup]) -> Result<()> {
    for (index, plot) in tree.plots.iter().enumerate() {
        let limits = match plot.kind {
            CoordKind::Polar => [(Channel::Theta, 1), (Channel::Radius, 1)],
            _ => [(Channel::X, 2), (Channel::Y, 2)],
        };
        for (channel, limit) in limits {
            let count = (groups.iter())
                .filter(|group| {
                    group.channel == channel
                        && group
                            .members
                            .iter()
                            .any(|member| tree.layers[member.layer].plot == index)
                })
                .count();
            if count > limit {
                let reason = match limit {
                    1 => format!("a polar plot has one scale of `{}`, and it has {count}", channel.field_name()),
                    _ => format!(
                        "a plot has at most two scales of `{}`, one on each side, and it has {count}",
                        channel.field_name()
                    ),
                };
                return Err(ChartError::invalid(plot.path.clone(), reason));
            }
        }
    }
    for group in groups {
        // Polar plots always fit one circle for the whole domain.
        if matches!(group.channel, Channel::Theta | Channel::Radius) {
            let mut first: Option<(&str, [f32; 3])> = None;
            for &index in group.alignments.iter().flat_map(|a| &a.plots) {
                let plot = &tree.plots[index];
                let Some(circle) = circle(plot.plot) else {
                    continue;
                };
                match first {
                    None => first = Some((&plot.path, circle)),
                    Some((path, known)) if known != circle => {
                        return Err(ChartError::invalid(
                            plot.path.clone(),
                            format!(
                                "the polar plots `{path}` and `{}` share `{}`, so they draw one part of a circle, and their angles or inner radii differ",
                                plot.path,
                                group.channel.field_name()
                            ),
                        ));
                    }
                    Some(_) => {}
                }
            }
            continue;
        }
        if !matches!(group.channel, Channel::X | Channel::Y) {
            continue;
        }
        for alignment in &group.alignments {
            check_alignment(tree, group, alignment)?;
        }
    }
    Ok(())
}

fn check_alignment(tree: &Tree, group: &ScaleGroup, alignment: &Alignment) -> Result<()> {
    let plots = || alignment.plots.iter().map(|&plot| &tree.plots[plot]);
    let mut members = plots();
    if let Some(first) = members.next() {
        for plot in members {
            if plot.inset(group.channel) != first.inset(group.channel) {
                return Err(ChartError::invalid(
                    plot.path.clone(),
                    format!(
                        "plots `{}` and `{}` sharing a position scale must agree on inset_{}",
                        first.path,
                        plot.path,
                        group.channel.field_name()
                    ),
                ));
            }
        }
    }
    let length = |plot: &PlotRef| match group.channel {
        Channel::X => plot.plot.width,
        Channel::Y => plot.plot.height,
        _ => None,
    };
    let mut fixed: Option<(&str, f32)> = None;
    for plot in plots() {
        match (fixed, length(plot)) {
            (None, Some(length)) => fixed = Some((&plot.path, length)),
            (Some((path, known)), Some(length)) if known != length => {
                return Err(ChartError::invalid(
                    plot.path.clone(),
                    format!(
                        "the plots `{path}` and `{}` share `{}` and fix different lengths along it, which is a conflict",
                        plot.path,
                        group.channel.field_name()
                    ),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// One widget: the declarations of one id, as `Widget` describes, and the declaration that
/// merges theirs.
pub struct WidgetGroup {
    pub delegated: bool,
    pub occurrence: Occurrence,
    pub traversal: usize,
    /// The id of the widget.
    pub id: String,
    /// The shared declaration. Members retain their own summaries so the
    /// evaluator can fit one domain over all copies.
    pub widget: proto::Widget,
    pub item: Option<proto::LayoutItem>,
    /// The copies, in tree order.
    pub members: Vec<WidgetMember>,
    /// The path of the innermost node that holds every plot and leaf of the group, whose part
    /// rules decide how many times the widget draws.
    pub owner: String,
}

/// A copy of a widget: the plot or the leaf that declares it, and its part of a summary domain.
pub struct WidgetMember {
    /// The plot or the leaf that declares the copy.
    pub site: WidgetSite,
    /// The position of the copy among the widgets of its plot, and 0 for a leaf.
    pub index: usize,
    /// The copy's summary, for a summary domain.
    pub summary: Option<proto::ValueRef>,
}

/// The domain type or the scalar type for widgets without a domain. Modes have no variable.
fn widget_value_type(chart: &Chart, widget: &proto::Widget) -> Option<arrow::datatypes::DataType> {
    use arrow::datatypes::DataType;
    use proto::{widget::Kind, widget_domain::Domain};
    let data_type = match widget.kind.as_ref()? {
        Kind::TextInput(_) => {
            let name = widget.variable()?;
            let variable = chart.variables().iter().find(|v| v.name == name)?;
            chart.value(variable.initial.as_ref()?).data_type().clone()
        }
        _ => {
            let values = match widget.domain()? {
                Domain::Explicit(values) => values,
                Domain::Summary(summary) => summary.values.as_ref()?,
            };
            match chart.value(values).data_type() {
                DataType::List(field) => field.data_type().clone(),
                _ => return None,
            }
        }
    };
    Some(crate::validate::dictionary_values(&data_type).clone())
}

/// The widgets of `tree`. The declarations of one id are one group, wherever they stand. The
/// copies of each group must agree, and their values have one type.
pub(crate) fn widgets(chart: &Chart, tree: &Tree) -> Result<Vec<WidgetGroup>> {
    let same = |a: proto::ValueRef, b: proto::ValueRef| {
        chart.value(&a).as_ref() == chart.value(&b).as_ref()
    };
    let mut groups: Vec<WidgetGroup> = Vec::new();
    let mut group_of: HashMap<&str, usize> = HashMap::new();
    for declaration in &tree.widgets {
        let declared = declaration.widget;
        let site = declaration.site;
        let item = match site {
            WidgetSite::Plot(i) => tree.plots[i].plot.controls[declaration.index]
                .guide
                .as_ref()
                .and_then(|g| g.item.as_ref()),
            WidgetSite::Leaf(_) => None,
        };
        let summary = match declared.domain() {
            Some(proto::widget_domain::Domain::Summary(summary)) => summary.values,
            _ => None,
        };
        let member = WidgetMember {
            site,
            index: declaration.index,
            summary,
        };
        match group_of.get(declaration.id.as_str()) {
            Some(&group) => {
                let merged = &mut groups[group];
                if merged.item.as_ref() != item {
                    return Err(ChartError::invalid(
                        &declaration.path,
                        "shared widget declarations need the same placement",
                    ));
                }
                let first = &merged.members[0];
                let first_path = tree.widget_path(first.site, first.index);
                // The plots of a widget hold it together, and a leaf holds it alone.
                if matches!(first.site, WidgetSite::Leaf(_)) || matches!(site, WidgetSite::Leaf(_))
                {
                    return Err(ChartError::invalid(
                        declaration.path.clone(),
                        format!(
                            "the widget `{}` at `{first_path}` and here would draw twice, and a \
                             widget draws in one place of its chart: declare it on the plots \
                             that hold it together, or in one widget leaf",
                            declared.id
                        ),
                    ));
                }
                // The first copy keeps its own column and domain in the merged declaration, so
                // its type is the type of the group.
                let types = (
                    widget_value_type(chart, member_widget(tree, first)),
                    widget_value_type(chart, declared),
                );
                if types.0 != types.1 {
                    return Err(ChartError::invalid(
                        declaration.path.clone(),
                        format!(
                            "the copies of the widget `{}` at `{first_path}` and here are one \
                             widget, and their values have different types{}",
                            declared.id,
                            declared.default_id_hint()
                        ),
                    ));
                }
                if let Err(reason) = merge::merge_widget(&mut merged.widget, declared, &same) {
                    return Err(ChartError::invalid(
                        declaration.path.clone(),
                        format!(
                            "the copies of the widget `{}` at `{first_path}` and here are one \
                             widget and {reason}{}",
                            declared.id,
                            declared.default_id_hint()
                        ),
                    ));
                }
                merged.owner = common_path(&merged.owner, tree.site_path(site));
                merged.members.push(member);
            }
            None => {
                group_of.insert(declaration.id.as_str(), groups.len());
                groups.push(WidgetGroup {
                    traversal: declaration.traversal,
                    delegated: declaration.delegate.is_some(),
                    occurrence: Occurrence {
                        id: declaration
                            .delegate
                            .clone()
                            .unwrap_or_else(|| declaration.writer.clone()),
                        panel: declaration.panel.clone(),
                    },
                    id: declaration.id.clone(),
                    widget: declared.clone(),
                    item: item.cloned(),
                    members: vec![member],
                    owner: tree.site_path(site).to_string(),
                });
            }
        }
    }
    Ok(groups)
}

/// The declaration of the copy `member` in `tree`.
fn member_widget<'a>(tree: &Tree<'a>, member: &WidgetMember) -> &'a proto::Widget {
    (tree.widgets.iter())
        .find(|declaration| declaration.site == member.site && declaration.index == member.index)
        .map(|declaration| declaration.widget)
        .expect("a member is a declaration of the tree")
}

impl proto::widget::Kind {
    /// The field name used in validation paths and the CSS widget type selector.
    pub fn field_name(&self) -> &'static str {
        match self {
            Self::Slider(_) => "slider",
            Self::RangeSlider(_) => "range_slider",
            Self::Radio(_) => "radio",
            Self::Checkboxes(_) => "checkboxes",
            Self::TextInput(_) => "text_input",
            Self::Mode(_) => "mode",
        }
    }
}

impl proto::Widget {
    /// The variable set by the widget, or None for mode controls and controlled editors.
    pub fn variable(&self) -> Option<&str> {
        use proto::widget::Kind;
        Some(match self.kind.as_ref()? {
            Kind::Slider(w) => &w.variable,
            Kind::RangeSlider(w) => &w.variable,
            Kind::Radio(w) => &w.variable,
            Kind::Checkboxes(w) => &w.variable,
            Kind::TextInput(w) if w.value.is_some() => return None,
            Kind::TextInput(w) => &w.variable,
            Kind::Mode(_) => return None,
        })
    }

    /// Variables written by this widget, primary first.
    pub fn variable_names(&self) -> impl Iterator<Item = &str> {
        let output = match &self.kind {
            Some(proto::widget::Kind::TextInput(input)) => input.submissions.as_deref(),
            _ => None,
        };
        self.variable().into_iter().chain(output)
    }

    /// The id defaults to the variable, mode group or toggle name.
    pub fn default_id(&self) -> &str {
        use proto::{mode_widget::Modes, widget::Kind};
        match self.kind.as_ref() {
            Some(Kind::Mode(mode)) => match mode.modes.as_ref() {
                Some(Modes::Group(name) | Modes::Toggle(name)) => name,
                None => "",
            },
            _ => self.variable().unwrap_or(""),
        }
    }

    /// The end of an error about the id of this widget, when its id is its default id: what the
    /// default stands for, and the advice to give each widget an explicit `id`. Empty for a
    /// widget whose id is not its default.
    pub(crate) fn default_id_hint(&self) -> String {
        use proto::{mode_widget::Modes, widget::Kind};
        if self.id.is_empty() || self.id != self.default_id() {
            return String::new();
        }
        let of = match self.kind.as_ref() {
            Some(Kind::Mode(mode)) => match mode.modes.as_ref() {
                Some(Modes::Group(group)) => format!("a mode widget of the group `{group}`"),
                Some(Modes::Toggle(toggle)) => format!("a mode widget of the toggle `{toggle}`"),
                None => return String::new(),
            },
            _ => format!("a widget of the variable `{}`", self.default_id()),
        };
        format!(
            ", and `{}` is the default id of {of}, so give each widget an explicit `id`",
            self.id
        )
    }

    /// The domain of the widget's kind, or `None` for a text input or a mode widget, which have
    /// none.
    pub fn domain(&self) -> Option<&proto::widget_domain::Domain> {
        use proto::widget::Kind;
        let domain = match self.kind.as_ref()? {
            Kind::Slider(slider) => slider.domain.as_ref(),
            Kind::RangeSlider(slider) => slider.domain.as_ref(),
            Kind::Radio(radio) => radio.domain.as_ref(),
            Kind::Checkboxes(checkboxes) => checkboxes.domain.as_ref(),
            Kind::TextInput(_) | Kind::Mode(_) => None,
        };
        domain?.domain.as_ref()
    }
}
