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
    /// Content after borders, padding, guides and aspect constraints.
    #[default]
    Content,
    /// Content expanded by the node's padding, bounded by the inner border edge.
    Padding,
    /// The placed box including exported slabs.
    Outer,
    /// The enclosing solve's allocation, including canvas padding.
    Root,
}

/// Sizing and alignment in one dimension of a positioned box.
/// Start and end mean left and right horizontally, top and bottom vertically.
/// A single inset pins its edge. With both insets or neither, the placement
/// aligns the box in the remaining space. The default fits content at the start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxPlacement {
    pub start: Option<Offset>,
    pub end: Option<Offset>,
    pub placement: Placement,
    /// An explicit box length overrides fit/stretch. Lengths include borders, padding and contained guides.
    pub size: Option<f32>,
    pub min: Option<f32>,
    pub max: Option<f32>,
}

impl Default for BoxPlacement {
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

impl BoxPlacement {
    /// Fit the content and pin the start edge.
    pub fn start(offset: Offset) -> Self {
        Self {
            start: Some(offset),
            ..Self::default()
        }
    }

    /// Fit the content and pin the end edge.
    pub fn end(offset: Offset) -> Self {
        Self {
            end: Some(offset),
            ..Self::default()
        }
    }

    /// Fill the space between two insets, subject to size limits.
    pub fn stretch(start: Offset, end: Offset) -> Self {
        Self {
            start: Some(start),
            end: Some(end),
            placement: Placement::stretch(Position::Start),
            ..Self::default()
        }
    }

    /// Center the fitted box in the reference frame.
    pub fn center() -> Self {
        Self {
            placement: Placement::fit(Position::Center),
            ..Self::default()
        }
    }

    /// Request a length in layout pixels, subject to size limits.
    pub fn size(mut self, length: f32) -> Self {
        self.size = Some(length);
        self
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
    pub(crate) placements: [BoxPlacement; 2],
}

impl<Id> Overlay<Id> {
    /// Stretch to fill the reference frame, subject to size limits.
    pub fn new(node: impl Into<Layout<Id>>) -> Self {
        Self {
            node: Box::new(node.into()),
            anchor: None,
            frame: Frame::Content,
            mapping: None,
            placements: [BoxPlacement::stretch(Offset::Px(0.), Offset::Px(0.)); 2],
        }
    }

    /// Set the horizontal placement first and the vertical placement second.
    /// Each placement uses the original reference frame for fractional insets.
    pub fn position(mut self, horizontal: BoxPlacement, vertical: BoxPlacement) -> Self {
        self.placements = [horizontal, vertical];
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
