//! The style tree of a chart, built once for each chart from its resolved models, as
//! the style proposal's table of nodes gives it, with the inline styles of the format's style
//! fields.

use std::collections::HashMap;

use arrow::datatypes::DataType;
use avenger_chart::{
    layer::{CoordKind, LayerRef, MarkMessage},
    proto::{self, encoding, layer_tool, node::Node, plot::Coord, select, tool, widget},
    resolve::{PlotRef, Resolved, ScaleGroup, WidgetSite},
    Chart, FitKind,
};
use avenger_style::{Element, NodeId, StyleTree};

use crate::{
    polar::Sector,
    variants::{Variant, Variants},
    EvalWarning,
};

use super::{
    guide_kind, inline,
    inline::{
        AxisNodes, ColorbarNodes, FacetNodes, GraticuleNodes, LegendNodes, Styled, WidgetNodes,
    },
    scale_type, GuideKind,
};

/// The nodes of a guide and its parts.
#[derive(Clone, Debug)]
pub(crate) enum GuideNodes {
    Axis(AxisNodes),
    PolarAxis(AxisNodes),
    Legend(LegendNodes),
    Colorbar(ColorbarNodes),
}

/// The style element of a plot or composition, its title and its supporting nodes.
#[derive(Clone, Debug)]
pub(crate) struct NodeNodes {
    pub(crate) listbox: Option<Box<crate::listbox::Parts>>,
    pub(crate) plot: NodeId,
    pub(crate) title: Option<NodeId>,
    pub(crate) subtitle: Option<NodeId>,
    /// The sphere of a geo plot that draws one.
    #[cfg_attr(not(feature = "geo"), allow(dead_code))]
    pub(crate) sphere: Option<NodeId>,
    /// The graticule of a geo plot that has one.
    #[cfg_attr(not(feature = "geo"), allow(dead_code))]
    pub(crate) graticule: Option<GraticuleNodes>,
}

/// A tool occurrence and the local layer indices that contribute to it.
#[derive(Clone, Debug)]
pub(crate) struct ToolNode {
    pub definition: crate::FocusDefinition,
    pub owner: avenger_chart::resolve::Occurrence,
    pub chain: Vec<NodeId>,
    pub focus: proto::Focus,
    pub activation_keys: Vec<String>,
    pub layers: Vec<usize>,
}

/// The nodes of the style tree that stand for the parts of a chart.
#[derive(Clone, Debug)]
pub(crate) struct StyleNodes {
    /// Direct layout items and standalone boxes that can paint a background, by path.
    pub(crate) items: HashMap<String, NodeId>,
    /// The root `chart`.
    pub(crate) chart: NodeId,
    /// The nodes of each plot, concat, and wrap, by its path, such as `root.concat` or
    /// `root.concat.children[1].plot`.
    pub(crate) nodes: HashMap<String, NodeNodes>,
    /// The drawing rectangle of each coordinate plot, in the order of `Tree::plots`.
    pub(crate) plot_areas: Vec<NodeId>,
    /// The `attribution` of each plot that has one, in the order of `Tree::plots`.
    pub(crate) attributions: Vec<Option<NodeId>>,
    /// The `mark` of each layer, in the order of `Tree::layers`.
    pub(crate) marks: Vec<NodeId>,
    /// Enclosing tools of each layer, outermost first. Shared by their marks.
    pub(crate) tools: Vec<Vec<NodeId>>,
    /// Each plot's unique tool instances, with their enclosing tool nodes.
    pub(crate) tool_keys: Vec<Vec<ToolNode>>,
    /// The variants of the `mark` of each layer, in the order of `Tree::layers`: an `other` where
    /// its encodings read a column of lumps, which styles the rows of the Other group, and a
    /// `null` where an encoding of a categorical scale reads a NULL category, which styles its
    /// rows.
    pub(crate) variants: Vec<Variants>,
    /// The `scale` of each scale group, in the order of `Resolved::scales`.
    pub(crate) scales: Vec<NodeId>,
    /// The nodes of each scale group's guide, or `None` for a group without a guide.
    pub(crate) guides: Vec<Option<GuideNodes>>,
    /// The `facet` of each concat or wrap with a facet that shows, by the path of the concat or
    /// the wrap.
    pub(crate) facets: HashMap<String, FacetNodes>,
    /// The nodes of each widget, in the order of `Resolved::widgets`: its `widget` and the parts
    /// that its kind draws. A widget belongs to its plot, its composition or the root chart.
    pub(crate) widgets: Vec<WidgetNodes>,
}

impl StyleNodes {
    /// The nodes of the plot at `path`.
    pub(crate) fn plot(&self, path: &str) -> &NodeNodes {
        &self.nodes[path]
    }
}

/// The path of the innermost plot, concat, or wrap of `nodes` at or above `path`.
pub(crate) fn owner_path<'a, T>(nodes: &HashMap<String, T>, path: &'a str) -> &'a str {
    let mut end = path.len();
    loop {
        let candidate = &path[..end];
        if nodes.contains_key(candidate) {
            return candidate;
        }
        end = candidate
            .rfind('.')
            .expect("a path is below the root's node");
    }
}

/// The style tree of `chart`, whose plots are Cartesian or polar, with its nodes and a warning for each
/// style field whose text is not a value of its property. `kinds` holds the kind of fit of each
/// scale group, by its position in `Resolved::scales`.
pub(crate) fn build(
    chart: &Chart,
    resolved: &Resolved,
    kinds: &[FitKind],
) -> (StyleTree, StyleNodes, Vec<EvalWarning>) {
    let mut tree = Styled {
        tree: StyleTree::new(Element::Chart),
        warnings: Vec::new(),
    };
    let chart_node = tree.root();
    inline::chart(&mut tree, chart_node, chart.message());

    let mut items = HashMap::new();
    let mut nodes = HashMap::new();
    let mut facets = HashMap::new();
    composition(
        &mut tree,
        chart_node,
        chart.root(),
        "root",
        resolved,
        kinds,
        &mut nodes,
        &mut facets,
        &mut items,
    );

    // The scale groups that fit categories with a NULL category, and the layers of their members.
    let nulls: Vec<bool> = (resolved.scales.iter().zip(kinds))
        .map(|(group, kind)| *kind == FitKind::Categories && holds_null(resolved, group))
        .collect();
    let null_layers: Vec<usize> = (resolved.scales.iter().zip(&nulls))
        .filter(|(_, null)| **null)
        .flat_map(|(group, _)| group.members.iter().map(|member| member.layer))
        .collect();
    let mut marks = Vec::with_capacity(resolved.tree.layers.len());
    let mut tools = Vec::with_capacity(resolved.tree.layers.len());
    let mut tool_keys = vec![vec![]; resolved.tree.plots.len()];
    let mut variants = Vec::with_capacity(resolved.tree.layers.len());
    // Tool scopes enclose their marks inside the plot. Components already enclose the plot.
    let mut scope_nodes = HashMap::new();
    for (index, layer) in resolved.tree.layers.iter().enumerate() {
        let plot = &resolved.tree.plots[layer.plot];
        let plot_node = nodes[&plot.path].plot;
        let mut ancestors = Vec::new();
        let mut parent = plot_node;
        let scopes = layer.layer.scopes();
        for (depth, scope) in scopes.iter().enumerate() {
            let (node, tool) = *scope_nodes
                .entry((parent, scope.id.as_str()))
                .or_insert_with(|| {
                    let node = tree.add(parent, Element::Tool);
                    identify_scope(&mut tree, node, scope);
                    let path = plot.components.iter().copied().chain(&scopes[..=depth]);
                    let owner = avenger_chart::resolve::Occurrence::of(path, &plot.partition);
                    let chain = ancestors.iter().copied().chain([node]).collect();
                    let tool = tool_keys[layer.plot].len();
                    tool_keys[layer.plot].push(ToolNode {
                        definition: crate::FocusDefinition::Tool(
                            scope.module.clone(),
                            scope.type_name.clone(),
                        ),
                        owner,
                        chain,
                        focus: scope.focus(),
                        activation_keys: scope.activation_keys.clone(),
                        layers: Vec::new(),
                    });
                    (node, tool)
                });
            tool_keys[layer.plot][tool]
                .layers
                .push(index - plot.layers.start);
            parent = node;
            ancestors.push(parent);
        }
        tools.push(ancestors);
        let node = tree.add(parent, Element::Mark);
        tree.set_attribute_forms(node, "type", layer.mark.name(), prefixed_name(layer.mark));
        identify(&mut tree, node, layer.layer.id(), layer.layer.classes());
        role(&mut tree, node, layer.layer.role());
        if !layer.roles.is_empty() {
            tree.set_attribute(node, "roles", layer.roles.join(" "));
        }
        match layer.layer {
            LayerRef::Canvas(canvas) => {
                inline::canvas_mark(
                    &mut tree,
                    node,
                    canvas.mark.as_ref().expect("a valid layer has a mark"),
                );
            }
            LayerRef::Cartesian(cartesian) => {
                let mark = cartesian.mark.as_ref().expect("a valid layer has a mark");
                inline::mark(&mut tree, node, mark);
            }
            LayerRef::Polar(polar) => {
                let mark = polar.mark.as_ref().expect("a valid layer has a mark");
                inline::polar_mark(&mut tree, node, mark);
            }
            LayerRef::Geo(geo) => {
                let mark = geo.mark.as_ref().expect("a valid layer has a mark");
                inline::geo_mark(&mut tree, node, mark);
            }
        }
        marks.push(node);
        let reads_lumps = layer
            .mark
            .encodings()
            .any(|(_, encoding)| match &encoding.kind {
                // A lump is never a direct field, so only scaled fields read lumps.
                Some(encoding::Kind::ScaledField(name)) => (layer.table.column_by_name(name))
                    .is_some_and(|column| avenger_chart::lump::is_lump(column.data_type())),
                _ => false,
            });
        variants.push(Variants {
            other: reads_lumps.then(|| tree.add(node, Element::Other)),
            null: null_layers
                .contains(&index)
                .then(|| tree.add(node, Element::Null)),
        });
    }

    let mut scales = Vec::with_capacity(resolved.scales.len());
    for (group, kind) in resolved.scales.iter().zip(kinds) {
        let owner = nodes[owner_path(&nodes, &group.owner)].plot;
        let node = tree.add(owner, Element::Scale);
        let type_name = scale_type(&group.spec);
        tree.set_attribute(node, "type", type_name);
        tree.set_attribute(node, "channel", group.channel.field_name());
        tree.set_attribute(node, "kind", scale_kind(chart, resolved, group, *kind));
        let [kinds, functions] = mark_names(resolved, group);
        tree.set_attribute_forms(node, "marks", kinds, functions);
        inline::scale(&mut tree, node, &group.spec, chart);
        scales.push(node);
    }

    let mut guides = Vec::with_capacity(resolved.scales.len());
    for ((group, kind), null) in resolved.scales.iter().zip(kinds).zip(&nulls) {
        let owner = nodes[owner_path(&nodes, &group.owner)].plot;
        guides.push(guide_nodes(
            &mut tree, owner, chart, resolved, group, *kind, *null,
        ));
    }

    let mut attributions = Vec::with_capacity(resolved.tree.plots.len());
    for plot_ref in &resolved.tree.plots {
        let plot_node = nodes[&plot_ref.path].plot;
        attributions.push(plot_ref.plot.attribution.as_ref().map(|attribution| {
            let node = tree.add(plot_node, Element::Attribution);
            inline::attribution(&mut tree, node, attribution);
            node
        }));
        store_marks(&mut tree, plot_node, resolved, plot_ref);
    }

    // Add each widget and its parts under the element that owns the control.
    let mut widgets = Vec::with_capacity(resolved.widgets.len());
    for group in &resolved.widgets {
        let parent = match group.members[0].site {
            WidgetSite::Plot(_) => nodes[owner_path(&nodes, &group.owner)].plot,
            // The leaf of a chart whose root is a leaf has no node above it but the root
            // `chart`.
            WidgetSite::Leaf(leaf) => match resolved.tree.leaves[leaf].path.as_str() {
                "root.widget" => chart_node,
                path => nodes[owner_path(&nodes, path)].plot,
            },
        };
        let existing = match group.members[0].site {
            WidgetSite::Leaf(i) => {
                let path = &resolved.tree.leaves[i].path;
                let id = items.get(path).copied();
                // Only a layout item delegates its constraints to the parent.
                if !matches!(
                    tree.node(parent).element,
                    Element::Layout | Element::Component
                ) {
                    items.remove(path);
                }
                id
            }
            site @ WidgetSite::Plot(_) => {
                items.remove(&resolved.tree.widget_path(site, group.members[0].index))
            }
        };
        let node = existing.unwrap_or_else(|| tree.add(parent, Element::Widget));
        if let Some(kind) = &group.widget.kind {
            tree.set_attribute(node, "type", kind.field_name());
        }
        identify(&mut tree, node, &group.widget.id, &group.widget.classes);
        if matches!(group.members[0].site, WidgetSite::Plot(_)) {
            tree.set_attribute(node, "guide", "true");
        }
        let widget = widget_nodes(&mut tree, node, group.widget.kind.as_ref());
        if let Some(item) = &group.item {
            inline::item(&mut tree, node, item);
        }
        inline::widget(&mut tree, &widget, &group.widget);
        widgets.push(widget);
    }

    // Append the area after the other parts to preserve their sibling positions.
    // Tree::plots includes guide plots and excludes composition containers.
    let plot_areas = resolved
        .tree
        .plots
        .iter()
        .map(|plot| {
            let area = tree.add(nodes[&plot.path].plot, Element::PlotArea);
            inline::plot_area(&mut tree, area, plot.plot);
            area
        })
        .collect();

    let nodes = StyleNodes {
        items,
        chart: chart_node,
        plot_areas,
        nodes,
        attributions,
        marks,
        tools,
        tool_keys,
        variants,
        scales,
        guides,
        facets,
        widgets,
    };
    (tree.tree, nodes, tree.warnings)
}

/// Sets the attributes of `plot_node`, the node of `plot` at `path`: its
/// type, its id, its classes, its role, and the position channels whose scales are discrete.
fn plot_attributes(
    tree: &mut Styled,
    plot_node: NodeId,
    plot: &proto::Plot,
    path: &str,
    resolved: &Resolved,
    kinds: &[FitKind],
) {
    let coord = CoordKind::of(plot).expect("a valid plot has a coordinate system");
    tree.set_attribute(plot_node, "type", coord.field());
    identify(tree, plot_node, &plot.id, &plot.classes);
    role(tree, plot_node, &plot.role);
    let plot_index = (resolved.tree.plots.iter())
        .position(|plot_ref| plot_ref.path == path)
        .expect("the tree has every plot");
    // Wrappers do not turn a lone plot into a multi-view dashboard.
    let mut parent = tree.parent(plot_node);
    while let Some(id) = parent.filter(|id| tree.node(*id).element == Element::Component) {
        if tree.node(id).attribute("guide").is_some() {
            tree.set_attribute(plot_node, "hosted-root", "true");
            break;
        }
        parent = tree.parent(id);
    }
    if parent.is_some_and(|id| tree.node(id).element == Element::Chart && tree.parent(id).is_none())
    {
        tree.set_attribute(plot_node, "standalone", "true");
    }
    let discrete: Vec<&str> = (resolved.scales.iter().zip(kinds))
        .filter(|(group, kind)| {
            group.is_position()
                && **kind == FitKind::Categories
                && (group.members.iter())
                    .any(|member| resolved.tree.layers[member.layer].plot == plot_index)
        })
        .map(|(group, _)| group.channel.field_name())
        .collect();
    if !discrete.is_empty() {
        tree.set_attribute(plot_node, "discrete", discrete.join(" "));
    }
}

fn identify_scope(tree: &mut StyleTree, node: NodeId, scope: &proto::Scope) {
    identify(tree, node, &scope.id, &scope.classes);
    if !scope.type_name.is_empty() {
        tree.set_attribute(node, "type", &scope.type_name);
    }
    if let Some(module) = &scope.module {
        tree.set_attribute(node, "module", module);
    }
}

fn guide_attribute(tree: &mut Styled, plot_node: NodeId, guide: &proto::Guide) {
    tree.set_attribute(plot_node, "guide", "true");
    inline::keyword(
        tree,
        plot_node,
        avenger_style::Property::Orient,
        inline::side(guide.orient),
    );
    if let Some(item) = &guide.item {
        inline::item(tree, plot_node, item);
    }
}

/// Add the element for this node and recurse into its children. Only layout
/// items skip the intermediate chart wrapper.
#[allow(clippy::too_many_arguments)]
fn composition(
    tree: &mut Styled,
    chart_node: NodeId,
    node: &proto::Node,
    path: &str,
    resolved: &Resolved,
    kinds: &[FitKind],
    nodes: &mut HashMap<String, NodeNodes>,
    facets: &mut HashMap<String, FacetNodes>,
    items: &mut HashMap<String, NodeId>,
) {
    let kind = node.node.as_ref().expect("a valid node has a kind");
    let (path, element, title, children, facet) = match kind {
        Node::Component(c) => (
            format!("{path}.component"),
            Element::Component,
            None,
            &c.children[..],
            None,
        ),
        Node::Plot(plot) => (
            format!("{path}.plot"),
            Element::Plot,
            plot.title.as_ref(),
            &[][..],
            None,
        ),
        Node::Concat(concat) => (
            format!("{path}.concat"),
            match (concat.direction(), concat.facet.is_some()) {
                (proto::Direction::Row, false) => Element::HConcat,
                (proto::Direction::Column, false) => Element::VConcat,
                (proto::Direction::Row, true) => Element::FacetColumn,
                (proto::Direction::Column, true) => Element::FacetRow,
                (proto::Direction::Unspecified, _) => unreachable!("validated concat direction"),
            },
            concat.title.as_ref(),
            &concat.children[..],
            concat.facet.as_ref(),
        ),
        Node::Wrap(wrap) => (
            format!("{path}.wrap"),
            if wrap.facet.is_some() {
                Element::FacetWrap
            } else {
                Element::Wrap
            },
            wrap.title.as_ref(),
            &wrap.children[..],
            wrap.facet.as_ref(),
        ),
        Node::Layout(p) => (
            format!("{path}.layout"),
            Element::Layout,
            None,
            &p.children[..],
            None,
        ),
        Node::Text(_) => (
            format!("{path}.text"),
            Element::TextBox,
            None,
            &[][..],
            None,
        ),
        // An empty cell has no nodes, and a widget leaf has its `widget`, which the build adds.
        Node::Empty(_) | Node::Widget(_) => return,
    };
    // A direct item owns its title. Elsewhere the chart owns both title and plot.
    let direct = matches!(
        tree.node(chart_node).element,
        Element::Layout | Element::Component | Element::Plot
    )
    .then(|| tree.add(chart_node, element));
    let (title_node, subtitle_node) = match title {
        Some(title) => {
            let title_node = tree.add(direct.unwrap_or(chart_node), Element::Title);
            let subtitle_node = (title.subtitle.as_ref())
                .filter(|subtitle| !subtitle.text.is_empty())
                .map(|_| tree.add(title_node, Element::Subtitle));
            inline::title(tree, title_node, subtitle_node, title);
            (Some(title_node), subtitle_node)
        }
        None => (None, None),
    };
    let plot_node = direct.unwrap_or_else(|| tree.add(chart_node, element));
    if matches!(kind, Node::Component(_) | Node::Layout(_) | Node::Text(_)) {
        items.insert(path.clone(), plot_node);
    }
    let (mut sphere, mut graticule) = (None, None);
    match kind {
        Node::Component(c) => identify_scope(tree, plot_node, c.scope.as_ref().unwrap()),
        Node::Plot(plot) => {
            plot_attributes(tree, plot_node, plot, &path, resolved, kinds);
            if let Some(Coord::Geo(geo)) = &plot.coord {
                (sphere, graticule) = geo_plot(tree, plot_node, geo);
            }
        }
        Node::Concat(concat) => {
            identify(tree, plot_node, &concat.id, &concat.classes);
            role(tree, plot_node, &concat.role);
            inline::concat(tree, plot_node, concat);
        }
        Node::Wrap(wrap) => {
            identify(tree, plot_node, &wrap.id, &wrap.classes);
            role(tree, plot_node, &wrap.role);
            inline::wrap(tree, plot_node, wrap);
        }
        Node::Layout(p) => {
            identify(tree, plot_node, &p.id, &p.classes);
            role(tree, plot_node, &p.role);
            if p.action.as_ref().is_some_and(|a| a.disabled)
                || p.select_list()
                    .and_then(|l| l.listbox.as_ref())
                    .is_some_and(|m| m.disabled || m.options.iter().all(|r| r.disabled))
            {
                tree.set_attribute(plot_node, "disabled", "");
            }
            inline::layout(tree, plot_node, p);
        }
        Node::Text(p) => {
            identify(tree, plot_node, &p.id, &p.classes);
            role(tree, plot_node, &p.role);
            inline::text_box(tree, plot_node, p);
        }
        Node::Empty(_) | Node::Widget(_) => {
            unreachable!("an empty node and a widget leaf have no nodes here")
        }
    }
    if let Some(facet) = facet.filter(|facet| facet.display != Some(false)) {
        let facet_node = tree.add(plot_node, Element::Facet);
        let facet_type = match element {
            Element::FacetWrap => "wrap",
            Element::FacetRow => "row",
            Element::FacetColumn => "column",
            _ => unreachable!("only facet compositions have a header"),
        };
        tree.set_attribute(facet_node, "type", facet_type);
        identify(tree, facet_node, &facet.id, &facet.classes);
        let facet_nodes = FacetNodes {
            facet: facet_node,
            title: tree.add(facet_node, Element::Title),
            label: tree.add(facet_node, Element::Label),
            tick: tree.add(facet_node, Element::Tick),
            rule: tree.add(facet_node, Element::Rule),
        };
        inline::facet(tree, &facet_nodes, facet);
        facets.insert(path.clone(), facet_nodes);
    }
    // Occurrence styles override the view's own declarations per property.
    if let Some(guide) = &node.guide {
        guide_attribute(tree, plot_node, guide);
    }
    nodes.insert(
        path.clone(),
        NodeNodes {
            listbox: match kind {
                Node::Layout(l) => l
                    .listbox
                    .as_ref()
                    .map(|menu| Box::new(crate::listbox::Parts::build(tree, plot_node, menu))),
                _ => None,
            },
            plot: plot_node,
            title: title_node,
            subtitle: subtitle_node,
            sphere,
            graticule,
        },
    );
    if let Node::Plot(plot) = kind {
        for (index, view) in plot.controls.iter().enumerate() {
            let slot = format!("{path}.controls[{index}]");
            if let Some(Node::Widget(_)) = &view.node {
                if resolved
                    .widgets
                    .iter()
                    .any(|g| g.owner == path && g.members.iter().any(|m| m.index == index))
                {
                    items.insert(slot, tree.add(plot_node, Element::Widget));
                }
            } else {
                composition(
                    tree, plot_node, view, &slot, resolved, kinds, nodes, facets, items,
                );
            }
        }
    }
    for (index, child) in children.iter().enumerate() {
        let slot = format!("{path}.children[{index}]");
        if matches!(kind, Node::Layout(_) | Node::Component(_)) {
            let child_path = crate::guides::node_path(child, &slot);
            let id = match child.node {
                Some(Node::Empty(_)) => tree.add(plot_node, Element::Empty),
                Some(Node::Widget(_)) => tree.add(plot_node, Element::Widget),
                _ => {
                    composition(
                        tree, plot_node, child, &slot, resolved, kinds, nodes, facets, items,
                    );
                    nodes[&child_path].plot
                }
            };
            if index == 1 && matches!(kind,Node::Layout(p) if p.select_list().is_some()) {
                // Only an explicit select popup lends its trigger to the list.
                let list = nodes
                    .get_mut(&child_path)
                    .unwrap()
                    .listbox
                    .as_mut()
                    .unwrap();
                list.trigger = plot_node;
            }
            if let Some(item) = &child.item {
                inline::item(tree, id, item);
            }
            items.insert(child_path, id);
        } else if matches!(child.node, Some(Node::Widget(_))) {
            items.insert(
                crate::guides::node_path(child, &slot),
                tree.add(plot_node, Element::Widget),
            );
        } else if !matches!(child.node, Some(Node::Empty(_))) {
            let chart = tree.add(plot_node, Element::Chart);
            composition(
                tree, chart, child, &slot, resolved, kinds, nodes, facets, items,
            );
        }
    }
}

/// The nodes of the parts that a widget of `kind` draws under its `widget`: a title for every kind,
/// the labels of the items of a radio group, a check box list, and a mode widget of a group, and
/// the rail, the thumbs, and the readout of the sliders.
fn widget_nodes(tree: &mut Styled, widget: NodeId, kind: Option<&widget::Kind>) -> WidgetNodes {
    let mut nodes = WidgetNodes {
        widget,
        title: tree.add(widget, Element::Title),
        label: None,
        rail: None,
        thumb: None,
        readout: None,
    };
    match kind {
        Some(widget::Kind::Slider(_) | widget::Kind::RangeSlider(_)) => {
            nodes.rail = Some(tree.add(widget, Element::Rail));
            nodes.thumb = Some(tree.add(widget, Element::Thumb));
            nodes.readout = Some(tree.add(widget, Element::Readout));
        }
        Some(widget::Kind::Radio(_) | widget::Kind::Checkboxes(_)) => {
            nodes.label = Some(tree.add(widget, Element::Label));
        }
        Some(widget::Kind::Mode(mode)) => {
            if let Some(proto::mode_widget::Modes::Group(_)) = mode.modes {
                nodes.label = Some(tree.add(widget, Element::Label));
            }
        }
        Some(widget::Kind::TextInput(_)) | None => {}
    }
    nodes
}

/// The `projection` of the `plot[type=geo]` of a geo plot, and the nodes of its sphere and of its
/// graticule, with their inline styles, when it draws them.
fn geo_plot(
    tree: &mut Styled,
    plot_node: NodeId,
    plot: &proto::GeoPlot,
) -> (Option<NodeId>, Option<GraticuleNodes>) {
    let Some(spec) = plot.options.as_ref() else {
        return (None, None);
    };
    if let Some(name) = spec.projection.as_ref().and_then(projection_name) {
        tree.set_attribute(plot_node, "projection", name);
    }
    let sphere = crate::geo::draws_sphere(spec).then(|| {
        let node = tree.add(plot_node, Element::Sphere);
        inline::sphere(tree, node, spec);
        node
    });
    let graticule = crate::geo::graticule(spec).map(|graticule| {
        let graticule_node = tree.add(plot_node, Element::Graticule);
        let nodes = GraticuleNodes {
            grid: tree.add(graticule_node, Element::Grid),
            label: tree.add(graticule_node, Element::Label),
        };
        inline::graticule(tree, &nodes, graticule);
        nodes
    });
    (sphere, graticule)
}

/// The name of a projection: its type in lowercase without the prefix, such as `equal_earth` or
/// `identity`, or the name of a custom projection.
pub(crate) fn projection_name(projection: &proto::Projection) -> Option<String> {
    match projection.r#type.as_ref()? {
        proto::projection::Type::Builtin(builtin) => {
            let name = proto::ProjectionType::try_from(*builtin)
                .ok()?
                .as_str_name();
            Some(name.strip_prefix("PROJECTION_TYPE_")?.to_lowercase())
        }
        proto::projection::Type::Custom(custom) => Some(custom.name.clone()),
    }
}

/// The nodes of the guide of `group` under `owner`, the `plot` of the node that owns it.
#[allow(clippy::too_many_arguments)]
fn guide_nodes(
    tree: &mut Styled,
    owner: NodeId,
    chart: &Chart,
    resolved: &Resolved,
    group: &ScaleGroup,
    kind: FitKind,
    null: bool,
) -> Option<GuideNodes> {
    let plot = &resolved.tree.plots[resolved.tree.layers[group.lead().layer].plot];
    if plot.host.is_some() && group.axis.is_none() && group.legend.is_none() {
        return None;
    }
    let attributes = |tree: &mut StyleTree, node: NodeId| {
        tree.set_attribute(node, "channel", group.channel.field_name());
        tree.set_attribute(node, "scale", scale_type(&group.spec));
        tree.set_attribute(node, "kind", scale_kind(chart, resolved, group, kind));
    };
    let lumps =
        (values_type(chart, resolved, group).as_ref()).is_some_and(avenger_chart::lump::is_lump);
    // The label of the Other group of a lump is the `other` variant of the guide's `label`, and
    // the label of the NULL category its `null` variant.
    let other = |tree: &mut Styled, label: NodeId| Variants {
        other: lumps.then(|| tree.add(label, Element::Other)),
        null: null.then(|| tree.add(label, Element::Null)),
    };
    match guide_kind(group, kind)? {
        GuideKind::PolarAxis => {
            let axis = tree.add(owner, Element::Axis);
            attributes(tree, axis);
            let title = tree.add(axis, Element::Title);
            let label = tree.add(axis, Element::Label);
            let nodes = AxisNodes {
                axis,
                title,
                label,
                variants: other(tree, label),
                tick: tree.add(axis, Element::Tick),
                rule: tree.add(axis, Element::Rule),
                grid: tree.add(axis, Element::Grid),
                levels: Vec::new(),
            };
            if let Some(message) = &group.axis {
                identify(tree, axis, &message.id, &message.classes);
                let plot = resolved.tree.layers[group.lead().layer].plot;
                let start = (Sector::of_plot(resolved.tree.plots[plot].plot))
                    .map_or(0.0, |sector| sector.start());
                inline::polar_axis(tree, &nodes, message, start);
            }
            Some(GuideNodes::PolarAxis(nodes))
        }
        GuideKind::Axis => {
            let axis = tree.add(owner, Element::Axis);
            attributes(tree, axis);
            let title = tree.add(axis, Element::Title);
            let label = tree.add(axis, Element::Label);
            let nodes = AxisNodes {
                axis,
                title,
                label,
                variants: other(tree, label),
                tick: tree.add(axis, Element::Tick),
                rule: tree.add(axis, Element::Rule),
                grid: tree.add(axis, Element::Grid),
                levels: (0..nested_levels(chart, resolved, group))
                    .map(|_| {
                        let level = tree.add(axis, Element::Level);
                        (level, tree.add(level, Element::Label))
                    })
                    .collect(),
            };
            if let Some(message) = &group.axis {
                identify(tree, axis, &message.id, &message.classes);
                inline::axis(tree, &nodes, message);
            }
            Some(GuideNodes::Axis(nodes))
        }
        GuideKind::Legend => {
            let legend = tree.add(owner, Element::Legend);
            tree.set_attribute(legend, "type", "symbol");
            attributes(tree, legend);
            let title = tree.add(legend, Element::Title);
            let swatch = tree.add(legend, Element::Swatch);
            let label = tree.add(legend, Element::Label);
            let nodes = LegendNodes {
                legend,
                title,
                swatch,
                label,
                variants: other(tree, label),
            };
            if let Some(message) = &group.legend {
                identify(tree, legend, &message.id, &message.classes);
                inline::legend(tree, &nodes, message);
            }
            Some(GuideNodes::Legend(nodes))
        }
        GuideKind::Colorbar => {
            let legend = tree.add(owner, Element::Legend);
            tree.set_attribute(legend, "type", "colorbar");
            attributes(tree, legend);
            let nodes = ColorbarNodes {
                legend,
                title: tree.add(legend, Element::Title),
                ramp: tree.add(legend, Element::Ramp),
                label: tree.add(legend, Element::Label),
                tick: tree.add(legend, Element::Tick),
                rule: tree.add(legend, Element::Rule),
            };
            if let Some(message) = &group.legend {
                identify(tree, legend, &message.id, &message.classes);
                inline::colorbar(tree, &nodes, message);
            }
            Some(GuideNodes::Colorbar(nodes))
        }
    }
}

/// A `mark[store]` under `plot_node` for each `Select` tool of the plot and its layers with a box,
/// which a select without a form also draws, or a lasso, for the mark of its selection's store,
/// which the app draws.
fn store_marks(tree: &mut Styled, plot_node: NodeId, resolved: &Resolved, plot_ref: &PlotRef) {
    let layer_selects = (resolved.tree.layers[plot_ref.layers.clone()].iter())
        .flat_map(|layer| layer.layer.tools())
        .filter_map(|tool| match &tool.kind {
            Some(layer_tool::Kind::Select(select)) => Some(select),
            _ => None,
        });
    let selects = (plot_ref.plot.tools.iter())
        .filter_map(|tool| match &tool.kind {
            Some(tool::Kind::Select(select)) => Some(select),
            _ => None,
        })
        .chain(layer_selects);
    for select in selects {
        let mark = match select.r#type {
            // A select without a form is an interval on the plot's positional channels.
            Some(select::Type::Interval(_)) | None => "rect",
            Some(select::Type::Lasso(_)) => "path",
            _ => continue,
        };
        let node = tree.add(plot_node, Element::Mark);
        tree.set_attribute_forms(node, "type", mark, mark);
        tree.set_attribute(node, "store", select.selection.clone());
    }
}

/// Sets the attribute `role` of a plot, a concat, or a wrap that has a role.
fn role(tree: &mut StyleTree, node: NodeId, role: &str) {
    if !role.is_empty() {
        tree.set_attribute(node, "role", role);
    }
}

/// Sets the id and the classes of a node from the format.
fn identify(tree: &mut StyleTree, node: NodeId, id: &str, classes: &[String]) {
    if !id.is_empty() {
        tree.set_id(node, id);
    }
    for class in classes {
        tree.add_class(node, class.clone());
    }
}

/// The prefixed name of a mark: its kind with the prefix of its coordinate system, such as
/// `polar_bar`, and a Cartesian mark's kind as it is.
fn prefixed_name(mark: &dyn MarkMessage) -> String {
    match mark.kind() {
        CoordKind::Cartesian => mark.name().to_string(),
        kind => format!("{}_{}", kind.field(), mark.name()),
    }
}

/// The kinds and the prefixed names of the marks of the layers of a scale group whose values
/// take part in its domain, each once, in tree order, separated by spaces.
fn mark_names(resolved: &Resolved, group: &ScaleGroup) -> [String; 2] {
    let mut kinds: Vec<&str> = Vec::new();
    let mut prefixed: Vec<String> = Vec::new();
    for member in group.members.iter().filter(|member| member.fits) {
        let mark = resolved.tree.layers[member.layer].mark;
        if !kinds.contains(&mark.name()) {
            kinds.push(mark.name());
        }
        let name = prefixed_name(mark);
        if !prefixed.contains(&name) {
            prefixed.push(name);
        }
    }
    [kinds.join(" "), prefixed.join(" ")]
}

/// The Arrow type of the values that a scale group maps: of its lead member's scaled column or
/// scaled constant, or of its explicit domain.
pub(crate) fn values_type(
    chart: &Chart,
    resolved: &Resolved,
    group: &ScaleGroup,
) -> Option<DataType> {
    let member = group.lead();
    let layer = &resolved.tree.layers[member.layer];
    let from_encoding = match layer.mark.encoding(member.channel)?.kind.as_ref()? {
        encoding::Kind::ScaledField(name) => Some(avenger_chart::span::values_type(
            layer.table.column_by_name(name)?.data_type(),
        )),
        encoding::Kind::ScaledValue(value) => Some(chart.value(value).data_type().clone()),
        encoding::Kind::DirectField(_) | encoding::Kind::DirectValue(_) => None,
    };
    from_encoding.or_else(|| match group.spec.domain.as_ref()? {
        proto::scale::Domain::Explicit(values) => {
            Some(chart.list_elements(values).data_type().clone())
        }
        _ => None,
    })
}

/// Whether a member of `group` reads a NULL category: a NULL value of a column that is not a
/// struct, or the NULL category of a column of lumps.
fn holds_null(resolved: &Resolved, group: &ScaleGroup) -> bool {
    group
        .members
        .iter()
        .filter(|member| member.fits)
        .any(|member| {
            let layer = &resolved.tree.layers[member.layer];
            let Some(encoding::Kind::ScaledField(name)) = layer
                .mark
                .encoding(member.channel)
                .and_then(|e| e.kind.as_ref())
            else {
                return false;
            };
            (layer.table.column_by_name(name)).is_some_and(|column| {
                let keys = avenger_chart::lump::keys(column).unwrap_or_else(|| column.clone());
                Variant::Null.holds(&keys)
            })
        })
}

/// The `kind` of a scale: `sequential` for a continuous scale, and for a discrete scale, its own
/// kind, or `categorical` over strings, booleans, dictionaries of strings, and lumps, and
/// `ordinal` over other values.
fn scale_kind(
    chart: &Chart,
    resolved: &Resolved,
    group: &ScaleGroup,
    kind: FitKind,
) -> &'static str {
    use proto::scale::Type;
    if kind != FitKind::Categories {
        return match pins_middle(&group.spec) {
            true => "diverging",
            false => "sequential",
        };
    }
    let kind = match &group.spec.r#type {
        Some(Type::Band(band)) => band.kind,
        Some(Type::Point(point)) => point.kind,
        Some(Type::NestedBand(nested)) => nested.kind,
        Some(Type::Ordinal(ordinal)) => ordinal.kind,
        _ => 0,
    };
    match proto::ScaleKind::try_from(kind).unwrap_or_default() {
        proto::ScaleKind::Categorical => return "categorical",
        proto::ScaleKind::Ordinal => return "ordinal",
        proto::ScaleKind::Unspecified => {}
    }
    let data_type = values_type(chart, resolved, group);
    // The kept categories of a lump follow their weights, not their values, so they are
    // categories whatever their type.
    if (data_type.as_ref()).is_some_and(avenger_chart::lump::is_lump) {
        return "categorical";
    }
    let values = data_type.as_ref().map(plain_type);
    match values {
        Some(DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View | DataType::Boolean)
        | None => "categorical",
        Some(_) => "ordinal",
    }
}

/// Whether the fit of `spec`'s domain, or of its selection domain's fallback, pins its middle, as
/// a diverging scale's fit does. A valid spec pins only a domain that the renderer fits.
fn pins_middle(spec: &proto::Scale) -> bool {
    (spec.pin.as_ref()).is_some_and(|pin| pin.position() == proto::PinPosition::Mid)
}

/// The type of the values of `data_type`, without a dictionary.
fn plain_type(data_type: &DataType) -> DataType {
    match data_type {
        DataType::Dictionary(_, values) => values.as_ref().clone(),
        other => other.clone(),
    }
}

/// The number of the levels of a nested band scale's axis: the fields of the structs that its
/// values are, or 0 for another scale.
fn nested_levels(chart: &Chart, resolved: &Resolved, group: &ScaleGroup) -> usize {
    if !matches!(group.spec.r#type, Some(proto::scale::Type::NestedBand(_))) {
        return 0;
    }
    match values_type(chart, resolved, group) {
        Some(DataType::Struct(fields)) => fields.len(),
        _ => 0,
    }
}
