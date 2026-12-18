//! Geometry inputs for out-of-flow attachments.
use crate::{Layout, Placement, Position, Rect, Sizing};
use std::{fmt, sync::Arc};

/// Signed distance in layout pixels or as a fraction of the reference span.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Offset {
    Px(f32),
    Fraction(f32),
}

impl Offset {
    pub(crate) fn resolve(self, span: f64) -> f64 {
        match self {
            Self::Px(px) => f64::from(px),
            Self::Fraction(f) => f64::from(f) * span,
        }
    }
}

/// The rectangle supplied by the host or a named anchor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Frame {
    /// Content after padding, guides and aspect constraints.
    #[default]
    Content,
    /// Content expanded by the node's own padding.
    Padding,
    /// The placed box including exported slabs.
    Outer,
    /// The enclosing solve's allocation, including canvas padding.
    Root,
}

/// One axis of an absolutely positioned box. A missing inset leaves that
/// edge free. A single inset pins its edge. Otherwise alignment chooses
/// where the box sits within the remaining space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Axis {
    pub start: Option<Offset>,
    pub end: Option<Offset>,
    pub placement: Placement,
    /// An explicit box length overrides fit/stretch. All lengths include padding and guides.
    pub size: Option<f32>,
    pub min: Option<f32>,
    pub max: Option<f32>,
}

impl Default for Axis {
    fn default() -> Self {
        Self {
            start: None,
            end: None,
            placement: Placement::fit(Position::Start),
            size: None,
            min: None,
            max: None,
        }
    }
}

impl Axis {
    pub fn start(offset: Offset) -> Self {
        Self {
            start: Some(offset),
            ..Self::default()
        }
    }

    pub fn end(offset: Offset) -> Self {
        Self {
            end: Some(offset),
            ..Self::default()
        }
    }

    pub(crate) fn fits(self) -> bool {
        self.size.is_none() && self.placement.size == Sizing::Fit
    }

    pub(crate) fn range(self, origin: f64, span: f64) -> (f64, f64) {
        let start = self.start.map_or(0., |e| e.resolve(span));
        let end = self.end.map_or(0., |e| e.resolve(span));
        // A lone end inset can put the pinned edge before the frame.
        // With two insets the start edge wins when they cross.
        let start = if self.start.is_none() {
            (span - end).min(0.)
        } else {
            start
        };
        (origin + start, (span - start - end).max(0.))
    }

    pub(crate) fn allocate(self, available: f64, fit: f64, min: f64, max: f64) -> (f64, f64) {
        let requested = match (self.size, self.placement.size) {
            (Some(size), _) => f64::from(size),
            (None, Sizing::Fit) => fit.min(available),
            (None, Sizing::Stretch) => available,
        };
        let length = requested.min(max).max(min);
        let free = available - length;
        let position = match (self.start, self.end) {
            (None, Some(_)) => Position::End,
            (Some(_), None) => Position::Start,
            _ => self.placement.position,
        };
        let shift = match position {
            Position::Start => 0.,
            Position::Center => free * 0.5,
            Position::End => free,
        };
        (shift, length)
    }
}

#[derive(Clone)]
pub(crate) struct Mapping(pub Arc<dyn Fn(Rect) -> Rect + Send + Sync>);

impl fmt::Debug for Mapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("frame mapping")
    }
}

/// A subtree solved after its host. Its size never participates in normal flow.
#[derive(Clone, Debug)]
pub struct Overlay<Id = usize> {
    pub(crate) node: Box<Layout<Id>>,
    pub(crate) anchor: Option<Id>,
    pub(crate) frame: Frame,
    pub(crate) mapping: Option<Mapping>,
    pub(crate) rect: Option<[f32; 4]>,
    pub(crate) axes: Option<[Axis; 2]>,
}

impl<Id> Overlay<Id> {
    /// Cover the host's content unless given a rectangle or axes.
    pub fn new(node: impl Into<Layout<Id>>) -> Self {
        Self {
            node: Box::new(node.into()),
            anchor: None,
            frame: Frame::Content,
            mapping: None,
            rect: None,
            axes: None,
        }
    }

    /// Fractional coordinates of the two corners within the frame, from 0 to 1.
    pub fn rect(mut self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        self.rect = Some([left, top, right, bottom]);
        self
    }

    /// Size and align independently on each axis. Mutually exclusive with `rect`.
    pub fn axes(mut self, horizontal: Axis, vertical: Axis) -> Self {
        self.axes = Some([horizontal, vertical]);
        self
    }

    /// Use an in-flow node in the host's solve as the reference, retaining the host's path.
    pub fn anchor(mut self, id: Id) -> Self {
        self.anchor = Some(id);
        self
    }

    pub fn frame(mut self, frame: Frame) -> Self {
        self.frame = frame;
        self
    }

    /// Map the solved frame on every resize, for example to fit a view box.
    /// Capture immutable projection parameters only. The mapping must be pure.
    pub fn map_frame(mut self, map: impl Fn(Rect) -> Rect + Send + Sync + 'static) -> Self {
        self.mapping = Some(Mapping(Arc::new(map)));
        self
    }
}
