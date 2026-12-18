# avenger-layout

Compute rectangles for plots, axes, titles, and legends. Build a layout tree,
provide content sizes, and use the result to position your chart's drawing commands.
Nested `HConcat` and `VConcat` containers can align plot areas and share guides across panels.
Your application supplies the data, scales, text measurement, and rendering.

The default build has no runtime dependencies and supports WebAssembly. The
optional `diagnostics` feature adds Avenger dependencies for visual debugging.

## Quick start

This layout places two plots side by side and reserves space for their axes:

```rust
use avenger_layout::{HConcat, Layout, Leaf, Rect, Side, Size, Slab, SolveOptions};

let plot = |index| {
    Leaf::new()
        .id(("plot", index))
        .min_size(Size::new(200.0, 150.0))
        .slab(Side::Left, Slab::new().id(("y-axis", index)).min_width(40.0))
        .slab(Side::Bottom, Slab::new().id(("x-axis", index)).min_height(24.0))
};
let layout: Layout<(&str, usize)> = HConcat::new([plot(0), plot(1)]).into();
let solution = layout.solve(&SolveOptions::sized(600.0, 300.0)).unwrap();

let first_plot = solution.region(&("plot", 0)).unwrap().content;
let first_y_axis = solution.region(&("y-axis", 0)).unwrap().content;
assert_eq!(first_plot, Rect::new(40.0, 0.0, 260.0, 276.0));
assert_eq!(first_y_axis.width, 40.0);
```

Use `solve` when sizes are known, or `measure` when they depend on available space.
IDs are optional, but a node needs one for measurement or lookup with `region`.
IDs must be unique within a layout and implement `Clone + Eq + Hash`.

A region's `slot` is the space allocated by its parent. Its `boxed` rectangle
follows placement and includes the border. Its `outer` rectangle also includes
guides that extend beyond the border. Draw into `content` after the solver
reserves space for borders, padding and contained guides. Coordinates
use `f32` layout units, with the origin at the canvas's top-left corner. The solver
computes in `f64`, so a length that it chooses, such as a slab's max-content
length, comes back exactly in a region's size and in the lengths that measurement
is asked at. Set `SolveOptions::pixel_ratio` to the number of device pixels per
layout unit to snap the result to pixels.

## Choose a container

A `Leaf` represents one item whose internal layout your application handles.
Choose a container according to how its children should be arranged:

| Container | Use it for |
| --- | --- |
| `HConcat` | Children placed left to right, such as adjacent plots. |
| `VConcat` | Children placed top to bottom, such as a chart and a caption. |
| `Grid` | Explicit rows, columns, and spans, such as a dashboard. |
| `Wrap` | Equal-width panels that reflow into rows as the width changes. |
| `Flow` | Variable-width items that break into lines, such as legend entries. |
| `Flex` | Independent controls that grow or shrink along a row, column or wrapped line. |

`HConcat` and `VConcat` correspond to `hconcat` and `vconcat` in Avenger SQL.
Use them when plots need to align their drawing areas or share guides.
Use `Flex::row()` or `Flex::column()` when each child should size its own guides
and grow or shrink independently.

Nested concats share tracks by default. Each track is a row or column of the
resulting table. A `VConcat` of horizontal concats aligns corresponding columns.
An `HConcat` of vertical concats aligns corresponding rows. Nesting two horizontal
concats adds the inner children to the outer row. A standalone child spans the
table in the cross direction. For example, `VConcat[HConcat[a, b], c]` puts `c`
beneath both `a` and `b`.

Use `share(false)` when child containers need independent layouts. For example,
`VConcat::new([row_a, row_b]).share(false)` lets the two rows choose their column
widths separately. A concat inside a `Grid`, `Wrap`, `Flow`, or `Flex` starts its
own table.

Only the outermost sequence in a shared table can set padding, a border, a maximum size,
placement, `distribute`, or `Overflow::Contain`. Setting these on a sequence that
joins its parent's table returns `LayoutError::SharedSequenceSetting`. Disable
sharing when a nested container needs those settings.

A child of an `HConcat` or `VConcat` can use `span(n)` to occupy multiple tracks in the
parent's direction. For a `Grid`, declare column and row tracks with `Grid::new`
and place children with `GridSlot::new(column, row).span(columns, rows)`. Track
indices start at zero. Empty cells are allowed.

By default, a grid aligns plot edges across cells. In the first image the taller
axis sets the bottom edge of both plots. Use `Grid::new(columns, rows).independent_cells()`
to reserve guide space inside each cell. In the second image, plot A uses the
extra height above its shorter axis. The grid still sizes tracks, gaps and spans
together. Tag rules on the grid or its ancestors cannot reach into the cells.
Each cell can still share guides among its own children.

![Grid with aligned plot edges](../avenger-layout-gallery/tests/baselines/grid_coordinated_cells.png)
![Grid with independent cells](../avenger-layout-gallery/tests/baselines/grid_independent_cells.png)

For responsive facets, set a column minimum and an optional column limit:

```rust
use avenger_layout::{Gap, Layout, Leaf, Size, SolveOptions, Wrap};

let panels = (0..7).map(|id| Leaf::new().id(id).min_size(Size::new(120.0, 90.0)));
let layout: Layout<i32> = Wrap::new(panels)
    .min_column(240.0)
    .max_columns(4)
    .gap(Gap::new(12.0))
    .into();
let solution = layout.solve(&SolveOptions::sized(800.0, 600.0)).unwrap();
```

`Wrap` fills rows from left to right. Each column is at least `min_column` or the
widest child's minimum, whichever is larger. Guides and gaps also affect how many
columns fit. `RegionKind::Wrap` reports the chosen column count and the empty cells
in the last row. A bottom guide above an empty cell can extend into that cell.

`Flow` breaks lines using each child's max-content width, or its minimum width
when no max-content size is provided. Columns do not align between lines, and its
children's guides do not collapse or merge. Use
`distribute(Direction::Horizontal, ...)` to place unused space on each line.
Children of `Wrap` and `Flow` cannot span tracks. Both use `Track::fr(1.0)` for
their rows by default. Use `rows(track)` to change row sizing.

## Size independent items with flex

Use `Flex::row()` for a toolbar or `Flex::column()` for a vertical group.
`Flex::wrap(FlexWrap::Greedy)` starts a new line before the next item would
exceed the available width. Each line divides its own spare space.

```rust
use avenger_layout::{Flex, FlexItem, FlexWrap, Layout, Leaf, SolveOptions};

let card = |id, weight| FlexItem::new(Leaf::new().id(id))
    .basis(100.0)
    .grow(weight);
let layout: Layout<usize> = Flex::wrap(FlexWrap::Greedy)
    .gap(10.0)
    .item(card(0, 1.0))
    .item(card(1, 2.0))
    .item(card(2, 1.0))
    .into();

let result = layout.solve(&SolveOptions::sized(300.0, 90.0)).unwrap();
let widths = [0, 1, 2].map(|id| result.region(&id).unwrap().slot.width);
assert_eq!(widths, [130.0, 160.0, 300.0]);
```

The first two cards and their gap use 210 pixels. Their growth weights split
the remaining 90 pixels into 30 and 60. The last card grows alone. At 320
pixels all three fit. With `FlexWrap::OnePerLine` the cards switch from a
single line to one card per line as soon as the full row no longer fits.

Use `child(leaf)` for the defaults. The basis starts at the natural size,
`grow` defaults to zero and `shrink` to one. The basis includes borders, padding
and contained guides. A flexible basis is at least as large as the sum of the
border widths and padding. Line breaks use the basis within the
item's limits before shrinking. On a single line, items absorb a deficit in
proportion to their shrink factors times their original bases excluding
borders and padding. When a factor sum is below one, the line can leave spare space
or overflow.

An unconstrained root places the bounded natural sizes on one line. A
growing, shrinkable child contributes its natural size even with a zero
basis. A bare leaf with no preferred size uses its basis. An explicit
max-content size of zero still counts as a measurement. Once a parent
assigns a definite slot, the flex rules apply within that slot.

Supply a soft minimum with `Leaf::min_content_width` or the
`Measure::min_content_width` callback. An explicit item minimum such as
`min(0.0)` replaces that suggestion. The child's declared minimum, measured
width and height, and required guides still apply. Use `length` on its own
for a fixed slot. `Solution::warnings` reports `Warning::FlexOverflow` if
a hard minimum exceeds the fixed slot or an explicit item maximum.
The slot stays fixed in the first case and expands in the second.

The container stretches into its assigned space by default. Use
`place(Direction::Vertical, Placement::fit(Position::Start))` to fit a row
to its content height. `justify_content` positions items along each line
after growth. Wrapped lines keep their natural heights when space is short
and split extra height equally when space permits. `align_items` sets
cross-axis placement within a line and `align_self` overrides it for one
item. The child's own placement still applies inside the resulting slot.
A flex item keeps its guides and nested tables independent of its siblings.

Each item keeps its child path across line breaks. `RegionKind::Flex`
reports ranges of child indices. With `SolveOptions::explain` enabled,
`Solution::report` shows each basis, limit, final size and the reason the
item stopped growing or shrinking. `explain_at` returns lines with an item
under the point. Callers with exhaustive matches on `Layout`, `RegionKind`
or `Warning` need to handle the new variants.

## Control sizes and spacing

`min_size`, `max_size` and the per-axis limits bound the placed border box
(`Region::boxed`). They include used border widths, padding and contained guides.
A parent's slot can be larger. Exported guides extend the outer rectangle.
Nodes stretch to their slots by default, subject to their maximum sizes.
`Placement::fit(position)` uses the node's max-content size within the available
space and size bounds, or its minimum if no max-content size is provided.

Max-content is the size content would take without a space constraint, such as
the width of unwrapped text. Declare it with `Leaf::max_content`, or return it from
`Measure::max_content`. Intrinsic sizes, measurement callbacks and leaf aspect
ratios describe content. The solver adds the space inside the border once.

To reserve a drawing area, use `Leaf::content_bounds(min, max)`. For example,
`.content_bounds(Size::new(400., 0.), Size::new(400., f32::INFINITY))`
keeps a plot 400 units wide. A contained 30-unit axis makes the box 430 units
wide. An exported axis leaves the box at 400 and extends the outer width to 430.
A hard drawing minimum takes precedence over a smaller box limit and can overflow.

Use `HConcat::track` for a column and `VConcat::track` for a row. `tracks` sets the
default for all their tracks. These indices count tracks, including spans, rather
than children. Undeclared tracks use `Track::fr(1.0)`. Declarations for the same
track in a shared table must agree.

| Track | Behavior |
| --- | --- |
| `Track::fr(weight)` | Share remaining space by weight, respecting content minimums. |
| `Track::auto()` | Grow from the content minimum toward its max-content size before fractional tracks take the rest. |
| `Track::fit_content(limit)` | Like `auto`, but cap growth beyond the minimum at `limit`. |
| `Track::px(length)` | Use a fixed length. Larger content can overflow it. |
| `Track::aspect(column, ratio)` | Set a `Grid` row's height to the named column's width divided by `ratio`. |

Grids, concats, wraps and guide stacks use the same CSS Grid fraction rule.
When the factors sum to less than one, the tracks take only that fraction of
the available space, subject to their minimums. A lone `0.5fr` track with a
small minimum takes 100 pixels out of 200. Use `1fr` and `3fr` to divide
the full width in a 1-to-3 ratio.

`Track::fr_max` caps a fractional track's growth. `Track::fr_basis` adds a fixed
basis to its weighted share. For example, `fr_basis(band_count, padding)` can give
panels equal band steps while reserving fixed padding in each panel.
`Distribute` controls space left after track sizing. Fractional tracks consume
that space first, so changing distribution may have no visible effect.

`Gap::new(min)` sets a minimum distance between tracks. Guides can make the gap
larger. Add `clearance` to reserve space beyond the guides themselves:
`Gap::new(12.0).clearance(4.0)`. Use `gap` on sequences, `Wrap`, and `Flow`, or
`column_gap` and `row_gap` on a `Grid`.

### Size a grid around its content

Use `Track::auto()` for a label and `Track::fr(1.)` for a slider. A heading
that spans both columns sets the natural width of the form. The label keeps
its width as the form grows or shrinks.

```rust
use avenger_layout::{Grid, GridSlot, Layout, Leaf, Size, SolveOptions, Track};

let form: Layout<usize> = Grid::new(
    [Track::auto(), Track::fr(1.)],
    [Track::auto(), Track::auto()],
)
.child(
    GridSlot::new(0, 0).span(2, 1),
    Leaf::new().max_content(Size::new(300., 20.)),
)
.child(GridSlot::new(0, 1), Leaf::new().min_width(80.))
.child(GridSlot::new(1, 1), Leaf::new().min_width(120.).id(1))
.into();

let natural = form.solve(&SolveOptions::default()).unwrap();
assert_eq!(natural.region(&1).unwrap().slot.width, 220.);
let narrow = form.solve(&SolveOptions::sized(220., 60.)).unwrap();
assert_eq!(narrow.region(&1).unwrap().slot.width, 140.);
```

The heading requests 300 pixels through `max_content`. At 220 pixels the
heading can wrap or overflow. Use `min_width` to require a width. The grid
reserves that minimum even when its tracks overflow the canvas.

A `Grid` uses the [CSS Grid rules for flexible tracks](https://www.w3.org/TR/css-grid-2/#algo-flex-tracks)
on each axis. At natural size, each item that crosses a flexible track
contributes to the size of one `fr` across the grid. The calculation includes
the gaps and fixed tracks inside each span. With a fixed canvas, tracks
that reach their minimum keep it and the others divide the remaining space.
If their weights total less than one, they take only that fraction of the
space. The default `Distribute::Stretch` shares the rest among `auto` tracks.
Concats, wraps and guide stacks use relative weights.

In this three-column grid the label and readout stay at 62 and 50 pixels.
The two gaps take 20 pixels. At widths of 260, 320 and 460 pixels, the
slider takes 128, 188 and 328 pixels.

![Narrow settings grid](../avenger-layout-gallery/tests/baselines/grid_fr_narrow.png)
![Settings grid at natural width](../avenger-layout-gallery/tests/baselines/grid_fr_natural.png)
![Wide settings grid](../avenger-layout-gallery/tests/baselines/grid_fr_wide.png)

### Fit an aspect ratio

A `Leaf::aspect(ratio)` fits its content to a width-to-height ratio inside its
allocated space. This differs from `Track::aspect`, which sizes a whole row.
With a canvas width and no canvas height, such a leaf is as tall as its width
gives, within its maximum height, so the layout takes the height that it needs
at that width.

Leaving a canvas dimension as `None` uses max-content sizing in that direction.
For responsive wrapping, supply a width. A canvas smaller than the required
content can produce overflow. Check `Solution::warnings()` when deciding whether
to enlarge, scroll, or clip a chart.

## Attach axes, titles, and legends

A `Slab` is a strip attached to one side of a node. Its thickness is its width on
the left or right, or its height on the top or bottom. It normally runs along the
host's content edge. Repeated calls to `slab` on the same side add strips outward,
so an axis title can follow tick marks and tick labels.

Give a slab a fixed minimum thickness or an ID for measurement. Its minimum
length along the side can also enlarge its host. `max_length`, `max_content`, and
`place` control its content along that side. For example,
`Placement::fit(Position::Center)` centers a title at its content length.
`full()` extends a slab across neighboring corners. Full top and bottom slabs
take the corners ahead of full left and right slabs.
`space()` runs a slab or a stack from the start of its host's content to the
end of the space that the content gets, so legends beside a leaf that keeps its
aspect can run past its short side instead of squeezing to its length.

Several guides can share one strip with `slab_stack`. A `SlabStack` is one band,
as thick as its thickest member, outward of the slabs and stacks before it. Its
member slabs divide the band's length along the side by tracks, with the track
rules of an `HConcat` or `VConcat`: an `auto` track grows toward its member's
max-content length, and `fr` tracks share the rest. Without an `fr` track, the
default distribution keeps the members together at the stack's start. A gap
between two members grows to hold their overhang. This legend takes its
max-content height, and the colorbar below it takes the rest of the plot's height:

```rust
use avenger_layout::{Layout, Leaf, Side, Size, Slab, SlabStack, SolveOptions, Track};

let layout: Layout<&str> = Leaf::new()
    .id("plot")
    .min_size(Size::new(300.0, 200.0))
    .slab_stack(
        Side::Right,
        SlabStack::new([
            Slab::new().id("legend").min_width(60.0).max_content(80.0),
            Slab::new().id("colorbar").min_width(40.0),
        ])
        .track(0, Track::auto()),
    )
    .into();
let solution = layout.solve(&SolveOptions::sized(400.0, 200.0)).unwrap();
assert_eq!(solution.region(&"legend").unwrap().content.height, 80.0);
assert_eq!(solution.region(&"colorbar").unwrap().content.height, 120.0);
```

`wrap(gap)` lets a stack break its members into lines when they do not fit along
the side, as a row of widgets or legends does. A line breaks before a member
that would take it past the stack's length, each member at the length its track
grows toward, or an `fr` track at its base. Each line divides the length by the
track rules and is as thick as its thickest member. The first line lies nearest
the host, and `gap` separates the lines. A wrapped stack needs only its longest
member's minimum along the side. These three widgets fill one row of 300 and
then start a second row above it:

```rust
use avenger_layout::{Gap, Layout, Leaf, Side, Size, Slab, SlabStack, SolveOptions, Track};

let widget = |id, length| Slab::new().id(id).min_height(30.0).max_content(length);
let layout: Layout<&str> = Leaf::new()
    .id("plot")
    .min_size(Size::new(300.0, 200.0))
    .slab_stack(
        Side::Top,
        SlabStack::new([widget("a", 140.0), widget("b", 140.0), widget("c", 100.0)])
            .tracks(Track::auto())
            .gap(Gap::new(12.0))
            .wrap(Gap::new(8.0)),
    )
    .into();
let solution = layout.solve(&SolveOptions::default()).unwrap();
let region = |id| solution.region(&id).unwrap().content;
assert_eq!(region("b").x, 152.0);
assert_eq!((region("a").y, region("c").y), (38.0, 0.0));
assert_eq!(region("plot").y, 68.0);
```

A left or right stack breaks its lines in the height pass, after the width pass
gave it its width, so new lines start another solve.

A node's overflow policy determines where space for its slabs and child overflow
is reserved:

| Policy | Effect |
| --- | --- |
| `Overflow::Propagate` (default) | Reserve space outside the node, in its parent's gaps or margins. |
| `Overflow::Contain` | Reserve space inside the node's slot. Useful for a padded dashboard card. |
| `Overflow::Flush` | Reserve no space for overflow. Content may overlap neighboring regions. |

The root, flex items and independent grid cells contain overflow that they would
otherwise propagate. Node `padding` reserves space inside the node regardless of
its overflow policy.
`SolveOptions::padding` reserves an outer margin within the requested canvas.
These policies allocate rectangles. Your renderer controls clipping.

## Reserve space for a border

Pass the used widths to `border(Edges)`. Each width must be finite and
nonnegative. All four widths default to zero. The renderer chooses the paint.
A transparent border can still reserve space. With pixel snapping enabled,
the solver rounds each border width up to a whole device pixel.
`Region::border_widths` reports the widths used for layout.

For example, a 200-unit box with a 4-unit border and 16 units of padding
on each side has 160 units for content. A 30-unit guide exported on the left
extends the outer width to 230. Containing the guide instead leaves 130 units
for content. With no guide, `max_width(160.)` caps a shrinkable card at 160
units and leaves 120 for content.

| Region field | Left edge | Width |
| --- | ---: | ---: |
| `outer` | 0 | 230 |
| `boxed` | 30 | 200 |
| `padding` | 34 | 192 |
| `content` | 50 | 160 |

Use `boxed` for a card background or focus ring. Use `padding` to place a
badge inside the border. It is the same rectangle that `Frame::Padding`
supplies to an overlay.

![A badge inside the border with a facet header outside](../avenger-layout-gallery/tests/baselines/positioned_border.png)

## Position a subtree

An `Overlay` follows a solved host without taking a grid cell, a flex item,
or space in the host's minimum size. `Overlay::new(child)` stretches the
child across the reference frame, subject to size limits. Use
`.position(horizontal, vertical)` to set each dimension independently.

This badge stays eight pixels from the top right of the host's content
as the host resizes.

```rust
use avenger_layout::{BoxPlacement, Layout, Leaf, Offset::Px, Overlay, Rect, Size, SolveOptions};

let badge = Leaf::new().id(1).min_size(Size::new(60., 20.));
let page: Layout = Leaf::new()
    .overlay(Overlay::new(badge).position(
        BoxPlacement::end(Px(8.)),
        BoxPlacement::start(Px(8.)),
    ))
    .into();
let solution = page.solve(&SolveOptions::sized(300., 200.)).unwrap();
assert_eq!(solution.region(&1).unwrap().outer, Rect::new(232., 8., 60., 20.));
```

Start and end mean left and right horizontally, top and bottom vertically.
A `BoxPlacement` fits its content by default.

| Placement | Result in one dimension |
| --- | --- |
| `BoxPlacement::start(Px(8.))` | Pin the start edge eight pixels from the frame. |
| `BoxPlacement::end(Px(8.))` | Pin the end edge eight pixels from the frame. |
| `BoxPlacement::stretch(Px(12.), Px(12.))` | Fill the space between two 12 px insets. |
| `BoxPlacement::center()` | Center the fitted box. |
| `BoxPlacement::center().size(120.)` | Center a box with a requested length of 120 px. |

Both arguments to `stretch` are distances from their respective edges.
For example, to fill the upper right quadrant, inset the left and bottom
edges by half the original frame width and height.

```rust
use avenger_layout::{BoxPlacement, Layout, Leaf, Offset::{Fraction, Px}, Overlay, Rect, SolveOptions};

let inset = Overlay::new(Leaf::new().id(1)).position(
    BoxPlacement::stretch(Fraction(0.5), Px(0.)),
    BoxPlacement::stretch(Px(0.), Fraction(0.5)),
);
let page: Layout = Leaf::new().overlay(inset).into();
let solution = page.solve(&SolveOptions::sized(300., 200.)).unwrap();
assert_eq!(solution.region(&1).unwrap().outer, Rect::new(150., 0., 150., 100.));
```

- Signed offsets can move a box beyond the frame. When insets cross,
  the available length is zero at the start inset.
- The requested size, minimum and maximum include borders, padding and
  contained guides. Insets pin the child's border edge. Exported guides can
  extend past that edge. A minimum can make the box larger than the available space.
  With two insets or neither, `placement.position` aligns the box.
- Use `.frame(Frame::Padding)` to include the host's padding,
  `Frame::Outer` to include its guides, or `Frame::Root` for the enclosing
  root allocation. The padding frame expands the content by the declared
  padding up to the inner border edge. It can overlap contained guides. Use the content
  frame to keep the inset inside those guides.
- Use `.anchor(id)` to follow another node in the same
  flow. A pure `.map_frame(...)` can fit the frame to a projection on each solve.
- The positioned root's `Region::reference` records the frame before insets.
  `Region::outer` gives the placed bounds including guides.

Use `.relative(x, y)` to move an in-flow subtree after allocation. Its slot
and its siblings stay in place. Fractions use the parent's content size,
or the root's slot size for a root.

## Share guides across panels

A **tag** identifies a role, such as `x-labels` or `y-title`. A **content key**
identifies what is drawn. Build every panel with its guides, then apply rules on
a containing `HConcat`, `VConcat`, `Grid`, or `Wrap`:

- `match_tag(tag)` equalizes tagged track sizes, gap sizes, or slab thicknesses
  within its scope. Each kind and direction is matched separately. It does not
  remove guides or require equal content keys.
- `collapse_tag(tag)` keeps the outermost guide in each aligned run of panels
  with the same content key. For bottom axes, runs follow columns. For left axes,
  they follow rows. Runs do not cross separate tables or incompatible spans, or a
  panel that draws a different guide on that side.
  Slabs on an `HConcat` or `VConcat` take part too, so the facet labels above each row
  of a grid collapse to the top one.
- `merge_tag(tag)` first collapses guides, then replaces the remaining guides on
  a side with one on the container if they have the same key, collectively
  cover that side's tracks, and pass only panels that show the same guide or none
  on that side. Use it for a common title or legend.

A `SlabStack` takes part in collapse and merge rules as one unit, by its own tag
and content key, and its members follow it by position. A merged stack divides
the container's whole length, so its `fr` colorbar fills the figure's side.
Give the stack a key that covers every legend in it. Members' tags take part
only in `match_tag`. Matching them gives every panel's stack one width, even in
a `Wrap`, whose children are separate tables.

This pair of vertically stacked plots shares one bottom axis:

```rust
use avenger_layout::{Layout, Leaf, Side, Size, Slab, SolveOptions, VConcat};

let panel = |index| {
    Leaf::new()
        .id(("plot", index))
        .min_size(Size::new(120.0, 90.0))
        .slab(
            Side::Bottom,
            Slab::new()
                .id(("x-axis", index))
                .min_height(24.0)
                .tag("x-labels")
                .content_key("month-domain/month-format/12px-font"),
        )
};
let layout: Layout<(&str, usize)> = VConcat::new([panel(0), panel(1)])
    .collapse_tag("x-labels")
    .into();
let solution = layout.solve(&SolveOptions::sized(400.0, 300.0)).unwrap();
let axis = solution.representative(&("x-axis", 0)).unwrap();
assert_eq!(axis.id, Some(("x-axis", 1)));
```

Use `Solution::representative(&id)` to find the guide that draws a slab's content.
For a stack's member, it returns the member at the same position in the stack
that draws.
Deduplicate returned regions by `path` before drawing them. A collapsed slab still
resolves by ID but takes no space. A merged slab uses the first member's ID.

Equal content keys must describe the same drawing at the same available length.
For axes, include the domain, scale type, tick settings, format, font, and rotation
rules. For titles, include text, font, and wrapping settings. For legends, include
entries, fonts, and layout options. Leave the available length out of the key:
measurement receives it separately. The same key also shares cached measurements,
even without a tag.

Slabs that collapse or merge must have compatible size limits, placement, and
extent. Stacks must also have the same tracks, gap, distribution, and members.
A slab never stands in for a stack. A host can have only one slab or stack of a
collapsed or merged tag on each side.
For `Wrap`, left and right guides collapse only when every child has the same key,
and a guide merges past its children only when every panel in it shows that guide
or none.

## Measure content that depends on available space

Implement `Measure<Id>` and call `Layout::measure`. A measurement specifies a
minimum size in one direction at the supplied size in the other direction.
Return `None` for IDs or directions that your measurer does not handle.

| Content | Method |
| --- | --- |
| Bottom or top axis, wrapped text, horizontal legend | `height(id, width)` |
| Left or right axis, legend that adds columns as height decreases | `width(id, height)` |
| Unwrapped text or another unconstrained content size | `max_content(id, direction)` |

For slabs, `height` and `width` measure thickness only. The input is the slab's
content length along its side. Use declared sizes or `max_content` for that
length. A stack's members are measured as slabs, each at its own length, and
the solver asks each member's `max_content` along its side for its track and,
in a stack that wraps, for its lines. For
ordinary leaves, the input is the content size in the other direction.

This example models an axis whose labels use two lines below a width of 200:

```rust
use avenger_layout::{Layout, Leaf, Measure, Measurement, Side, Size, Slab, SolveOptions};

struct AxisMeasure;

impl Measure<&str> for AxisMeasure {
    fn height(&mut self, id: &&str, width: f32) -> Option<Measurement> {
        if *id != "x-axis" {
            return None;
        }
        Some(if width >= 200.0 {
            Measurement::over(24.0, 200.0..=f32::INFINITY)
        } else {
            Measurement::over(48.0, 0.0..=200.0f32.next_down())
        })
    }
}

let layout: Layout<&str> = Leaf::new()
    .id("plot")
    .min_size(Size::new(100.0, 80.0))
    .slab(Side::Bottom, Slab::new().id("x-axis"))
    .into();
let mut measured = layout
    .measure(&SolveOptions::sized(400.0, 200.0), &mut AxisMeasure)
    .unwrap();
assert_eq!(measured.solution().region(&"x-axis").unwrap().content.height, 24.0);

let narrow = measured.remeasure(Size::new(150.0, 200.0), &mut AxisMeasure).unwrap();
assert_eq!(narrow.region(&"x-axis").unwrap().content.height, 48.0);
```

In a renderer integration, return sizes from the actual text or guide measurement.
avenger-guides gives these answers for axes, colorbars and legends: `Axis::extent`,
`Colorbar::extent` and `Legend::extent` return a part's thickness, its overhang, and the lengths
over which both hold, which become `Measurement::over(thickness, holds).with_overhang(overhang)`.
A legend's range is exact, so the solver asks again only when its entries reflow.
`Legend::max_content` answers `max_content` for a legend in a stack.
The solver caches answers according to their validity:

- `Measurement::from(size)` is valid only at the input size that was asked.
- `Measurement::over(size, range)` is valid throughout the inclusive range, which
  must contain the input size.
- `Measurement::always(size)` is valid at every input size. Use it only when the
  result is independent of the other dimension.

A slab can add `with_overhang([start, end])` for labels extending past the ends of
its slot. Overhang follows the host's overflow policy, just like its slabs.
With the default policy, the solver reserves room in adjacent gaps or outer margins.
The declared validity range applies to both the size and the overhang.

Answers must depend only on the ID and input size, or on the content key and input
size when a key is set. An overly broad validity range can silently reuse an
incorrect size. Start with exact-size answers unless your measurement code can
establish a valid range.

For wrapping content, measure the dimension that changes: a side legend that adds
columns should answer `width` and declare a minimum height. Answering `height`
with its full one-column height would prevent it from wrapping. Width measurements
and overhangs only grow within one solve operation, so start from the minimum you
actually require.

The solver can repeat measurement when widths, overhangs, or aspect fitting change
the available space. A measured width or overhang that grows by less than 0.001
does not start another solve, so measurements that converge settle.
`SolveOptions::max_solves` defaults to 4. If it reaches that limit while sizes are
still changing, the result includes `Warning::StillGrowing`.
Inspect that warning before treating a measured layout as settled.

## Resize and update content

`Layout::measure` returns a `Measured` that stores its solution and measurement
cache. Choose the next operation according to what changed:

| Operation | Use it when |
| --- | --- |
| `Measured::remeasure(size, measure)` | The canvas changed and measurement is allowed. It reuses valid answers and stores the new solution. |
| `Measured::resize(size)` | Measurement must be deferred. It returns a solution using cached answers, falling back to the last measurements where necessary. |
| `Layout::measure_reusing(previous, options, measure)` | The layout tree changed and measurements for unchanged content can be reused. |
| `Measured::min_size()` | You need the narrowest layout and its required height, based on stored measurements. |
| `Measured::measurements()` | You need the measurement that the solution counts for each node: its height, its width, and its overhang. |

A drag over a chart with axes calls `remeasure` on each frame, because an axis's labels answer
only at the length that was asked. After `resize`, check `solution.stale()`. It identifies content that used a
fallback measurement, including a forgotten intrinsic answer that was `None`.
Remeasure before relying on those sizes. `resize` leaves
the stored solution unchanged. Cached answers remain valid only while the content
and measurement settings they describe remain unchanged.

When content changes, call `forget(&id)` for nodes cached by ID before remeasuring
or reusing the cache. For nodes with content keys, rebuild the layout with a new
key instead. `forget(&id)` does not invalidate answers stored under a content key.

## Inspect and render the result

Use `region(&id)` for a named rectangle or `regions()` to visit regions in drawing
order. `Region::cell` identifies a child's tracks within its table.
`Solution::warnings()` reports slab overlaps, content beyond the canvas, aspect
adjustments, unsettled measurements, and stale answers. Invalid inputs such as
duplicate IDs or conflicting track declarations return `LayoutError` instead.

Set `SolveOptions::explain` to record track and gap sizing decisions. Read them
with `explanation()`, print them with `report()`, or query a point with
`explain_at([x, y])`.

With the `diagnostics` feature, `diagnostics::diagnostic_scene` creates an Avenger
scene graph for inspection. `diagnostics::diagnostic_layer` creates an overlay to
add to your chart. Both take an ID-naming function and a `LabelEngine`. Enable
`explain` to include tracks, gaps and flex lines.

A dashed violet outline marks each flex line. Darker violet bands show the
configured gaps. In a justified row, the lighter space beside a gap comes
from justification. A green bar marks an item larger than its basis and
an orange bar marks a smaller one. The bar runs along the main axis.
Teal stripes show where a child extends beyond its fixed slot.

Green dashes mark a positioned subtree's reference frame. Dark dashes mark
its outer box. Compare the [content and padding frames](../avenger-layout-gallery/tests/baselines/positioned_frames.png)
or follow a nested badge as its host [wraps](../avenger-layout-gallery/tests/baselines/positioned_nested_narrow.png).

Compare the same seven cards at [430 pixels](../avenger-layout-gallery/tests/baselines/flex_wrap_wide.png)
and [320 pixels](../avenger-layout-gallery/tests/baselines/flex_wrap_narrow.png).
The [diagnostic gallery](../avenger-layout-gallery/tests/baselines/) also shows
[sizing](../avenger-layout-gallery/tests/baselines/flex_sizing.png),
[alignment](../avenger-layout-gallery/tests/baselines/flex_alignment.png),
[a nested grid](../avenger-layout-gallery/tests/baselines/flex_nested_grid.png)
and [overflow](../avenger-layout-gallery/tests/baselines/flex_overflow.png).

The [chart_grid example](../avenger-layout-gallery/examples/chart_grid/) measures
each axis's ticks, labels, and title in their own slabs, and its legend in one, with the
prepared axes and legend of `avenger-guides`, then renders through `avenger-svg`.
Run it from the workspace root:

```sh
cargo run --release -p avenger-layout-gallery --example chart_grid
```

It writes `target/layout-gallery/chart-grid.png`. The example and image tests live
in `avenger-layout-gallery`, so the core crate's tests build without a renderer.

![Three plots with aligned edges and a spanning bottom row](docs/images/chart-grid.png)

To run the core tests and compile the README examples:

```sh
cargo test -p avenger-layout
```
