//! The rules that span the messages of a chart: the identities and partitions of its nodes and
//! layers, its facets, its selections and their clauses, its shared scales and projections, and
//! its tables of tracks.

use std::collections::{BTreeMap, HashMap};

use arrow::array::ArrayRef;

use super::{fail, Checker, Result};
use crate::{
    proto::{self, layer_tool, node::Node, tool},
    resolve::{self, Identity, Tree},
};

impl Checker<'_> {
    /// Checks the rules that span the messages of the chart.
    pub(super) fn shared(&self) -> Result<()> {
        let tree = Tree::new(self.chart)?;
        self.facets(self.chart.root(), "root", &tree)?;
        self.joined_selections()?;
        self.joined_modes()?;
        let resolved = resolve::resolve_tree(self.chart, tree)?;
        self.variable_keys(&resolved.tree)?;
        self.widget_keys(&resolved.tree, &resolved.widgets)?;
        self.clauses(&resolved.tree, &resolved.widgets)?;
        Ok(())
    }

    /// Checks the facets of the concats and the wraps at and below `node`: every child's partition
    /// has a value of the facet's column, of one Arrow type, and the children share each channel
    /// alike, so the panels of a facet grid cannot disagree.
    fn facets(&self, node: &proto::Node, path: &str, tree: &Tree) -> Result<()> {
        let (kind, children, facet) = match node.node.as_ref() {
            Some(Node::Concat(concat)) => ("concat", &concat.children, concat.facet.as_ref()),
            Some(Node::Wrap(wrap)) => ("wrap", &wrap.children, wrap.facet.as_ref()),
            _ => return Ok(()),
        };
        let path = format!("{path}.{kind}");
        for (index, child) in children.iter().enumerate() {
            self.facets(child, &format!("{path}.children[{index}]"), tree)?;
        }
        let Some(facet) = facet else { return Ok(()) };
        let mut data_type = None;
        let mut sharing: Option<Sharing> = None;
        for (index, child) in children.iter().enumerate() {
            let child_path = format!("{path}.children[{index}]");
            let node_path = match child.node.as_ref() {
                Some(Node::Plot(_)) => format!("{child_path}.plot"),
                Some(Node::Concat(_)) => format!("{child_path}.concat"),
                Some(Node::Wrap(_)) => format!("{child_path}.wrap"),
                Some(Node::Widget(_)) => format!("{child_path}.widget"),
                _ => format!("{child_path}.empty"),
            };
            let value = tree
                .partitions
                .get(&node_path)
                .and_then(|partition| partition.get(&facet.column));
            let Some(value) = value else {
                return Err(fail(
                    &child_path,
                    format!(
                        "the partition of a child of a facet has the facet's column `{}`",
                        facet.column
                    ),
                ));
            };
            match &data_type {
                None => data_type = Some(value.data_type().clone()),
                Some(known) if known != value.data_type() => {
                    return Err(fail(
                        &child_path,
                        "the values of the column of a facet have one Arrow type",
                    ));
                }
                Some(_) => {}
            }
            let child_sharing = match child.node.as_ref() {
                Some(Node::Plot(plot)) => Some((rules(plot.resolve.as_ref()), None)),
                Some(Node::Concat(concat)) => Some((
                    rules(concat.resolve.as_ref()),
                    concat.facet.as_ref().map(|facet| facet.column.as_str()),
                )),
                Some(Node::Wrap(wrap)) => Some((
                    rules(wrap.resolve.as_ref()),
                    wrap.facet.as_ref().map(|facet| facet.column.as_str()),
                )),
                _ => None,
            };
            if let Some(child_sharing) = child_sharing {
                match &sharing {
                    None => sharing = Some(child_sharing),
                    Some(known) if *known != child_sharing => {
                        return Err(fail(
                            &child_path,
                            "the children of a facet share each channel alike and facet one column, so the panels of a facet grid cannot disagree",
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        if let (Some(labels), Some(data_type)) = (&facet.labels, &data_type) {
            self.pattern(
                &labels.format,
                data_type,
                &format!("{path}.facet.labels.format"),
            )?;
        }
        Ok(())
    }

    /// Checks that the widgets that target one variable have one key, so they are copies of one
    /// widget.
    fn variable_keys(&self, tree: &Tree) -> Result<()> {
        let mut keys: HashMap<&str, (&str, &str)> = HashMap::new();
        for declaration in &tree.widgets {
            let Some(variable) = declaration.widget.variable() else {
                continue;
            };
            let key = declaration.widget.key.as_str();
            match keys.get(variable) {
                Some((known, first)) if *known != key => {
                    return Err(fail(
                        format!("{}.key", declaration.path),
                        format!(
                            "the widgets `{known}` at `{first}` and `{key}` here set the variable \
                             `{variable}`, and the widgets of one variable have one key"
                        ),
                    ));
                }
                Some(_) => {}
                None => {
                    keys.insert(variable, (key, &declaration.path));
                }
            }
        }
        Ok(())
    }

    /// Checks that the modes with one name, which join, are equal.
    fn joined_modes(&self) -> Result<()> {
        let modes = &self.chart.message.modes;
        for (index, mode) in modes.iter().enumerate() {
            let first = modes[..index].iter().find(|first| first.name == mode.name);
            if first.is_some_and(|first| first != mode) {
                return Err(fail(
                    format!("modes[{index}]"),
                    format!(
                        "the modes named `{}` join, and they differ, which is a conflict",
                        mode.name
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Checks that the selections with one name, which join, have equal resolutions.
    fn joined_selections(&self) -> Result<()> {
        let selections = &self.chart.message.selections;
        for (index, selection) in selections.iter().enumerate() {
            if let Some(first) = selections[..index]
                .iter()
                .find(|first| first.name == selection.name)
            {
                if first.resolution != selection.resolution {
                    return Err(fail(
                        format!("selections[{index}].resolution"),
                        format!("the selections named `{}` join, and their resolutions differ, which is a conflict", selection.name),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Checks that the key of no widget is the id of a plot or of a layer: an id names one thing.
    /// The key of a widget owns the clause of the widget, and the id of a plot or of a layer owns
    /// the clauses of its tools, so a key that is such an id would give the two one owner in a
    /// selection. A concat, a wrap, a facet, and a widget leaf write no clause, so the id of one
    /// can be a key, as a producer can give a widget leaf the key of its widget as its id.
    fn widget_keys(&self, tree: &Tree, widgets: &[resolve::WidgetGroup]) -> Result<()> {
        for group in widgets {
            let plots = (tree.plots.iter()).map(|plot| (&plot.identity, plot.path.as_str()));
            let layers = (tree.layers.iter()).map(|layer| (&layer.identity, layer.path.as_str()));
            let named = (plots.chain(layers))
                .find(|(identity, _)| identity.given_id() == Some(group.key.as_str()));
            if let Some((_, path)) = named {
                let member = &group.members[0];
                return Err(fail(
                    format!("{}.key", tree.widget_path(member.site, member.index)),
                    format!(
                        "the key `{}` is the id of `{path}`, and an id names one thing: a key \
                         owns the clause of its widget, as the id of a plot or of a layer owns \
                         the clauses of its tools{}",
                        group.key,
                        group.widget.default_key_hint()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Checks that a plot or a layer declares at most one `Select` of each selection, and that each
    /// initial clause names its owner: by its id and its partition, a plot or a layer that declares
    /// a `Select` of its selection, or by its key, a widget of its selection, with one clause for
    /// each owner.
    fn clauses(&self, tree: &Tree, widgets: &[resolve::WidgetGroup]) -> Result<()> {
        // The selections that each plot and each layer write, with their identities.
        let mut writers: Vec<(&Identity, Vec<&str>, &str)> = Vec::new();
        for plot in &tree.plots {
            let selects: Vec<(&str, &[String])> = (plot.plot.tools.iter())
                .filter_map(|tool| match &tool.kind {
                    Some(tool::Kind::Select(select)) => {
                        Some((select.selection.as_str(), select.modes.as_slice()))
                    }
                    _ => None,
                })
                .collect();
            once_each(&selects, &self.chart.message.modes, &plot.path)?;
            let selections = selects.iter().map(|(selection, _)| *selection).collect();
            if let Some(identity) = plot.identity.named() {
                writers.push((identity, selections, &plot.path));
            }
        }
        for layer in &tree.layers {
            let selects: Vec<(&str, &[String])> = (layer.layer.tools().iter())
                .filter_map(|tool| match &tool.kind {
                    Some(layer_tool::Kind::Select(select)) => {
                        Some((select.selection.as_str(), select.modes.as_slice()))
                    }
                    _ => None,
                })
                .collect();
            once_each(&selects, &self.chart.message.modes, &layer.path)?;
            let selections: Vec<&str> = selects.iter().map(|(selection, _)| *selection).collect();
            if let Some(identity) = layer.identity.named() {
                writers.push((identity, selections, &layer.path));
            }
        }
        // The clauses of the owners of each selection, of every entry with its name, which join.
        let mut owners_of: HashMap<&str, Vec<(Identity, &proto::Clause)>> = HashMap::new();
        for (index, selection) in self.chart.message.selections.iter().enumerate() {
            let owners = owners_of.entry(selection.name.as_str()).or_default();
            for (position, clause) in selection.initial.iter().enumerate() {
                let path = format!("selections[{index}].initial[{position}]");
                let partition: BTreeMap<String, ArrayRef> = (clause.partition.iter())
                    .map(|value| {
                        (
                            value.column.clone(),
                            self.chart.partition_value(value).clone(),
                        )
                    })
                    .collect();
                let owner = Identity::given(clause.owner.clone(), partition);
                // The key of a widget is the id of no plot and of no layer, so the owner names
                // one of them.
                let widget = widgets.iter().find(|group| group.key == clause.owner);
                let writer = writers.iter().find(|(identity, _, _)| **identity == owner);
                match (widget, writer) {
                    (Some(widget), _) => self.widget_clause(clause, widget, selection, &path)?,
                    (None, Some((_, selections, _)))
                        if selections.contains(&selection.name.as_str()) => {}
                    (None, Some((_, _, path_of))) => {
                        return Err(fail(
                            &path,
                            format!("`{path_of}` declares no `Select` of the selection `{}`, so it writes none of its clauses", selection.name),
                        ));
                    }
                    (None, None) => {
                        return Err(fail(
                            &path,
                            format!(
                                "the chart has no plot or layer with the identity `{}`, and no \
                                 widget of that key",
                                owner.name()
                            ),
                        ));
                    }
                }
                if let Some((_, first)) = owners.iter().find(|(known, _)| *known == owner) {
                    if !self.same_clause(first, clause) {
                        return Err(fail(
                            &path,
                            format!(
                                "two initial clauses of the owner `{}` differ, which is a \
                                 conflict",
                                owner.name()
                            ),
                        ));
                    }
                }
                owners.push((owner, clause));
            }
        }
        Ok(())
    }

    /// Checks the initial clause of the widget `group`, which its `owner` names by its key: the
    /// key alone is the identity of the widget, so the clause has no `partition`, and the widget
    /// writes the selection of the clause.
    fn widget_clause(
        &self,
        clause: &proto::Clause,
        group: &resolve::WidgetGroup,
        selection: &proto::Selection,
        path: &str,
    ) -> Result<()> {
        let key = &group.key;
        if !clause.partition.is_empty() {
            return Err(fail(
                path,
                format!(
                    "the key of the widget `{key}` owns its clause, so the clause has no \
                     `partition`"
                ),
            ));
        }
        let reason = match (group.widget.selection(), group.widget.variable()) {
            (Some(writes), _) if writes == selection.name => return Ok(()),
            (Some(writes), _) => format!(
                "the widget `{key}` writes the selection `{writes}`, not `{}`",
                selection.name
            ),
            (None, Some(variable)) => {
                format!("the widget `{key}` sets the variable `{variable}` and writes no clause")
            }
            (None, None) => {
                format!("the widget `{key}` sets the chart's modes and writes no clause")
            }
        };
        Err(fail(path, reason))
    }

    /// Whether two clauses of one owner hold equal conditions.
    fn same_clause(&self, a: &proto::Clause, b: &proto::Clause) -> bool {
        let mut a = a.conditions.clone();
        let mut b = b.conditions.clone();
        let values = |conditions: &mut Vec<proto::Condition>| {
            let mut keys = Vec::new();
            for condition in conditions {
                crate::walk::VisitValues::visit_values_mut(condition, &mut |value| {
                    keys.push(super::value_key(self.chart.value(value)).unwrap_or_default());
                    value.index = 0;
                });
            }
            keys
        };
        values(&mut a) == values(&mut b) && a == b
    }
}

/// How a child of a facet shares its channels: its sharing rules, and the column of its own facet.
type Sharing<'a> = (proto::Resolve, Option<&'a str>);

/// The sharing rules of the channels of `resolve`.
fn rules(resolve: Option<&proto::Resolve>) -> proto::Resolve {
    let mut rules = resolve.cloned().unwrap_or_default();
    rules.projection = 0;
    rules
}

/// Fails when two of `selects`, the selections of the `Select` tools of one owner with the modes of
/// each tool, write one selection and can be active at once: a plot or a layer owns one clause of
/// a selection. Two tools are never active at once when every mode that they name is of one group
/// of `modes` and no mode is named by both.
fn once_each(selects: &[(&str, &[String])], modes: &[proto::Mode], path: &str) -> Result<()> {
    let group = |name: &String| {
        (modes.iter())
            .find(|mode| &mode.name == name)
            .map(|mode| mode.group.as_str())
            .filter(|group| !group.is_empty())
    };
    let apart = |a: &[String], b: &[String]| {
        let first = a.first().and_then(group);
        first.is_some()
            && a.iter().chain(b).all(|name| group(name) == first)
            && !a.iter().any(|name| b.contains(name))
    };
    for (index, (selection, own)) in selects.iter().enumerate() {
        if (selects[..index].iter())
            .any(|(other, theirs)| other == selection && !apart(own, theirs))
        {
            return Err(fail(
                path,
                format!(
                    "two `Select` tools of one owner write the selection `{selection}` and can be \
                     active at once, which is a conflict"
                ),
            ));
        }
    }
    Ok(())
}
