//! The calls of mark functions: a [`MarkCall`] takes the channel arguments, the properties, the
//! options of the plot and the layer, and `coord` of a call, checks them by the rules of its mark,
//! and gives a [`MarkTemplate`], which builds the chart of one layer from a table.

use arrow::array::{ArrayRef, RecordBatch};
use prost::{bytes::Bytes, Message};

use super::{
    check_role,
    generated::{
        apply_all_encoding, apply_all_mark_options, to_canvas, to_cartesian, to_geo, to_polar,
        PARAMS_ENCODING, PARAMS_MARK_OPTIONS,
    },
    Arg, ArgError, ChannelFunction, FormatSyntaxes, Kind, Mark, COORD,
};
use crate::{
    builder::{from_fragment, to_fragment, Build, Builder, Parts, Value},
    layer::MarkMessage,
    proto::{self, ConditionalValue, Encoding, EncodingBuilder, Plot},
    validate::{is_position, scales_numbers, scales_strings},
    Chart, ChartError, CoordKind,
};

/// What a channel or one of its conditional values draws: a column or a value, of a kind.
enum Read {
    Field(Kind, String),
    Value(Kind, Value),
}

/// A mark in the `mark` oneof of its layer.
pub(crate) enum LayerMark {
    Canvas(proto::canvas_layer::Mark),
    Cartesian(proto::cartesian_layer::Mark),
    Polar(proto::polar_layer::Mark),
    Geo(proto::geo_layer::Mark),
}

impl LayerMark {
    fn as_mark(&mut self) -> &mut dyn MarkMessage {
        match self {
            Self::Canvas(mark) => mark,
            Self::Cartesian(mark) => mark,
            Self::Polar(mark) => mark,
            Self::Geo(mark) => mark,
        }
    }
}

/// The function that applies the arguments of the properties of a mark to its message and its
/// parts.
pub(crate) type ApplyProperties =
    fn(&mut LayerMark, &mut Parts, &[Option<Arg>]) -> Result<(), ArgError>;

/// The argument of a channel: a field, which names a column of the layer's table, or a value,
/// an array of one element, which can be a null of a type.
#[derive(Clone, Debug)]
pub enum ChannelArg {
    Field(String),
    Value(ArrayRef),
}

/// A conditional value of a channel: the rows that `predicate` selects draw `arg`, of the kind
/// `kind`, or of the channel's default kind for `None`, in place of the channel's own value.
#[derive(Clone, Debug)]
pub struct Conditional {
    pub predicate: proto::Predicate,
    pub arg: ChannelArg,
    pub kind: Option<Kind>,
}

impl super::Channel {
    /// The kind that a bare field of the channel takes: scaled on a channel that scales strings,
    /// such as `color`, and direct on another, such as `text`.
    pub fn field_kind(&self) -> Kind {
        match !self.coord.direct_position(self.channel) && scales_strings(self.channel) {
            true => Kind::Scaled,
            false => Kind::Direct,
        }
    }

    /// The kind that a bare value of the channel takes: scaled on a channel that scales numbers,
    /// such as `y` for a reference line, and direct on another, such as `fill`.
    pub fn value_kind(&self) -> Kind {
        match !self.coord.direct_position(self.channel) && scales_numbers(self.channel) {
            true => Kind::Scaled,
            false => Kind::Direct,
        }
    }
}

impl Mark {
    /// A call of the mark function, without arguments.
    pub fn call(&'static self) -> MarkCall {
        MarkCall {
            mark: self,
            layer: (self.mark)(),
            parts: Parts::default(),
            options: None,
            plot: Builder::default(),
            layer_options: Builder::default(),
            columns: Vec::new(),
            detail: Vec::new(),
            selections: Vec::new(),
        }
    }
}

/// A call of a mark function, which takes its arguments one at a time. Each step fails with the
/// first error of its arguments.
pub struct MarkCall {
    mark: &'static Mark,
    layer: LayerMark,
    parts: Parts,
    options: Option<proto::Fragment>,
    /// The options of the call's plot, which hold the tools that the call declares until `bind`
    /// places them.
    plot: Builder<proto::Plot>,
    /// The options of the call's layer: its id, classes, keys, role, and interactivity.
    layer_options: Builder<proto::CartesianLayer>,
    columns: Vec<String>,
    detail: Vec<proto::DetailField>,
    selections: Vec<(String, proto::SelectionResolution)>,
}

impl MarkCall {
    /// Declares `selections` in the call's chart, each a name and a resolution, as a binding
    /// declares the selections that its select tools write and its conditions test, so that
    /// every chart of one document declares them.
    pub fn selections(
        &mut self,
        selections: impl IntoIterator<Item = (String, proto::SelectionResolution)>,
    ) {
        self.selections.extend(selections);
    }

    /// Sets the channel `name` from `arg`, with the kind `kind`, or the default kind of the
    /// channel for `None`. `function` is the channel function that wraps the value, when the call
    /// writes one, and `options` are its arguments after the value, in the order of its
    /// [`options`](super::ChannelFunction::options). A constant of the scaled kind, which
    /// [`DATUM`](super::DATUM) gives, needs a channel with a scale. The rows that a predicate of
    /// `conditions` selects draw its value instead, the first that selects them, as a restyle by
    /// a selection draws them, which a position channel and `order` do not take.
    pub fn channel(
        &mut self,
        name: &str,
        arg: ChannelArg,
        kind: Option<Kind>,
        function: Option<&ChannelFunction>,
        options: &[Option<Arg>],
        conditions: &[Conditional],
    ) -> Result<(), ArgError> {
        let mark = self.mark.name;
        let declared = (self.mark.channels.iter())
            .find(|channel| channel.name == name)
            .ok_or_else(|| ArgError::mark(format!("{mark}() has no channel `{name}`")))?;
        let channel = declared.channel;
        if declared.coord.direct_position(channel) && function.is_some() {
            return Err(ArgError::mark(format!(
                "`{name}` of {mark}() takes a direct canvas coordinate without a scale or axis"
            )));
        }
        if let Some(function) = function.filter(|function| function.channel != channel) {
            return Err(ArgError::mark(format!(
                "`{name}` of {mark}() takes `{name}(...)`, not `{}(...)`, which sets the channel `{}`",
                function.name, function.name
            )));
        }
        let mut encoding = match self.read(declared, arg, kind)? {
            Read::Field(Kind::Scaled, column) => Encoding::scaled_field(column),
            Read::Field(Kind::Direct, column) => Encoding::direct_field(column),
            Read::Value(Kind::Scaled, value) => Encoding::scaled_value(value),
            Read::Value(Kind::Direct, value) => Encoding::direct_value(value),
        };
        if !conditions.is_empty() {
            if is_position(channel)
                || self.layer.as_mark().canvas_extent(channel)
                || matches!(channel, proto::Channel::Order)
            {
                return Err(ArgError::mark(format!(
                    "`{name}` of {mark}() draws every row by its own value, so a selection can't \
                     restyle it: restyle a channel such as `color`, `opacity`, or `size`"
                )));
            }
            let mut values = Vec::with_capacity(conditions.len());
            for condition in conditions {
                let predicate = builder(condition.predicate.clone(), Parts::default());
                values.push(
                    match self.read(declared, condition.arg.clone(), condition.kind)? {
                        Read::Field(Kind::Scaled, column) => {
                            ConditionalValue::scaled_field(predicate, column)
                        }
                        Read::Field(Kind::Direct, column) => {
                            ConditionalValue::direct_field(predicate, column)
                        }
                        Read::Value(Kind::Scaled, value) => {
                            ConditionalValue::scaled_value(predicate, value)
                        }
                        Read::Value(Kind::Direct, value) => {
                            ConditionalValue::direct_value(predicate, value)
                        }
                    },
                );
            }
            encoding = encoding.conditional(values);
        }
        if let Some(function) = function {
            if options.len() > function.options.len() {
                return Err(ArgError::arity(
                    function.options.len() + 1,
                    options.len() + 1,
                ));
            }
            // The function's options are some of the options of every encoding, which apply in
            // their order.
            let mut all: Vec<Option<Arg>> = vec![None; PARAMS_ENCODING.len()];
            for (option, arg) in function.options.iter().zip(options) {
                let index = (PARAMS_ENCODING.iter())
                    .position(|every| every.name == option.name)
                    .expect("an option of a channel function is an option of an encoding");
                all[index] = arg.clone();
            }
            if all.iter().any(Option::is_some) {
                encoding =
                    apply_all_encoding(encoding, &all).map_err(|e| e.within(declared.name))?;
            }
        }
        set_encoding(
            &mut self.layer,
            &mut self.parts,
            declared.name,
            channel,
            encoding,
        );
        Ok(())
    }

    /// Sets `selection_field` on the encoding already bound to `name` when it has none.
    pub fn set_channel_selection_field(&mut self, name: &str, field: impl Into<String>) {
        let Some(declared) = self.mark.channels.iter().find(|c| c.name == name) else {
            return;
        };
        if let Some(encoding) = self.layer.as_mark().encoding_mut(declared.channel) {
            if encoding.selection_field.is_empty() {
                encoding.selection_field = field.into();
            }
        }
    }

    /// What the channel `declared` draws of `arg`, of the kind `kind` or of the channel's default
    /// kind for `None`, with the column of a field among the call's columns.
    fn read(
        &mut self,
        declared: &super::Channel,
        arg: ChannelArg,
        kind: Option<Kind>,
    ) -> Result<Read, ArgError> {
        let mark = self.mark.name;
        let name = declared.name;
        if kind == Some(Kind::Scaled) {
            if declared.coord.direct_position(declared.channel) || !scales_strings(declared.channel)
            {
                return Err(ArgError::mark(format!(
                    "{}() needs a channel with a scale, and `{name}` of {mark}() has none",
                    Kind::Scaled.name()
                )));
            }
            if let ChannelArg::Field(column) = &arg {
                return Err(ArgError::mark(format!(
                    "{}() takes a constant, and `{name}` of {mark}() holds `{column}`, which \
                     passes through the channel's scale without it",
                    Kind::Scaled.name()
                )));
            }
        }
        Ok(match arg {
            ChannelArg::Field(column) => {
                if !self.columns.contains(&column) {
                    self.columns.push(column.clone());
                }
                Read::Field(kind.unwrap_or(declared.field_kind()), column)
            }
            ChannelArg::Value(array) => {
                Read::Value(kind.unwrap_or(declared.value_kind()), Value::scalar(array))
            }
        })
    }

    /// Sets the properties of the mark from `args`, in the order of the mark's properties.
    pub fn properties(&mut self, args: &[Option<Arg>]) -> Result<(), ArgError> {
        (self.mark.apply_properties)(&mut self.layer, &mut self.parts, args)
    }

    /// Sets the options of the mark's plot and layer from `args`, in the order of the mark's
    /// options.
    pub fn options(&mut self, args: &[Option<Arg>]) -> Result<(), ArgError> {
        // The mark's options are some of the options of every mark, which apply in their order.
        let mut all: Vec<Option<Arg>> = vec![None; PARAMS_MARK_OPTIONS.len()];
        for (option, arg) in self.mark.options.iter().zip(args) {
            let index = (PARAMS_MARK_OPTIONS.iter())
                .position(|every| every.name == option.name)
                .expect("an option of a mark is an option of every mark");
            all[index] = arg.clone();
        }
        check_role(PARAMS_MARK_OPTIONS, &all)?;
        let plot = std::mem::take(&mut self.plot);
        let layer = std::mem::take(&mut self.layer_options);
        let (plot, layer) = apply_all_mark_options(plot, layer, &all)?;
        self.plot = plot;
        self.layer_options = layer;
        Ok(())
    }

    /// The keys of the call's layer, as its options name them: the columns that identify one
    /// instance of the mark, which the table of the call holds.
    pub fn keys(&self) -> Vec<String> {
        self.layer_options.clone().into_parts().0.keys
    }

    /// Sets the level-of-detail columns of the call's layer.
    pub fn detail(&mut self, fields: Vec<proto::DetailField>) {
        self.detail = fields;
    }

    /// Whether `name` matches a caller alias already carried by an encoding's `selection_field`
    /// or by a `DetailField.field` on this mark.
    pub fn has_column_alias(&mut self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let mark = self.layer.as_mark();
        let on_encoding = mark
            .encodings()
            .any(|(_, encoding)| encoding.selection_field == name);
        on_encoding || self.detail.iter().any(|entry| entry.field == name)
    }

    /// The columns captured by deferred `tooltip(content => ...)` tools declared on this mark.
    pub fn tooltip_captures(&self) -> Vec<String> {
        let mut columns = Vec::new();
        for tool in self.plot.clone().into_parts().0.tools {
            let Some(proto::tool::Kind::Tooltip(tooltip)) = tool.kind else {
                continue;
            };
            let Some(content) = tooltip.content else {
                continue;
            };
            for capture in content.captures {
                if !columns.contains(&capture.column) {
                    columns.push(capture.column);
                }
            }
        }
        columns
    }

    /// Marks captures for `added` columns (those appended to the mark table solely for tooltip
    /// capture) as `internal = true` so default tooltip inference excludes them.
    pub fn set_internal_tooltip_captures(&mut self, added: &[String]) {
        if added.is_empty() {
            return;
        }
        let (mut plot, parts) = std::mem::take(&mut self.plot).into_parts();
        for tool in &mut plot.tools {
            let Some(proto::tool::Kind::Tooltip(tooltip)) = &mut tool.kind else {
                continue;
            };
            let Some(content) = &mut tooltip.content else {
                continue;
            };
            for capture in &mut content.captures {
                if added.iter().any(|col| col == &capture.column) {
                    capture.internal = true;
                }
            }
        }
        self.plot = builder(plot, parts);
    }

    /// Sets the options of the mark's plot from `arg`, a fragment of the options of its
    /// coordinate system or an argument that converts to one, such as
    /// `geo(projection => 'mercator')` for a geo plot.
    pub fn coord(&mut self, arg: &Arg) -> Result<(), ArgError> {
        self.set_coord(arg).map_err(|error| error.within(COORD))
    }

    fn set_coord(&mut self, arg: &Arg) -> Result<(), ArgError> {
        let fragment = match self.mark.coord {
            CoordKind::Canvas => to_canvas(arg)?.to_fragment(),
            CoordKind::Cartesian => to_cartesian(arg)?.to_fragment(),
            CoordKind::Polar => to_polar(arg)?.to_fragment(),
            CoordKind::Geo => to_geo(arg)?.to_fragment(),
        };
        self.options = Some(fragment.map_err(ArgError::invalid)?);
        Ok(())
    }

    /// The template of the call, after the checks of the rules of its mark: a geo mark has
    /// `coord`, and each required channel has an argument. A call whose channels read no column
    /// draws one instance for each row of its table, which holds no column.
    pub fn bind(mut self) -> Result<MarkTemplate, ArgError> {
        let mark = self.mark;
        let name = mark.name;
        if mark.coord == CoordKind::Geo && self.options.is_none() {
            return Err(ArgError::mark(format!(
                "{name}() needs `coord`, the options of its geo plot, such as `coord => geo(projection => 'equal_earth')`"
            )));
        }
        if let Some(declared) = (mark.channels.iter()).find(|declared| {
            declared.required && self.layer.as_mark().encoding(declared.channel).is_none()
        }) {
            return Err(ArgError::mark(format!(
                "{name}() needs a value for `{}`",
                declared.name
            )));
        }
        let (mut plot, plot_parts) = self.plot.into_parts();
        let (layer_options, _) = self.layer_options.into_parts();
        let has_nav_selection = plot.tools.iter().any(|tool| {
            matches!(
                tool.kind.as_ref(),
                Some(proto::tool::Kind::Navigate(navigate)) if !navigate.selection.is_empty()
            )
        });
        // A tooltip acts on the call's layer, and a navigation on its plot. A selection acts on
        // the layer unless the plot also declares a `Navigate` with a `selection`, in which case
        // both stay on the plot so they share one owner id and mode-conflict checks apply.
        let mut tools = Vec::new();
        plot.tools.retain(|tool| {
            let kind = match &tool.kind {
                Some(proto::tool::Kind::Tooltip(tooltip)) => {
                    proto::layer_tool::Kind::Tooltip(tooltip.clone())
                }
                Some(proto::tool::Kind::Select(select)) if !has_nav_selection => {
                    proto::layer_tool::Kind::Select(select.clone())
                }
                _ => return true,
            };
            tools.push(proto::LayerTool { kind: Some(kind) });
            false
        });
        let proto::CartesianLayer {
            mut id,
            classes,
            keys,
            role,
            interactive,
            cursor,
            ..
        } = layer_options;
        // A plot-level `Navigate` that writes a selection names its plot by id, so move the
        // mark's `id` (explicit or generated) onto the plot when it has none.
        if has_nav_selection && plot.id.is_empty() && !id.is_empty() {
            plot.id = std::mem::take(&mut id);
        }
        let detail = self.detail;
        let parts = self.parts;
        let layer = match self.layer {
            LayerMark::Cartesian(mark) => to_fragment(builder(
                proto::CartesianLayer {
                    mark: Some(mark),
                    id,
                    classes,
                    keys,
                    detail,
                    role,
                    interactive,
                    cursor,
                    tools,
                    ..Default::default()
                },
                parts,
            )),
            LayerMark::Canvas(mark) => to_fragment(builder(
                proto::CanvasLayer {
                    mark: Some(mark),
                    id,
                    classes,
                    keys,
                    detail,
                    role,
                    interactive,
                    cursor,
                    tools,
                    ..Default::default()
                },
                parts,
            )),
            LayerMark::Polar(mark) => to_fragment(builder(
                proto::PolarLayer {
                    mark: Some(mark),
                    id,
                    classes,
                    keys,
                    detail,
                    role,
                    interactive,
                    cursor,
                    tools,
                    ..Default::default()
                },
                parts,
            )),
            LayerMark::Geo(mark) => to_fragment(builder(
                proto::GeoLayer {
                    mark: Some(mark),
                    id,
                    classes,
                    keys,
                    detail,
                    role,
                    interactive,
                    cursor,
                    tools,
                    ..Default::default()
                },
                parts,
            )),
        }
        .map_err(ArgError::invalid)?;
        let plot = match plot == proto::Plot::default() {
            true => None,
            false => Some(to_fragment(builder(plot, plot_parts)).map_err(ArgError::invalid)?),
        };
        Ok(MarkTemplate {
            name,
            coord: mark.coord,
            layer: layer.encode_to_vec().into(),
            options: self.options.map(|options| options.encode_to_vec().into()),
            plot: plot.map(|plot| plot.encode_to_vec().into()),
            columns: self.columns,
            selections: self.selections,
        })
    }
}

/// A checked call of a mark function: the encoded fragment of its layer, which holds its
/// encodings and their values and no table, the encoded fragment of the options of its plot, and
/// the names of the columns that its table holds, in the order of their first channels.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MarkTemplate {
    name: &'static str,
    coord: CoordKind,
    layer: Bytes,
    options: Option<Bytes>,
    /// The encoded fragment of the options of its plot other than those of its coordinate
    /// system, or `None` when the call sets none.
    plot: Option<Bytes>,
    columns: Vec<String>,
    /// The selections that the chart declares, each a name and a resolution.
    selections: Vec<(String, proto::SelectionResolution)>,
}

/// A mark template as bytes: the fields of [`MarkTemplate`], which [`MarkTemplate::from_bytes`]
/// reads, as a host that sends a plan of a chart writes them.
#[derive(Clone, PartialEq, Message)]
struct TemplateBytes {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(string, tag = "2")]
    coord: String,
    #[prost(bytes = "bytes", tag = "3")]
    layer: Bytes,
    #[prost(bytes = "bytes", optional, tag = "4")]
    options: Option<Bytes>,
    #[prost(bytes = "bytes", optional, tag = "5")]
    plot: Option<Bytes>,
    #[prost(string, repeated, tag = "6")]
    columns: Vec<String>,
    #[prost(message, repeated, tag = "7")]
    selections: Vec<SelectionBytes>,
}

#[derive(Clone, PartialEq, Message)]
struct SelectionBytes {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(enumeration = "proto::SelectionResolution", tag = "2")]
    resolution: i32,
}

impl MarkTemplate {
    /// The template as bytes, which [`MarkTemplate::from_bytes`] reads.
    pub fn to_bytes(&self) -> Vec<u8> {
        TemplateBytes {
            name: self.name.to_string(),
            coord: self.coord.field().to_string(),
            layer: self.layer.clone(),
            options: self.options.clone(),
            plot: self.plot.clone(),
            columns: self.columns.clone(),
            selections: (self.selections.iter())
                .map(|(name, resolution)| SelectionBytes {
                    name: name.clone(),
                    resolution: *resolution as i32,
                })
                .collect(),
        }
        .encode_to_vec()
    }

    /// The template of the bytes `bytes`, as [`MarkTemplate::to_bytes`] writes them, or an error
    /// for bytes of no template, or of a mark function or a coordinate system that this build
    /// does not know.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ChartError> {
        let invalid = |message: String| ChartError::invalid("", message);
        let decoded = TemplateBytes::decode(bytes).map_err(|error| invalid(error.to_string()))?;
        let mark = super::mark(&decoded.name)
            .ok_or_else(|| invalid(format!("no mark function `{}`", decoded.name)))?;
        let coord = [
            CoordKind::Canvas,
            CoordKind::Cartesian,
            CoordKind::Polar,
            CoordKind::Geo,
        ]
        .into_iter()
        .find(|kind| kind.field() == decoded.coord)
        .ok_or_else(|| invalid(format!("no coordinate system `{}`", decoded.coord)))?;
        let selections = (decoded.selections.into_iter())
            .map(|selection| {
                let resolution = proto::SelectionResolution::try_from(selection.resolution)
                    .map_err(|error| invalid(error.to_string()))?;
                Ok((selection.name, resolution))
            })
            .collect::<Result<_, ChartError>>()?;
        Ok(MarkTemplate {
            name: mark.name,
            coord,
            layer: decoded.layer,
            options: decoded.options,
            plot: decoded.plot,
            columns: decoded.columns,
            selections,
        })
    }

    /// The name of the mark function.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The names of the columns that the table of the layer holds.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The chart of one layer whose table is `table`, in a plot with the options of the call, with
    /// the format syntaxes `syntaxes`.
    pub fn chart(&self, table: RecordBatch, syntaxes: FormatSyntaxes) -> Result<Chart, ChartError> {
        let decode = |bytes: &Bytes| {
            proto::Fragment::decode(bytes.clone())
                .map_err(|error| ChartError::invalid("", error.to_string()))
        };
        let fragment = decode(&self.layer)?;
        let options = self.options.as_ref().map(decode).transpose()?;
        let mut plot = match self.coord {
            CoordKind::Cartesian => {
                let mut layer = from_fragment::<proto::CartesianLayer>(&fragment)?;
                layer.message.table = Some(layer.parts.table("table", table));
                let mut plot = proto::CartesianPlot::new([layer]);
                if let Some(options) = &options {
                    plot = plot.options(from_fragment::<proto::Cartesian>(options)?);
                }
                Plot::cartesian(plot)
            }
            CoordKind::Canvas => {
                let mut layer = from_fragment::<proto::CanvasLayer>(&fragment)?;
                layer.message.table = Some(layer.parts.table("table", table));
                let mut plot = proto::CanvasPlot::new([layer]);
                if let Some(options) = &options {
                    plot = plot.options(from_fragment::<proto::Canvas>(options)?);
                }
                Plot::canvas(plot)
            }
            CoordKind::Polar => {
                let mut layer = from_fragment::<proto::PolarLayer>(&fragment)?;
                layer.message.table = Some(layer.parts.table("table", table));
                let mut plot = proto::PolarPlot::new([layer]);
                if let Some(options) = &options {
                    plot = plot.options(from_fragment::<proto::Polar>(options)?);
                }
                Plot::polar(plot)
            }
            CoordKind::Geo => {
                let mut layer = from_fragment::<proto::GeoLayer>(&fragment)?;
                layer.message.table = Some(layer.parts.table("table", table));
                let options = options.expect("a geo mark has the options of its plot");
                let options = from_fragment::<proto::Geo>(&options)?;
                Plot::geo(proto::GeoPlot::new(options, [layer]))
            }
        };
        if let Some(bytes) = &self.plot {
            let (own, parts) = from_fragment::<proto::Plot>(&decode(bytes)?)?.into_parts();
            let own = plot.parts.adopt("", own, parts);
            plot.message.id = own.id;
            plot.message.title = own.title;
            plot.message.attribution = own.attribution;
            plot.message.tools = own.tools;
            plot.message.width = own.width;
            plot.message.height = own.height;
            plot.message.max_width = own.max_width;
            plot.message.max_height = own.max_height;
            plot.message.min_width = own.min_width;
            plot.message.min_height = own.min_height;
            plot.message.preferred_width = own.preferred_width;
            plot.message.preferred_height = own.preferred_height;
        }
        let selections = (self.selections.iter())
            .map(|(name, resolution)| proto::Selection::new(name.as_str(), *resolution));
        syntaxes.builder(plot).selections(selections).build()
    }
}

/// Sets the encoding of `channel` of `mark`, with its values moved into `parts`.
fn set_encoding(
    mark: &mut LayerMark,
    parts: &mut Parts,
    field: &str,
    channel: proto::Channel,
    encoding: EncodingBuilder,
) {
    let encoding = parts.embed(field, encoding);
    let slot = (mark.as_mark().encoding_slot(channel))
        .expect("a declared channel is a channel of its mark");
    *slot = Some(encoding);
}

/// A builder of `message` with `parts`.
fn builder<M>(message: M, parts: Parts) -> Builder<M> {
    Builder { message, parts }
}

#[cfg(test)]
mod tests {
    use super::super::marks;

    #[test]
    fn the_function_name_of_each_mark_is_its_mark_function() {
        for mark in marks() {
            let mut layer = (mark.mark)();
            assert_eq!(layer.as_mark().function_name(), mark.name);
        }
    }
}
