//! The methods of the builders that are not fields of the format: the building of a chart, a
//! finished chart as a node of a builder tree, the overlay of plots, and partition values of
//! nodes, from a table or one by one.

use std::collections::HashMap;

use arrow::{
    array::{ArrayRef, RecordBatch, UInt32Array},
    compute::{cast, take_record_batch, SortOptions},
    datatypes::DataType,
    row::{RowConverter, SortField},
};

use crate::{
    builder::{Finish, PartitionOrder, Parts, Syntaxes, Value},
    layer::CoordKind,
    proto::{
        self, node::Node, plot::Coord, ChartBuilder, NodeBuilder, PartitionValue,
        PartitionValueBuilder, Plot, PlotBuilder,
    },
    Chart, ChartError, FORMAT_VERSION,
};

impl Chart {
    /// A builder of a chart with its root, the builder of the message
    /// [`proto::Chart`](crate::proto::Chart), whose [`build`](ChartBuilder::build) returns a
    /// checked chart. The root is a node, such as a plot, a concat, or a finished chart.
    pub fn builder(root: impl Into<NodeBuilder>) -> ChartBuilder {
        proto::Chart::new(root)
    }
}

impl ChartBuilder {
    /// The chart: the builder's message with the version of the format, the tables and the values
    /// that its references refer to, and the selections, the modes, the variables, and the format
    /// syntaxes of the charts that it embeds, read as [`Chart::from_parts`] reads a chart: with its
    /// absent scales inferred, checked against every rule of the format, and in its canonical form.
    ///
    /// The selections, the modes, and the variables of the embedded charts join the builder's own,
    /// after them. A format syntax that the builder or one embedded chart sets is the chart's, and
    /// two different syntaxes are an error. The width, the height, and the padding of an embedded
    /// chart do not carry over.
    pub fn build(self) -> Result<Chart, ChartError> {
        let ChartBuilder { mut message, parts } = self;
        parts.error("")?;
        for embedded in &parts.syntaxes {
            agree(
                &mut message.number_format_syntax,
                &embedded.number,
                "number_format_syntax",
                &embedded.path,
            )?;
            agree(
                &mut message.datetime_format_syntax,
                &embedded.datetime,
                "datetime_format_syntax",
                &embedded.path,
            )?;
        }
        message.selections.extend(parts.selections);
        message.modes.extend(parts.modes);
        message.variables.extend(parts.variables);
        message.version = FORMAT_VERSION;
        let (tables, streams): (Vec<RecordBatch>, Vec<_>) = parts.tables.into_iter().unzip();
        Chart::read_parts(message, tables, streams, parts.values)
    }
}

/// Sets `known` to `syntax`, the syntax of the chart at `path`, when it is empty, where two
/// different syntaxes are an error.
fn agree(known: &mut String, syntax: &str, field: &str, path: &str) -> Result<(), ChartError> {
    if syntax.is_empty() {
        return Ok(());
    }
    if known.is_empty() {
        *known = syntax.to_string();
        return Ok(());
    }
    match known == syntax {
        true => Ok(()),
        false => Err(ChartError::invalid(
            path,
            format!(
                "the chart here has the {field} `{syntax}`, and the chart that embeds it has \
                 `{known}`, which is a conflict"
            ),
        )),
    }
}

/// A finished chart as a node: its root, with its tables, their IPC streams, its values, its
/// selections, its modes, its variables, and its format syntaxes, which [`ChartBuilder::build`]
/// merges.
impl From<Chart> for NodeBuilder {
    fn from(chart: Chart) -> Self {
        let Chart {
            mut message,
            tables,
            streams,
            values,
        } = chart;
        let root = message.root.take().expect("a valid chart has a root");
        let parts = Parts {
            tables: tables.into_iter().zip(streams).collect(),
            values,
            selections: std::mem::take(&mut message.selections),
            modes: std::mem::take(&mut message.modes),
            variables: std::mem::take(&mut message.variables),
            syntaxes: vec![Syntaxes {
                path: String::new(),
                number: message.number_format_syntax,
                datetime: message.datetime_format_syntax,
            }],
            errors: Vec::new(),
            datum: Some(String::new()),
            tabular: Some(String::new()),
            overlays: Vec::new(),
        };
        NodeBuilder {
            message: root,
            parts,
        }
    }
}

impl NodeBuilder {
    /// Adds partition values to the member of the node, whichever it is, as its `partition` field
    /// describes, such as the value of the cell of a finished chart in a facet:
    /// `NodeBuilder::from(chart).partition([..])`. A node without a member is an error of
    /// [`ChartBuilder::build`].
    pub fn partition(
        mut self,
        values: impl IntoIterator<Item = impl Into<PartitionValueBuilder>>,
    ) -> Self {
        for value in values {
            let NodeBuilder { message, parts } = &mut self;
            let (member, partition) = match message.node.as_mut() {
                Some(Node::Plot(plot)) => ("plot", &mut plot.partition),
                Some(Node::Concat(concat)) => ("concat", &mut concat.partition),
                Some(Node::Wrap(wrap)) => ("wrap", &mut wrap.partition),
                Some(Node::Layout(n)) => ("layout", &mut n.partition),
                Some(Node::Text(n)) => ("text", &mut n.partition),
                Some(Node::Empty(empty)) => ("empty", &mut empty.partition),
                Some(Node::Widget(_)) => {
                    parts.errors.push((
                        "widget".to_string(),
                        "a widget leaf takes no partition value".to_string(),
                    ));
                    continue;
                }
                None => {
                    parts.errors.push((
                        String::new(),
                        "a node without a member takes no partition value".to_string(),
                    ));
                    continue;
                }
            };
            let path = format!("{member}.partition[{}]", partition.len());
            let value: PartitionValue = parts.embed(&path, value.into());
            partition.push(value);
        }
        self
    }
}

impl proto::Node {
    /// One node for each distinct value of the column `column` of `batch`, in the order `order`:
    /// `cell` builds each node from the rows that hold the value, and the node's partition declares
    /// the value. The rows keep their order in `batch` and keep the key column. The value has the
    /// Arrow type of the column, and a dictionary column gives the type of its values. A null key
    /// forms its own node, last in both sorted orders, and NaN sorts above every number.
    ///
    /// Two nested calls build a facet grid: a column concat that facets the rows, of row concats
    /// that facet the columns. The function adds no empty cells. It fails when `batch` has no
    /// column `column`, and with the first error of `cell`.
    pub fn partitions<N: Into<NodeBuilder>>(
        batch: &RecordBatch,
        column: &str,
        order: PartitionOrder,
        mut cell: impl FnMut(RecordBatch) -> Result<N, ChartError>,
    ) -> Result<Vec<NodeBuilder>, ChartError> {
        let key = batch.column_by_name(column).ok_or_else(|| {
            ChartError::invalid(column, format!("the table has no column `{column}`"))
        })?;
        let key: ArrayRef = match key.data_type() {
            DataType::Dictionary(_, values) => cast(key, values)?,
            _ => key.clone(),
        };
        let options = SortOptions {
            descending: order == PartitionOrder::Descending,
            nulls_first: false,
        };
        let converter = RowConverter::new(vec![SortField::new_with_options(
            key.data_type().clone(),
            options,
        )])?;
        let rows = converter.convert_columns(std::slice::from_ref(&key))?;
        // The rows of each value, in the order in which the values first appear.
        let mut groups: Vec<(Vec<u8>, Vec<u32>)> = Vec::new();
        let mut known: HashMap<Vec<u8>, usize> = HashMap::new();
        for (index, row) in rows.iter().enumerate() {
            let bytes = row.as_ref().to_vec();
            match known.get(&bytes) {
                Some(group) => groups[*group].1.push(index as u32),
                None => {
                    known.insert(bytes.clone(), groups.len());
                    groups.push((bytes, vec![index as u32]));
                }
            }
        }
        // The encoded rows compare in the order of `options`, and the values are distinct.
        if order != PartitionOrder::Appearance {
            groups.sort_by(|a, b| a.0.cmp(&b.0));
        }
        (groups.into_iter())
            .map(|(_, indices)| {
                let value = key.slice(indices[0] as usize, 1);
                let rows = take_record_batch(batch, &UInt32Array::from(indices))?;
                let node: NodeBuilder = cell(rows)?.into();
                Ok(node.partition([PartitionValue::new(column, Value::scalar(value))]))
            })
            .collect()
    }
}

impl Plot {
    /// A builder of a plot of the layers of `plots`, which gives the plot its coordinate system,
    /// with the widgets of the widget leaves among them, as [`PlotBuilder::overlay`] describes.
    pub fn overlay(plots: impl IntoIterator<Item = impl Into<NodeBuilder>>) -> PlotBuilder {
        PlotBuilder::default().overlay(plots)
    }
}

impl PlotBuilder {
    /// Adds plots whose layers join this plot, finished charts or builders whose roots are plots of
    /// the plot's coordinate system. The plot's own fields win whenever they are set, and
    /// otherwise:
    ///
    /// - the id, the title, the attribution, the sizes, and the options of the coordinate system
    ///   are those that one overlaid plot sets, where two different values are an error
    /// - the sharing of a channel that the plot's resolve sets wins over the overlaid plots', which
    ///   are those that one overlaid plot sets, where two different sharings are an error
    /// - the tools are those of the plot, then those of the overlaid plots, where the overlaid
    ///   plots' navigations join when they are equal and are a conflict when they differ, and give
    ///   way to a navigation of the plot itself, and the classes are those of the plot, then the
    ///   overlaid plots' classes that the plot lacks
    /// - the plot's own layers come first, then the layers of each overlaid plot in order, and the
    ///   partition values of each overlaid plot move to its layers
    /// - the plot keeps its own role, and the role of each overlaid plot moves to its layers, before
    ///   the roles that they hold from overlays inside it, so the outermost role comes first
    /// - the plot's own widgets come first, then the widgets of each overlaid plot in order, and a
    ///   plot declares the id of a widget once, so two overlaid plots that declare one widget
    ///   are an error of the chart
    /// - an overlaid plot with a `guide` joins the plot's guides and not its layers, after the
    ///   plot's own guides and the guides of the overlaid plots before it, and an overlay of
    ///   guides alone, on a plot without layers of its own, is an error
    ///
    /// An overlaid node can also be a widget leaf, a finished chart or a builder whose root is one,
    /// at any place among the plots. The plot keeps widgets and component views in declaration
    /// order. An overlay of widget leaves alone needs a plot with layers to hold the widgets.
    pub fn overlay(mut self, plots: impl IntoIterator<Item = impl Into<NodeBuilder>>) -> Self {
        self.parts
            .overlays
            .extend(plots.into_iter().map(Into::into));
        self
    }
}

impl proto::Plot {
    /// Declaration order on each side. Consuming one item per occurrence keeps
    /// indices implicit even when merging the controls of several plots.
    pub(crate) fn controls(&self) -> Vec<proto::ControlKind> {
        use proto::ControlKind::*;
        if self.control_order.is_empty() {
            return std::iter::repeat_n(Widget, self.widgets.len())
                .chain(std::iter::repeat_n(Plot, self.guides.len()))
                .chain(std::iter::repeat_n(View, self.guide_views.len()))
                .collect();
        }
        self.control_order
            .iter()
            .map(|&kind| proto::ControlKind::try_from(kind).unwrap_or_default())
            .collect()
    }
}

/// A plot's builder ends with the plots that it overlays merged into the plot, and the widgets of
/// the widget leaves that it overlays among the plot's widgets.
impl Finish for proto::Plot {
    fn finish(mut message: Self, mut parts: Parts) -> (Self, Parts) {
        let overlays = std::mem::take(&mut parts.overlays);
        let mut plots = Vec::with_capacity(overlays.len());
        use proto::ControlKind as Kind;
        let mut order = message.controls();
        for (index, overlay) in overlays.into_iter().enumerate() {
            let path = format!("overlay[{index}]");
            let node = parts.embed(&path, overlay);
            match node.node {
                Some(ref view) if view.view().is_some_and(|v| v.guide.is_some()) => {
                    order.push(Kind::View);
                    message.guide_views.push(node);
                }
                Some(Node::Plot(plot)) if plot.guide.is_some() => {
                    order.push(Kind::Plot);
                    message.guides.push(plot);
                }
                Some(Node::Plot(mut plot)) => {
                    order.extend(plot.controls());
                    message.widgets.append(&mut plot.widgets);
                    message.guides.append(&mut plot.guides);
                    message.guide_views.append(&mut plot.guide_views);
                    plots.push((path, plot));
                }
                Some(Node::Widget(leaf)) => {
                    if let Some(widget) = leaf.widget {
                        order.push(Kind::Widget);
                        message.widgets.push(widget);
                    }
                }
                _ => parts.errors.push((
                    path,
                    "an overlaid node is a plot or a widget leaf".to_string(),
                )),
            }
        }
        if plots.is_empty() && !message.widgets.is_empty() && message.coord.is_none() {
            parts.errors.push((
                "overlay".to_string(),
                "an overlay of widget leaves alone has no plot that holds their widgets"
                    .to_string(),
            ));
        }
        if plots.is_empty()
            && (!message.guides.is_empty() || !message.guide_views.is_empty())
            && message.coord.is_none()
        {
            parts.errors.push((
                "overlay".to_string(),
                "an overlay of guides alone has no plot that holds the guides".to_string(),
            ));
        }
        if !plots.is_empty() {
            if let Err((path, reason)) = merge(&mut message, plots) {
                parts.errors.push((path, reason));
            }
        }
        message.control_order = order.into_iter().map(|kind| kind as i32).collect();
        (message, parts)
    }
}

type Conflict = (String, String);

/// Merges `plots`, each at its path from the plot, into `plot`.
fn merge(plot: &mut proto::Plot, plots: Vec<(String, proto::Plot)>) -> Result<(), Conflict> {
    let kind = CoordKind::of(plot)
        .or_else(|| CoordKind::of(&plots[0].1))
        .ok_or_else(|| {
            (
                plots[0].0.clone(),
                "an overlaid plot has a coordinate system".to_string(),
            )
        })?;
    if let Some((path, _)) = (plots.iter()).find(|(_, child)| CoordKind::of(child) != Some(kind)) {
        return Err((
            path.clone(),
            format!(
                "an overlaid plot is a plot of the coordinate system of the plot, which is {}",
                kind.name()
            ),
        ));
    }
    if plot.id.is_empty() {
        plot.id = pick(
            plots
                .iter()
                .map(|(path, child)| (path, (!child.id.is_empty()).then(|| child.id.clone()))),
            "id",
        )?
        .unwrap_or_default();
    }
    if plot.title.is_none() {
        plot.title = pick(
            plots
                .iter()
                .map(|(path, child)| (path, child.title.clone())),
            "title",
        )?;
    }
    if plot.attribution.is_none() {
        plot.attribution = pick(
            plots
                .iter()
                .map(|(path, child)| (path, child.attribution.clone())),
            "attribution",
        )?;
    }
    macro_rules! inherit_size {
        ($field:ident) => {
            if plot.$field.is_none() {
                plot.$field = pick(
                    plots.iter().map(|(path, child)| (path, child.$field)),
                    stringify!($field),
                )?;
            }
        };
    }
    // An outer fixed size replaces flexible hints on that axis, and an
    // outer minimum or preference replaces a child's fixed size. Otherwise
    // merge the hints independently so different layers can supply bounds.
    macro_rules! inherit_axis {
        ($length:ident, $min:ident, $preferred:ident, $max:ident) => {
            if plot.$length.is_none() {
                if plot.$min.is_none() && plot.$preferred.is_none() {
                    inherit_size!($length);
                }
                inherit_size!($min);
                inherit_size!($preferred);
                inherit_size!($max);
            }
        };
    }
    inherit_axis!(width, min_width, preferred_width, max_width);
    inherit_axis!(height, min_height, preferred_height, max_height);
    // The plot's own sharing of a channel wins, and the overlaid plots' sharings of a channel
    // that the plot leaves unset must agree.
    let mut resolve = plot.resolve.take().unwrap_or_default();
    for channel in crate::resolve::RESOLVE_CHANNELS {
        let own = crate::resolve::resolve_sharing(&resolve, channel);
        if own != 0 {
            continue;
        }
        let sharings = (plots.iter()).map(|(path, child)| {
            let sharing = (child.resolve.as_ref())
                .map(|resolve| crate::resolve::resolve_sharing(resolve, channel))
                .filter(|sharing| *sharing != 0);
            (path, sharing)
        });
        let field = format!("resolve.{}", channel.field_name());
        if let Some(sharing) = pick(sharings, &field)? {
            *crate::resolve::resolve_sharing_mut(&mut resolve, channel)
                .expect("a channel of `Resolve`") = sharing;
        }
    }
    plot.resolve = (resolve != proto::Resolve::default()).then_some(resolve);
    // A plot navigates in one way: its own navigation wins, and the overlaid plots' navigations
    // join when they are equal and are a conflict when they differ.
    let is_navigation =
        |tool: &&proto::Tool| matches!(tool.kind, Some(proto::tool::Kind::Navigate(_)));
    let own_navigation = plot.tools.iter().any(|tool| is_navigation(&tool));
    let mut navigation: Option<(&proto::Tool, &String)> = None;
    for (path, child) in &plots {
        for tool in &child.tools {
            if is_navigation(&tool) {
                match navigation {
                    _ if own_navigation => continue,
                    Some((known, _)) if known == tool => continue,
                    Some((_, first)) => {
                        return Err((
                            path.clone(),
                            format!(
                                "the overlaid plot declares a navigation other than that of \
                                 `{first}`, which is a conflict"
                            ),
                        ))
                    }
                    None => navigation = Some((tool, path)),
                }
            }
            plot.tools.push(tool.clone());
        }
    }
    for (_, child) in &plots {
        for class in &child.classes {
            if !plot.classes.contains(class) {
                plot.classes.push(class.clone());
            }
        }
    }
    // The options of the plot's own coordinate system win over those of the overlaid plots.
    if let Some(Coord::Canvas(canvas)) = &mut plot.coord {
        canvas.normalize_options();
    }
    // A layer can supply just one Cartesian setting. Pick each field with
    // its own source path so a conflict names the two layers that set it.
    if kind == CoordKind::Cartesian && !has_options(plot.coord.as_ref()) {
        let options = plots.iter().filter_map(|(path, child)| {
            let Coord::Cartesian(cartesian) = child.coord.as_ref()? else {
                return None;
            };
            Some((path, cartesian.options.as_ref()?))
        });
        if options.clone().next().is_some() {
            let merged = proto::Cartesian {
                aspect_ratio: pick(
                    options.clone().map(|(path, o)| (path, o.aspect_ratio)),
                    "options",
                )?,
                inset_x: pick(
                    options.clone().map(|(path, o)| (path, o.inset_x)),
                    "inset_x",
                )?,
                inset_y: pick(options.map(|(path, o)| (path, o.inset_y)), "inset_y")?,
            };
            let coord = plot
                .coord
                .get_or_insert_with(|| Coord::Cartesian(Default::default()));
            if let Coord::Cartesian(cartesian) = coord {
                cartesian.options = Some(merged);
            }
        }
    }
    let own_options = has_options(plot.coord.as_ref());
    let mut coord = plot.coord.take();
    let mut options_path: Option<String> = None;
    for (path, child) in plots {
        let mut child_coord = child
            .coord
            .expect("an overlaid plot has a coordinate system");
        if let Coord::Canvas(canvas) = &mut child_coord {
            canvas.normalize_options();
        }
        coord = Some(merge_coord(
            coord,
            child_coord,
            &child.partition,
            &child.role,
            &path,
            own_options,
            &mut options_path,
        )?);
    }
    plot.coord = coord;
    Ok(())
}

/// Whether `coord` holds the options of its coordinate system.
fn has_options(coord: Option<&Coord>) -> bool {
    match coord {
        Some(Coord::Cartesian(cartesian)) => cartesian.options.is_some(),
        Some(Coord::Canvas(canvas)) => canvas.options.is_some(),
        Some(Coord::Polar(polar)) => polar.options.is_some(),
        Some(Coord::Geo(geo)) => geo.options.is_some(),
        None => false,
    }
}

/// `coord` with the layers of `child`, the overlaid plot at `path`, each with the plot partition
/// `partition` and with the overlaid plot's role `role` before the roles that overlays moved to
/// it already. Unless the plot's own options win, the options of `child` merge into those of
/// `coord`, where two different options are an error.
fn merge_coord(
    coord: Option<Coord>,
    child: Coord,
    partition: &[proto::PartitionValue],
    role: &str,
    path: &str,
    own_options: bool,
    options_path: &mut Option<String>,
) -> Result<Coord, Conflict> {
    macro_rules! merge {
        ($variant:ident, $message:ident, $own:expr, $child:expr) => {{
            let mut own: proto::$message = $own.unwrap_or_default();
            if !own_options {
                match (&own.options, $child.options) {
                    (_, None) => {}
                    (None, Some(options)) => {
                        own.options = Some(options);
                        *options_path = Some(path.to_string());
                    }
                    (Some(known), Some(options)) if *known != options => {
                        return Err((
                            path.to_string(),
                            conflict("options", options_path.as_deref()),
                        ))
                    }
                    _ => {}
                }
            }
            for mut layer in $child.layers {
                let mut values = partition.to_vec();
                values.append(&mut layer.partition);
                layer.partition = values;
                if !role.is_empty() {
                    layer.overlay_roles.insert(0, role.to_string());
                }
                own.layers.push(layer);
            }
            Coord::$variant(own)
        }};
    }
    Ok(match (coord, child) {
        (None, Coord::Cartesian(child)) => merge!(Cartesian, CartesianPlot, None, child),
        (Some(Coord::Cartesian(own)), Coord::Cartesian(child)) => {
            merge!(Cartesian, CartesianPlot, Some(own), child)
        }
        (None, Coord::Canvas(child)) => merge!(Canvas, CanvasPlot, None, child),
        (Some(Coord::Canvas(own)), Coord::Canvas(child)) => {
            merge!(Canvas, CanvasPlot, Some(own), child)
        }
        (None, Coord::Polar(child)) => merge!(Polar, PolarPlot, None, child),
        (Some(Coord::Polar(own)), Coord::Polar(child)) => {
            merge!(Polar, PolarPlot, Some(own), child)
        }
        (None, Coord::Geo(child)) => merge!(Geo, GeoPlot, None, child),
        (Some(Coord::Geo(own)), Coord::Geo(child)) => merge!(Geo, GeoPlot, Some(own), child),
        _ => unreachable!("the overlaid plots are of the plot's coordinate system"),
    })
}

/// The value that the overlaid plots set, each at its path, where two different values are an
/// error at the path of the second.
fn pick<'a, T: PartialEq>(
    values: impl IntoIterator<Item = (&'a String, Option<T>)>,
    field: &str,
) -> Result<Option<T>, Conflict> {
    let mut picked: Option<(T, &'a String)> = None;
    for (path, value) in values {
        let Some(value) = value else {
            continue;
        };
        match &picked {
            Some((known, first)) if *known != value => {
                return Err((path.clone(), conflict(field, Some(first))))
            }
            Some(_) => {}
            None => picked = Some((value, path)),
        }
    }
    Ok(picked.map(|(value, _)| value))
}

/// The reason of a conflict of `field` with the overlaid plot at `first`.
fn conflict(field: &str, first: Option<&str>) -> String {
    match first {
        Some(first) => format!(
            "the overlaid plot sets `{field}` to a value other than that of `{first}`, which is a \
             conflict"
        ),
        None => format!("the overlaid plot sets `{field}` to a value other than another's"),
    }
}
