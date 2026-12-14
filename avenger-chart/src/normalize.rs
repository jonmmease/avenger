//! The canonical form of a chart, into which a reader rewrites every chart that it reads, so the
//! ways of writing one chart that the format accepts make equal charts and equal bytes.
//!
//! The canonical form:
//!
//! - declares each partition value once, on the highest node whose layers and empty cells all
//!   hold it
//! - joins the selections with one name, orders the selections by name, and orders the initial
//!   clauses of each by the tree order of their owners
//! - joins the modes with one name at the place of the first, keeping the order of the modes
//! - orders the variables by name, with one variable for each name
//! - gives each widget without an id its default id
//! - orders each other keyed list by its key, with one entry for each key
//! - leaves out the fields that a reader ignores, and the messages whose comments say that leaving
//!   them out means the default of each of their fields, when every field is at its default
//! - holds one copy of each table, in the order of the first layer that refers to it, and the
//!   values in the order that `Chart.values` describes
//!
//! A field that sets a value equal to the default that its comment gives when it is not set stays
//! as it is written.

use std::collections::{BTreeMap, HashMap};

use arrow::{
    array::{ArrayRef, RecordBatch},
    datatypes::DataType,
};
use prost::bytes::Bytes;

use crate::{
    layer::MarkMessage,
    proto::{self, node::Node, plot::Coord},
    resolve::{Identity, Tree, WidgetRef, WidgetSite},
    walk::{VisitTables, VisitValues},
    Chart,
};

/// Writes the default id into each widget without an `id`, as `Widget.id` describes, before the
/// rules that line the declarations of a widget up by their ids. A widget without a kind keeps its
/// empty id for the rule that requires its kind.
pub(crate) fn widget_ids(chart: &mut Chart) {
    fn visit(node: &mut proto::Node) {
        match node.node.as_mut() {
            Some(Node::Plot(plot)) => {
                for widget in plot.widgets.iter_mut() {
                    if widget.id.is_empty() {
                        widget.id = widget.default_id().to_string();
                    }
                }
            }
            Some(Node::Widget(leaf)) => {
                if let Some(widget) = leaf.widget.as_mut().filter(|widget| widget.id.is_empty()) {
                    widget.id = widget.default_id().to_string();
                }
            }
            Some(Node::Concat(concat)) => concat.children.iter_mut().for_each(visit),
            Some(Node::Panel(p)) => p.children.iter_mut().for_each(visit),
            Some(Node::Overlay(p)) => p.children.iter_mut().for_each(visit),
            Some(Node::Flow(p)) => p.children.iter_mut().for_each(visit),
            Some(Node::Wrap(wrap)) => wrap.children.iter_mut().for_each(visit),
            Some(Node::Empty(_) | Node::Text(_)) | None => {}
        }
    }
    if let Some(root) = chart.message.root.as_mut() {
        visit(root);
    }
}

/// Rewrites what each message of `chart`, whose messages are each valid, decides alone: keyed lists
/// in order, the fields that a reader ignores left out, and the option messages at every default
/// left out. The rules that span messages compare the specs and the options in this form.
pub(crate) fn local(chart: &mut Chart) {
    let root = (chart.message.root.as_mut()).expect("a valid chart has a root");
    local_node(root, Place::Root);
}

/// Rewrites the tree of `chart`, which is valid, into the canonical form: the partition values,
/// the selections, the tables, and the values.
pub(crate) fn tree(chart: &mut Chart) {
    let tree = Tree::new(chart).expect("a valid chart has a valid tree");
    let mut partitions = tree.partitions.clone();
    for layer in &tree.layers {
        partitions.insert(layer.path.clone(), layer.partition.clone());
    }
    let owners = owner_order(&tree);
    drop(tree);

    let mut hoist = Hoist {
        partitions,
        values: &mut chart.values,
    };
    let root = (chart.message.root.as_mut()).expect("a valid chart has a root");
    hoist.node(root, "root", &BTreeMap::new());
    selections(&mut chart.message.selections, &owners, &chart.values);
    modes(&mut chart.message.modes);
    // The variables with one name are equal in a valid chart.
    by_key(&mut chart.message.variables, |variable| {
        variable.name.clone()
    });
    (chart.tables, chart.streams) =
        canonical_tables(&mut chart.message, &chart.tables, &chart.streams);
    chart.values = canonical_values(&mut chart.message, &chart.values);
}

/// The position of each owner of clauses in tree order, by the key of its identity: each
/// identified plot, then its identified layers, then the widgets that the plot declares, and the
/// widget of each leaf at its place among the plots. A widget owns its clause by its id, without
/// a partition, at the place of the first declaration of the id.
fn owner_order(tree: &Tree) -> HashMap<Vec<u8>, usize> {
    let mut order = HashMap::new();
    let widget = |order: &mut HashMap<Vec<u8>, usize>, declaration: &WidgetRef| {
        let position = order.len();
        let owner = Identity::given(declaration.widget.id.as_str(), BTreeMap::new());
        order.entry(owner.key()).or_insert(position);
    };
    // The declarations of widgets are in tree order: those of the leaves before a plot, then those
    // of the plot.
    let mut widgets = tree.widgets.iter().peekable();
    for (index, plot) in tree.plots.iter().enumerate() {
        while let Some(declaration) = widgets.next_if(|declaration| match declaration.site {
            WidgetSite::Leaf(leaf) => tree.leaves[leaf].plots_before <= index,
            WidgetSite::Plot(_) => false,
        }) {
            widget(&mut order, declaration);
        }
        let layers = tree.layers[plot.layers.clone()].iter();
        let identities = (plot.identity.named().into_iter())
            .chain(layers.filter_map(|layer| layer.identity.named()));
        for identity in identities {
            let position = order.len();
            order.entry(identity.key()).or_insert(position);
        }
        // The widgets that the plot declares, by their ids, after the plot's tools and layers.
        while let Some(declaration) = widgets.next_if(|declaration| match declaration.site {
            WidgetSite::Plot(plot) => plot == index,
            WidgetSite::Leaf(_) => false,
        }) {
            widget(&mut order, declaration);
        }
    }
    for declaration in widgets {
        widget(&mut order, declaration);
    }
    order
}

/// Where a node stands, which decides the fields of it that a reader ignores.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The root.
    Root,
    /// A child of a concat.
    Child,
    /// A cell of a wrap.
    Cell,
}

fn local_node(node: &mut proto::Node, place: Place) {
    match node.node.as_mut().expect("a valid node has a kind") {
        Node::Plot(plot) => {
            for view in &mut plot.guide_views {
                local_node(view, Place::Root);
            }
            default_to_none(&mut plot.resolve);
            distinct(&mut plot.classes);
            widgets(&mut plot.widgets);
            if place == Place::Cell {
                plot.width = None;
                plot.height = None;
            }
            match (plot.coord.as_mut()).expect("a valid plot has a coordinate system") {
                Coord::Cartesian(cartesian) => {
                    default_to_none(&mut cartesian.options);
                    for layer in &mut cartesian.layers {
                        distinct(&mut layer.classes);
                        encodings(layer.mark.as_mut().expect("a valid layer has a mark"));
                    }
                }
                Coord::Canvas(canvas) => {
                    canvas.normalize_options();
                    for layer in &mut canvas.layers {
                        distinct(&mut layer.classes);
                        encodings(layer.mark.as_mut().expect("a valid layer has a mark"));
                    }
                }
                Coord::Polar(polar) => {
                    default_to_none(&mut polar.options);
                    for layer in &mut polar.layers {
                        distinct(&mut layer.classes);
                        encodings(layer.mark.as_mut().expect("a valid layer has a mark"));
                    }
                }
                Coord::Geo(geo) => {
                    geo_options(geo.options.as_mut().expect("a valid geo plot has options"));
                    for layer in &mut geo.layers {
                        distinct(&mut layer.classes);
                        encodings(layer.mark.as_mut().expect("a valid layer has a mark"));
                    }
                }
            }
        }
        Node::Text(t) => distinct(&mut t.classes),
        Node::Empty(_) => {}
        Node::Widget(leaf) => widgets(leaf.widget.as_mut_slice()),
        Node::Panel(p) => {
            distinct(&mut p.classes);
            for child in &mut p.children {
                local_node(child, Place::Root);
            }
        }
        Node::Overlay(p) => {
            for (index, child) in p.children.iter_mut().enumerate() {
                local_node(child, if index == 0 { place } else { Place::Root });
            }
        }
        Node::Flow(p) => {
            distinct(&mut p.classes);
            for child in &mut p.children {
                local_node(child, Place::Root);
            }
        }
        Node::Concat(concat) => {
            default_to_none(&mut concat.resolve);
            distinct(&mut concat.classes);
            default_to_none(&mut concat.parts);
            // Only the outermost concat of a table distributes its free length.
            if place == Place::Child {
                concat.horizontal_distribute = 0;
                concat.vertical_distribute = 0;
            }
            if let Some(facet) = &mut concat.facet {
                distinct(&mut facet.classes);
            }
            for child in &mut concat.children {
                local_node(child, Place::Child);
            }
        }
        Node::Wrap(wrap) => {
            default_to_none(&mut wrap.resolve);
            distinct(&mut wrap.classes);
            default_to_none(&mut wrap.parts);
            if let Some(facet) = &mut wrap.facet {
                distinct(&mut facet.classes);
            }
            for child in &mut wrap.children {
                local_node(child, Place::Cell);
            }
        }
    }
}

/// Declares each partition value on the highest node whose layers and empty cells all hold it.
struct Hoist<'a> {
    /// The partition of each node and layer, by its path, as `Tree` gives it.
    partitions: HashMap<String, BTreeMap<String, ArrayRef>>,
    /// The values of the chart, to which the partition values that move are added.
    values: &'a mut Vec<ArrayRef>,
}

impl Hoist<'_> {
    /// The partition values that the node or layer at `path` declares: the values of its
    /// partition that the partition of its parent, `parent`, does not hold. With them, its
    /// partition.
    fn declare(
        &mut self,
        path: &str,
        parent: &BTreeMap<String, ArrayRef>,
    ) -> (Vec<proto::PartitionValue>, BTreeMap<String, ArrayRef>) {
        let partition = self.partitions[path].clone();
        let declared = (partition.iter())
            .filter(|(column, value)| {
                parent
                    .get(*column)
                    .is_none_or(|known| known.as_ref() != value.as_ref())
            })
            .map(|(column, value)| {
                self.values.push(value.clone());
                proto::PartitionValue {
                    column: column.clone(),
                    value: Some(proto::ValueRef {
                        index: (self.values.len() - 1) as u32,
                    }),
                }
            })
            .collect();
        (declared, partition)
    }

    /// The partition values of a concat or a wrap at `path`, and those of its children.
    fn children(
        &mut self,
        path: &str,
        partition: &mut Vec<proto::PartitionValue>,
        children: &mut [proto::Node],
        parent: &BTreeMap<String, ArrayRef>,
    ) {
        let (declared, own) = self.declare(path, parent);
        *partition = declared;
        for (index, child) in children.iter_mut().enumerate() {
            self.node(child, &format!("{path}.children[{index}]"), &own);
        }
    }

    fn node(&mut self, node: &mut proto::Node, path: &str, parent: &BTreeMap<String, ArrayRef>) {
        match node.node.as_mut().expect("a valid node has a kind") {
            Node::Plot(plot) => {
                let path = format!("{path}.plot");
                let (declared, partition) = self.declare(&path, parent);
                plot.partition = declared;
                for (i, view) in plot.guide_views.iter_mut().enumerate() {
                    self.node(view, &format!("{path}.guide_views[{i}]"), &partition);
                }
                let mut layer = |coord: &str, index: usize, values: &mut Vec<_>| {
                    *values = self
                        .declare(&format!("{path}.{coord}.layers[{index}]"), &partition)
                        .0;
                };
                match (plot.coord.as_mut()).expect("a valid plot has a coordinate system") {
                    Coord::Cartesian(cartesian) => {
                        for (index, each) in cartesian.layers.iter_mut().enumerate() {
                            layer("cartesian", index, &mut each.partition);
                        }
                    }
                    Coord::Canvas(canvas) => {
                        for (index, each) in canvas.layers.iter_mut().enumerate() {
                            layer("canvas", index, &mut each.partition);
                        }
                    }
                    Coord::Polar(polar) => {
                        for (index, each) in polar.layers.iter_mut().enumerate() {
                            layer("polar", index, &mut each.partition);
                        }
                    }
                    Coord::Geo(geo) => {
                        for (index, each) in geo.layers.iter_mut().enumerate() {
                            layer("geo", index, &mut each.partition);
                        }
                    }
                }
            }
            Node::Text(t) => t.partition = self.declare(&format!("{path}.text"), parent).0,
            Node::Empty(empty) => {
                empty.partition = self.declare(&format!("{path}.empty"), parent).0;
            }
            // A widget leaf declares no partition values: its partition is its ancestors'.
            Node::Widget(_) => {}
            Node::Panel(p) => self.children(
                &format!("{path}.panel"),
                &mut p.partition,
                &mut p.children,
                parent,
            ),
            Node::Overlay(p) => self.children(
                &format!("{path}.overlay"),
                &mut p.partition,
                &mut p.children,
                parent,
            ),
            Node::Flow(p) => self.children(
                &format!("{path}.flow"),
                &mut p.partition,
                &mut p.children,
                parent,
            ),
            Node::Concat(concat) => {
                let path = format!("{path}.concat");
                self.children(&path, &mut concat.partition, &mut concat.children, parent);
            }
            Node::Wrap(wrap) => {
                let path = format!("{path}.wrap");
                self.children(&path, &mut wrap.partition, &mut wrap.children, parent);
            }
        }
    }
}

/// Orders the entries of a keyed list by their keys and keeps one entry for each key. The chart
/// is valid, so entries with one key are equal.
fn by_key<T, K: Ord>(items: &mut Vec<T>, key: impl Fn(&T) -> K) {
    items.sort_by_key(&key);
    items.dedup_by(|a, b| key(a) == key(b));
}

/// Leaves out a message whose fields are all at their defaults, where its comment says that
/// leaving it out means the default of each field.
fn default_to_none<T: Default + PartialEq>(message: &mut Option<T>) {
    if message
        .as_ref()
        .is_some_and(|message| *message == T::default())
    {
        *message = None;
    }
}

fn geo_options(options: &mut proto::Geo) {
    if let Some(sides) = (options.graticule.as_mut())
        .and_then(|graticule| (graticule.labels.as_mut()).and_then(|labels| labels.sides.as_mut()))
    {
        sides.sides.sort_unstable();
        sides.sides.dedup();
    }
}

/// Rewrites each encoding of `mark`.
fn encodings(mark: &mut dyn MarkMessage) {
    for channel in mark.channels() {
        if let Some(encoding) = mark.encoding_mut(*channel) {
            self::encoding(encoding);
        }
    }
}

/// Rewrites an encoding: leaves out the title of an encoding without a scale, which has no axis or
/// legend, and removes the repeated classes of its axis or legend.
fn encoding(encoding: &mut proto::Encoding) {
    if let Some(axis) = encoding.axis.as_mut() {
        distinct(&mut axis.classes);
    }
    if let Some(legend) = encoding.legend.as_mut() {
        distinct(&mut legend.classes);
    }
    if encoding.scale.is_none() {
        encoding.title = None;
    }
}

/// Rewrites the widgets of a plot or of a leaf: distinct classes.
fn widgets(widgets: &mut [proto::Widget]) {
    for widget in widgets {
        distinct(&mut widget.classes);
    }
}

/// Joins the modes with one name into the first, whose labels are equal in a valid chart.
fn modes(modes: &mut Vec<proto::Mode>) {
    let mut joined: Vec<proto::Mode> = Vec::new();
    for mode in std::mem::take(modes) {
        if !joined.iter().any(|known| known.name == mode.name) {
            joined.push(mode);
        }
    }
    *modes = joined;
}

/// Joins the selections with one name, orders them by name, and orders the initial clauses of
/// each by the tree order of their owners, with one clause for each owner and the partition of
/// each clause by column.
fn selections(
    selections: &mut Vec<proto::Selection>,
    owners: &HashMap<Vec<u8>, usize>,
    values: &[ArrayRef],
) {
    let mut joined: Vec<proto::Selection> = Vec::new();
    for selection in std::mem::take(selections) {
        match joined.iter_mut().find(|known| known.name == selection.name) {
            Some(known) => {
                known.initial.extend(selection.initial);
                known.external_owners.extend(selection.external_owners);
            }
            None => joined.push(selection),
        }
    }
    joined.sort_by(|a, b| a.name.cmp(&b.name));
    for selection in &mut joined {
        selection.external_owners.sort();
        selection.external_owners.dedup();
        let mut clauses: Vec<((usize, Vec<u8>), proto::Clause)> = Vec::new();
        for mut clause in std::mem::take(&mut selection.initial) {
            by_key(&mut clause.partition, |value| value.column.clone());
            let owner = Identity {
                id: crate::resolve::Id::Given(clause.owner.clone()),
                partition: (clause.partition.iter())
                    .map(|value| {
                        let index = value.value.as_ref().expect("a valid value is set").index;
                        (value.column.clone(), values[index as usize].clone())
                    })
                    .collect(),
            };
            let position = owners.get(&owner.key()).copied().unwrap_or_else(|| {
                owners.len()
                    + selection
                        .external_owners
                        .binary_search(&clause.owner)
                        .expect("validation checked the external owner")
            });
            let position = (position, owner.key());
            // Clauses of one owner and partition are equal in a valid chart.
            if !clauses.iter().any(|(known, _)| *known == position) {
                clauses.push((position, clause));
            }
        }
        clauses.sort_by(|a, b| a.0.cmp(&b.0));
        selection.initial = clauses.into_iter().map(|(_, clause)| clause).collect();
    }
    *selections = joined;
}

/// The tables that the layers of `message` refer to, one copy of each, in the order of the first
/// layer that refers to each, with the layers' `TableRef`s renumbered, and the stream of each,
/// which is the stream of its first copy. Tables with equal streams are equal.
fn canonical_tables(
    message: &mut proto::Chart,
    tables: &[RecordBatch],
    streams: &[Option<Bytes>],
) -> (Vec<RecordBatch>, Vec<Option<Bytes>>) {
    let mut renumbered: HashMap<u32, u32> = HashMap::new();
    let mut ordered: Vec<(RecordBatch, Option<Bytes>)> = Vec::new();
    if let Some(root) = &mut message.root {
        root.visit_tables_mut(&mut |table| {
            let index = *renumbered.entry(table.index).or_insert_with(|| {
                let batch = &tables[table.index as usize];
                let stream = &streams[table.index as usize];
                let same = |(known, known_stream): &(RecordBatch, Option<Bytes>)| {
                    matches!((known_stream, stream), (Some(a), Some(b)) if a == b)
                        || same_table(known, batch)
                };
                match ordered.iter().position(same) {
                    Some(position) => position as u32,
                    None => {
                        ordered.push((batch.clone(), stream.clone()));
                        (ordered.len() - 1) as u32
                    }
                }
            });
            table.index = index;
        });
    }
    ordered.into_iter().unzip()
}

/// Whether two tables are equal: their schemas, with their metadata, and their columns.
fn same_table(a: &RecordBatch, b: &RecordBatch) -> bool {
    a.schema() == b.schema()
        && a.num_rows() == b.num_rows()
        && (a.columns().iter())
            .zip(b.columns())
            .all(|(a, b)| std::sync::Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref())
}

/// The values that the fields of `message` refer to, in the order that `Chart.values` describes,
/// with the fields renumbered: one value for each field, the values of each type together, the
/// types and the values of each type in the order of the first field that refers to them.
pub(crate) fn canonical_values<M: VisitValues>(
    message: &mut M,
    values: &[ArrayRef],
) -> Vec<ArrayRef> {
    let mut references: Vec<usize> = Vec::new();
    message.visit_values(&mut |value| references.push(value.index as usize));
    let mut types: Vec<&DataType> = Vec::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (position, index) in references.iter().enumerate() {
        let data_type = values[*index].data_type();
        let group = match types.iter().position(|known| *known == data_type) {
            Some(group) => group,
            None => {
                types.push(data_type);
                groups.push(Vec::new());
                groups.len() - 1
            }
        };
        groups[group].push(position);
    }
    let mut renumbered = vec![0; references.len()];
    let mut ordered = Vec::with_capacity(references.len());
    for position in groups.into_iter().flatten() {
        renumbered[position] = ordered.len() as u32;
        ordered.push(values[references[position]].clone());
    }
    let mut position = 0;
    message.visit_values_mut(&mut |value| {
        value.index = renumbered[position];
        position += 1;
    });
    ordered
}

/// Removes each class that an earlier class of `classes` repeats, so a node lists each once.
fn distinct(classes: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    classes.retain(|class| seen.insert(class.clone()));
}
