//! The layout tree: leaves, rows, columns, grids, slabs and overlays, and the options for
//! solving it.

use crate::{Offset, Overlay};
use std::fmt;
use std::sync::Arc;

use crate::geometry::{Direction, Edges, Side, Size};

/// A string name that is cheap to clone and compare.
macro_rules! name_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct $name(Arc<str>);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<&str> for $name {
            fn from(name: &str) -> Self {
                Self(Arc::from(name))
            }
        }

        impl From<String> for $name {
            fn from(name: String) -> Self {
                Self(Arc::from(name))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

name_type!(
    /// A role label on a track, a gap or a slab, such as `x-labels` or `panel-gap`.
    ///
    /// A tag only names a part. It takes effect where a container declares a rule for it:
    /// [`match_tag`](Grid::match_tag) makes sizes equal, and [`collapse_tag`](Grid::collapse_tag)
    /// and [`merge_tag`](Grid::merge_tag) let one slab stand in for others.
    Tag
);

name_type!(
    /// What a leaf or slab draws, such as a scale domain with its format and font, or a title's
    /// text.
    ///
    /// The layout only compares content keys for equality. Equal keys must mean the same drawing
    /// at the same length, so the caller builds each key from everything that changes how the
    /// node draws, and leaves out the length, which [`Measure`](crate::Measure) receives
    /// separately.
    ///
    /// Nodes with equal keys share their measurement answers. Slabs with a tag and a key also
    /// take part in the [`collapse_tag`](Grid::collapse_tag) and [`merge_tag`](Grid::merge_tag)
    /// rules of the containers around them.
    ContentKey
);

/// What a node does, on one side, with its slabs and its children's overflow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Overflow {
    /// They hang outside the node into the parent's gaps, so the parent reserves room for them.
    #[default]
    Propagate,
    /// They stay inside the node's slot, which grows to hold them.
    Contain,
    /// They are drawn but reserve no space anywhere.
    Flush,
}

/// How a node fills its slot in one direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Sizing {
    /// The node takes its fit-content size, as CSS `fit-content` sizes a box: its max-content
    /// size, no smaller than its minimum and no larger than its slot or its maximum. A node
    /// without a max-content size keeps its minimum.
    Fit,
    /// The node grows to its slot, up to its maximum size, as CSS `stretch` does.
    #[default]
    Stretch,
}

/// Where a node sits in its slot when it does not fill it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    #[default]
    Start,
    Center,
    End,
}

/// A node's size and position in its slot, in one direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Placement {
    pub size: Sizing,
    pub position: Position,
}

impl Placement {
    /// Take the fit-content size, at `position` in the slot. See [`Sizing::Fit`].
    pub fn fit(position: Position) -> Self {
        Self {
            size: Sizing::Fit,
            position,
        }
    }

    /// Stretch to the slot up to the maximum size, at `position` when the maximum stops it
    /// short.
    pub fn stretch(position: Position) -> Self {
        Self {
            size: Sizing::Stretch,
            position,
        }
    }
}

/// How far a slab runs along its side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Extent {
    /// Along the host's content edge, as a facet's labels run along its panel.
    #[default]
    Content,
    /// Across the corners too, over the slabs on the neighboring sides, as a title runs over a
    /// chart's axes. Top and bottom slabs take the corners: a full left or right slab stops at
    /// the inner edge of the full top and bottom slabs.
    Full,
    /// From the start of the host's content edge to the end of the space that the host's content
    /// gets, past the end of a content that an aspect shrinks, as legends beside a wide map may
    /// run below it. Without an aspect, it is the content edge, as for [`Extent::Content`].
    Space,
}

/// The size of a grid track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrackSize {
    /// As large as the largest item in the track, and growing toward the largest max-content
    /// size of its items when there is room, before Fr tracks share what is left, as CSS `auto`
    /// tracks do. With stretch alignment, Auto tracks share any space left in a grid.
    Auto,
    /// A length in layout units. Items larger than the track overflow it.
    Px(f32),
    /// An Auto track that grows toward its items' max-content size no further than the limit,
    /// as CSS `fit-content(limit)` does.
    FitContent(f32),
    /// A fixed `basis` plus a share of the remaining space, subject to the
    /// track's minimum and optional cap. [`Grid`] uses CSS Grid fractions.
    /// At natural size each spanning item contributes to a common fraction.
    /// At a fixed size, weights that sum to less than one leave space for
    /// alignment. Concats, wraps and guide stacks use relative weights.
    Fr {
        weight: f32,
        basis: f32,
        max: Option<f32>,
    },
    /// A row as tall as `column`'s final width divided by `ratio`, where `ratio` is width over
    /// height. Valid only for rows. Items larger than the row overflow it.
    Aspect { column: usize, ratio: f32 },
}

/// A grid column or row: its size and an optional tag.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub size: TrackSize,
    pub tag: Option<Tag>,
}

impl Track {
    pub fn auto() -> Self {
        Self::sized(TrackSize::Auto)
    }

    pub fn px(length: f32) -> Self {
        Self::sized(TrackSize::Px(length))
    }

    pub fn fr(weight: f32) -> Self {
        Self::sized(TrackSize::Fr {
            weight,
            basis: 0.0,
            max: None,
        })
    }

    /// An Auto track whose growth toward its items' max-content size stops at `limit`.
    pub fn fit_content(limit: f32) -> Self {
        Self::sized(TrackSize::FitContent(limit))
    }

    /// An Fr track that grows no larger than `max`.
    pub fn fr_max(weight: f32, max: f32) -> Self {
        Self::sized(TrackSize::Fr {
            weight,
            basis: 0.0,
            max: Some(max),
        })
    }

    /// An Fr track of `basis` plus its share by `weight`. For example, band columns whose
    /// widths are a fixed padding plus a step per band have equal steps when each column is
    /// `fr_basis(bands, padding)`.
    pub fn fr_basis(weight: f32, basis: f32) -> Self {
        Self::sized(TrackSize::Fr {
            weight,
            basis,
            max: None,
        })
    }

    /// A row as tall as `column`'s width divided by `ratio`, where `ratio` is width over height.
    pub fn aspect(column: usize, ratio: f32) -> Self {
        Self::sized(TrackSize::Aspect { column, ratio })
    }

    pub fn sized(size: TrackSize) -> Self {
        Self { size, tag: None }
    }

    pub fn tag(mut self, tag: impl Into<Tag>) -> Self {
        self.tag = Some(tag.into());
        self
    }
}

/// The gaps between a grid's tracks in one direction, as CSS `column-gap` and `row-gap` set.
///
/// Each gap is `max(min, trailing + leading + clearance)`, where `trailing` and `leading` are
/// the overflow of the items on either side of it in the same column or row. A grid's gap
/// applies to the boundaries that it is the innermost grid around.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gap {
    pub min: f32,
    /// The room between a neighbor's overflow and the content beside it.
    pub clearance: f32,
    pub tag: Option<Tag>,
}

impl Gap {
    pub fn new(min: f32) -> Self {
        Self {
            min,
            ..Self::default()
        }
    }

    pub fn clearance(mut self, clearance: f32) -> Self {
        self.clearance = clearance;
        self
    }

    pub fn tag(mut self, tag: impl Into<Tag>) -> Self {
        self.tag = Some(tag.into());
        self
    }
}

/// Where a grid puts the space left over after its tracks are sized, as CSS
/// `justify-content` and `align-content` do. Fr tracks take their shares first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Distribute {
    /// Grow the Auto tracks equally to fill any remaining grid space.
    #[default]
    Stretch,
    Start,
    Center,
    End,
    /// Add the same amount to every gap.
    SpaceBetween,
    /// Add the same amount on both sides of every track, so the space before the first track
    /// and after the last is half of what each gap gains.
    SpaceAround,
    /// Add the same amount to every gap and before the first track and after the last.
    SpaceEvenly,
}

/// The tracks that a grid child occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GridSlot {
    pub column: usize,
    pub row: usize,
    pub column_span: usize,
    pub row_span: usize,
}

impl GridSlot {
    /// The cell at `column` and `row`.
    pub fn new(column: usize, row: usize) -> Self {
        Self {
            column,
            row,
            column_span: 1,
            row_span: 1,
        }
    }

    /// The slot spanning `columns` columns and `rows` rows from its first cell.
    pub fn span(mut self, columns: usize, rows: usize) -> Self {
        self.column_span = columns;
        self.row_span = rows;
        self
    }

    /// The first track and the span in `direction`.
    pub(crate) fn along(self, direction: Direction) -> (usize, usize) {
        match direction {
            Direction::Horizontal => (self.column, self.column_span),
            Direction::Vertical => (self.row, self.row_span),
        }
    }
}

/// The settings that every node shares.
#[derive(Clone, Debug)]
pub(crate) struct Common<Id> {
    pub id: Option<Id>,
    /// Slabs and stacks per side, by [`Side::index`], innermost first.
    pub slabs: [Vec<SideEntry<Id>>; 4],
    pub overlays: Vec<Overlay<Id>>,
    pub relative: Option<[Offset; 2]>,
    /// By [`Side::index`].
    pub overflow: [Overflow; 4],
    /// By [`Direction::index`].
    pub place: [Placement; 2],
    /// The tracks that the node spans along its parent [`HConcat`] or [`VConcat`].
    pub span: Option<usize>,
    pub padding: Edges,
    pub border: Edges,
    pub min: Size,
    pub max: Size,
}

impl<Id> Default for Common<Id> {
    fn default() -> Self {
        Self {
            id: None,
            slabs: Default::default(),
            overlays: Vec::new(),
            relative: None,
            overflow: [Overflow::Propagate; 4],
            place: [Placement::default(); 2],
            span: None,
            padding: Edges::default(),
            border: Edges::default(),
            min: Size::ZERO,
            max: UNBOUNDED,
        }
    }
}

macro_rules! common_methods {
    ($what:literal, $($common:ident).+) => {
        #[doc = concat!(
            "The smallest size of the ", $what, ", as CSS `min-width` and `min-height` set."
        )]
        pub fn min_size(mut self, size: Size) -> Self {
            self.$($common).+.min = size;
            self
        }

        pub fn min_width(mut self, width: f32) -> Self {
            self.$($common).+.min.width = width;
            self
        }

        pub fn min_height(mut self, height: f32) -> Self {
            self.$($common).+.min.height = height;
            self
        }

        #[doc = concat!(
            "The largest size of the ", $what, ", as CSS `max-width` and `max-height` set."
        )]
        pub fn max_size(mut self, size: Size) -> Self {
            self.$($common).+.max = size;
            self
        }

        pub fn max_width(mut self, width: f32) -> Self {
            self.$($common).+.max.width = width;
            self
        }

        pub fn max_height(mut self, height: f32) -> Self {
            self.$($common).+.max.height = height;
            self
        }

        /// The id that the node's region and measure calls carry.
        pub fn id(mut self, id: Id) -> Self {
            self.$($common).+.id = Some(id);
            self
        }

        /// Attaches `slab` to `side`, outside the slabs and stacks already there.
        pub fn slab(mut self, side: Side, slab: Slab<Id>) -> Self {
            self.$($common).+.slabs[side.index()].push(SideEntry::Slab(slab));
            self
        }

        /// Attaches `stack` to `side`, outside the slabs and stacks already there.
        pub fn slab_stack(mut self, side: Side, stack: SlabStack<Id>) -> Self {
            self.$($common).+.slabs[side.index()].push(SideEntry::Stack(stack));
            self
        }

        /// Move this box and its descendants after layout. The flow slot stays put.
        /// Fractions use the parent's content span, or the root slot at a root.
        pub fn relative(mut self, x: Offset, y: Offset) -> Self {
            self.$($common).+.relative = Some([x, y]);
            self
        }

        /// Places `overlay` over the node. Overlays never change sizes.
        pub fn overlay(mut self, overlay: Overlay<Id>) -> Self {
            self.$($common).+.overlays.push(overlay);
            self
        }

        /// What happens to the slabs and children's overflow on `side`.
        pub fn overflow(mut self, side: Side, overflow: Overflow) -> Self {
            self.$($common).+.overflow[side.index()] = overflow;
            self
        }

        /// What happens to the slabs and children's overflow on both sides of `direction`.
        pub fn overflow_direction(self, direction: Direction, overflow: Overflow) -> Self {
            let [leading, trailing] = direction.sides();
            self.overflow(leading, overflow)
                .overflow(trailing, overflow)
        }

        /// How the node fills its slot in `direction`.
        pub fn place(mut self, direction: Direction, placement: Placement) -> Self {
            self.$($common).+.place[direction.index()] = placement;
            self
        }

        /// Reserve the used border widths outside the padding. Each width must be finite
        /// and nonnegative. Propagated and flush guides sit outside the border.
        pub fn border(mut self, border: Edges) -> Self {
            self.$($common).+.border = border;
            self
        }

        /// Space inside the border on each side, around the content and any contained guides.
        pub fn padding(mut self, padding: Edges) -> Self {
            self.$($common).+.padding = padding;
            self
        }

        /// Spans `tracks` tracks along the parent: columns in an [`HConcat`], rows in a [`VConcat`].
        /// Only a child of an `HConcat` or `VConcat` can span, since a [`Grid`] places its children
        /// by [`GridSlot`].
        pub fn span(mut self, tracks: usize) -> Self {
            self.$($common).+.span = Some(tracks);
            self
        }
    };
}

/// No limit on a size.
const UNBOUNDED: Size = Size::new(f32::INFINITY, f32::INFINITY);

/// A node that the layout does not look inside: a plot, a legend or a block of text.
#[derive(Clone, Debug)]
pub struct Leaf<Id = usize> {
    pub(crate) common: Common<Id>,
    pub(crate) content_key: Option<ContentKey>,
    pub(crate) max_content: Option<Size>,
    pub(crate) aspect: Option<f32>,
    pub(crate) min_content_width: Option<f32>,
    pub(crate) content_bounds: [Size; 2],
    /// Axes that derive their natural size from the ratio. With neither
    /// axis selected, an aspect ratio constrains the final rectangle.
    pub(crate) natural_aspect: [bool; 2],
}

impl<Id> Default for Leaf<Id> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Id> Leaf<Id> {
    /// A leaf with no minimum and no maximum. A leaf whose size depends on the space it gets is
    /// measured through [`Measure`](crate::Measure), given an id.
    pub fn new() -> Self {
        Self {
            common: Common::default(),
            content_key: None,
            max_content: None,
            aspect: None,
            min_content_width: None,
            content_bounds: [Size::ZERO, UNBOUNDED],
            natural_aspect: [false; 2],
        }
    }

    /// What the leaf draws. Leaves with equal keys share their measurement answers. See
    /// [`ContentKey`].
    pub fn content_key(mut self, key: impl Into<ContentKey>) -> Self {
        self.content_key = Some(key.into());
        self
    }

    /// The size the leaf's content takes with no constraint, such as the width of unwrapped
    /// text, as CSS max-content sizes a box. Auto tracks grow toward it when there is room, and
    /// [`Sizing::Fit`] takes it within the leaf's bounds. A measured leaf can answer it through
    /// [`Measure::max_content`](crate::Measure::max_content) instead.
    pub fn max_content(mut self, size: Size) -> Self {
        self.max_content = Some(size);
        self
    }

    /// Bound a drawing surface independently of its border box. For example,
    /// a fixed plot width still needs space for any axes inside the box.
    /// Use `f32::INFINITY` for an unbounded maximum.
    pub fn content_bounds(mut self, min: Size, max: Size) -> Self {
        self.content_bounds = [min, max];
        self
    }

    /// The intrinsic width before padding and borders. A flex item can override this
    /// suggestion with an explicit minimum. Use [`Leaf::min_width`] for a hard limit.
    pub fn min_content_width(mut self, width: f32) -> Self {
        self.min_content_width = Some(width);
        self
    }

    /// Keeps the leaf's content at `ratio`, width over height, inside the space it gets.
    pub fn aspect(mut self, ratio: f32) -> Self {
        self.aspect = Some(ratio);
        self.natural_aspect = [false; 2];
        self
    }

    /// Size a free axis from the other axis at `ratio` (width over height).
    /// When both axes have space, the leaf fills its box and fits its own drawing.
    pub fn natural_aspect(mut self, ratio: f32) -> Self {
        self.aspect = Some(ratio);
        self.natural_aspect = [true; 2];
        self
    }

    /// Derive the size of only the free axis in `direction` from the other
    /// axis. As with [`Leaf::natural_aspect`], `ratio` is width over height.
    pub fn natural_aspect_for(mut self, direction: Direction, ratio: f32) -> Self {
        self.aspect = Some(ratio);
        self.natural_aspect = [false; 2];
        self.natural_aspect[direction.index()] = true;
        self
    }

    common_methods!("leaf's border box", common);
}

/// A leaf attached to one side of a node, outside its content, such as an axis, facet labels, or a
/// legend.
///
/// Its thickness is its size across the side: its width on the left or right, its height on
/// the top or bottom. Along the side it spans the host's content edge, or the whole box with
/// [`Extent::Full`], and its content sits in that length by its placement, up to its maximum
/// length.
#[derive(Clone, Debug)]
pub struct Slab<Id = usize> {
    pub(crate) id: Option<Id>,
    pub(crate) min: Size,
    pub(crate) max_length: f32,
    pub(crate) place: Placement,
    pub(crate) extent: Extent,
    pub(crate) tag: Option<Tag>,
    pub(crate) content_key: Option<ContentKey>,
    pub(crate) max_content: Option<f32>,
}

impl<Id> Default for Slab<Id> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Id> Slab<Id> {
    /// A slab with no minimum and no maximum. Its minimum is its thickness across its side and
    /// its length along it, and a measured slab's thickness comes from
    /// [`Measure`](crate::Measure), given an id.
    pub fn new() -> Self {
        Self {
            id: None,
            min: Size::ZERO,
            max_length: f32::INFINITY,
            place: Placement::default(),
            extent: Extent::Content,
            tag: None,
            content_key: None,
            max_content: None,
        }
    }

    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    /// The slab's smallest thickness across its side and smallest length along it, as a width
    /// and a height. A minimum length raises the host's minimum along the side.
    pub fn min_size(mut self, size: Size) -> Self {
        self.min = size;
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min.width = width;
        self
    }

    pub fn min_height(mut self, height: f32) -> Self {
        self.min.height = height;
        self
    }

    /// The largest length of the slab's content along its side. A slab is as thick as its
    /// minimum and its measurement need, so it has no maximum thickness.
    pub fn max_length(mut self, length: f32) -> Self {
        self.max_length = length;
        self
    }

    /// The length the slab's content takes along its side with no constraint, such as a
    /// title's unwrapped text width. With [`Placement::fit`], the slab's content takes it when
    /// there is room. Unlike its minimum length, a max-content length does not widen the host.
    /// See [`Leaf::max_content`].
    pub fn max_content(mut self, length: f32) -> Self {
        self.max_content = Some(length);
        self
    }

    /// How the slab's content fills the slab along its side.
    pub fn place(mut self, placement: Placement) -> Self {
        self.place = placement;
        self
    }

    /// Runs the slab across the corners. See [`Extent::Full`].
    pub fn full(mut self) -> Self {
        self.extent = Extent::Full;
        self
    }

    /// Runs the slab along the space of its host's content. See [`Extent::Space`].
    pub fn space(mut self) -> Self {
        self.extent = Extent::Space;
        self
    }

    pub fn tag(mut self, tag: impl Into<Tag>) -> Self {
        self.tag = Some(tag.into());
        self
    }

    /// What the slab draws, such as a scale's tick labels or a title's text. With a tag, the
    /// slab can stand in for or be represented by others through the containers'
    /// [`collapse_tag`](Grid::collapse_tag) and [`merge_tag`](Grid::merge_tag) rules. See
    /// [`ContentKey`].
    pub fn content_key(mut self, key: impl Into<ContentKey>) -> Self {
        self.content_key = Some(key.into());
        self
    }
}

/// One entry on a side of a node: a slab, or a stack of slabs that share one band.
#[derive(Clone, Debug)]
pub(crate) enum SideEntry<Id> {
    Slab(Slab<Id>),
    Stack(SlabStack<Id>),
}

/// Slabs that share one band on a side of a node, each with part of the band's length.
///
/// A stack is one entry in its side's outward order, as a slab is: it lies outward of the slabs
/// and stacks attached before it. Its band is as thick as its thickest member, and every
/// member's region spans the band. The members divide the band's length from the side's start,
/// the top on a left or right side and the left on a top or bottom side, by their tracks, which
/// follow an [`HConcat`]'s or [`VConcat`]'s track rules. A member's base size is its minimum length,
/// an `auto` track grows toward the member's max-content length, and `fr` tracks share the
/// rest. Within its segment, a member's content takes its maximum length and placement. Each
/// member is measured as a slab is, as its thickness at its length, and the gap between two
/// members holds their overhang.
///
/// With [`wrap`](Self::wrap), the members break into lines along the side, and each line is a
/// band of its own, outward of the line before it.
///
/// A stack takes part in a container's collapse and merge rules as one unit, by its tag and
/// content key. A member's tag takes part only in match rules.
#[derive(Clone, Debug)]
pub struct SlabStack<Id = usize> {
    pub(crate) id: Option<Id>,
    pub(crate) slabs: Vec<Slab<Id>>,
    pub(crate) flex: bool,
    pub(crate) tracks: Vec<(usize, Track)>,
    pub(crate) all: Option<Track>,
    pub(crate) gap: Option<Gap>,
    pub(crate) wrap: Option<Gap>,
    pub(crate) distribute: Distribute,
    pub(crate) extent: Extent,
    pub(crate) tag: Option<Tag>,
    pub(crate) content_key: Option<ContentKey>,
}

impl<Id> SlabStack<Id> {
    /// A stack of `slabs`, from the side's start, each on a `Track::fr(1.0)` track until
    /// [`track`](Self::track) or [`tracks`](Self::tracks) declares another.
    pub fn new(slabs: impl IntoIterator<Item = Slab<Id>>) -> Self {
        Self {
            id: None,
            slabs: slabs.into_iter().collect(),
            flex: false,
            tracks: Vec::new(),
            all: None,
            gap: None,
            wrap: None,
            distribute: Distribute::Start,
            extent: Extent::Content,
            tag: None,
            content_key: None,
        }
    }

    /// Names the stack's region. The solver measures the members, never the stack.
    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    /// Pack lines at minimum lengths and flex from each member's natural
    /// length. Fractional weights divide spare space up to each track's cap.
    /// Fixed tracks keep their length. Other members shrink but do not grow.
    pub fn flex(mut self) -> Self {
        self.flex = true;
        self
    }

    /// The track of the member at `index`: its length along the side.
    pub fn track(mut self, index: usize, track: Track) -> Self {
        self.tracks.push((index, track));
        self
    }

    /// The track of every member that [`track`](Self::track) does not declare.
    pub fn tracks(mut self, track: Track) -> Self {
        self.all = Some(track);
        self
    }

    /// The space between members. Each gap is at least its minimum, and at least the
    /// neighboring members' overhang toward each other plus its clearance.
    pub fn gap(mut self, gap: Gap) -> Self {
        self.gap = Some(gap);
        self
    }

    /// Breaks the members into lines along the side, `gap` apart across it.
    ///
    /// In member order, a line breaks before a member that would take the line past the stack's
    /// length, and the first member of a line stays on it even when it is longer. The length of a
    /// member is the size that its track grows toward: its max-content length for an `auto` or
    /// fit-content track, the length of a `px` track, and the base of an `fr` track. With [`flex`](Self::flex),
    /// all tracks break at their minimum length instead. Each line
    /// divides the stack's length among its members by their tracks and the stack's
    /// distribution, and is a band as thick as its thickest member. The first line is nearest
    /// the host. The stack's minimum length is its longest member's minimum.
    ///
    /// A left or right stack breaks its lines at its height, which the solver finds after the
    /// stack's width, so lines that differ from those that its width took start another solve.
    pub fn wrap(mut self, gap: Gap) -> Self {
        self.wrap = Some(gap);
        self
    }

    /// Where the stack puts the length that no `fr` track takes. The default is
    /// [`Distribute::Start`], which keeps the members together at the stack's start. A wrapped
    /// stack distributes each line.
    pub fn distribute(mut self, distribute: Distribute) -> Self {
        self.distribute = distribute;
        self
    }

    /// Runs the stack across the corners, as [`Slab::full`] runs a slab.
    pub fn full(mut self) -> Self {
        self.extent = Extent::Full;
        self
    }

    /// Runs the stack along the space of its host's content, as [`Slab::space`] runs a slab.
    pub fn space(mut self) -> Self {
        self.extent = Extent::Space;
        self
    }

    pub fn tag(mut self, tag: impl Into<Tag>) -> Self {
        self.tag = Some(tag.into());
        self
    }

    /// What the stack draws, such as its legends' scales. With a tag, the stack can stand in
    /// for or be represented by others through the containers' collapse and merge rules.
    /// Members without a content key of their own share answers with the members at the same
    /// position in other stacks with this key, so their answers must depend only on the key,
    /// their position and the value.
    pub fn content_key(mut self, key: impl Into<ContentKey>) -> Self {
        self.content_key = Some(key.into());
        self
    }
}

macro_rules! rule_methods {
    ($($rules:ident).+) => {
        /// Makes everything with `tag` take the largest size: the tracks with the tag that the
        /// container spans, and the gaps and slabs with the tag anywhere inside it, each in its
        /// direction.
        pub fn match_tag(mut self, tag: impl Into<Tag>) -> Self {
            self.$($rules).+.matches.push(tag.into());
            self
        }

        /// Lets slabs with `tag` inside the container stand in for each other along each lane:
        /// on each side, the outermost slab of a run that shows one content key is drawn, and
        /// the slabs inward of it take no space.
        ///
        /// A lane is the same tracks of one table across the side, such as one column for
        /// bottom slabs, so the lanes of separate tables never meet. A run passes empty cells and
        /// the cells of its lane that draw nothing on the side. A slab that shows another key, or
        /// none, ends the run, and so does a cell that draws another slab there, or a cell that
        /// overlaps the lane without matching it, such as a plot that spans more columns. A host
        /// can be a container, such as each row of a grid with facet labels above its panels, and
        /// the cells inside the hosts never end their run.
        /// When containers nest, the outermost one that declares a rule for a tag sets the runs.
        /// Only slabs with a content key take part.
        pub fn collapse_tag(mut self, tag: impl Into<Tag>) -> Self {
            self.$($rules).+.collapses.push(tag.into());
            self
        }

        /// Collapses slabs with `tag` as [`collapse_tag`](Self::collapse_tag) does, and then
        /// replaces the slabs left on a side with one slab on the container, when they all show
        /// one content key, their hosts cover every track of the container along that side, and
        /// every other cell between a host and that side draws the slab too or draws nothing
        /// there. Which cells of a Wrap share a lane depends on the count, so a slab merges past
        /// a Wrap's children only when each of them lets it pass.
        ///
        /// The merged slab is innermost on the container's side, runs along the container's
        /// content edge, takes its members' placement, extent, size limits and tag, and takes
        /// the id of the first slab in tree order that it stands for. Merges run from the
        /// innermost declaring container outward, and a merged slab counts as one of the slabs
        /// left for the next container out.
        pub fn merge_tag(mut self, tag: impl Into<Tag>) -> Self {
            self.$($rules).+.merges.push(tag.into());
            self
        }
    };
}

/// A node that places its children in slots on declared column and row tracks.
///
/// A grid's children are separate cells: an [`HConcat`] or [`VConcat`] in a grid cell starts its own
/// table.
///
/// A grid's minimum and maximum sizes bound its border box. Its tracks and gaps use
/// the space left after borders, padding and contained slabs. Extra space from a
/// minimum grows the tracks as a larger canvas would. Placement aligns a grid
/// that reaches its maximum inside a larger slot.
#[derive(Clone, Debug)]
pub struct Grid<Id = usize> {
    pub(crate) common: Common<Id>,
    /// Columns, then rows.
    pub(crate) tracks: [Vec<Track>; 2],
    pub(crate) children: Vec<(GridSlot, Layout<Id>)>,
    pub(crate) gaps: [Option<Gap>; 2],
    pub(crate) distribute: [Distribute; 2],
    pub(crate) rules: Rules,
    pub(crate) fit_aspect: bool,
    pub(crate) independent_cells: bool,
}

/// The tags that a container declares rules for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rules {
    pub matches: Vec<Tag>,
    pub collapses: Vec<Tag>,
    pub merges: Vec<Tag>,
}

impl<Id> Grid<Id> {
    pub fn new(
        columns: impl IntoIterator<Item = Track>,
        rows: impl IntoIterator<Item = Track>,
    ) -> Self {
        Self {
            common: Common::default(),
            tracks: [columns.into_iter().collect(), rows.into_iter().collect()],
            children: Vec::new(),
            gaps: [None, None],
            distribute: [Distribute::Stretch; 2],
            rules: Rules::default(),
            fit_aspect: false,
            independent_cells: false,
        }
    }

    /// Reserve space for guides inside each cell instead of aligning plot edges across cells.
    ///
    /// The grid still sizes its tracks, gaps and spans together. Like flex items, cells contain
    /// overflow they would otherwise propagate. An explicit [`Overflow::Flush`] still applies.
    /// Tag rules on the grid or its ancestors stop at the cell boundary. Rules inside a cell
    /// still apply, and the grid's own guides remain visible to its parent.
    pub fn independent_cells(mut self) -> Self {
        self.independent_cells = true;
        self
    }

    pub fn child(mut self, slot: GridSlot, child: impl Into<Layout<Id>>) -> Self {
        self.children.push((slot, child.into()));
        self
    }

    /// The gaps between the grid's columns.
    pub fn column_gap(mut self, gap: Gap) -> Self {
        self.gaps[Direction::Horizontal.index()] = Some(gap);
        self
    }

    /// The gaps between the grid's rows.
    pub fn row_gap(mut self, gap: Gap) -> Self {
        self.gaps[Direction::Vertical.index()] = Some(gap);
        self
    }

    /// Where the grid puts its leftover space in `direction`.
    pub fn distribute(mut self, direction: Direction, distribute: Distribute) -> Self {
        self.distribute[direction.index()] = distribute;
        self
    }

    rule_methods!(rules);

    /// When the canvas height is fixed and the grid's Aspect rows make the layout too tall, runs
    /// one more width pass with the grid's Fr columns capped so that the rows fit.
    ///
    /// Each grid that fits takes the whole amount by which the layout is too tall, which is exact
    /// for one such grid or for grids side by side. Grids that fit and are stacked vertically
    /// shrink more than they need to.
    pub fn fit_aspect(mut self) -> Self {
        self.fit_aspect = true;
        self
    }

    common_methods!("grid's border box", common);
}

/// The settings that [`HConcat`] and [`VConcat`] share.
#[derive(Clone, Debug)]
pub(crate) struct Sequence<Id> {
    pub common: Common<Id>,
    pub children: Vec<Layout<Id>>,
    /// Tracks declared one at a time, by index in the sequence's direction.
    pub tracks: Vec<(usize, Track)>,
    /// The track for every index that `tracks` does not declare.
    pub all: Option<Track>,
    pub gap: Option<Gap>,
    /// By [`Direction::index`], `None` where the sequence leaves the default.
    pub distribute: [Option<Distribute>; 2],
    pub share: bool,
    pub rules: Rules,
}

impl<Id> Sequence<Id> {
    fn new(children: impl IntoIterator<Item = impl Into<Layout<Id>>>) -> Self {
        Self {
            common: Common::default(),
            children: children.into_iter().map(Into::into).collect(),
            tracks: Vec::new(),
            all: None,
            gap: None,
            distribute: [None; 2],
            share: true,
            rules: Rules::default(),
        }
    }
}

macro_rules! sequence {
    ($name:ident, $along:literal, $across:literal, $order:literal, $other:literal) => {
        #[doc = concat!("A node that places its children ", $order, ", one or more ", $along, "s each.")]
        ///
        /// Nested [`HConcat`] and [`VConcat`] containers share tracks
        /// by default, so nested sequences form one table. For example, the rows of a
        /// facet line up their columns. A table ends at a [`Grid`], [`Wrap`], [`Flow`] or [`Flex`] cell,
        #[doc = concat!("at a sequence with [`share(false)`](", stringify!($name), "::share), or at the root.")]
        ///
        #[doc = concat!("- A child `", $other, "` lines up with the `", stringify!($name), "`'s other children, and a child `", stringify!($name), "`")]
        #[doc = concat!("  adds its children to the `", stringify!($name), "`'s ", $along, "s.")]
        /// - A leaf, a [`Grid`], a [`Wrap`], a [`Flow`], a [`Flex`] or a sequence that does not share is one
        ///   cell, which spans
        #[doc = concat!("  every ", $across, " of the `", stringify!($name), "`. A child `", $other, "` with fewer ", $across, "s than its")]
        ///   neighbors leaves its last cells empty.
        #[doc = concat!("- The `", stringify!($name), "` declares the sizes of its ", $along, "s with [`track`](", stringify!($name), "::track) and")]
        #[doc = concat!("  [`tracks`](", stringify!($name), "::tracks). A ", $along, " that it leaves undeclared takes the size that another")]
        #[doc = concat!("  sequence in the table declares for it, and a ", $along, " that no sequence declares is")]
        ///   `Fr(1)`. Two sequences that declare different sizes for one track fail validation.
        ///
        /// Its size limits bound its border box, as a [`Grid`]'s do.
        /// In a sequence that joins its parent's table, a minimum spreads over the tracks
        /// that it spans, as a spanning child's does. Only the outermost sequence of a table
        /// can take a maximum, a border, padding, a placement, `distribute` or a contained side.
        #[derive(Clone, Debug)]
        pub struct $name<Id = usize> {
            pub(crate) sequence: Sequence<Id>,
        }

        impl<Id> $name<Id> {
            pub fn new(children: impl IntoIterator<Item = impl Into<Layout<Id>>>) -> Self {
                Self {
                    sequence: Sequence::new(children),
                }
            }

            #[doc = concat!("Declares the size and tag of ", $along, " `index`, counted in tracks rather than children: a")]
            /// spanning child or a nested sequence in the same direction covers several indices.
            pub fn track(mut self, index: usize, track: Track) -> Self {
                self.sequence.tracks.push((index, track));
                self
            }

            #[doc = concat!("Declares the size and tag of every ", $along, " that [`track`](Self::track) does not declare.")]
            pub fn tracks(mut self, track: Track) -> Self {
                self.sequence.all = Some(track);
                self
            }

            #[doc = concat!("The gaps between the `", stringify!($name), "`'s children. A gap uses the settings of the")]
            /// innermost sequence or grid around it.
            pub fn gap(mut self, gap: Gap) -> Self {
                self.sequence.gap = Some(gap);
                self
            }

            /// Where the table puts its leftover space in `direction`. Only the outermost
            /// sequence of a table sizes it, so a sequence that joins its parent's table cannot
            /// set this.
            pub fn distribute(mut self, direction: Direction, distribute: Distribute) -> Self {
                self.sequence.distribute[direction.index()] = Some(distribute);
                self
            }

            /// With `false`, makes each child a separate table in one cell, so the children's
            /// tracks do not line up. Sequences inside a child still share with that child, and
            /// tags that this sequence or one around it matches still reach the children.
            pub fn share(mut self, share: bool) -> Self {
                self.sequence.share = share;
                self
            }

            rule_methods!(sequence.rules);

            common_methods!("sequence's border box", sequence.common);
        }

        impl<Id> From<$name<Id>> for Layout<Id> {
            fn from(node: $name<Id>) -> Self {
                Self::$name(node)
            }
        }
    };
}

sequence!(HConcat, "column", "row", "left to right", "VConcat");
sequence!(VConcat, "row", "column", "top to bottom", "HConcat");

/// A node that places its children row by row in as many equal columns as fit its width, so a
/// facet wrap or a card gallery reflows as the canvas resizes.
///
/// A `Wrap` that chooses `k` columns solves as a [`VConcat`] of [`HConcat`]s with `k` children per
/// row would, with equal `Fr(1)` columns as CSS `repeat(auto-fit, minmax(min, 1fr))` gives,
/// except that each column gap takes the largest gap that any two children could need, so that
/// the widths do not depend on the count. Its children are its table's cells, so lanes,
/// collapse and merge work on its columns. A `Wrap` always starts its own table, like a
/// [`Grid`], and its children cannot span.
///
/// - The count is the largest that fits the width the `Wrap` gets, at least 1, and at most the
///   number of children and [`max_columns`](Wrap::max_columns). Each column is at least the
///   larger of [`min_column`](Wrap::min_column) and the widest child's minimum.
/// - A short last row leaves its last cells empty. A kept slab above an empty cell hangs into
///   it: the `Wrap` flushes the bottom of a child whose cell below is empty.
/// - Left and right slabs collapse only when every child shows the same content key, since only
///   then is the first child of each row the same at every count. Every child's slabs are
///   measured, so a resize that changes the count needs no measuring.
/// - A solve without a canvas size puts every child on one row.
///
/// The `Wrap` is row-major only: a wrap that fills columns first would take its count from its
/// height, which makes its width depend on its height.
#[derive(Clone, Debug)]
pub struct Wrap<Id = usize> {
    pub(crate) common: Common<Id>,
    pub(crate) children: Vec<Layout<Id>>,
    pub(crate) min_column: f32,
    pub(crate) max_columns: Option<usize>,
    pub(crate) rows: Track,
    pub(crate) gap: Option<Gap>,
    pub(crate) distribute: Distribute,
    pub(crate) rules: Rules,
}

impl<Id> Wrap<Id> {
    pub fn new(children: impl IntoIterator<Item = impl Into<Layout<Id>>>) -> Self {
        Self {
            common: Common::default(),
            children: children.into_iter().map(Into::into).collect(),
            min_column: 0.0,
            max_columns: None,
            rows: Track::fr(1.0),
            gap: None,
            distribute: Distribute::Stretch,
            rules: Rules::default(),
        }
    }

    /// The smallest column width that the count allows.
    pub fn min_column(mut self, width: f32) -> Self {
        self.min_column = width;
        self
    }

    /// The most columns, however wide the `Wrap` is.
    pub fn max_columns(mut self, columns: usize) -> Self {
        self.max_columns = Some(columns);
        self
    }

    /// The size and tag of every row. Rows are `Fr(1)` unless declared otherwise.
    pub fn rows(mut self, track: Track) -> Self {
        self.rows = track;
        self
    }

    /// The gaps between the `Wrap`'s columns and between its rows.
    pub fn gap(mut self, gap: Gap) -> Self {
        self.gap = Some(gap);
        self
    }

    /// Where the `Wrap` puts the leftover space of its rows, as CSS `align-content` does. Its
    /// columns fill its width, so they have none.
    pub fn distribute(mut self, distribute: Distribute) -> Self {
        self.distribute = distribute;
        self
    }

    rule_methods!(rules);

    common_methods!("wrap's border box", common);
}

impl<Id> From<Wrap<Id>> for Layout<Id> {
    fn from(wrap: Wrap<Id>) -> Self {
        Self::Wrap(wrap)
    }
}

/// A node that breaks its children into lines by their max-content widths, or their minimums
/// when they have none, as widget rows, filter chips and horizontal legend entries do.
///
/// Each line is a separate row with its own columns, so nothing aligns across lines, and the
/// children's slabs never collapse or merge. A `Flow` starts its own table, like a [`Grid`],
/// and its children cannot span. A solve without a canvas size puts every child on one line.
#[derive(Clone, Debug)]
pub struct Flow<Id = usize> {
    pub(crate) common: Common<Id>,
    pub(crate) children: Vec<Layout<Id>>,
    pub(crate) rows: Track,
    pub(crate) gap: Option<Gap>,
    pub(crate) distribute: [Distribute; 2],
    pub(crate) matches: Vec<Tag>,
}

impl<Id> Flow<Id> {
    pub fn new(children: impl IntoIterator<Item = impl Into<Layout<Id>>>) -> Self {
        Self {
            common: Common::default(),
            children: children.into_iter().map(Into::into).collect(),
            rows: Track::fr(1.0),
            gap: None,
            distribute: [Distribute::Start, Distribute::Stretch],
            matches: Vec::new(),
        }
    }

    /// The size and tag of every line's row. Rows are `Fr(1)` unless declared otherwise.
    pub fn rows(mut self, track: Track) -> Self {
        self.rows = track;
        self
    }

    /// The gaps between the children of a line and between the lines.
    pub fn gap(mut self, gap: Gap) -> Self {
        self.gap = Some(gap);
        self
    }

    /// Where the `Flow` puts leftover space in `direction`: each line's leftover space for
    /// horizontal, at the start unless set otherwise, and the rows' leftover space for
    /// vertical.
    pub fn distribute(mut self, direction: Direction, distribute: Distribute) -> Self {
        self.distribute[direction.index()] = distribute;
        self
    }

    /// Makes the rows and gaps with `tag` inside the `Flow` take the largest size, as
    /// [`Grid::match_tag`] does.
    pub fn match_tag(mut self, tag: impl Into<Tag>) -> Self {
        self.matches.push(tag.into());
        self
    }

    common_methods!("flow's border box", common);
}

impl<Id> From<Flow<Id>> for Layout<Id> {
    fn from(flow: Flow<Id>) -> Self {
        Self::Flow(flow)
    }
}

/// A row or column of independent boxes. Each child keeps its own tracks and guides.
/// Use [`HConcat`] or [`VConcat`] to coordinate them across children.
#[derive(Clone, Debug)]
pub struct Flex<Id = usize> {
    pub(crate) common: Common<Id>,
    pub(crate) items: Vec<FlexItem<Id>>,
    pub(crate) direction: Direction,
    pub(crate) wrap: FlexWrap,
    pub(crate) gap: f32,
    pub(crate) gaps: [Option<f32>; 2],
    pub(crate) align: Placement,
    pub(crate) justify: Distribute,
}

/// How a horizontal flex container collects lines before sizing their items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexWrap {
    /// Keep all items together, shrinking them when necessary.
    #[default]
    NoWrap,
    /// Start a new line when the next bounded basis would overflow.
    Greedy,
    /// Use one item per line if all the items cannot fit on one line.
    OnePerLine,
}

impl<Id> Flex<Id> {
    /// A single horizontal line, with no gaps and stretched items.
    pub fn row() -> Self {
        Self {
            common: Common::default(),
            items: Vec::new(),
            direction: Direction::Horizontal,
            wrap: FlexWrap::NoWrap,
            gap: 0.0,
            gaps: [None; 2],
            align: Placement::default(),
            justify: Distribute::Start,
        }
    }

    /// A single vertical line. Heights are measured after widths are assigned.
    pub fn column() -> Self {
        Self {
            direction: Direction::Vertical,
            ..Self::row()
        }
    }

    /// A horizontal row with independent lines.
    pub fn wrap(mode: FlexWrap) -> Self {
        Self {
            wrap: mode,
            ..Self::row()
        }
    }

    /// Append a child with the default sizing rules.
    pub fn child(self, child: impl Into<Layout<Id>>) -> Self {
        self.item(FlexItem::new(child))
    }

    /// Append a configured item.
    pub fn item(mut self, item: FlexItem<Id>) -> Self {
        self.items.push(item);
        self
    }

    /// The horizontal and vertical gaps, unless overridden individually.
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    /// The horizontal gap between neighbors.
    pub fn column_gap(mut self, gap: f32) -> Self {
        self.gaps[0] = Some(gap);
        self
    }

    /// The vertical gap between rows.
    pub fn row_gap(mut self, gap: f32) -> Self {
        self.gaps[1] = Some(gap);
        self
    }

    /// How items fit and align across their line.
    pub fn align_items(mut self, align: Placement) -> Self {
        self.align = align;
        self
    }

    /// Where remaining space goes along each line after sizing.
    /// [`Distribute::Stretch`] behaves like [`Distribute::Start`] here.
    pub fn justify_content(mut self, justify: Distribute) -> Self {
        self.justify = justify;
        self
    }

    common_methods!("flex container's border box", common);
}

impl<Id> From<Flex<Id>> for Layout<Id> {
    fn from(flex: Flex<Id>) -> Self {
        Self::Flex(flex)
    }
}

/// How one child participates in its flex container. The item adds no region or path step.
#[derive(Clone, Debug)]
pub struct FlexItem<Id = usize> {
    pub(crate) child: Layout<Id>,
    pub(crate) sizing: FlexSizing,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FlexSizing {
    pub length: Option<f32>,
    pub basis: Option<f32>,
    pub min: Option<f32>,
    pub max: Option<f32>,
    pub grow: Option<f32>,
    pub shrink: Option<f32>,
    pub align: Option<Placement>,
}

impl<Id> FlexItem<Id> {
    /// Start at the child's natural size, with no growth and a shrink factor of one.
    pub fn new(child: impl Into<Layout<Id>>) -> Self {
        Self {
            child: child.into(),
            sizing: FlexSizing::default(),
        }
    }

    /// Reserve a fixed slot even if the child overflows. Only alignment may accompany it.
    pub fn length(mut self, length: f32) -> Self {
        self.sizing.length = Some(length);
        self
    }

    /// The starting length including borders, padding and contained guides, before enforcing limits.
    pub fn basis(mut self, basis: f32) -> Self {
        self.sizing.basis = Some(basis);
        self
    }

    /// Replace the intrinsic suggestion. The child's hard minimum still applies.
    pub fn min(mut self, min: f32) -> Self {
        self.sizing.min = Some(min);
        self
    }

    /// Cap the slot unless the child's hard minimum requires more room.
    pub fn max(mut self, max: f32) -> Self {
        self.sizing.max = Some(max);
        self
    }

    /// Weight for sharing spare space. Zero disables growth.
    pub fn grow(mut self, grow: f32) -> Self {
        self.sizing.grow = Some(grow);
        self
    }

    /// Weight for absorbing a deficit, scaled by the inner basis.
    pub fn shrink(mut self, shrink: f32) -> Self {
        self.sizing.shrink = Some(shrink);
        self
    }

    /// Override the container's cross-axis alignment for this item.
    pub fn align_self(mut self, align: Placement) -> Self {
        self.sizing.align = Some(align);
        self
    }
}

/// One node of a layout.
#[derive(Clone, Debug)]
pub enum Layout<Id = usize> {
    Leaf(Leaf<Id>),
    HConcat(HConcat<Id>),
    VConcat(VConcat<Id>),
    Grid(Grid<Id>),
    Wrap(Wrap<Id>),
    Flow(Flow<Id>),
    Flex(Flex<Id>),
}

impl<Id> From<Leaf<Id>> for Layout<Id> {
    fn from(leaf: Leaf<Id>) -> Self {
        Self::Leaf(leaf)
    }
}

impl<Id> From<Grid<Id>> for Layout<Id> {
    fn from(grid: Grid<Id>) -> Self {
        Self::Grid(grid)
    }
}

impl<Id> Layout<Id> {
    pub(crate) fn common(&self) -> &Common<Id> {
        match self {
            Layout::Leaf(leaf) => &leaf.common,
            Layout::HConcat(row) => &row.sequence.common,
            Layout::VConcat(column) => &column.sequence.common,
            Layout::Grid(grid) => &grid.common,
            Layout::Wrap(wrap) => &wrap.common,
            Layout::Flow(flow) => &flow.common,
            Layout::Flex(flex) => &flex.common,
        }
    }
    fn common_mut(&mut self) -> &mut Common<Id> {
        match self {
            Layout::Leaf(leaf) => &mut leaf.common,
            Layout::HConcat(row) => &mut row.sequence.common,
            Layout::VConcat(column) => &mut column.sequence.common,
            Layout::Grid(grid) => &mut grid.common,
            Layout::Wrap(wrap) => &mut wrap.common,
            Layout::Flow(flow) => &mut flow.common,
            Layout::Flex(flex) => &mut flex.common,
        }
    }
    /// Attach an out-of-flow child after converting the host to a layout.
    pub fn overlay(mut self, overlay: Overlay<Id>) -> Self {
        self.common_mut().overlays.push(overlay);
        self
    }

    /// Move the placed subtree without changing its allocation.
    pub fn relative(mut self, x: Offset, y: Offset) -> Self {
        self.common_mut().relative = Some([x, y]);
        self
    }
}

/// The canvas and settings for a solve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SolveOptions {
    /// The canvas width, or `None` to take the layout's max-content width.
    pub width: Option<f32>,
    /// The canvas height, or `None` to take the layout's max-content height.
    pub height: Option<f32>,
    /// Space between the canvas edges and everything the layout draws, reserved on each side
    /// whatever the root's overflow policies are. The canvas size includes it.
    pub padding: Edges,
    /// Device pixels per layout unit to snap to, or `None` to leave coordinates unsnapped.
    pub pixel_ratio: Option<f32>,
    /// Whether to record why each track and gap has its size, for
    /// [`Solution::report`](crate::Solution::report) and the diagnostic image. Recording changes
    /// no rectangle of the solution.
    pub explain: bool,
    /// The most solves that growing measured widths can start. Must be at least 1.
    pub max_solves: u32,
}

impl SolveOptions {
    /// Options for a canvas of `width` by `height`.
    pub fn sized(width: f32, height: f32) -> Self {
        Self {
            width: Some(width),
            height: Some(height),
            ..Self::default()
        }
    }
}

impl Default for SolveOptions {
    fn default() -> Self {
        Self {
            width: None,
            height: None,
            padding: Edges::all(0.0),
            pixel_ratio: None,
            explain: false,
            max_solves: 4,
        }
    }
}
