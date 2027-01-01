//! The rules of the nodes of the tree: plots and their coordinate systems, concats, wraps, and
//! empty cells, with their layouts, titles, attributions, partitions, sharing, and tools.

use arrow::{datatypes::DataType, record_batch::RecordBatch};

use super::{
    classes, fail, label_settings, non_negative, overlay_roles, positive, role, scopes,
    shown_labels, size, title, within, Checker, Result, REQUIRED,
};
use crate::{
    layer::{CoordKind, LayerRef},
    proto::{
        self, encoding::Kind, layer_tool, node::Node, plot::Coord, projection, select,
        spherical_clip, tool, track, Channel, ProjectionType,
    },
};

// A delegated scope presents one focus stop. Allow a caption and layout
// frames, but reject nested owners, plots, and ambiguous editors.
fn delegated_editors(node: &proto::Node) -> Option<usize> {
    match node.node.as_ref()? {
        Node::Text(_) => Some(0),
        Node::Layout(layout) if layout.text_input.is_some() => Some(1),
        Node::Layout(layout) if !layout.interactive() => {
            layout.children.iter().map(delegated_editors).sum()
        }
        _ => None,
    }
}

/// What a node inherits from its ancestors: the columns of their partitions, and whether the node
/// is a cell of a wrap.
#[derive(Clone, Default)]
pub(super) struct Scope {
    pub(super) partition: Vec<String>,
    cell: bool,
    hosted: bool,
    in_popup: bool,
    in_action: bool,
}

impl Scope {
    /// The scope of the children of a node that declares `partition`, which are cells of a wrap
    /// when `cell` is set.
    fn with(&self, partition: &[proto::PartitionValue], cell: bool) -> Self {
        let mut scope = self.clone();
        scope
            .partition
            .extend(partition.iter().map(|value| value.column.clone()));
        scope.cell = cell;
        scope
    }
}

// A guide can travel through Arrow as a chart root before layer() attaches it.
enum Site {
    Root,
    Panel,
    LayoutItem,
    Guide,
}

impl Checker<'_> {
    pub(super) fn root(&self, node: &proto::Node) -> Result<()> {
        self.node(node, "root", &Scope::default(), Site::Root)
    }

    fn node(&self, node: &proto::Node, path: &str, scope: &Scope, site: Site) -> Result<()> {
        if let Some(item) = &node.item {
            if !matches!(site, Site::LayoutItem) {
                return Err(fail(path, "item() requires a direct child of layout()"));
            }
            item.check().map_err(|e| fail(path, e))?;
        }

        if let Some(guide) = &node.guide {
            if !matches!(site, Site::Root | Site::Guide)
                || !matches!(
                    node.node,
                    Some(Node::Component(_) | Node::Plot(_) | Node::Layout(_) | Node::Text(_),)
                )
            {
                return Err(fail(
                    path,
                    "guide placement requires a hosted component, widget, layout, plot or text box",
                ));
            }
            if !guide.inherit_scales.is_empty()
                && !matches!(node.node, Some(Node::Component(_) | Node::Plot(_)))
            {
                return Err(fail(
                    path,
                    "only a component or plot can inherit host scales",
                ));
            }
            check_guide(guide, path)?;
        } else if matches!(site, Site::Guide) {
            return Err(fail(path, "a hosted view needs a guide"));
        }
        if scope.in_action
            && match node.node.as_ref() {
                Some(Node::Component(c)) => c.scope.as_ref().is_some_and(|s| s.focusable()),
                Some(Node::Layout(l)) => l.interactive(),
                _ => false,
            }
        {
            return Err(fail(
                path,
                "a button or popup trigger cannot contain another control",
            ));
        }
        match node.node.as_ref() {
            Some(Node::Component(c)) => {
                let path = &format!("{path}.component");
                scopes(c.scope.as_slice(), path)?;
                if c.scope.as_ref().is_some_and(|s| {
                    s.focus() == proto::Focus::Delegated
                        && (!s.activation_keys.is_empty()
                            || c.children.first().and_then(delegated_editors) != Some(1))
                }) {
                    return Err(fail(
                        path,
                        "delegated focus needs exactly one text input and no other controls",
                    ));
                }
                self.values.partition(&c.partition, path)?;
                if c.scope.is_none() || c.children.len() != 1 {
                    return Err(fail(path, "a component needs one child and a scope"));
                }
                self.node(
                    &c.children[0],
                    &format!("{path}.children[0]"),
                    &scope.with(&c.partition, false),
                    Site::Panel,
                )
            }
            Some(Node::Plot(plot)) => self.plot(plot, &format!("{path}.plot"), scope),
            Some(Node::Concat(concat)) => self.concat(concat, &format!("{path}.concat"), scope),
            Some(Node::Wrap(wrap)) => self.wrap(wrap, &format!("{path}.wrap"), scope),
            Some(Node::Text(t)) => {
                let path = &format!("{path}.text");
                self.values.partition(&t.partition, path)?;
                classes(&t.classes, path)?;
                role(&t.role, path)?;
                non_negative(t.min_width.map(f64::from), path)?;
                non_negative(
                    t.border_width.map(f64::from),
                    &format!("{path}.border_width"),
                )?;
                non_negative(
                    t.border_radius.map(f64::from),
                    &format!("{path}.border_radius"),
                )?;
                positive(t.font_size.map(f64::from), path)?;
                let value = self.values.scalar(t.value.as_ref(), path)?;
                if let Some(candidates) = &t.measure_over {
                    if self.values.list(candidates, path)?.data_type() != value.data_type() {
                        return Err(fail(
                            path,
                            "measure_over needs the type of the displayed value",
                        ));
                    }
                }
                self.pattern(&t.format, value.data_type(), path)
            }
            Some(Node::Layout(p)) => {
                let path = &format!("{path}.layout");
                p.check_options(path)?;
                if let Some(menu) = &p.listbox {
                    let mut keys = std::collections::HashSet::new();
                    if !p.interactive()
                        || p.id.is_empty()
                        || menu.options.iter().any(|o| {
                            o.token.is_empty()
                                || o.label.trim().is_empty()
                                || !keys.insert(&o.token)
                        })
                    {
                        return Err(fail(
                            path,
                            "listbox requires an id, distinct nonempty tokens and nonblank labels",
                        ));
                    }
                }
                if let Some(input) = &p.text_input {
                    if !p.interactive()
                        || p.id.is_empty()
                        || p.listbox.is_some()
                        || p.action.is_some()
                        || !p.children.is_empty()
                    {
                        return Err(fail(
                            path,
                            "text_input requires an interactive layout with an id and no children, listbox, or action",
                        ));
                    }
                    if input.value.contains(['\r', '\n'])
                        || input.placeholder.contains(['\r', '\n'])
                    {
                        return Err(fail(
                            path,
                            "text_input value and placeholder must be single-line strings",
                        ));
                    }
                    if input.clear_on_submit && !input.submit {
                        return Err(fail(
                            path,
                            "text_input clear_on_submit requires submit mode",
                        ));
                    }
                }
                self.values.partition(&p.partition, path)?;
                self.values.partition(&p.key_values, path)?;
                if p.keys.len() != p.key_values.len()
                    || p.keys.iter().zip(&p.key_values).any(|(name, key)| {
                        *name != key.column
                            || self.chart.partition_value(key).logical_null_count() != 0
                    })
                {
                    return Err(fail(path, "each layout key needs one non-null value"));
                }
                let mut scope = scope.with(&p.partition, false);
                if let Some(action) = &p.action {
                    if !p.interactive()
                        || p.id.is_empty()
                        || p.listbox.is_some()
                        || p.children.len() != if action.popup { 2 } else { 1 }
                    {
                        return Err(fail(path,"a named button needs one child and a popup needs a trigger and content"));
                    }
                    if action.select_mode && (!action.popup || p.select_list().is_none()) {
                        return Err(fail(
                            path,
                            "popup mode 'select' requires one direct listbox as its content",
                        ));
                    }
                    if action.close_session.is_some() && (!action.popup || action.select_mode) {
                        return Err(fail(path, "close_session requires a form popup"));
                    }
                    if action.popup && scope.in_popup {
                        return Err(fail(path, "a popup cannot contain another popup"));
                    }
                    scope.in_popup |= action.popup;
                }
                for (i, child) in p.children.iter().enumerate() {
                    if p.action.is_some() {
                        scope.in_action = i == 0;
                    }
                    let slot = format!("{path}.children[{i}]");
                    self.node(child, &slot, &scope, Site::LayoutItem)?;
                }
                Ok(())
            }
            Some(Node::Empty(empty)) => self
                .values
                .partition(&empty.partition, &format!("{path}.empty")),
            None => Err(fail(
                path,
                "a node is a plot, a concat, a wrap, a layout, a component, a text box, or an empty cell",
            )),
        }
    }

    fn concat(&self, concat: &proto::Concat, path: &str, scope: &Scope) -> Result<()> {
        self.values.partition(&concat.partition, path)?;
        classes(&concat.classes, path)?;
        role(&concat.role, path)?;
        title(concat.title.as_ref(), &format!("{path}.title"), true)?;
        resolve(concat.resolve.as_ref(), path, false)?;
        non_negative(concat.gap.map(f64::from), &format!("{path}.gap"))?;
        if !concat.tracks.is_empty() && concat.tracks.len() != concat.children.len() {
            return Err(fail(
                format!("{path}.tracks"),
                format!(
                    "a concat has one track for each child or no tracks, and it has {} tracks for {} children",
                    concat.tracks.len(),
                    concat.children.len()
                ),
            ));
        }
        for (index, track) in concat.tracks.iter().enumerate() {
            track_size(track, &format!("{path}.tracks[{index}]"))?;
        }
        if let Some(facet) = &concat.facet {
            let path = format!("{path}.facet");
            facet_column(facet, &path)?;
            classes(&facet.classes, &path)?;
            title(facet.title.as_ref(), &format!("{path}.title"), false)?;
            facet_labels(facet.labels.as_ref(), &format!("{path}.labels"))?;
        }
        let scope = scope.with(&concat.partition, false);
        for (index, child) in concat.children.iter().enumerate() {
            self.node(
                child,
                &format!("{path}.children[{index}]"),
                &scope,
                Site::Panel,
            )?;
        }
        Ok(())
    }

    fn wrap(&self, wrap: &proto::Wrap, path: &str, scope: &Scope) -> Result<()> {
        self.values.partition(&wrap.partition, path)?;
        classes(&wrap.classes, path)?;
        role(&wrap.role, path)?;
        title(wrap.title.as_ref(), &format!("{path}.title"), true)?;
        resolve(wrap.resolve.as_ref(), path, false)?;
        size(wrap.min_column_width, &format!("{path}.min_column_width"))?;
        if wrap.max_columns == Some(0) {
            return Err(fail(
                format!("{path}.max_columns"),
                "a wrap has a column or more",
            ));
        }
        if let Some(row) = &wrap.row_height {
            track_size(row, &format!("{path}.row_height"))?;
        }
        non_negative(wrap.gap.map(f64::from), &format!("{path}.gap"))?;
        if let Some(facet) = &wrap.facet {
            let path = format!("{path}.facet");
            facet_column(facet, &path)?;
            classes(&facet.classes, &path)?;
            title(facet.title.as_ref(), &format!("{path}.title"), false)?;
            facet_labels(facet.labels.as_ref(), &format!("{path}.labels"))?;
        }
        let scope = scope.with(&wrap.partition, true);
        for (index, child) in wrap.children.iter().enumerate() {
            self.node(
                child,
                &format!("{path}.children[{index}]"),
                &scope,
                Site::Panel,
            )?;
        }
        Ok(())
    }

    fn plot(&self, plot: &proto::Plot, path: &str, scope: &Scope) -> Result<()> {
        if scope.in_action && !plot.controls.is_empty() {
            return Err(fail(
                path,
                "a button or popup trigger cannot contain hosted controls",
            ));
        }
        if scope.hosted && !plot.controls.is_empty() {
            return Err(fail(path, "a hosted plot cannot have controls of its own"));
        }
        self.values.partition(&plot.partition, path)?;
        classes(&plot.classes, path)?;
        role(&plot.role, path)?;
        title(plot.title.as_ref(), &format!("{path}.title"), true)?;
        resolve(plot.resolve.as_ref(), path, true)?;
        size(plot.width, &format!("{path}.width"))?;
        size(plot.height, &format!("{path}.height"))?;
        size(plot.max_width, &format!("{path}.max_width"))?;
        size(plot.max_height, &format!("{path}.max_height"))?;
        for (axis, fixed, min, preferred, max) in [
            (
                "width",
                plot.width,
                plot.min_width,
                plot.preferred_width,
                plot.max_width,
            ),
            (
                "height",
                plot.height,
                plot.min_height,
                plot.preferred_height,
                plot.max_height,
            ),
        ] {
            non_negative(min.map(f64::from), &format!("{path}.min_{axis}"))?;
            size(preferred, &format!("{path}.preferred_{axis}"))?;
            if fixed.is_some() && (min.is_some() || preferred.is_some()) {
                return Err(fail(
                    path,
                    format!("a fixed {axis} cannot have min_{axis} or preferred_{axis}"),
                ));
            }
            if min.zip(max).is_some_and(|(a, b)| a > b) {
                return Err(fail(path, format!("min_{axis} exceeds max_{axis}")));
            }
            if preferred.is_some_and(|p| min.is_some_and(|m| p < m) || max.is_some_and(|m| p > m)) {
                return Err(fail(
                    path,
                    format!("preferred_{axis} must be between min_{axis} and max_{axis}"),
                ));
            }
        }
        if let Some(attribution) = &plot.attribution {
            let path = format!("{path}.attribution");
            if matches!(
                proto::Side::try_from(attribution.orient),
                Ok(proto::Side::Left | proto::Side::Right)
            ) {
                return Err(fail(
                    &path,
                    "an attribution stands at the top or the bottom of its plot",
                ));
            }
            if proto::TextAlign::try_from(attribution.text_align) == Ok(proto::TextAlign::Center) {
                return Err(fail(
                    format!("{path}.text_align"),
                    "an attribution stands at the start or the end of its side",
                ));
            }
            non_negative(
                attribution.separator_space.map(f64::from),
                &format!("{path}.separator_space"),
            )?;
            non_negative(
                attribution.line_gap.map(f64::from),
                &format!("{path}.line_gap"),
            )?;
        }
        let kind = CoordKind::of(plot).expect(REQUIRED);
        let coord_path = format!("{path}.{}", kind.field());
        match plot
            .coord
            .as_ref()
            .expect("the kind says that the plot sets one")
        {
            Coord::Canvas(canvas) => {
                if let Some(options) = &canvas.options {
                    let values = options.view_box.as_slice();
                    if !values.is_empty() && options.bounds().is_none() {
                        return Err(fail(format!("{coord_path}.options.view_box"), "a canvas view_box needs [width, height] or [x, y, width, height] with a finite origin and positive dimensions and ratio that fit in single precision"));
                    }
                }
            }
            Coord::Cartesian(cartesian) => {
                if let Some(options) = &cartesian.options {
                    non_negative(
                        options.inset_x.map(f64::from),
                        &format!("{coord_path}.options.inset_x"),
                    )?;
                    non_negative(
                        options.inset_y.map(f64::from),
                        &format!("{coord_path}.options.inset_y"),
                    )?;
                    positive(
                        options.aspect_ratio.map(f64::from),
                        &format!("{coord_path}.options.aspect_ratio"),
                    )?;
                    // A reader ignores the size of a plot in a cell of a wrap.
                    if options.aspect_ratio.is_some()
                        && !scope.cell
                        && plot.width.is_some()
                        && plot.height.is_some()
                    {
                        return Err(fail(
                            path,
                            "a Cartesian plot with an aspect ratio that sets its width and its \
                             height is a conflict",
                        ));
                    }
                }
            }
            Coord::Polar(polar) => {
                if let Some(options) = &polar.options {
                    polar_options(options, &format!("{coord_path}.options"))?;
                }
            }
            Coord::Geo(geo) => {
                let options = geo.options.as_ref().expect(REQUIRED);
                self.geo_options(options, &format!("{coord_path}.options"))?;
            }
        }
        let layers = LayerRef::of(plot);
        // The partition columns of the plot: those of its ancestors and its own, and those that
        // every layer declares with one value.
        let mut scope = scope.with(&plot.partition, false);
        scope.partition.extend(self.shared_columns(&layers));
        let tables: Vec<Option<&RecordBatch>> = (layers.iter())
            .map(|layer| layer.table().map(|table| self.chart.table(table)))
            .collect();
        for (index, layer) in layers.iter().enumerate() {
            let path = format!("{coord_path}.layers[{index}]");
            let table = tables[index].expect(REQUIRED);
            self.values.partition(layer.partition(), &path)?;
            let layer_scope = scope.with(layer.partition(), false);
            for (position, key) in layer.keys().iter().enumerate() {
                let path = format!("{path}.keys[{position}]");
                // A key is a plain column: a selection reads lumps and spans through the channel
                // that draws them, which records the column that they stand for.
                let held = match column_type(key, &[table], &layer_scope, &path)? {
                    Some(data_type) if crate::lump::is_lump(&data_type) => "lumps",
                    Some(data_type) if crate::span::is_span(&data_type) => "spans, such as bins",
                    _ => continue,
                };
                return Err(fail(
                    path,
                    format!(
                        "`{key}` is a column of {held}, which a key does not name: select through \
                         the channel that draws it, as the `channels` of a selection name it"
                    ),
                ));
            }
            for (position, entry) in layer.detail().iter().enumerate() {
                let path = format!("{path}.detail[{position}]");
                if entry.column.is_empty() {
                    return Err(fail(path, "a detail column name cannot be empty"));
                }
                if layer.detail()[..position]
                    .iter()
                    .any(|prev| prev.column == entry.column)
                {
                    return Err(fail(
                        path,
                        format!("duplicate detail column `{}`", entry.column),
                    ));
                }
                let _ = column_type(&entry.column, &[table], &layer_scope, &path)?;
            }
            for (position, tool) in layer.tools().iter().enumerate() {
                let path = format!("{path}.tools[{position}]");
                match tool.kind.as_ref() {
                    Some(layer_tool::Kind::Tooltip(tooltip)) => self.tooltip(
                        tooltip,
                        &[(*layer, table)],
                        &layer_scope,
                        &format!("{path}.tooltip"),
                    )?,
                    Some(layer_tool::Kind::Select(select)) => self.select(
                        select,
                        kind,
                        &[(*layer, table)],
                        &layer_scope,
                        &format!("{path}.select"),
                    )?,
                    None => unreachable!("{REQUIRED}"),
                }
            }
            // A selection's clauses name their owner by id, and a layer without one is a part of
            // the chart by its path, which no clause names.
            let selects = (layer.tools().iter())
                .any(|tool| matches!(tool.kind, Some(layer_tool::Kind::Select(_))));
            if selects && layer.id().is_empty() {
                return Err(fail(
                    &path,
                    "a layer that declares a selection has an id, which its clauses name",
                ));
            }
            if scope.in_action && layer.scopes().iter().any(|s| s.focusable()) {
                return Err(fail(
                    &path,
                    "a button or popup trigger cannot contain a focusable tool",
                ));
            }
            scopes(layer.scopes(), &path)?;
            if layer
                .scopes()
                .iter()
                .any(|s| s.focus() == proto::Focus::Delegated)
            {
                return Err(fail(&path, "a layer cannot delegate keyboard focus"));
            }
            classes(layer.classes(), &path)?;
            role(layer.role(), &path)?;
            overlay_roles(layer.overlay_roles(), &path)?;
            self.layer(*layer, table, &path)?;
        }

        // The layers that draw rows, each with its table, which a tool of the plot acts on.
        let drawn: Vec<(LayerRef, &RecordBatch)> = (layers.iter().zip(&tables))
            .filter_map(|(layer, table)| Some((*layer, (*table)?)))
            .collect();
        let mut navigations = 0;
        for (index, tool) in plot.tools.iter().enumerate() {
            let path = format!("{path}.tools[{index}]");
            match tool.kind.as_ref() {
                Some(tool::Kind::Navigate(navigate)) => {
                    self.tool_modes(&navigate.modes, &format!("{path}.navigate.modes"))?;
                    navigations += 1;
                    if kind == CoordKind::Canvas {
                        return Err(fail(&path, "a canvas has no scales to navigate"));
                    }
                    if kind == CoordKind::Polar {
                        return Err(fail(&path, "a navigation is invalid on a polar plot"));
                    }
                    if navigations > 1 {
                        return Err(fail(&path, "a plot has at most one navigation"));
                    }
                    for channel in &navigate.channels {
                        let channel = Channel::try_from(*channel).unwrap_or_default();
                        if !kind.navigated().contains(&channel) {
                            return Err(fail(
                                format!("{path}.navigate.channels"),
                                format!(
                                    "a navigation of a {} plot does not move the scale of `{}`",
                                    kind.name(),
                                    channel.field_name()
                                ),
                            ));
                        }
                    }
                    let reads_selection_domain = navigates_selection(plot, kind, &layers);
                    if !navigate.selection.is_empty() {
                        let sel_path = format!("{path}.navigate.selection");
                        self.selection(&navigate.selection, &sel_path)?;
                        for (i, column) in navigate.scope.iter().enumerate() {
                            if !scope.partition.contains(column) {
                                return Err(fail(
                                    format!("{path}.navigate.scope[{i}]"),
                                    format!(
                                        "`{column}` is not a partition column of the plot or its ancestors"
                                    ),
                                ));
                            }
                        }
                        if reads_selection_domain {
                            return Err(fail(
                                &sel_path,
                                "a navigation cannot name `selection` on a plot whose navigated \
                                 scale domain already reads a selection",
                            ));
                        }
                        if kind == CoordKind::Geo {
                            let Some(Coord::Geo(geo)) = plot.coord.as_ref() else {
                                unreachable!("{REQUIRED}");
                            };
                            if !geo_is_orthogonal_for_navigate(geo) {
                                return Err(fail(
                                    &sel_path,
                                    "a geo navigation with `selection` requires an unrotated \
                                     orthogonal projection (`mercator`, `equirectangular`, \
                                     `miller`, `cylindrical_equal_area`, or `identity`) without \
                                     spherical clip or sphere pan mode",
                                ));
                            }
                            recorded(Channel::Longitude, &drawn, &sel_path)?;
                            recorded(Channel::Latitude, &drawn, &sel_path)?;
                        } else {
                            for channel in kind.navigated() {
                                if navigate.channels.is_empty()
                                    || navigate.channels.contains(&(*channel as i32))
                                {
                                    recorded(*channel, &drawn, &sel_path)?;
                                }
                            }
                        }
                    } else {
                        if !navigate.scope.is_empty() {
                            return Err(fail(
                                format!("{path}.navigate.scope"),
                                "a navigation takes `scope` only with `selection`",
                            ));
                        }
                        if navigate.throttle.is_some() && !reads_selection_domain {
                            return Err(fail(
                                format!("{path}.navigate.throttle"),
                                "a navigation takes `throttle` only with `selection` or a \
                                 navigated scale whose domain reads a selection",
                            ));
                        }
                    }
                }
                Some(tool::Kind::Tooltip(tooltip)) => {
                    self.tooltip(tooltip, &drawn, &scope, &format!("{path}.tooltip"))?
                }
                Some(tool::Kind::Select(select)) => {
                    self.select(select, kind, &drawn, &scope, &format!("{path}.select"))?
                }
                None => unreachable!("{REQUIRED}"),
            }
        }
        // A selection's clauses name their owner by id, and a plot without one is a part of the
        // chart by its path, which no clause names. A navigation that moves a scale whose domain
        // reads a selection writes a clause too.
        let selects = (plot.tools.iter()).any(|tool| {
            matches!(tool.kind.as_ref(), Some(tool::Kind::Select(_)))
                || matches!(
                    tool.kind.as_ref(),
                    Some(tool::Kind::Navigate(navigate)) if !navigate.selection.is_empty()
                )
        });
        if selects && plot.id.is_empty() {
            return Err(fail(
                path,
                "a plot that declares a selection has an id, which its clauses name",
            ));
        }
        if plot.id.is_empty() && navigates_selection(plot, kind, &layers) {
            return Err(fail(
                path,
                "a plot whose navigation moves a scale whose domain reads a selection has an id, \
                 which the clauses of its navigation name",
            ));
        }
        let mut hosted = scope.clone();
        hosted.hosted = true;
        for (index, view) in plot.controls.iter().enumerate() {
            let path = format!("{path}.controls[{index}]");
            self.node(view, &path, &hosted, Site::Guide)?;
        }
        Ok(())
    }

    fn geo_options(&self, geo: &proto::Geo, path: &str) -> Result<()> {
        let projection = geo.projection.as_ref().expect(REQUIRED);
        projection_takes(geo, path)?;
        self.projection(projection, &format!("{path}.projection"))?;
        if let Some(proto::geo::AspectRatio::Ratio(ratio)) = geo.aspect_ratio {
            positive(Some(f64::from(ratio)), &format!("{path}.aspect_ratio"))?;
        }
        if let Some(navigation) = &geo.navigation {
            let path = format!("{path}.navigation");
            positive(navigation.min_zoom, &format!("{path}.min_zoom"))?;
            positive(navigation.max_zoom, &format!("{path}.max_zoom"))?;
            if let (Some(min), Some(max)) = (navigation.min_zoom, navigation.max_zoom) {
                if min > max {
                    return Err(fail(
                        &path,
                        "the zoom limits of a geo plot run from `min_zoom` up to `max_zoom`",
                    ));
                }
            }
        }
        if let Some(graticule) = &geo.graticule {
            let path = format!("{path}.graticule");
            for (step, at) in [
                (&graticule.step, "step"),
                (&graticule.step_major, "step_major"),
            ] {
                let at = format!("{path}.{at}");
                count(
                    step,
                    &[2],
                    &at,
                    "a graticule's step holds two numbers of degrees",
                )?;
                for value in step {
                    positive(Some(*value), &at)?;
                }
            }
            for (extent, at) in [
                (&graticule.extent, "extent"),
                (&graticule.extent_major, "extent_major"),
            ] {
                lon_lat_box(extent, &format!("{path}.{at}"))?;
            }
            positive(graticule.precision, &format!("{path}.precision"))?;
            if let Some(labels) = &graticule.labels {
                let path = format!("{path}.labels");
                if !labels.markup.is_empty() {
                    return Err(fail(
                        format!("{path}.markup"),
                        "the labels of a graticule take no `markup`",
                    ));
                }
                label_settings(
                    Some(labels),
                    &path,
                    "a graticule",
                    &["margin", "frame", "sides"],
                )?;
                if let Some(sides) = &labels.sides {
                    if sides.sides.contains(&(proto::Side::Unspecified as i32)) {
                        return Err(fail(format!("{path}.sides"), "a label side is a side"));
                    }
                }
                self.pattern(
                    &labels.format,
                    &DataType::Float64,
                    &format!("{path}.format"),
                )?;
                non_negative(labels.margin.map(f64::from), &format!("{path}.margin"))?;
            }
            non_negative(
                graticule.grid_stroke_width.map(f64::from),
                &format!("{path}.grid_stroke_width"),
            )?;
        }
        if let Some(tiles) = &geo.tiles {
            let path = format!("{path}.tiles");
            if tiles.tile_size == Some(0) {
                return Err(fail(
                    format!("{path}.tile_size"),
                    "a tile is more than 0 pixels wide",
                ));
            }
            if let (Some(min), Some(max)) = (tiles.min_zoom, tiles.max_zoom) {
                if min > max {
                    return Err(fail(
                        &path,
                        "the zoom levels of tiles run from `min_zoom` up to `max_zoom`",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Checks the values of the parameters of a projection, after `projection_takes` checked that
    /// its type takes them.
    fn projection(&self, projection: &proto::Projection, path: &str) -> Result<()> {
        let at = |field: &str| format!("{path}.{field}");
        count(
            &projection.parallels,
            &[1, 2],
            &at("parallels"),
            "a conic projection takes one or two standard parallels",
        )?;
        for parallel in &projection.parallels {
            within(Some(*parallel), -90.0, 90.0, &at("parallels"))?;
        }
        within(projection.parallel, -90.0, 90.0, &at("parallel"))?;
        if (projection.coefficient).is_some_and(|value| !(value.is_finite() && value >= 1.0)) {
            return Err(fail(
                at("coefficient"),
                "the coefficient of a Hammer projection is at least 1",
            ));
        }
        count(
            &projection.rotate,
            &[2, 3],
            &at("rotate"),
            "a rotation takes two or three angles: the yaw, the pitch, and an optional roll",
        )?;
        if !projection.rotate.iter().all(|angle| angle.is_finite()) {
            return Err(fail(at("rotate"), "the angles of a rotation are finite"));
        }
        count(
            &projection.center,
            &[2],
            &at("center"),
            "a center takes two numbers: its longitude and its latitude",
        )?;
        if let [longitude, latitude] = projection.center[..] {
            lon_lat(longitude, latitude, &at("center"))?;
        }
        if let Some(spherical_clip::Clip::CircleAngle(angle)) =
            projection.clip.as_ref().and_then(|clip| clip.clip.as_ref())
        {
            if !(angle.is_finite() && *angle > 0.0 && *angle <= 180.0) {
                return Err(fail(
                    at("clip.circle_angle"),
                    "the angle of a circle clip is more than 0 and at most 180 degrees",
                ));
            }
        }
        non_negative(projection.precision, &at("precision"))?;
        if let Some(projection::Fit::Box(fit)) = &projection.fit {
            lon_lat_box(&fit.bounds, &at("box.bounds"))?;
        }
        Ok(())
    }

    fn tooltip(
        &self,
        tooltip: &proto::Tooltip,
        layers: &[(LayerRef, &RecordBatch)],
        scope: &Scope,
        path: &str,
    ) -> Result<()> {
        self.tool_modes(&tooltip.modes, &format!("{path}.modes"))?;
        if !tooltip.nearest {
            let found = [
                ("max_radius", tooltip.max_radius.is_some()),
                ("metric", tooltip.metric != 0),
            ];
            if let Some((name, _)) = found.iter().find(|(_, set)| *set) {
                return Err(fail(
                    format!("{path}.{name}"),
                    "a tooltip without `nearest` finds the topmost instance under the pointer, \
                     so it has no `max_radius` and no `metric`",
                ));
            }
        }
        non_negative(
            tooltip.max_radius.map(f64::from),
            &format!("{path}.max_radius"),
        )?;
        if let Some(content) = &tooltip.content {
            if tooltip.title.is_some() {
                return Err(fail(
                    format!("{path}.title"),
                    "a tooltip with `content` cannot also set `title`",
                ));
            }
            if !tooltip.fields.is_empty() {
                return Err(fail(
                    format!("{path}.fields"),
                    "a tooltip with `content` cannot also set `fields`",
                ));
            }
            if tooltip.hide_swatch {
                return Err(fail(
                    format!("{path}.hide_swatch"),
                    "a tooltip with `content` cannot also set `hide_swatch`",
                ));
            }
            for (index, capture) in content.captures.iter().enumerate() {
                let cap_path = format!("{path}.content.captures[{index}]");
                tooltip_column_type(
                    &capture.column,
                    layers,
                    scope,
                    &format!("{cap_path}.column"),
                )?;
            }
        }
        if let Some(title) = &tooltip.title {
            let path = format!("{path}.title");
            let data_type =
                tooltip_column_type(&title.column, layers, scope, &format!("{path}.column"))?;
            if let Some(data_type) = data_type {
                self.pattern(&title.format, &data_type, &format!("{path}.format"))?;
            }
        }
        for (index, field) in tooltip.fields.iter().enumerate() {
            let path = format!("{path}.fields[{index}]");
            let data_type =
                tooltip_column_type(&field.column, layers, scope, &format!("{path}.column"))?;
            if let Some(data_type) = data_type {
                self.pattern(&field.format, &data_type, &format!("{path}.format"))?;
            }
        }
        Ok(())
    }

    /// The partition columns that every one of `layers` declares with one value. A value that does
    /// not refer to a value counts as no value, and the check of its layer reports it.
    fn shared_columns(&self, layers: &[LayerRef]) -> Vec<String> {
        let key = |value: &proto::PartitionValue| {
            (value.value.as_ref()).and_then(|value| self.values.key(Some(value), "").ok())
        };
        let Some((first, rest)) = layers.split_first() else {
            return Vec::new();
        };
        (first.partition().iter())
            .filter(|value| {
                let Some(known) = key(value) else {
                    return false;
                };
                rest.iter().all(|layer| {
                    (layer.partition().iter()).any(|other| {
                        other.column == value.column && key(other).as_ref() == Some(&known)
                    })
                })
            })
            .map(|value| value.column.clone())
            .collect()
    }

    fn select(
        &self,
        select: &proto::Select,
        kind: CoordKind,
        layers: &[(LayerRef, &RecordBatch)],
        scope: &Scope,
        path: &str,
    ) -> Result<()> {
        if kind == CoordKind::Canvas
            && !matches!(select.r#type.as_ref(), Some(select::Type::Point(point)) if point.channels.is_empty())
        {
            return Err(fail(
                path,
                "a canvas selects by keys with `point()`. Omit `channels` and give the layer its `keys`",
            ));
        }
        self.tool_modes(&select.modes, &format!("{path}.modes"))?;
        self.selection(&select.selection, &format!("{path}.selection"))?;
        for (index, column) in select.scope.iter().enumerate() {
            if !scope.partition.contains(column) {
                return Err(fail(
                    format!("{path}.scope[{index}]"),
                    format!("`{column}` is not a partition column of the plot or its ancestors"),
                ));
            }
        }
        match select.r#type.as_ref() {
            Some(select::Type::Interval(interval)) => {
                for channel in &interval.channels {
                    let channel = Channel::try_from(*channel).unwrap_or_default();
                    if !kind.positions().contains(&channel) {
                        return Err(fail(
                            format!("{path}.interval.channels"),
                            format!(
                                "a box of a {} plot selects on its positional channels, not `{}`",
                                kind.name(),
                                channel.field_name()
                            ),
                        ));
                    }
                }
                non_negative(interval.cell, &format!("{path}.interval.cell"))?;
                let positions = kind.positions();
                let covered = (positions.iter().copied()).filter(|position| {
                    interval.channels.is_empty() || interval.channels.contains(&(*position as i32))
                });
                for channel in covered {
                    recorded(channel, layers, &format!("{path}.interval.channels"))?;
                }
            }
            Some(select::Type::Point(points)) => {
                let path = format!("{path}.point");
                match points.channels.is_empty() {
                    true => keyed(layers, &path)?,
                    false => through(&points.channels, Some(points.toggle), layers, &path)?,
                }
            }
            Some(select::Type::Lasso(lasso)) => {
                let path = format!("{path}.lasso");
                if lasso.keyed && !lasso.channels.is_empty() {
                    return Err(fail(
                        path,
                        "a keyed lasso selects by the `keys` of its layer, and names no `channels`",
                    ));
                }
                if lasso.cell.is_some() && (lasso.keyed || !lasso.channels.is_empty()) {
                    return Err(fail(
                        format!("{path}.cell"),
                        "only a lasso of rows takes `cell`, not a keyed lasso or a lasso of `channels`",
                    ));
                }
                non_negative(lasso.cell, &format!("{path}.cell"))?;
                if lasso.keyed {
                    keyed(layers, &path)?;
                }
                through(&lasso.channels, None, layers, &path)?;
            }
            None => {}
        }
        Ok(())
    }
}

/// The column that a selection through `channel` records in each of `layers` that draws it with
/// a field, which is one column: the `selection_field` of the layer's encoding, or its encoded
/// column. `None` when no layer draws the channel with a field. A tool of a plot acts on each of
/// its layers, so layers that record two columns through one channel are a failure.
fn recorded_column(layer: LayerRef<'_>, channel: Channel) -> Option<&str> {
    let encoding = layer.mark().and_then(|mark| mark.encoding(channel))?;
    match (encoding.selection_field.as_str(), encoding.kind.as_ref()) {
        ("", Some(Kind::DirectField(column) | Kind::ScaledField(column))) => Some(column.as_str()),
        ("", _) => None,
        (field, _) => Some(field),
    }
}

fn recorded(
    channel: Channel,
    layers: &[(LayerRef, &RecordBatch)],
    path: &str,
) -> Result<Option<String>> {
    let has_interactive = layers.len() > 1
        && layers
            .iter()
            .any(|(layer, _)| layer.interactive() && recorded_column(*layer, channel).is_some());
    let mut found: Option<String> = None;
    for (layer, _) in layers {
        if has_interactive && !layer.interactive() {
            continue;
        }
        let Some(column) = recorded_column(*layer, channel) else {
            continue;
        };
        match &found {
            Some(other) if other != column => {
                return Err(fail(
                    path,
                    format!(
                        "the layers of the plot record `{other}` and `{column}` through `{}`: a \
                         tool of a plot selects through a channel that its layers record as one \
                         column",
                        channel.field_name()
                    ),
                ));
            }
            _ => found = Some(column.to_string()),
        }
    }
    Ok(found)
}

/// Checks a selection at `path` that selects instances by the keys of the `layers` that it acts
/// on: its layer names keys, and a tool of a plot acts on layers that name the same keys.
fn keyed(layers: &[(LayerRef, &RecordBatch)], path: &str) -> Result<()> {
    let mut keys = layers.iter().map(|(layer, _)| layer.keys());
    let Some(first) = keys.next().filter(|keys| !keys.is_empty()) else {
        if layers
            .first()
            .is_some_and(|(layer, _)| layer.kind() == CoordKind::Canvas)
        {
            return Err(fail(
                path,
                "a canvas point selection needs `keys` on its layer",
            ));
        }
        return Err(fail(
            path,
            "the selection selects instances by the `keys` of its layer, which names none: name \
             the `channels` that it selects through, or give the layer its `keys`",
        ));
    };
    match keys.all(|other| other == first) {
        true => Ok(()),
        false => Err(fail(
            path,
            "the layers of the plot name different `keys`: a tool of a plot selects instances by \
             the keys that its layers share",
        )),
    }
}

/// Checks the channels of a point selection or a lasso at `path`, which acts on `layers`: each
/// is a first channel that a layer draws with a field, once. `toggle` is whether a point
/// selection toggles, and `None` for a lasso. A channel of lumps is the one channel of a point
/// selection, and so is a channel of spans of one that toggles. Neither is a channel of a lasso.
fn through(
    channels: &[i32],
    toggle: Option<bool>,
    layers: &[(LayerRef, &RecordBatch)],
    path: &str,
) -> Result<()> {
    for (index, raw) in channels.iter().enumerate() {
        let path = format!("{path}.channels[{index}]");
        let channel = Channel::try_from(*raw).unwrap_or_default();
        let name = channel.field_name();
        if crate::resolve::scale_channel(channel) != channel {
            return Err(fail(
                path,
                format!(
                    "`{name}` is the second channel of a pair, which a selection does not go \
                     through"
                ),
            ));
        }
        if channels[..index].contains(raw) {
            return Err(fail(path, format!("the selection names `{name}` twice")));
        }
        // The types of the columns that the layers draw through the channel.
        let mut types = Vec::new();
        for (layer, table) in layers {
            let Some(encoding) = layer.mark().and_then(|mark| mark.encoding(channel)) else {
                continue;
            };
            let Some(Kind::DirectField(column) | Kind::ScaledField(column)) = &encoding.kind else {
                return Err(fail(
                    path,
                    format!(
                        "`{name}` draws a constant, so a selection has no column to go through"
                    ),
                ));
            };
            types.extend(
                table
                    .column_by_name(column)
                    .map(|column| column.data_type()),
            );
        }
        if recorded(channel, layers, &path)?.is_none() {
            return Err(fail(
                path,
                format!("no layer of the selection draws `{name}`"),
            ));
        }
        let spans = types
            .iter()
            .any(|data_type| crate::span::is_span(data_type));
        let lumps = types
            .iter()
            .any(|data_type| crate::lump::is_lump(data_type));
        let reason = match (spans, lumps, toggle) {
            (true, _, None) => "draws spans, such as bins, which a lasso does not select through",
            (_, true, None) => "draws lumps, which a lasso does not select through",
            (true, _, Some(true)) if channels.len() != 1 => {
                "draws spans, such as bins, so it is the one channel of a point selection with \
                 `toggle`"
            }
            (_, true, Some(_)) if channels.len() != 1 => {
                "draws lumps, so it is the point selection's one channel"
            }
            _ => continue,
        };
        return Err(fail(path, format!("`{name}` {reason}")));
    }
    Ok(())
}

/// The type of a tooltip column `name`: resolves caller aliases through `encoding.selection_field`
/// and `DetailField.field` first, then falls back to literal table columns and partition columns.
fn tooltip_column_type(
    name: &str,
    layers: &[(LayerRef, &RecordBatch)],
    scope: &Scope,
    path: &str,
) -> Result<Option<DataType>> {
    if !name.is_empty() {
        for (layer, table) in layers {
            if let Some(mark) = layer.mark() {
                for (_, encoding) in mark.encodings() {
                    let Some(Kind::ScaledField(col) | Kind::DirectField(col)) =
                        encoding.kind.as_ref()
                    else {
                        continue;
                    };
                    if encoding.selection_field == name {
                        if let Some(column) = table.column_by_name(col) {
                            return Ok(Some(column.data_type().clone()));
                        }
                    }
                }
            }
            for entry in layer.detail() {
                if entry.field == name {
                    if let Some(column) = table.column_by_name(&entry.column) {
                        return Ok(Some(column.data_type().clone()));
                    }
                }
            }
        }
    }
    let tables: Vec<&RecordBatch> = layers.iter().map(|(_, table)| *table).collect();
    column_type(name, &tables, scope, path)
}

/// The type of the column `name` of the first of `tables` that has it, or `None` for a partition
/// column, and a failure for a column that neither has.
fn column_type(
    name: &str,
    tables: &[&RecordBatch],
    scope: &Scope,
    path: &str,
) -> Result<Option<DataType>> {
    if let Some(column) = tables.iter().find_map(|table| table.column_by_name(name)) {
        return Ok(Some(column.data_type().clone()));
    }
    if scope.partition.iter().any(|column| column == name) {
        return Ok(None);
    }
    Err(fail(
        path,
        format!("no table of the plot and no partition has a column `{name}`"),
    ))
}

fn polar_options(polar: &proto::Polar, path: &str) -> Result<()> {
    let [start, end, inner] = crate::resolve::polar_circle(polar);
    if !(start.is_finite() && end.is_finite() && end > start && end - start <= 360.0) {
        return Err(fail(
            path,
            "the end angle of a polar plot is more than its start angle and at most 360 degrees \
             past it",
        ));
    }
    if !(0.0..1.0).contains(&inner) {
        return Err(fail(
            format!("{path}.inner_radius"),
            "the inner radius of a polar plot is at least 0 and less than 1",
        ));
    }
    Ok(())
}

fn lon_lat(longitude: f64, latitude: f64, path: &str) -> Result<()> {
    if !(longitude.is_finite() && (-90.0..=90.0).contains(&latitude)) {
        return Err(fail(
            path,
            "a place has a finite longitude and a latitude from -90 to 90",
        ));
    }
    Ok(())
}

/// Checks a box of longitudes and latitudes, which an empty list leaves unset: four numbers, its
/// western, southern, eastern, and northern edges.
fn lon_lat_box(bounds: &[f64], path: &str) -> Result<()> {
    count(
        bounds,
        &[4],
        path,
        "a box takes four numbers: its western, southern, eastern, and northern edges",
    )?;
    if let [west, south, east, north] = bounds[..] {
        lon_lat(west, south, path)?;
        lon_lat(east, north, path)?;
        if south > north {
            return Err(fail(
                path,
                "the south edge of a box is at most its north edge",
            ));
        }
    }
    Ok(())
}

/// Fails for a list that is not empty and whose length is not one of `lengths`.
fn count(values: &[f64], lengths: &[usize], path: &str, rule: &str) -> Result<()> {
    if !values.is_empty() && !lengths.contains(&values.len()) {
        return Err(fail(path, format!("{rule}, not {}", values.len())));
    }
    Ok(())
}

/// The projection types that take a parameter.
#[derive(Clone, Copy)]
enum Takers {
    /// These types only.
    Only(&'static [ProjectionType]),
    /// The projections of the sphere: every type but `identity`, and the custom projections.
    Sphere,
}

/// The parameters of a geo plot that some projection types take: the path of each from the
/// options of the plot, whether the options set it, and the types that take it. A projection of
/// the type `identity` takes coordinates that are already projected, so it does not rotate,
/// center, clip, resample, or fit a box or the whole sphere, it shows no graticule, sphere, or
/// tiles, and a drag only slides its view.
#[allow(clippy::type_complexity)]
const PROJECTION_PARAMETERS: [(&str, fn(&proto::Geo) -> bool, Takers); 15] = {
    use ProjectionType as T;
    const CONIC: &[ProjectionType] = &[T::ConicConformal, T::ConicEqualArea, T::ConicEquidistant];
    fn of(geo: &proto::Geo) -> &proto::Projection {
        geo.projection.as_ref().expect(REQUIRED)
    }
    [
        (
            "projection.parallels",
            |geo| !of(geo).parallels.is_empty(),
            Takers::Only(CONIC),
        ),
        (
            "projection.parallel",
            |geo| of(geo).parallel.is_some(),
            Takers::Only(&[T::CylindricalEqualArea]),
        ),
        (
            "projection.coefficient",
            |geo| of(geo).coefficient.is_some(),
            Takers::Only(&[T::Hammer]),
        ),
        (
            "projection.reflect_x",
            |geo| of(geo).reflect_x,
            Takers::Only(&[T::Identity]),
        ),
        (
            "projection.reflect_y",
            |geo| of(geo).reflect_y,
            Takers::Only(&[T::Identity]),
        ),
        (
            "projection.rotate",
            |geo| !of(geo).rotate.is_empty(),
            Takers::Sphere,
        ),
        (
            "projection.center",
            |geo| !of(geo).center.is_empty(),
            Takers::Sphere,
        ),
        (
            "projection.clip",
            |geo| of(geo).clip.is_some(),
            Takers::Sphere,
        ),
        (
            "projection.precision",
            |geo| of(geo).precision.is_some(),
            Takers::Sphere,
        ),
        (
            "projection.whole_sphere",
            |geo| matches!(of(geo).fit, Some(projection::Fit::WholeSphere(_))),
            Takers::Sphere,
        ),
        (
            "projection.box",
            |geo| matches!(of(geo).fit, Some(projection::Fit::Box(_))),
            Takers::Sphere,
        ),
        (
            "graticule",
            |geo| {
                (geo.graticule.as_ref()).is_some_and(|graticule| graticule.display != Some(false))
            },
            Takers::Sphere,
        ),
        ("sphere", |geo| geo.sphere == Some(true), Takers::Sphere),
        ("tiles", |geo| geo.tiles.is_some(), Takers::Sphere),
        (
            "navigation.pan_mode",
            |geo| {
                (geo.navigation.as_ref()).is_some_and(|navigation| {
                    matches!(
                        proto::PanMode::try_from(navigation.pan_mode),
                        Ok(proto::PanMode::Longitude | proto::PanMode::Sphere)
                    )
                })
            },
            Takers::Sphere,
        ),
    ]
};

/// Checks that the options of a geo plot at `path` set only the parameters that its projection's
/// type takes, as `PROJECTION_PARAMETERS` lists them.
fn projection_takes(geo: &proto::Geo, path: &str) -> Result<()> {
    // The sphere's styles style the sphere that `sphere` draws, so they need it.
    let sphere_styles = [
        ("sphere_fill", !geo.sphere_fill.is_empty()),
        ("sphere_stroke", !geo.sphere_stroke.is_empty()),
        ("sphere_stroke_width", geo.sphere_stroke_width.is_some()),
    ];
    if let Some((field, _)) = sphere_styles.iter().find(|(_, set)| *set) {
        if geo.sphere != Some(true) {
            return Err(fail(
                format!("{path}.{field}"),
                "the styles of the sphere need `sphere`, which draws it",
            ));
        }
    }
    let projection = geo.projection.as_ref().expect(REQUIRED);
    // The type of a built-in projection, or `None` for a custom projection.
    let builtin = match projection.r#type.as_ref().expect(REQUIRED) {
        projection::Type::Builtin(builtin) => {
            Some(ProjectionType::try_from(*builtin).unwrap_or(ProjectionType::Unspecified))
        }
        projection::Type::Custom(_) => None,
    };
    for (parameter, sets, takers) in PROJECTION_PARAMETERS {
        if !sets(geo) {
            continue;
        }
        let (takes, which) = match takers {
            Takers::Only(types) => (
                builtin.is_some_and(|builtin| types.contains(&builtin)),
                types
                    .iter()
                    .map(|builtin| format!("`{}`", type_name(*builtin)))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Takers::Sphere => (
                builtin != Some(ProjectionType::Identity),
                "a projection of the sphere".to_string(),
            ),
        };
        if !takes {
            let found = match builtin {
                Some(builtin) => format!("`{}`", type_name(builtin)),
                None => "a custom projection".to_string(),
            };
            return Err(fail(
                format!("{path}.{parameter}"),
                format!("`{parameter}` applies only to {which}, not to {found}"),
            ));
        }
    }
    Ok(())
}

/// The name of a projection type, as a string names it: its value in lowercase without the prefix.
fn type_name(builtin: ProjectionType) -> String {
    let name = builtin.as_str_name();
    (name.strip_prefix("PROJECTION_TYPE_").unwrap_or(name)).to_lowercase()
}

/// A fractional track needs a positive factor. Concats and wraps also allow a cap.
pub(crate) fn track_size(track: &proto::Track, path: &str) -> Result<()> {
    match &track.size {
        Some(track::Size::Length(length)) => {
            non_negative(Some(f64::from(*length)), &format!("{path}.length"))?
        }
        Some(track::Size::Fr(fr)) => positive(Some(f64::from(*fr)), &format!("{path}.fr"))?,
        None => {}
    }
    if track.max.is_some() && !matches!(track.size, Some(track::Size::Fr(_))) {
        return Err(fail(
            format!("{path}.max"),
            "a track has a maximum only with fr",
        ));
    }
    positive(track.max.map(f64::from), &format!("{path}.max"))
}

/// Checks the sharing rules of a plot, a concat, or a wrap at `path`: a plot, whose layers share
/// one projection, sets no sharing of the projection.
fn resolve(resolve: Option<&proto::Resolve>, path: &str, plot: bool) -> Result<()> {
    let Some(resolve) = resolve else {
        return Ok(());
    };
    let path = format!("{path}.resolve");
    if plot && resolve.projection != 0 {
        return Err(fail(
            format!("{path}.projection"),
            "the layers of a plot share one projection, so its resolve sets no `projection`",
        ));
    }
    Ok(())
}

/// A facet names its column. The constructor of a facet takes no column, because the composition
/// that builds a facet sets it from its key, so the reader checks it here rather than through
/// `required`.
fn facet_column(facet: &proto::Facet, path: &str) -> Result<()> {
    match facet.column.is_empty() {
        true => Err(fail(
            format!("{path}.column"),
            "`column` is required and not empty",
        )),
        false => Ok(()),
    }
}

/// Whether a geo plot's projection is orthogonal and unrotated enough for `Navigate.selection`
/// to map the visible screen rectangle to exact longitude/latitude (or planar) intervals.
fn geo_is_orthogonal_for_navigate(geo: &proto::GeoPlot) -> bool {
    let Some(options) = geo.options.as_ref() else {
        return false;
    };
    let Some(projection) = options.projection.as_ref() else {
        return false;
    };
    let Some(&projection::Type::Builtin(raw)) = projection.r#type.as_ref() else {
        return false;
    };
    let Ok(builtin) = ProjectionType::try_from(raw) else {
        return false;
    };
    match builtin {
        ProjectionType::Identity => true,
        ProjectionType::Equirectangular
        | ProjectionType::Mercator
        | ProjectionType::Miller
        | ProjectionType::CylindricalEqualArea => {
            let pitch = projection.rotate.get(1).copied().unwrap_or(0.0);
            let roll = projection.rotate.get(2).copied().unwrap_or(0.0);
            let antimeridian_clip = matches!(
                projection.clip.as_ref().and_then(|c| c.clip.as_ref()),
                None | Some(spherical_clip::Clip::Antimeridian(_))
            );
            let not_sphere_pan = options
                .navigation
                .as_ref()
                .and_then(|n| proto::PanMode::try_from(n.pan_mode).ok())
                != Some(proto::PanMode::Sphere);
            pitch == 0.0 && roll == 0.0 && antimeridian_clip && not_sphere_pan
        }
        _ => false,
    }
}

/// Whether a navigation of `plot` moves a channel whose scale domain, on an encoding of one of its
/// `layers`, reads a selection.
fn navigates_selection(plot: &proto::Plot, kind: CoordKind, layers: &[LayerRef]) -> bool {
    let moved: Vec<Channel> = (plot.tools.iter())
        .filter_map(|tool| match &tool.kind {
            Some(tool::Kind::Navigate(navigate)) => Some(navigate),
            _ => None,
        })
        .flat_map(|navigate| match navigate.channels.is_empty() {
            true => kind.navigated().to_vec(),
            false => (navigate.channels.iter())
                .map(|channel| Channel::try_from(*channel).unwrap_or_default())
                .collect(),
        })
        .collect();
    (layers.iter().filter_map(|layer| layer.mark())).any(|mark| {
        mark.encodings().any(|(channel, encoding)| {
            let domain = (encoding.scale.as_ref()).and_then(|scale| scale.domain.as_ref());
            moved.contains(&channel) && matches!(domain, Some(proto::scale::Domain::Selection(_)))
        })
    })
}

/// Checks the labels of a facet, which always show, and which take an angle and a margin.
fn facet_labels(labels: Option<&proto::Labels>, path: &str) -> Result<()> {
    shown_labels(labels, path, "a facet")?;
    label_settings(labels, path, "a facet", &["angle", "margin"])
}

impl proto::Layout {
    /// Only an explicit select popup delegates focus to its trigger.
    pub fn select_list(&self) -> Option<&Self> {
        if !self.action.as_ref()?.select_mode {
            return None;
        }
        let Node::Layout(child) = self.children.get(1)?.node.as_ref()? else {
            return None;
        };
        child.listbox.as_ref().map(|_| child)
    }

    /// Check declarations shared by SQL binding and chart validation. The
    /// active direction and wrapping combination depends on the cascade.
    pub(crate) fn check_options(&self, path: &str) -> Result<()> {
        for (name, template) in [
            ("grid_template_columns", &self.grid_template_columns),
            ("grid_template_rows", &self.grid_template_rows),
        ] {
            let Some(template) = template else { continue };
            let tracks = &template.tracks;
            if tracks.is_empty() {
                return Err(fail(
                    path,
                    format!("{name} must contain at least one track"),
                ));
            }
            if tracks.len() > crate::grid::MAX_TRACKS {
                return Err(fail(path, format!("{name} exceeds the grid track limit")));
            }
            for (i, t) in tracks.iter().enumerate() {
                let track_path = format!("{path}.{name}[{i}]");
                if t.max.is_some() {
                    return Err(fail(track_path, "grid templates do not support track max"));
                }
                track_size(t, &track_path)?;
            }
        }
        if self.interactive() && self.id.is_empty() {
            return Err(fail(path, "an interactive layout needs an id"));
        }
        if !self.keys.is_empty() && !self.interactive() {
            return Err(fail(path, "layout keys require interactive => TRUE"));
        }
        for (i, key) in self.keys.iter().enumerate() {
            if self.keys[..i].contains(key) {
                return Err(fail(path, format!("duplicate layout key `{key}`")));
            }
        }
        for (name, value) in [
            ("border_width", self.border_width),
            ("border_radius", self.border_radius),
            ("row_gap", self.row_gap),
            ("column_gap", self.column_gap),
            ("padding_top", self.padding_top),
            ("padding_right", self.padding_right),
            ("padding_bottom", self.padding_bottom),
            ("padding_left", self.padding_left),
        ] {
            non_negative(value.map(f64::from), &format!("{path}.{name}"))?;
        }
        classes(&self.classes, path)?;
        role(&self.role, path)?;
        non_negative(self.gap.map(f64::from), &format!("{path}.gap"))?;
        non_negative(self.padding.map(f64::from), &format!("{path}.padding"))?;
        Ok(())
    }
}

impl proto::LayoutItem {
    pub(crate) fn check_hosted(&self) -> std::result::Result<(), &'static str> {
        if self.flex_grow.is_some()
            || self.flex_shrink.is_some()
            || self.basis.is_some()
            || self.row.is_some()
            || self.column.is_some()
            || self.row_span.is_some()
            || self.column_span.is_some()
            || self.reserve
        {
            return Err("flex, grid and reserve options require a child of a layout");
        }
        self.check()
    }

    pub fn check(&self) -> std::result::Result<(), &'static str> {
        if self.row.is_some() != self.column.is_some() {
            return Err("item row and column must be supplied together");
        }
        self.check_values()
    }

    /// Validate known values even when other options are still expressions.
    pub fn check_values(&self) -> std::result::Result<(), &'static str> {
        use proto::layout_item::Basis;
        if [self.row, self.column, self.row_span, self.column_span].contains(&Some(0)) {
            return Err("grid starts and spans must be positive");
        }
        if self
            .classes
            .iter()
            .any(|class| class.is_empty() || class.chars().any(char::is_whitespace))
        {
            return Err("each item class must be nonempty and contain no whitespace");
        }
        let basis = match self.basis {
            Some(Basis::AutoBasis(false)) => return Err("auto_basis must be true"),
            Some(Basis::FlexBasis(n)) => Some(n),
            _ => None,
        };
        let flexible = [
            self.flex_grow,
            self.flex_shrink,
            self.width,
            self.height,
            basis,
            self.min_width,
            self.max_width,
            self.min_height,
            self.max_height,
        ];
        if flexible
            .into_iter()
            .flatten()
            .any(|n| !n.is_finite() || n < 0.)
        {
            return Err("item dimensions and flex factors must be finite and nonnegative");
        }
        Ok(())
    }
}

pub(crate) fn check_guide(guide: &proto::Guide, path: &str) -> Result<()> {
    if let Some(item) = &guide.item {
        item.check_hosted().map_err(|e| fail(path, e))?;
    }
    for (i, &channel) in guide.inherit_scales.iter().enumerate() {
        if !crate::resolve::inheritable_channels().any(|c| c as i32 == channel)
            || guide.inherit_scales[..i].contains(&channel)
        {
            return Err(fail(
                path,
                "inherit_scales needs distinct non-position channels with scales",
            ));
        }
    }
    Ok(())
}
