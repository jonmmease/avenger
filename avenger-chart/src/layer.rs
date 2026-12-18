//! The plots and layers of a chart: the coordinate system of a plot, a view of a layer of any
//! coordinate system, and the channels and encodings of the mark of a layer.
//!
//! build.rs generates the channels and the encodings of each mark message, and an impl of
//! [`MarkMessage`] for the `mark` oneof of each kind of layer, from the descriptors of the format.

use crate::proto::{self, plot::Coord, Channel, Encoding};

include!(concat!(env!("OUT_DIR"), "/marks.rs"));

impl proto::CanvasPlot {
    // Overlays merge their options before chart normalization.
    pub(crate) fn normalize_options(&mut self) {
        if let Some(options) = &mut self.options {
            match *options.view_box.as_slice() {
                [] => self.options = None,
                [w, h] => options.view_box = vec![0., 0., w, h],
                _ => {}
            }
        }
    }
}

impl proto::Canvas {
    /// The finite logical rectangle, including the implicit origin of a two-element view box.
    pub fn bounds(&self) -> Option<[f64; 4]> {
        let bounds = match *self.view_box.as_slice() {
            [w, h] => [0., 0., w, h],
            [x, y, w, h] => [x, y, w, h],
            _ => return None,
        };
        // Origins stay in f64. Layout takes the natural size and ratio in f32.
        let [x, y, w, h] = bounds;
        (x.is_finite()
            && y.is_finite()
            && [w, h, w / h]
                .into_iter()
                .all(|v| (v as f32).is_finite() && (v as f32) > 0.))
        .then_some(bounds)
    }
}

/// The kind of a plot's coordinate system, with the facts of the kind that do not depend on a
/// chart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoordKind {
    Cartesian,
    Polar,
    Geo,
    Canvas,
}

impl CoordKind {
    /// Canvas positions bypass scale inference even when a column supplies them.
    pub fn direct_position(self, channel: Channel) -> bool {
        self == Self::Canvas
            && matches!(channel, Channel::X | Channel::X2 | Channel::Y | Channel::Y2)
    }

    /// The kind of the coordinate system of `plot`, or `None` when the plot does not set one.
    pub fn of(plot: &proto::Plot) -> Option<Self> {
        match plot.coord.as_ref()? {
            Coord::Cartesian(_) => Some(Self::Cartesian),
            Coord::Canvas(_) => Some(Self::Canvas),
            Coord::Polar(_) => Some(Self::Polar),
            Coord::Geo(_) => Some(Self::Geo),
        }
    }

    /// The name of the kind's member of `Plot.coord`, such as `cartesian`.
    pub fn field(self) -> &'static str {
        match self {
            Self::Cartesian => "cartesian",
            Self::Canvas => "canvas",
            Self::Polar => "polar",
            Self::Geo => "geo",
        }
    }

    /// The name of the kind in errors, such as `polar`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Canvas => "canvas",
            Self::Cartesian => "Cartesian",
            Self::Polar => "polar",
            Self::Geo => "geo",
        }
    }

    /// The position channels: `x` and `y` of a Cartesian plot, `theta` and `radius` of a polar
    /// plot, and `longitude` and `latitude` of a geo plot.
    pub fn positions(self) -> &'static [Channel] {
        match self {
            Self::Cartesian | Self::Canvas => &[Channel::X, Channel::Y],
            Self::Polar => &[Channel::Theta, Channel::Radius],
            Self::Geo => &[Channel::Longitude, Channel::Latitude],
        }
    }

    /// Each position channel with its second channel, such as `x` with `x2`, from which a mark
    /// with a range spans to its second channel.
    pub fn pairs(self) -> &'static [[Channel; 2]] {
        match self {
            Self::Cartesian | Self::Canvas => {
                &[[Channel::X, Channel::X2], [Channel::Y, Channel::Y2]]
            }
            Self::Polar => &[
                [Channel::Theta, Channel::Theta2],
                [Channel::Radius, Channel::Radius2],
            ],
            Self::Geo => &[
                [Channel::Longitude, Channel::Longitude2],
                [Channel::Latitude, Channel::Latitude2],
            ],
        }
    }

    /// The position channels whose scales run along a side of the plot: `x` and `y` of a
    /// Cartesian plot. The axis of such a scale stands on a side of the plot, and its range is the
    /// plot's length along the side.
    pub fn edges(self) -> &'static [Channel] {
        match self {
            Self::Cartesian => &[Channel::X, Channel::Y],
            Self::Polar | Self::Geo | Self::Canvas => &[],
        }
    }

    /// The position channels whose scales a `Navigate` moves: `x` and `y` of a Cartesian plot. A
    /// geo plot navigates its projection, and a polar plot takes no navigation.
    pub fn navigated(self) -> &'static [Channel] {
        match self {
            Self::Cartesian => &[Channel::X, Channel::Y],
            Self::Polar | Self::Geo | Self::Canvas => &[],
        }
    }
}

/// The type of a mark, which its messages in each coordinate system share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MarkType {
    Symbol,
    Line,
    Trail,
    Area,
    Bar,
    Rect,
    Rule,
    Text,
    Image,
    Path,
    Shape,
}

/// The mark of a layer: the `mark` oneof of a layer of each coordinate system. build.rs
/// implements it for each.
pub trait MarkMessage {
    /// The kind of the coordinate system that the mark draws in.
    fn kind(&self) -> CoordKind;
    /// The type of the mark, which the marks of each kind share.
    fn mark_type(&self) -> MarkType;
    /// The name of the mark's member of the `mark` oneof, such as `symbol`.
    fn name(&self) -> &'static str;
    /// The channels that the mark takes, in the order of `Channel`.
    fn channels(&self) -> &'static [Channel];
    /// The encoding of `channel`, or `None` when the mark does not encode it.
    fn encoding(&self, channel: Channel) -> Option<&Encoding>;
    /// The encoding of `channel`, to change, or `None` when the mark does not encode it.
    fn encoding_mut(&mut self, channel: Channel) -> Option<&mut Encoding>;
    /// The field of the encoding of `channel`, to set, or `None` when the mark does not take the
    /// channel.
    fn encoding_slot(&mut self, channel: Channel) -> Option<&mut Option<Encoding>>;
}

impl dyn MarkMessage + '_ {
    /// An extent determines the position of a canvas rectangle's second edge.
    pub(crate) fn canvas_extent(&self, channel: Channel) -> bool {
        self.kind() == CoordKind::Canvas
            && self.mark_type() == MarkType::Rect
            && matches!(channel, Channel::Width | Channel::Height)
    }

    /// The name of the mark function that draws the mark: `mark_` and the mark's name, after the
    /// field of its coordinate system outside Cartesian plots, such as `mark_symbol` and
    /// `mark_polar_bar`.
    pub fn function_name(&self) -> String {
        match self.kind() {
            CoordKind::Cartesian => format!("mark_{}", self.name()),
            kind => format!("mark_{}_{}", kind.field(), self.name()),
        }
    }

    /// The encodings of the mark with their channels, in the order of `Channel`.
    pub fn encodings(&self) -> impl Iterator<Item = (Channel, &Encoding)> {
        (self.channels().iter()).filter_map(|channel| Some((*channel, self.encoding(*channel)?)))
    }
}

/// A layer of any coordinate system.
#[derive(Clone, Copy, Debug)]
pub enum LayerRef<'a> {
    Cartesian(&'a proto::CartesianLayer),
    Canvas(&'a proto::CanvasLayer),
    Polar(&'a proto::PolarLayer),
    Geo(&'a proto::GeoLayer),
}

impl<'a> LayerRef<'a> {
    /// The layers of `plot`, in the order that they draw.
    pub fn of(plot: &'a proto::Plot) -> Vec<Self> {
        match &plot.coord {
            Some(Coord::Cartesian(plot)) => plot.layers.iter().map(Self::Cartesian).collect(),
            Some(Coord::Canvas(plot)) => plot.layers.iter().map(Self::Canvas).collect(),
            Some(Coord::Polar(plot)) => plot.layers.iter().map(Self::Polar).collect(),
            Some(Coord::Geo(plot)) => plot.layers.iter().map(Self::Geo).collect(),
            None => Vec::new(),
        }
    }

    /// The kind of the layer's coordinate system.
    pub fn kind(self) -> CoordKind {
        match self {
            Self::Cartesian(_) => CoordKind::Cartesian,
            Self::Canvas(_) => CoordKind::Canvas,
            Self::Polar(_) => CoordKind::Polar,
            Self::Geo(_) => CoordKind::Geo,
        }
    }

    pub fn id(self) -> &'a str {
        match self {
            Self::Cartesian(layer) => &layer.id,
            Self::Canvas(layer) => &layer.id,
            Self::Polar(layer) => &layer.id,
            Self::Geo(layer) => &layer.id,
        }
    }

    /// The class names of the layer, which stylesheets select.
    pub fn classes(self) -> &'a [String] {
        match self {
            Self::Cartesian(layer) => &layer.classes,
            Self::Canvas(layer) => &layer.classes,
            Self::Polar(layer) => &layer.classes,
            Self::Geo(layer) => &layer.classes,
        }
    }

    /// The role of the layer's mark, empty when it has none.
    pub fn role(self) -> &'a str {
        match self {
            Self::Cartesian(layer) => &layer.role,
            Self::Canvas(layer) => &layer.role,
            Self::Polar(layer) => &layer.role,
            Self::Geo(layer) => &layer.role,
        }
    }

    /// The roles of the plots that overlays merged into the layer's plot, outermost first.
    pub fn overlay_roles(self) -> &'a [String] {
        match self {
            Self::Cartesian(layer) => &layer.overlay_roles,
            Self::Canvas(layer) => &layer.overlay_roles,
            Self::Polar(layer) => &layer.overlay_roles,
            Self::Geo(layer) => &layer.overlay_roles,
        }
    }

    /// Whether pointer events find the layer's marks, as `interactive` of the format describes:
    /// true unless the layer sets it false.
    pub fn interactive(self) -> bool {
        match self {
            Self::Cartesian(layer) => layer.interactive,
            Self::Canvas(layer) => layer.interactive,
            Self::Polar(layer) => layer.interactive,
            Self::Geo(layer) => layer.interactive,
        }
        .unwrap_or(true)
    }
    /// The enclosing components and tools whose views hold the layer's mark, outermost first.
    pub fn scopes(self) -> &'a [proto::Scope] {
        match self {
            Self::Cartesian(layer) => &layer.scopes,
            Self::Canvas(layer) => &layer.scopes,
            Self::Polar(layer) => &layer.scopes,
            Self::Geo(layer) => &layer.scopes,
        }
    }

    /// The dot-joined ids of the layer's enclosing scopes, or empty when the layer has no scopes.
    pub fn scope_path(self) -> String {
        let scopes = self.scopes();
        let mut path = String::new();
        for (index, scope) in scopes.iter().enumerate() {
            if index > 0 {
                path.push('.');
            }
            path.push_str(&scope.id);
        }
        path
    }

    /// Whether the layer's encodings fit none of their scales, as `fits_no_scale` of the format
    /// describes.
    pub fn fits_no_scale(self) -> bool {
        match self {
            Self::Cartesian(layer) => layer.fits_no_scale,
            Self::Canvas(layer) => layer.fits_no_scale,
            Self::Polar(layer) => layer.fits_no_scale,
            Self::Geo(layer) => layer.fits_no_scale,
        }
    }

    /// Whether the instance of the layer's component takes the keyboard focus, as `focusable`
    /// of the format describes.
    pub fn focusable(self) -> bool {
        match self {
            Self::Cartesian(layer) => layer.focusable,
            Self::Canvas(layer) => layer.focusable,
            Self::Polar(layer) => layer.focusable,
            Self::Geo(layer) => layer.focusable,
        }
    }

    /// Whether the view of the instance of the layer's component draws its own focus ring, as
    /// `own_focus_ring` of the format describes.
    pub fn own_focus_ring(self) -> bool {
        match self {
            Self::Cartesian(layer) => layer.own_focus_ring,
            Self::Canvas(layer) => layer.own_focus_ring,
            Self::Polar(layer) => layer.own_focus_ring,
            Self::Geo(layer) => layer.own_focus_ring,
        }
    }

    /// The columns that identify one instance of the layer's mark.
    pub fn keys(self) -> &'a [String] {
        match self {
            Self::Cartesian(layer) => &layer.keys,
            Self::Canvas(layer) => &layer.keys,
            Self::Polar(layer) => &layer.keys,
            Self::Geo(layer) => &layer.keys,
        }
    }

    pub fn table(self) -> Option<&'a proto::TableRef> {
        match self {
            Self::Cartesian(layer) => layer.table.as_ref(),
            Self::Canvas(layer) => layer.table.as_ref(),
            Self::Polar(layer) => layer.table.as_ref(),
            Self::Geo(layer) => layer.table.as_ref(),
        }
    }

    pub fn tools(self) -> &'a [proto::LayerTool] {
        match self {
            Self::Cartesian(layer) => &layer.tools,
            Self::Canvas(layer) => &layer.tools,
            Self::Polar(layer) => &layer.tools,
            Self::Geo(layer) => &layer.tools,
        }
    }

    pub fn partition(self) -> &'a [proto::PartitionValue] {
        match self {
            Self::Cartesian(layer) => &layer.partition,
            Self::Canvas(layer) => &layer.partition,
            Self::Polar(layer) => &layer.partition,
            Self::Geo(layer) => &layer.partition,
        }
    }

    /// The layer's mark, or `None` when the layer does not set one.
    pub fn mark(self) -> Option<&'a dyn MarkMessage> {
        match self {
            Self::Cartesian(layer) => layer.mark.as_ref().map(|mark| mark as &dyn MarkMessage),
            Self::Canvas(layer) => layer.mark.as_ref().map(|mark| mark as &dyn MarkMessage),
            Self::Polar(layer) => layer.mark.as_ref().map(|mark| mark as &dyn MarkMessage),
            Self::Geo(layer) => layer.mark.as_ref().map(|mark| mark as &dyn MarkMessage),
        }
    }
}
