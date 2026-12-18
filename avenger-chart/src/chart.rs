use arrow::{
    array::{ArrayRef, AsArray},
    datatypes::DataType,
    record_batch::RecordBatch,
};
use prost::bytes::Bytes;

use crate::{codec, proto, read, ChartError};

/// Runs `body` with `layer` bound to each layer of `plot`, whichever its coordinate system.
macro_rules! each_layer {
    ($plot:expr, |$layer:ident| $body:expr) => {
        match &mut $plot.coord {
            Some(proto::plot::Coord::Cartesian(cartesian)) => {
                cartesian.layers.iter_mut().for_each(|$layer| $body)
            }
            Some(proto::plot::Coord::Canvas(canvas)) => {
                canvas.layers.iter_mut().for_each(|$layer| $body)
            }
            Some(proto::plot::Coord::Polar(polar)) => {
                polar.layers.iter_mut().for_each(|$layer| $body)
            }
            Some(proto::plot::Coord::Geo(geo)) => geo.layers.iter_mut().for_each(|$layer| $body),
            None => {}
        }
    };
}

/// A chart: its protobuf message, in the canonical form of the format, with the data tables that
/// its layers refer to and the values that its fields refer to, decoded as Arrow arrays.
///
/// A chart is always valid and canonical: each constructor checks every rule of the format and
/// rewrites the message into the one form that the writer writes, so the ways of writing one chart
/// that the format's comments name, such as keyed lists in any order or partition values on any
/// node, make equal charts. A field set to the default that its comment gives when it is not set
/// stays as it is written. A chart holds no runtime state, so it renders the same after a round trip
/// through bytes. Cloning a chart copies its message and shares the buffers of its tables and
/// values.
///
/// A chart read from bytes keeps the IPC stream of each table, and its writer writes the stream
/// again instead of encoding the table, so a chart that combines charts copies their data.
#[derive(Debug, Clone)]
pub struct Chart {
    /// The message, whose `tables` are empty and whose `values` is not set: its layers refer to
    /// `tables` by `TableRef`, and its fields refer to `values` by `ValueRef`.
    pub(crate) message: proto::Chart,
    pub(crate) tables: Vec<RecordBatch>,
    /// For each table, the IPC stream that it was decoded from, which the writer writes again, or
    /// `None` for a table that has no stream.
    pub(crate) streams: Vec<Option<Bytes>>,
    /// One value for each field that refers to one, in the order that `Chart.values` describes.
    pub(crate) values: Vec<ArrayRef>,
}

/// Charts are equal when their messages, their tables, and their values are, whatever streams
/// their tables were decoded from.
impl PartialEq for Chart {
    fn eq(&self, other: &Self) -> bool {
        self.message == other.message && self.tables == other.tables && self.values == other.values
    }
}

impl Chart {
    /// Add the external writers and initial contributions of a standalone result.
    /// Revalidate the assembled chart so external ids cannot shadow a local owner.
    pub fn with_external_writers(
        mut self,
        writers: impl IntoIterator<Item = proto::SelectionBuilder>,
    ) -> Result<Self, ChartError> {
        let mut parts = crate::builder::Parts {
            values: std::mem::take(&mut self.values),
            ..Default::default()
        };
        for writer in writers {
            self.message
                .selections
                .push(parts.embed("selections", writer));
        }
        parts.error("")?;
        self.values = parts.values;
        read::read(self)
    }

    /// A chart from a message whose tables and values are IPC streams inside it, as a producer
    /// that writes the message writes them. It fails for a chart that breaks a rule of the
    /// format.
    pub fn from_message(mut message: proto::Chart) -> Result<Self, ChartError> {
        let (tables, streams, values) = codec::decode_parts(&mut message)?;
        Self::read_parts(message, tables, streams, values)
    }

    /// A chart from its message, the tables that its layers refer to by `TableRef`, and the values
    /// that its fields refer to by `ValueRef`, each an array of one element, for a producer that
    /// holds its Arrow data already. The message's own `tables` are empty and its `values` is not
    /// set. A dictionary-encoded column becomes the values that its dictionary holds. It fails for
    /// a chart that breaks a rule of the format.
    pub fn from_parts(
        message: proto::Chart,
        tables: Vec<RecordBatch>,
        values: Vec<ArrayRef>,
    ) -> Result<Self, ChartError> {
        let streams = vec![None; tables.len()];
        Self::read_parts(message, tables, streams, values)
    }

    /// A chart from its parts and the IPC stream of each table, checked and in the canonical form.
    pub(crate) fn read_parts(
        message: proto::Chart,
        tables: Vec<RecordBatch>,
        streams: Vec<Option<Bytes>>,
        values: Vec<ArrayRef>,
    ) -> Result<Self, ChartError> {
        // The canonical form holds the values of dictionary-encoded columns, which the stream of
        // their table does not, so such a table keeps no stream.
        let (tables, streams) = (tables.into_iter().zip(streams))
            .map(|(table, stream)| match codec::has_dictionary(&table) {
                true => Ok((codec::plain(table)?, None)),
                false => Ok((table, stream)),
            })
            .collect::<Result<(Vec<_>, Vec<_>), ChartError>>()?;
        read::read(Self {
            message,
            tables,
            streams,
            values,
        })
    }

    /// The message of the chart, in the canonical form. Its `tables` are empty and its `values` is
    /// not set, because the chart holds them decoded.
    pub fn message(&self) -> &proto::Chart {
        &self.message
    }

    /// The root node of the chart.
    pub fn root(&self) -> &proto::Node {
        (self.message.root.as_ref()).expect("a valid chart has a root")
    }

    /// Whether the chart declares what a reader acts on: a tool of a plot or of a layer, or a
    /// widget of a plot or of a leaf, such as a mode widget. A chart without one draws the same
    /// however a host shows it, as its image does, since its modes change only by a widget or by
    /// its host.
    pub fn is_interactive(&self) -> bool {
        node_is_interactive(self.root())
    }

    /// The selections of the chart, in the order of their names.
    pub fn selections(&self) -> &[proto::Selection] {
        &self.message.selections
    }

    /// The variables of the chart, in the order of their names.
    pub fn variables(&self) -> &[proto::Variable] {
        &self.message.variables
    }

    /// The tables that the layers refer to by `TableRef`.
    pub fn tables(&self) -> &[RecordBatch] {
        &self.tables
    }

    /// The table that `table` refers to.
    pub fn table(&self, table: &proto::TableRef) -> &RecordBatch {
        &self.tables[table.index as usize]
    }

    /// The values that the fields of the message refer to by `ValueRef`.
    pub fn values(&self) -> &[ArrayRef] {
        &self.values
    }

    /// The value that `value` refers to, an array of one element, such as a constant or a
    /// partition value.
    pub fn value(&self, value: &proto::ValueRef) -> &ArrayRef {
        &self.values[value.index as usize]
    }

    /// The elements of the list that `value` refers to, such as the ends of an explicit domain.
    pub fn list_elements(&self, value: &proto::ValueRef) -> ArrayRef {
        match self.value(value).data_type() {
            DataType::List(_) => self.value(value).as_list::<i32>().value(0),
            other => panic!("a valid chart refers to a list here, not {other}"),
        }
    }

    /// The value of the partition value `value` of this chart.
    pub fn partition_value(&self, value: &proto::PartitionValue) -> &ArrayRef {
        self.value((value.value.as_ref()).expect("a valid partition value refers to its value"))
    }

    /// The models of the chart that a renderer reads: its tree of plots and layers, its scales, its
    /// projections, and its tables of tracks.
    pub fn resolve(&self) -> crate::resolve::Resolved<'_> {
        let tree = crate::resolve::Tree::new(self).expect("a valid chart has a valid tree");
        crate::resolve::resolve_tree(self, tree).expect("a valid chart resolves")
    }

    /// The chart with each of its layers fitting no scale, as `fits_no_scale` of the format
    /// describes: the view of a component that draws over the plot of its host.
    pub fn fitting_no_scale(mut self) -> Self {
        self.each_plot(true, &mut |plot| {
            each_layer!(plot, |layer| layer.fits_no_scale = true)
        });
        self
    }

    /// The chart with each of its layers focusable, as `focusable` of the format describes:
    /// the view of an instance of a component that takes the keyboard focus.
    pub fn focusable(mut self) -> Self {
        if let Some(view) = self.root_view() {
            view.focusable = true;
        } else {
            // A private guide view takes focus through its whole box. Leave
            // plots inside that box out of the host's set of focus rings.
            self.each_plot(false, &mut |plot| {
                each_layer!(plot, |layer| layer.focusable = true);
                // A private guide can receive a press outside the plot. Route
                // it to the outer scope, whose plots already draw the ring.
                for guide in &mut plot.guide_views {
                    if let Some(view) = guide
                        .node
                        .as_mut()
                        .and_then(proto::node::Node::view_mut)
                        .and_then(Option::as_mut)
                    {
                        view.focusable = true;
                        view.own_focus_ring = true;
                    }
                }
            });
        }
        self
    }

    /// The chart with each of its layers drawing its own focus ring, as `own_focus_ring` of the
    /// format describes: the view of a focusable instance that draws its own ring, around which
    /// the app draws none.
    pub fn own_focus_ring(mut self) -> Self {
        if let Some(view) = self.root_view() {
            view.own_focus_ring = true;
        } else {
            self.each_plot(false, &mut |plot| {
                each_layer!(plot, |layer| layer.own_focus_ring = true)
            });
        }
        self
    }

    fn root_view(&mut self) -> Option<&mut proto::ViewScope> {
        self.message
            .root
            .as_mut()?
            .node
            .as_mut()?
            .view_mut()?
            .as_mut()
    }

    /// Apply occurrence options before the layer builder collects the control.
    pub fn with_control_item(mut self, item: proto::LayoutItem) -> Result<Self, ChartError> {
        use proto::node::Node;
        item.check_hosted()
            .map_err(|e| ChartError::invalid("root", e))?;
        let root = self.message.root.as_mut().expect("valid chart");
        let target = match root.node.as_mut() {
            Some(Node::Widget(leaf)) => leaf.widget.as_mut().map(|w| &mut w.item),
            Some(Node::Plot(plot)) => plot.guide.as_mut().map(|g| &mut g.item),
            _ => root.guide.as_mut().map(|g| &mut g.item),
        }
        .ok_or_else(|| ChartError::invalid("root", "item() needs a hosted control"))?;
        *target = Some(item);
        Ok(self)
    }

    /// Place a plot, layout or text box beside its host plot.
    pub fn as_guide(self, orient: proto::Side) -> Result<Self, ChartError> {
        self.as_control(orient, &[])
    }

    /// Place the entire view on one side, borrowing only the requested scales.
    /// Only scoped views can request inherited channels.
    pub fn as_control(
        mut self,
        orient: proto::Side,
        inherit_scales: &[proto::Channel],
    ) -> Result<Self, ChartError> {
        use proto::node::Node;
        let placement = proto::Guide {
            item: None,
            orient: orient as i32,
            inherit_scales: inherit_scales.iter().map(|&c| c as i32).collect(),
        };
        crate::validate::check_guide(&placement, "root")?;
        let root = self
            .message
            .root
            .as_mut()
            .expect("a valid chart has a root");
        match root.node.as_mut() {
            Some(Node::Plot(plot)) => plot.guide = Some(placement),
            Some(node @ (Node::Layout(_) | Node::Text(_))) => {
                if node.view().is_none() && !inherit_scales.is_empty() {
                    return Err(ChartError::invalid(
                        "root",
                        "only a component can inherit host scales",
                    ));
                }
                root.guide = Some(placement);
            }
            _ => {
                return Err(ChartError::invalid(
                    "root",
                    "a hosted component must return a plot, layout or text box",
                ))
            }
        }
        Ok(self)
    }

    /// The chart with `id` of kind `kind` as the outermost scope of each of its layers, before
    /// the scopes that a layer has already, as `[range, lo]` for a layer of `lo`, and with the id
    /// of each of its widgets, plots, concats, wraps, facets, axes, and legends qualified by `id`:
    /// the view of the instance whose id is `id`, whose parts then have identities of their own,
    /// and whose views of other instances are its private parts. Its layers take no focus, as the
    /// instance decides with [`Chart::focusable`] and [`Chart::own_focus_ring`] after, so the
    /// instance that holds the others decides for all.
    pub fn with_scope(self, id: &str, kind: proto::ScopeKind) -> Self {
        self.with_panel_scope(id, kind, &[])
    }

    /// A repeated component is identified by its scope and the enclosing facet keys.
    pub fn with_panel_scope(self, id: &str, kind: proto::ScopeKind, columns: &[String]) -> Self {
        self.with_instance_scope(&proto::Scope {
            panel_columns: columns.to_vec(),
            id: id.to_string(),
            kind: kind as i32,
            ..Default::default()
        })
    }

    /// Apply one component or tool occurrence to the view and its layers.
    pub fn with_instance_scope(mut self, scope: &proto::Scope) -> Self {
        use proto::node::Node;
        let id = &scope.id;
        let qualify = |existing: &mut String| {
            if !existing.is_empty() {
                *existing = format!("{id}.{existing}");
            }
        };
        // Plot-only concats and wraps keep their per-plot focus rings. A mixed
        // view needs one box so its labels and padding also belong to the stop.
        fn contains_box(node: &proto::Node) -> bool {
            match &node.node {
                Some(Node::Layout(_) | Node::Text(_)) => true,
                Some(Node::Concat(p)) => p.children.iter().any(contains_box),
                Some(Node::Wrap(p)) => p.children.iter().any(contains_box),
                _ => false,
            }
        }
        let mut has_plot = false;
        self.each_plot(true, &mut |plot| {
            has_plot = true;
            qualify(&mut plot.id);
            (plot.widgets.iter_mut()).for_each(|each| qualify(&mut each.id));
            each_layer!(plot, |layer| {
                layer.scopes.insert(0, scope.clone());
                layer.focusable = false;
                layer.own_focus_ring = false;
                if let Some(mark) = layer.mark.as_mut() {
                    qualify_guides(mark, &qualify);
                }
            });
        });
        let mut root = true;
        self.each_node(true, &mut |node| {
            let owns_box = node.guide.is_some() || (root && (!has_plot || contains_box(node)));
            if let Some(view) = node.node.as_mut().and_then(Node::view_mut) {
                if owns_box {
                    view.get_or_insert_with(Default::default);
                }
                if let Some(view) = view {
                    view.scopes.insert(0, scope.clone());
                    view.focusable = false;
                    view.own_focus_ring = false;
                }
            }
            root = false;
            match &mut node.node {
                Some(Node::Plot(_)) => {}
                Some(Node::Layout(p)) => qualify(&mut p.id),
                Some(Node::Text(p)) => qualify(&mut p.id),
                Some(Node::Widget(leaf)) => leaf
                    .widget
                    .iter_mut()
                    .for_each(|each| qualify(&mut each.id)),
                Some(Node::Concat(concat)) => {
                    qualify(&mut concat.id);
                    (concat.facet.iter_mut()).for_each(|facet| qualify(&mut facet.id));
                }
                Some(Node::Wrap(wrap)) => {
                    qualify(&mut wrap.id);
                    (wrap.facet.iter_mut()).for_each(|facet| qualify(&mut facet.id));
                }
                Some(Node::Empty(_)) | None => {}
            }
        });
        self
    }

    /// The ids of the instances of components and tools whose views hold the layers of the chart,
    /// each the outermost scope, as `range` for a layer of its part `range.lo`.
    pub fn instances(&self) -> std::collections::BTreeSet<String> {
        self.shared_instances(None)
    }

    pub(crate) fn shared_instances(&self, key: Option<&str>) -> std::collections::BTreeSet<String> {
        use std::collections::BTreeSet;
        fn add_id(found: &mut BTreeSet<String>, id: &str) {
            if !id.is_empty() {
                found.insert(id.to_string());
            }
        }
        fn add_scopes(found: &mut BTreeSet<String>, scopes: &[proto::Scope], key: Option<&str>) {
            if let Some(outer) = scopes
                .first()
                .filter(|s| !s.panel_columns.iter().any(|c| Some(c.as_str()) == key))
            {
                add_id(found, &outer.id);
            }
        }
        fn widget(each: &proto::Widget, found: &mut BTreeSet<String>) {
            if let Some((outer, _)) = each.id.split_once('.') {
                add_id(found, outer);
            }
        }
        fn plot(each: &proto::Plot, found: &mut BTreeSet<String>, key: Option<&str>) {
            use proto::plot::Coord;
            match &each.coord {
                Some(Coord::Cartesian(cartesian)) => (cartesian.layers.iter())
                    .for_each(|layer| add_scopes(found, &layer.scopes, key)),
                Some(Coord::Canvas(canvas)) => {
                    (canvas.layers.iter()).for_each(|layer| add_scopes(found, &layer.scopes, key))
                }
                Some(Coord::Polar(polar)) => {
                    (polar.layers.iter()).for_each(|layer| add_scopes(found, &layer.scopes, key))
                }
                Some(Coord::Geo(geo)) => {
                    (geo.layers.iter()).for_each(|layer| add_scopes(found, &layer.scopes, key))
                }
                None => {}
            }
            (each.widgets.iter()).for_each(|w| widget(w, found));
            (each.guides.iter()).for_each(|guide| plot(guide, found, key));
            each.guide_views
                .iter()
                .for_each(|view| node(view, found, key));
        }
        fn node(each: &proto::Node, found: &mut BTreeSet<String>, key: Option<&str>) {
            use proto::node::Node;
            if let Some(view) = each.node.as_ref().and_then(Node::view) {
                add_scopes(found, &view.scopes, key);
            }
            match &each.node {
                Some(Node::Plot(each)) => plot(each, found, key),
                Some(
                    Node::Layout(proto::Layout { children, .. })
                    | Node::Concat(proto::Concat { children, .. })
                    | Node::Wrap(proto::Wrap { children, .. }),
                ) => {
                    for child in children {
                        node(child, found, key);
                    }
                }
                Some(Node::Text(_)) => {}
                Some(Node::Widget(leaf)) => {
                    if let Some(w) = leaf.widget.as_ref() {
                        widget(w, found);
                    }
                }
                Some(Node::Empty(_)) | None => {}
            }
        }
        let mut found = BTreeSet::new();
        if let Some(root) = self.message.root.as_ref() {
            node(root, &mut found, key);
        }
        found
    }

    /// Calls `visit` on each plot of the chart, each plot before its guides.
    fn each_plot(&mut self, include_views: bool, visit: &mut dyn FnMut(&mut proto::Plot)) {
        fn walk(plot: &mut proto::Plot, visit: &mut dyn FnMut(&mut proto::Plot)) {
            visit(plot);
            (plot.guides.iter_mut()).for_each(|guide| walk(guide, visit));
        }
        self.each_node(include_views, &mut |node| {
            if let Some(proto::node::Node::Plot(plot)) = &mut node.node {
                walk(plot, visit);
            }
        });
    }

    /// Calls `visit` on each node of the chart, each node before its children.
    fn each_node(&mut self, include_views: bool, visit: &mut dyn FnMut(&mut proto::Node)) {
        fn walk(
            node: &mut proto::Node,
            include_views: bool,
            visit: &mut dyn FnMut(&mut proto::Node),
        ) {
            use proto::node::Node;
            visit(node);
            match &mut node.node {
                Some(Node::Plot(p)) if include_views => p
                    .guide_views
                    .iter_mut()
                    .for_each(|child| walk(child, include_views, visit)),
                Some(Node::Layout(p)) => p
                    .children
                    .iter_mut()
                    .for_each(|child| walk(child, include_views, visit)),
                Some(Node::Concat(concat)) => {
                    (concat.children.iter_mut()).for_each(|child| walk(child, include_views, visit))
                }
                Some(Node::Wrap(wrap)) => {
                    (wrap.children.iter_mut()).for_each(|child| walk(child, include_views, visit))
                }
                _ => {}
            }
        }
        if let Some(root) = self.message.root.as_mut() {
            walk(root, include_views, visit);
        }
    }

    /// The message, the tables, and the values of the chart.
    pub fn into_parts(self) -> (proto::Chart, Vec<RecordBatch>, Vec<ArrayRef>) {
        (self.message, self.tables, self.values)
    }
}

/// Calls `qualify` on the id of the axis and of the legend of each encoding of `mark`.
fn qualify_guides(mark: &mut dyn crate::layer::MarkMessage, qualify: &dyn Fn(&mut String)) {
    for &channel in mark.channels() {
        if let Some(encoding) = mark.encoding_mut(channel) {
            (encoding.axis.iter_mut()).for_each(|axis| qualify(&mut axis.id));
            (encoding.legend.iter_mut()).for_each(|legend| qualify(&mut legend.id));
        }
    }
}

/// Whether `node` or a node below it declares a tool or a widget.
fn node_is_interactive(node: &proto::Node) -> bool {
    use proto::node::Node;
    match &node.node {
        Some(Node::Plot(plot)) => plot_is_interactive(plot),
        Some(Node::Concat(concat)) => concat.children.iter().any(node_is_interactive),
        Some(Node::Wrap(wrap)) => wrap.children.iter().any(node_is_interactive),
        Some(Node::Layout(p)) => p.interactive || p.children.iter().any(node_is_interactive),
        Some(Node::Text(_)) => false,
        Some(Node::Widget(_)) => true,
        Some(Node::Empty(_)) | None => false,
    }
}

/// Whether `plot`, a layer of it, or a guide of it declares a tool or a widget.
fn plot_is_interactive(plot: &proto::Plot) -> bool {
    use proto::plot::Coord;
    !plot.tools.is_empty()
        || !plot.widgets.is_empty()
        || plot.guides.iter().any(plot_is_interactive)
        || plot.guide_views.iter().any(node_is_interactive)
        || match &plot.coord {
            Some(Coord::Cartesian(cartesian)) => {
                (cartesian.layers.iter()).any(|layer| !layer.tools.is_empty())
            }
            Some(Coord::Canvas(canvas)) => {
                (canvas.layers.iter()).any(|layer| !layer.tools.is_empty())
            }
            Some(Coord::Polar(polar)) => (polar.layers.iter()).any(|layer| !layer.tools.is_empty()),
            Some(Coord::Geo(geo)) => (geo.layers.iter()).any(|layer| !layer.tools.is_empty()),
            None => false,
        }
}

impl proto::node::Node {
    /// The component that owns this layout box. Plots keep scope on each layer.
    pub fn view(&self) -> Option<&proto::ViewScope> {
        match self {
            Self::Layout(p) => p.view_scope.as_ref(),
            Self::Text(p) => p.view_scope.as_ref(),
            Self::Concat(p) => p.view_scope.as_ref(),
            Self::Wrap(p) => p.view_scope.as_ref(),
            _ => None,
        }
    }
    fn view_mut(&mut self) -> Option<&mut Option<proto::ViewScope>> {
        match self {
            Self::Layout(p) => Some(&mut p.view_scope),
            Self::Text(p) => Some(&mut p.view_scope),
            Self::Concat(p) => Some(&mut p.view_scope),
            Self::Wrap(p) => Some(&mut p.view_scope),
            _ => None,
        }
    }
}
