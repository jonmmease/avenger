# avenger-style

The CSS style language of avenger charts. A stylesheet styles the nodes of a chart's style tree: the chart, its plots and marks, its guides and their parts, and its scales. The crate parses stylesheets with `cssparser` and `selectors`, checks them against the vocabulary of the style tree, reports each problem as a diagnostic at a byte span of the stylesheet's text, and computes the style of every node of a style tree by the CSS cascade.

The language is CSS: the syntax of rules, selectors, at-rules, and values is the syntax of the [CSS reference](https://developer.mozilla.org/en-US/docs/Web/CSS/Reference). This README lists the parts of CSS that the language supports, the parts that it does not, and where it behaves differently from CSS in a web page.

```rust
use avenger_style::{ParseOptions, SourceId, Stylesheet};

let (sheet, diagnostics) = Stylesheet::parse(
    "mark[type=bar] { fill: #9e9e9e; corner-radius: 2; }",
    SourceId(1),
    ParseOptions::default(),
);
assert!(diagnostics.is_empty());
assert_eq!(sheet.rules.len(), 1);
assert_eq!(sheet.rules[0].declarations.len(), 2);
```

## The style tree

A renderer builds a style tree for each chart. Each node has an element, attributes, classes, and an id, and a selector matches nodes as a CSS selector matches the elements of an HTML document. The classes and the ids come from the chart. Ids can repeat: the plots of the facets of one table can share an id, and a selector matches each node with the id.

| Element | Node | Attributes |
|---|---|---|
| `chart` | The root and the wrapper around each child chart of a concat, wrap or facet | |
| `tooltip` | The detached root of a passive floating tooltip card | |
| `title` | The title of a chart, a guide, or a widget | |
| `subtitle` | The subtitle of a chart's title, below the `title` | |
| `plot` | A canvas, Cartesian, polar or geographic plot | `type`, `projection`, `discrete`, `role`, `guide` |
| `layout` | A flex or grid container from `layout()` or `layout_agg()`, including an empty box | `role`, `guide` |
| `text-box` | A block of text from `text_box()` | `role`, `guide` |
| `hconcat`, `vconcat`, `wrap` | A row, column or wrap of charts | `role` |
| `facet-row`, `facet-column`, `facet-wrap` | A composition grouped by a facet key | `role` |
| `plot-area` | The drawing rectangle of a canvas, Cartesian, polar or geographic plot, including a guide plot | |
| `mark` | The marks of a layer, or the box or the lasso that a selection tool draws | `type`, `store`, `role`, `roles` |
| `component` | One box around the view of a component instance. Use `component#orders > plot` for its direct plot and `component#range component#lo mark#thumb` for a private part. IDs in selectors are local, so `#thumb` matches the thumb in every instance. | `type`, `module`, `guide` |
| `tool` | A tool groups its marks inside the host plot. It passes color, font and custom properties to its marks without taking layout space. `display: none` hides its descendants and stops pointer and keyboard input. Use `plot > tool#mean > mark#rule` to select the rule of the tool instance `mean`. | `type`, `module` |
| `axis` | An axis | `channel`, `scale`, `kind` |
| `legend` | A legend or a colorbar | `type`, `channel`, `scale`, `kind` |
| `facet` | The header of a facet composition, with its title, labels, ticks and rule | `type` |
| `scale` | A scale, which is not drawn | `type`, `channel`, `kind`, `marks` |
| `attribution` | The credits of a plot's sources | |
| `graticule` | The graticule of a geo plot | |
| `sphere` | The sphere of a geo plot, which it fills and outlines | |
| `level` | A level of the axis of a nested band scale. The `label` of a level shows or hides the level's labels, which draw in the font and the text box of the axis's `label`. | |
| `label`, `tick`, `rule`, `grid` | The parts of an axis, a facet, a colorbar, or a graticule | |
| `swatch`, `ramp` | The symbols of a legend and the color ramp of a colorbar | |
| `widget` | A single-line text input widget (`text_input`) that edits a variable or renders a controlled text field | `type`, `guide` |
| `other` | The variant of its parent for the Other group of a lump: under a `mark`, the marks of the Other rows, and under the `label` of an axis or a legend, the Other label. Every property applies to it, and it keeps each value of its parent that no declaration changes. | |
| `null` | The variant of its parent for the NULL category of a band, a point, or an ordinal scale, as `other` is for the Other group: under a `mark`, the marks of the NULL rows, and under the `label` of an axis or a legend, the NULL label. | |

SQL component and tool calls accept `classes`. For example, `component.primary[type=badge][module="team.ui"] mark` selects the marks of a `badge` instance with class `primary`. The `type` and `module` attributes use the ASCII lowercase declaration name and defining module path, even through an import alias. Script-local definitions omit `module`. IDs and classes retain their authored spelling.

The attributes have these values:

| Attribute | Value |
|---|---|
| `component[type]`, `tool[type]` | The SQL declaration name in ASCII lowercase |
| `component[module]`, `tool[module]` | The defining module path in ASCII lowercase, absent for script-local definitions |
| `plot[type]` | `canvas`, `cartesian`, `polar` or `geo` |
| `plot[standalone]` | The only plot at the chart root, including a plot returned through one or more components |
| `plot[hosted-root]` | A plot returned directly through one or more components in a control slot |
| `plot[projection]` | The projection of a geo plot, such as `albers_usa` |
| `plot[discrete]` | The position channels whose scale is a band, point, or nested band scale, separated by spaces |
| `[role]` | The role of a plot or a composition, as the chart's `role` option sets it |
| `[guide]` | Matches the root of a hosted control. Use `component[guide] { orient: left; offset: 8px; }` to place a component on the left. The default side is bottom and the default gap is 12 pixels. An explicit SQL side wins over ordinary CSS. |
| `mark[type]` | Two forms: the kind of the mark, such as `bar`, `symbol`, or `shape`, and its name with the prefix of its coordinate system, such as `canvas_rect`, `polar_bar` or `geo_shape`. A Cartesian mark has the same name in both forms. |
| `mark[store]` | The name of the selection whose box or lasso the mark draws |
| `mark[role]` | The role of the mark's layer, as the chart's `role` option sets it |
| `mark[roles]` | The roles above the mark and its own, from the root, separated by spaces: those of the compositions above its plot, of its plot, of the plots that an overlay merged into the plot, and of its layer |
| `legend[type]` | `colorbar` for the legend of a continuous color scale, and `symbol` for every other legend |
| `facet[type]` | `row`, `column`, or `wrap`, the kind of the facet: rows, columns, or a wrapped grid |
| `widget[type]` | `slider`, `range_slider`, `radio`, `checkboxes`, `text_input`, or `mode` |
| `channel` | The channel of the scale, such as `x`, `theta`, `fill`, or `stroke_dasharray` |
| `axis[scale]`, `legend[scale]`, `scale[type]` | The type of the scale, such as `linear`, `log`, `band`, or `ordinal` |
| `kind` | The kind of the scale: `categorical`, `ordinal`, `sequential`, or `diverging` |
| `scale[marks]` | The types of the marks that use the scale, separated by spaces, in the two forms of `mark[type]` |

A selector names the element that the SQL function creates. Use hyphens in place of underscores and omit the aggregate suffix. For example, `facet_column()` creates a `facet-column`, and both `hconcat()` and `hconcat_agg()` create an `hconcat`. A `layer()` merges marks in a coordinate plot. Use an absolutely positioned layout item to place a view over another.

Here is a faceted chart with a label beside a plot in each panel. The `facet` element represents the header. A hidden header leaves the `facet-row` container in place.

```text
chart
└── facet-row
    ├── facet
    │   ├── title
    │   ├── label
    │   ├── tick
    │   └── rule
    ├── chart
    │   └── layout
    │       ├── text-box
    │       └── plot
    │           ├── mark
    │           ├── axis
    │           └── plot-area
    └── chart
        └── …
```

```css
facet-row { row-gap: 12px; }
facet-row > facet > label { font-weight: bold; }
layout > text-box { color: navy; }
layout > text-box.badge { position: absolute; top: 4px; right: 4px; }
```

When migrating older stylesheets, replace `plot[type=layout]` with `layout`, `plot[type=text_box]` with `text-box`, and the other composition type selectors with the element names above. A bare `plot` matches coordinate plots only. Use `:is(hconcat, vconcat, wrap)` to group several elements.

Use `plot-area` for the rectangle inside the axes. The plot keeps its ID, classes and attributes. To migrate a rule such as `plot.sales { width: 240px; }`, move the drawing properties to `plot.sales > plot-area`. Declarations for the drawing rectangle left on `plot` have no effect and produce no warning. The direct child selector keeps the rule from also styling nested guide plots. The composition itself has no `plot-area`.

```css
plot.sales > plot-area { width: 240px; background: white; border: 1px solid #ddd; }
plot.sales > mark { fill: steelblue; }
```

The area takes the plot's dimensions, minimum and maximum sizes, intrinsic size, aspect ratio, alignment, background and border. Its width excludes the axes and other guides. A guide plot keeps its background and draws no frame. The area is the last child of its plot, alongside marks and guides. Use `mark:last-of-type` to select the last mark. A sibling of `plot-area` cannot match `:last-child` or `:only-child`.

The fields of the chart format follow the tree, so a field reads as a selector and a property. A part with text of its own, such as a title or labels, is a message in its holder, and its fields are properties of the part's element: `Axis.labels.angle` is `axis > label { angle }`. A part that only draws is a prefix of its holder's fields: `Axis.tick_stroke` is `axis > tick { stroke }`. A field's leaf is a property of this vocabulary with its hyphens as underscores, and no property starts with the name of an element, so a property of a part is a property of the part's element. `avenger-chart-eval/tests/naming.rs` checks both rules against these parts and the elements that `STYLE_FIELDS` gives each message of the format.

An attribute selector on `mark[type]` or `scale[marks]` matches a node when it matches either form. `mark[type=bar]` selects the bars of Cartesian and polar plots, `mark[type=polar_bar]` selects the polar ones, and `mark[type^=polar_]` selects every mark of a polar plot. Either form gives the selector the same specificity.

### Hosted controls

Use the same positioning properties on a widget or on the root of a hosted view. For example, this rule moves a player into the chart on wide screens.

```css
@container (width >= 600px) {
  component.transport[guide] {
    position: absolute;
    position-area: center;
    top: 8px;
    left: 12px;
    right: 12px;
    justify-self: stretch;
  }
}
```

The default reference is the outer chart or local facet panel. With `position-area: center`, the control uses the drawing area and clips to it, including the fitted frame of a canvas. A missing or ambiguous anchor restores the normal slot. Shared widgets need a unique named anchor. Use `position: relative` to shift a control while keeping its space. Flex and grid item declarations on hosted roots have no effect on guide packing.

### Independent layouts

A `layout` exposes its items directly, including nested layouts, text boxes, plots, compositions, widgets and reserved blanks. A direct item owns its title. A child selector can style the outer box, including its guides. Use `plot-area` to style the drawing surface separately.

```css
layout.tools { flex-wrap: wrap; gap: 10px; align-items: center; }
layout.tools > plot { flex: 1 1 120px; min-width: 90px; }
layout.tools > plot > plot-area { background: white; }
```

A `layout` or `text-box` can have a background and border on its own, in a composition or as a positioned item. The SQL options `background`, `border_color`, `border_width` and `border_radius` on `layout`, `layout_agg` and `text_box` set the corresponding CSS properties. An explicit border color also sets `border-style: solid`. A stylesheet can supply omitted properties or override inline values with `!important`. Use `plot-area` to decorate the drawing rectangle inside a coordinate plot.

A row is the default. Set `flex-direction: column` for a single column. The `flex` shorthand accepts `auto`, `none` or all three values for growth, shrinkage and basis. Set `flex-wrap: wrap` to break a row across lines. Use `flex: 0 0 100px` for a 100-pixel basis without growth or shrinkage. Minimum and maximum sizes still apply. A hidden child keeps its place only when its chart reserves a slot.

## Selectors

The language supports these selectors:

- Element selectors, `*`, class selectors, id selectors, and attribute selectors with the operators `=`, `~=`, `|=`, `^=`, `$=`, and `*=`, and the flags `i` and `s`
- The combinators ` `, `>`, `+`, and `~`
- `:is()`, `:where()`, `:not()`, and `:has()`, with selector lists that are not forgiving: an invalid selector in the list makes the rule invalid
- `:root`, `:first-child`, `:last-child`, `:only-child`, `:nth-child()`, `:nth-last-child()`, the `of S` argument of both, and the `-of-type` forms of each
- `:hover`, `:active`, `:focus-visible`, `:open`, `:disabled` and `:checked`
- Nested rules, with `&` or without it

A selector that names an element outside the style tree is an error, as is an attribute that the element does not have, or an attribute that no element has when the compound selector names no element. Element names and attribute names are case-sensitive. A class or an id that is not a CSS identifier needs CSS escapes, such as `#\31 st` for the id `1st`.

`:focus-visible` styles the focus ring that a widget draws around its control while it has keyboard focus, and the ring around a focused component box or each plot of a focused tool. The ring shows when Tab gives the focus, or when a key is pressed while a press has given it. It is valid only on `widget`, `component`, and `tool`, the elements that keyboard focus reaches, and only in the last compound selector of a rule, outside `:not()` and `:has()`. A rule with `:focus-visible` sets only the outline properties, and the outline properties apply only through `:focus-visible`. Every selector of a rule, and every alternative of an `:is()` or a `:where()` in its last compound, ends with `:focus-visible`, or none does, so a list such as `widget:focus-visible, axis` is an error. So a widget, component, or tool with focus differs from itself without focus in its outline alone, and the cascade computes each outline once, as the ring that draws while it has focus: nothing restyles when focus moves. A component or tool whose view draws its own ring takes `focus_ring = FALSE` in the options of its definition, and has no ring of the outline.

The checks of elements, attributes, and focus apply to each alternative of `:is()` and `:where()` with the rest of its compound selector, and to a nested rule with its parent in place of `&`, so `title { &[type=bar] { ... } }` is an error, as `title[type=bar]` is, and so is `title { &:focus-visible { ... } }`.

The language does not support pseudo-elements, `:empty`, `:focus`, `:link`, or namespaces. Use `:focus-visible` for the focus outline.

### Pointer and keyboard feedback

```css
mark[type=bar]:hover { fill: orange; }
layout:hover { background: #eef2ff; }
component.primary:active mark[role=face] { fill: #184584; }
component.primary:hover:active text-box { color: white; }
```

A pointer over one bar highlights that datum. A rule on a hovered ancestor can style every matching descendant. Hover follows the pointer as a view resizes or its rows change. A primary press keeps its original target active through drag-out and re-entry until release or cancellation. Use explicit `keys` for data that reorders. Unkeyed instances use the row index. A component or tool can also declare `activation_keys` for keyboard feedback. Canceling a pointer press leaves a held activation key active. Disabling the pressed mark ends its pointer feedback. Escape and window focus loss clear both presses.

Interaction selectors support self, child and descendant matching. They cannot use sibling combinators, `:has()` or filtered positional lists. Only paint can change. Use `color`, `fill`, `stroke`, `opacity`, `fill-opacity`, `stroke-opacity`, `background` or `border-color` where supported. Use `outline-color` with `:focus-visible`. Static custom properties can supply values but interaction rules cannot declare them. The usual cascade applies. For example, overriding a SQL fill encoding requires `fill: orange !important`.

Passive layout boxes can respond without an event ID. Explicit `interactive => FALSE` excludes a mark or layout from direct targeting. A hover rule can reveal a hidden stroke at its resting `stroke-width`. Paint never changes event capture or hit geometry. Static images use the resting style.

### Text input

Use `component[type=text_input]` for the whole control, including its caption.
Set the size and focus outline on the component. Its `layout#editor` child
draws the background and border around the editable line. Its padding is
part of the click target. For example, a field with `id => 'query'` can use

```css
component#query { width: 240px; font-size: 14px; }
component#query layout#editor {
  padding: 6px 12px 6px 8px;
  background: white;
  color: #192230;
  border: 1px solid #8192a6;
  border-radius: 6px;
}
component#query:hover layout#editor { border-color: #2453ab; }
component#query layout#editor:active { background: #eaf2ff; }
component#query:focus-visible { outline: 2px solid #2453ab; }
```

Use `component:hover` to include the caption or `layout#editor:hover` for the
field alone. Text, selection, composition and the caret share the inner
content rectangle. The native line inherits typography through the frame.

## At-rules

`@import 'url'`, with an optional `layer` or `layer(name)`, imports a stylesheet. It comes before every rule except `@layer` statements, and it is valid only in a stylesheet file (`ParseOptions::allow_import`). `Sheet::load` parses a stylesheet and loads its imports, and theirs in turn, through a `Loader` that the caller gives, such as a closure that reads files. The loader receives each URL as the rule writes it, with the URL of the importing stylesheet, against which it resolves a relative URL. The standard stylesheets `std:base.css`, `std:reset.css`, and `std:vegalite.css` load without the loader. An import that does not load, of another `std:` URL, or that imports itself through other stylesheets is an error at the span of its URL, and the import loads nothing. The diagnostics of an imported stylesheet are at the spans of its own source, whose id the loader gives.

`@layer` declares cascade layers, as a statement that lists one name or several, such as `@layer base, theme;`, or as a block of one name. A block without a name is an anonymous layer. The layers of a stylesheet and of the stylesheets that it imports rank in the order of their first declarations whose conditions hold, so a statement before an `@import` decides the order of the layers that the import declares, and an `@layer` statement inside a false `@media` condition declares nothing. The layer `avenger` and its sublayers are reserved for the standard stylesheets (`ParseOptions::allow_reserved_layers`).

`@media` tests the preferences of the reader and the kind of output. It supports the media types `all`, `screen`, and `print`, `not` and `only`, and the features `prefers-color-scheme`, `prefers-contrast`, `prefers-reduced-motion`, and `forced-colors`, with or without a value. A chart has no viewport, so `@media` has no size features. A size feature such as `width` is an error that suggests `@container`.

`@container` tests the host box: the box that the host gives the chart, which is the only container. Its features are `width`, `height`, `aspect-ratio`, and `orientation`, with `min-` and `max-` prefixes or the range syntax, such as `(400px <= width < 800px)`, and `and`, `or`, and `not`. A size is a length in `px`, `rem`, or `em`. A container name is an error, as are the properties `container`, `container-type`, and `container-name`.

`@media` and `@container` can be nested inside style rules and inside each other. A rule inside several conditions applies when all of them hold. A test of a dimension that the host does not give is unknown, and an unknown condition is false, also under `not`.

`@palette name` defines a palette for the scales of colors, with the descriptors `kind` (`categorical`, `sequential`, or `diverging`, required), `colors` (required: at least one color for a categorical palette, two for a sequential one, and three for a diverging one), `interpolate` (`srgb`, `srgb-linear`, `lab`, `oklab`, `lch`, `oklch`, or `hsl`, by default `oklab`), and `cvd-safe` (`true` or `false`, by default `false`), which states that the colors stay distinguishable for readers with a color-vision deficiency. Palette names are case-insensitive.

Other at-rules, such as `@font-face`, `@keyframes`, `@supports`, `@scope`, and `@namespace`, are errors.

## Values

A declaration is a property, a shorthand, or a custom property such as `--accent`, with an optional `!important`. Property names and keywords are ASCII case-insensitive, and the names of custom properties are case-sensitive. A value with an unmatched `)`, `]`, or `}` is invalid, also in a custom property. A value can be a CSS-wide keyword: `initial`, `inherit`, or `unset`. The language does not support `revert` and `revert-layer`.

The lengths are `px`, `rem`, and `em`. A number without a unit is a number of pixels where a property takes a length, and a number of degrees where it takes an angle, so `stroke-width: 2` is 2 pixels. Angles also take `deg`, `grad`, `rad`, and `turn`. `1rem` is 10 pixels at a text scale of 1, and the host's text scale multiplies it. `calc()` combines numbers, lengths, angles, and percentages with `+`, `-`, `*`, and `/`. A value of `calc()` outside the range of its property is valid, and the cascade clamps it to the range. The language does not support viewport units, container units such as `cqw`, `min()`, `max()`, or `clamp()`. No value reads the size of the host box: a style changes with the size only at the breakpoints of `@container` conditions, and the layout of the chart fits its parts to the size. A container unit is an error with a hint to use `@container`.

`var(--name, fallback)` reads a custom property, and `env(name, fallback)` reads a value that the caller gives a stylesheet, such as a brand color. `Sheet::env_names` lists the names that a stylesheet and the stylesheets that it imports read, which are the parameters of its entry of a style table. Both are substituted when the styles are computed, so a declaration that reads them is checked then: a value that is invalid after substitution is a warning, and the declaration is `unset`. A reference without a value and without a fallback makes the value invalid. `env()` is not valid in a condition, because conditions read only the host box and the preferences.

Colors are the named colors, `transparent`, hexadecimal colors, `rgb()`, `hsl()`, `hwb()`, `lab()`, `lch()`, `oklab()`, `oklch()`, `color(srgb ...)`, `currentColor`, the system colors `Canvas`, `CanvasText`, `Highlight`, `HighlightText`, `GrayText`, and `LinkText`, `color-mix()` in `srgb`, `hsl`, `hwb`, `lab`, `lch`, `oklab`, or `oklch` with a hue interpolation method, and `contrast-color()`. The components of a color can be `calc()` expressions. A component or an alpha written as `none` is missing, and it draws as zero. `color-mix()` takes the other color's value for a missing component, also when the mix converts the color to another space, for the components of the same kind, such as the hues of `hsl()` and `oklch()`. Colors are normalized as CSS Color 4 specifies: the chroma of `lch()` and `oklch()` and the saturation of `hsl()` are at least zero, the lightness of `lab()`, `lch()`, `oklab()`, and `oklch()` is within its range, the channels of `rgb()` are from 0 to 255, and in its comma syntax they are all numbers or all percentages, and the alpha is from 0 to 1.

The box shorthands are `padding` (one to four lengths, and with one number the paddings of a band or point scale), `border`, `outline` (a width, `none` or `solid`, and a color), `gap` (one length, or two for rows and then columns), `contain-intrinsic-size` (`none`, or one length, or two for the width and then the height), and `all`, which takes only a CSS-wide keyword.

Use `flex: auto`, `flex: none` or all three parts such as `flex: 1 1 120px`. The `grid-column` and `grid-row` shorthands take an automatic or positive start and an optional span, such as `grid-row: 2 / span 3`. A single `span 2` lets the grid choose the start. The end longhand takes `auto` or `span n`.

## Positioning inside a layout

```css
.dashboard { position: relative; }
.dashboard > .meter { position: absolute; inset: 8px 8px auto auto; }
.dashboard > .field > plot-area { anchor-name: --drawing; }
@container (width >= 600px) {
  .dashboard > .meter { position-anchor: --drawing; }
}
```

A relative item keeps its slot. Absolute items leave flex and grid flow and use
the nearest positioned layout or the root of the current layout tree.
`inset` on a layout child sets one to four offsets in top, right, bottom, left
order. Signed lengths, percentages and `auto` are supported. A mark still uses
`inset` for its single nonnegative drawing inset. An item's `width` and `height`
include its guides. Set the size of the drawing itself on `plot-area`.

## Properties

The language has the properties of this table. A declaration on a node whose element does not accept the property has no effect, but an inherited property still passes through it to its children. A property that the table does not list is a warning, not an error, and the rule keeps its other declarations.

The initial values of the table hold on every node except these, where they depend on the node:

- `orient`: `left` on an axis of `y` or `radius`, `right` on a legend, `top` on a facet or title, and `bottom` on a hosted control
- `columns`: `none` on an `hconcat`
- `size`: `11` on a text mark, `auto` on a `swatch`, and `stroke-width`: `2` on a line mark
- `stroke-linecap` and `stroke-linejoin`: `round` on a shape mark
- `margin`: `2` on a label, and `4` on a title
- `overlap`: `greedy` on the labels of the axis of a log scale, and `parity` on the labels of the axis of a sequential or a diverging scale
- `padding-outer`: `0.5` on a point scale

`angle: auto` turns labels by their guide. The labels of a band or a point axis on the top or the bottom read across where they keep apart, and otherwise slant to 315 degrees or turn to 270, whichever keeps them apart with thinner labels, the labels of a level of a nested band axis take the angle of the axis's labels at the last level and 0 at the others, and the labels of a facet read along it: down beside a facet on the right, up beside one on the left, and level above or below. On other labels, and on a mark, a title, or an axis, `auto` is `0`.

`display` decides whether a node draws: `block` and `true` draw it, and `none` and `false` hide it with its parts. `block` and `none` are the same values as `true` and `false`, so a stylesheet can be written as CSS is. The `display` fields of the format set it.

`margin` is the space between a part and what it labels: labels and the ticks, the swatches, the lines, or the edge that they label, a title and the rest of its guide, and a colorbar's ramp and its axis.

`width` on a widget is the width of the widget, in place of the width of its cell for a widget leaf, and of the width of its content for a widget in a guide area. A widget takes no `height`: its height is the height that its content needs at its width.

On a canvas, `plot[type=canvas] > plot-area` sizes the rectangle that contains the drawing. With `aspect-ratio: auto`, a view box supplies the natural size and the ratio for a missing dimension. If a mark sets `preferred_width` or `preferred_height`, the plot uses the preferred size on that axis and fits the drawing into the resulting rectangle. If both dimensions are fixed, the drawing fits inside the rectangle with equal gutters on opposite sides. The background covers the gutters. Pointer input uses only the fitted drawing.

With `aspect-ratio: auto`, a geo plot uses the aspect of what its projection fits. A Cartesian plot has no intrinsic aspect. The value `none` removes the aspect constraint. A polar plot keeps the shape of its sector, whatever its `aspect-ratio`.

On `plot-area`, `min-width` and `min-height` constrain the drawing area inside the guides. A fixed size takes precedence over either bound. When style rules combine to give a minimum above the maximum, the minimum wins.

On marks, `stroke-linecap` styles the ends of the lines and outlines of line, area, path, shape, and rule marks and of polar bars and rects on the canvas route, and `stroke-linejoin` styles their corners, which a Cartesian rule does not have. `pad-angle` pads the sectors of polar bars and rects. A number of `line-height` multiplies the font size of a text, and `max-width` is the most width of a text mark without a `width` channel. `band-position` places a mark in a band where its encoding does not.

On a legend's `swatch`, `size: auto` follows the mark's size, while `fill`, `stroke`, and `stroke-width` style the neutral swatches of a `pattern` legend when the layer encodes fill on another field.

<!-- properties -->
| Property | Values | Initial | Inherited | Elements |
|---|---|---|---|---|
| `width` | `<length [0,∞]> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `plot-area`, `mark`, `empty` |
| `height` | `<length [0,∞]> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `plot-area`, `mark`, `empty` |
| `position` | `static \| relative \| absolute` | `static` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `top` | `<length> \| <percentage> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `right` | `<length> \| <percentage> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `bottom` | `<length> \| <percentage> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `left` | `<length> \| <percentage> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `anchor-name` | `<dashed-ident> \| none` | `none` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `plot-area` |
| `position-anchor` | `<dashed-ident> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `position-area` | `none \| center` | `none` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `contain-intrinsic-width` | `<length [0,∞]> \| none` | `none` | no | `plot-area` |
| `contain-intrinsic-height` | `<length [0,∞]> \| none` | `none` | no | `plot-area` |
| `aspect-ratio` | `<ratio> \| auto \| none` | `auto` | no | `plot-area` |
| `step` | `<length [0,∞]> \| none` | `none` | no | `scale` |
| `padding-top` | `<length [0,∞]>` | `0` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `legend`, `attribution` |
| `padding-right` | `<length [0,∞]>` | `0` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `legend`, `attribution` |
| `padding-bottom` | `<length [0,∞]>` | `0` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `legend`, `attribution` |
| `padding-left` | `<length [0,∞]>` | `0` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `legend`, `attribution` |
| `columns` | `<integer [1,∞]> \| auto \| none` | `auto` | no | `hconcat`, `legend` |
| `max-columns` | `<integer [1,∞]> \| none` | `none` | no | `wrap`, `facet-wrap` |
| `min-column-width` | `<length [0,∞]> \| auto` | `auto` | no | `wrap`, `facet-wrap` |
| `align` | `true \| false \| auto \| left \| center \| right` | `auto` | no | `plot-area`, `mark` |
| `flex-direction` | `row \| column` | `row` | no | `layout` |
| `flex-wrap` | `nowrap \| wrap` | `nowrap` | no | `layout` |
| `grid-template-columns` | `none \| [ auto \| <length [0,∞]> \| <positive-fr> ]+` | `none` | no | `layout` |
| `grid-template-rows` | `none \| [ auto \| <length [0,∞]> \| <positive-fr> ]+` | `none` | no | `layout` |
| `grid-column-start` | `auto \| <positive-integer>` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `grid-column-end` | `auto \| span <positive-integer>` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `grid-row-start` | `auto \| <positive-integer>` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `grid-row-end` | `auto \| span <positive-integer>` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `justify-items` | `start \| center \| end \| stretch` | `stretch` | no | `layout` |
| `justify-self` | `auto \| start \| center \| end \| stretch` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `align-items` | `start \| center \| end \| stretch` | `stretch` | no | `layout` |
| `justify-content` | `normal \| start \| center \| end \| space-between \| space-around \| space-evenly \| stretch` | `normal` | no | `layout` |
| `align-self` | `auto \| start \| center \| end \| stretch` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `flex-grow` | `<number [0,∞]>` | `0` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `flex-shrink` | `<number [0,∞]>` | `1` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `flex-basis` | `<length [0,∞]> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `empty` |
| `min-width` | `<length [0,∞]> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `plot-area`, `empty` |
| `min-height` | `<length [0,∞]> \| auto` | `auto` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `plot-area`, `empty` |
| `row-gap` | `<length [0,∞]>` | `0` | no | `layout`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `legend` |
| `column-gap` | `<length [0,∞]>` | `0` | no | `layout`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `legend` |
| `color` | `<color>` | `black` | yes | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `tool`, `title`, `subtitle`, `plot-area`, `mark`, `axis`, `legend`, `facet`, `scale`, `attribution`, `graticule`, `label`, `tick`, `rule`, `grid`, `swatch` |
| `fill` | `auto \| none \| <color>` | `auto` | yes | `mark`, `title`, `subtitle`, `attribution`, `label`, `sphere`, `swatch` |
| `stroke` | `auto \| none \| <color>` | `auto` | yes | `mark`, `tick`, `rule`, `grid`, `sphere`, `swatch` |
| `opacity` | `<number [0,1]>` | `1` | no | `mark` |
| `fill-opacity` | `<number [0,1]>` | `1` | no | `mark` |
| `stroke-opacity` | `<number [0,1]>` | `1` | no | `mark` |
| `stroke-width` | `<length [0,∞]>` | `1` | no | `mark`, `tick`, `rule`, `grid`, `sphere`, `swatch` |
| `stroke-dasharray` | `none \| <length>+` | `none` | no | `mark`, `tick`, `rule`, `grid` |
| `stroke-linecap` | `butt \| round \| square` | `butt` | no | `mark` |
| `stroke-linejoin` | `miter \| round \| bevel` | `miter` | no | `mark` |
| `shape` | `<shape>` | `circle` | no | `mark`, `swatch` |
| `angle` | `<angle> \| auto` | `0` | no | `mark`, `title`, `axis`, `label` |
| `size` | `<number [0,∞]> \| <percentage> \| auto` | `30` | no | `mark`, `swatch` |
| `continuous-size` | `<length [0,∞]>` | `5` | no | `mark` |
| `bin-spacing` | `<length [0,∞]>` | `0` | no | `mark` |
| `band-position` | `<number [0,1]>` | `0.5` | no | `mark` |
| `corner-radius` | `<length [0,∞]>` | `0` | no | `mark` |
| `pad-angle` | `<angle>` | `0` | no | `mark` |
| `inset` | `<length [0,∞]>` | `0` | no | `mark` |
| `baseline` | `top \| middle \| bottom \| alphabetic \| line-top \| line-bottom` | `middle` | no | `mark` |
| `width-mode` | `max \| fixed` | `max` | no | `mark` |
| `white-space` | `normal \| nowrap` | `normal` | no | `mark`, `title`, `subtitle`, `label` |
| `text-overflow` | `clip \| ellipsis` | `clip` | no | `mark`, `title`, `subtitle`, `label` |
| `radius-side` | `outward \| middle \| inward` | `outward` | no | `mark` |
| `theta-side` | `clockwise \| middle \| counterclockwise` | `middle` | no | `mark` |
| `text-orient` | `horizontal \| radial \| tangential` | `horizontal` | no | `mark`, `label` |
| `object-fit` | `contain \| fill` | `contain` | no | `mark` |
| `image-rendering` | `auto \| smooth \| pixelated` | `auto` | no | `mark` |
| `pattern` | `none \| <pattern>` | `none` | no | `mark`, `swatch` |
| `font-size` | `<length [0,∞]>` | `1rem` | yes | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `tool`, `title`, `subtitle`, `mark`, `axis`, `legend`, `facet`, `attribution`, `graticule`, `label` |
| `font-weight` | `normal \| bold \| <number [1,1000]>` | `normal` | yes | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `tool`, `title`, `subtitle`, `mark`, `axis`, `legend`, `facet`, `attribution`, `graticule`, `label` |
| `font-family` | `<family-name>#` | `sans-serif` | yes | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `tool`, `title`, `subtitle`, `mark`, `axis`, `legend`, `facet`, `attribution`, `graticule`, `label` |
| `font-style` | `normal \| italic` | `normal` | yes | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `tool`, `title`, `subtitle`, `mark`, `label` |
| `line-height` | `normal \| <number [0,∞]> \| <length [0,∞]>` | `normal` | yes | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `tool`, `mark`, `axis`, `legend`, `facet`, `graticule`, `title`, `subtitle`, `label` |
| `max-width` | `<length [0,∞]> \| none` | `none` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `plot-area`, `mark`, `title`, `subtitle`, `label`, `empty` |
| `max-height` | `<length [0,∞]> \| none` | `none` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `plot-area`, `empty` |
| `max-lines` | `<integer [1,∞]> \| none` | `none` | no | `mark`, `title`, `subtitle`, `label` |
| `text-align` | `start \| center \| end \| auto` | `auto` | no | `title`, `label`, `attribution`, `text-box` |
| `vertical-align` | `top \| middle \| bottom \| alphabetic \| auto` | `auto` | no | `label` |
| `orient` | `top \| bottom \| left \| right \| top-left \| top-right \| bottom-left \| bottom-right` | `bottom` | no | `axis`, `legend`, `facet`, `title`, `attribution`, `component`, `layout`, `text-box`, `plot` |
| `wrap` | `flow \| grid` | `flow` | no | `legend` |
| `value-count` | `<number [0,∞]> \| auto` | `auto` | no | `axis`, `legend` |
| `value-spacing` | `<length [0,∞]> \| auto` | `auto` | no | `axis` |
| `value-thinning` | `true \| false` | `false` | no | `axis` |
| `max-entries` | `<integer [2,∞]> \| none` | `none` | no | `legend` |
| `length` | `<length [0,∞]>` | `5` | no | `tick` |
| `margin` | `<length>` | `0` | no | `label`, `title`, `ramp` |
| `offset` | `<length>` | `0` | no | `axis`, `legend`, `facet`, `title`, `attribution`, `component`, `layout`, `text-box`, `plot` |
| `thickness` | `<length [0,∞]>` | `16` | no | `ramp` |
| `max-length` | `<length [0,∞]> \| none` | `none` | no | `ramp` |
| `overlap` | `none \| parity \| greedy` | `none` | no | `label` |
| `separator` | `<string>` | `" · "` | no | `attribution` |
| `separator-space` | `<length [0,∞]>` | `4` | no | `attribution` |
| `line-gap` | `<length [0,∞]>` | `2` | no | `attribution` |
| `background` | `<color>` | `transparent` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `plot-area`, `legend`, `attribution`, `empty` |
| `border-width` | `<length [0,∞]>` | `1` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `plot-area`, `legend`, `attribution`, `empty` |
| `border-style` | `none \| solid \| dashed \| dotted` | `none` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `plot-area`, `legend`, `attribution`, `empty` |
| `border-color` | `<color>` | `currentColor` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `plot-area`, `legend`, `attribution`, `empty` |
| `border-radius` | `<length [0,∞]>` | `0` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `plot-area`, `legend`, `attribution`, `empty` |
| `outline-width` | `<length [0,∞]>` | `2` | no | `component`, `tool`, `layout` |
| `outline-style` | `auto \| none \| solid` | `auto` | no | `component`, `tool`, `layout` |
| `outline-color` | `auto \| <color>` | `auto` | no | `component`, `tool`, `layout` |
| `outline-offset` | `<length>` | `2` | no | `component`, `tool`, `layout` |
| `display` | `true \| false \| auto \| block \| none \| flex \| grid` | `true` | no | `component`, `plot`, `layout`, `text-box`, `hconcat`, `vconcat`, `wrap`, `facet-row`, `facet-column`, `facet-wrap`, `chart`, `tooltip`, `tool`, `title`, `subtitle`, `mark`, `axis`, `legend`, `facet`, `scale`, `attribution`, `graticule`, `sphere`, `level`, `label`, `tick`, `rule`, `grid`, `swatch`, `ramp`, `empty` |
| `cursor` | `auto \| default \| context-menu \| help \| pointer \| progress \| wait \| cell \| crosshair \| text \| vertical-text \| alias \| copy \| move \| no-drop \| not-allowed \| grab \| grabbing \| all-scroll \| zoom-in \| zoom-out \| e-resize \| n-resize \| ne-resize \| nw-resize \| s-resize \| se-resize \| sw-resize \| w-resize \| ew-resize \| ns-resize \| nesw-resize \| nwse-resize \| col-resize \| row-resize` | `auto` | yes | every node |
| `forced-color-adjust` | `auto \| none` | `auto` | yes | every node |
| `scheme` | `auto \| <palette-name> <integer>? reverse?` | `auto` | no | `scale` |
| `range` | `auto \| <output>#` | `auto` | no | `scale` |
| `unknown` | `auto \| <output>` | `auto` | no | `scale` |
| `other` | `auto \| <output>` | `auto` | no | `scale` |
| `padding-inner` | `<number [0,∞]> \| <number [0,∞]>{2,8}` | `0.1` | no | `scale` |
| `padding-outer` | `<number [0,∞]> \| <number [0,∞]>{2,8}` | `0.05` | no | `scale` |
<!-- /properties -->

## Diagnostics

`Stylesheet::parse` never fails. It returns the rules that parse and a `Diagnostic` for each problem, with its severity, its message, a span of the stylesheet's text, and sometimes a hint. An invalid declaration is dropped from its rule, an invalid selector or condition drops its rule, and parsing continues after each problem, as CSS parsing does. An unknown property is a warning, and every other problem is an error.

## Computing styles

```rust
use avenger_style::{
    Cascade, Element, Env, HostInputs, Paint, ParseOptions, Property, SourceId, StyleTable,
    StyleTree, Stylesheet,
};

let (sheet, _) = Stylesheet::parse(
    ".highlight { fill: crimson; }",
    SourceId(1),
    ParseOptions::default(),
);
let table = StyleTable::new().with_author(sheet, Env::new());

let mut tree = StyleTree::new(Element::Chart);
let plot = tree.add(tree.root(), Element::Plot);
tree.set_attribute(plot, "type", "cartesian");
let bars = tree.add(plot, Element::Mark);
tree.set_attribute_forms(bars, "type", "bar", "bar");
tree.add_class(bars, "highlight");

let styles = Cascade::new(&table).compute(&tree, &HostInputs::sized(400.0, 300.0));
assert_eq!(
    styles[bars].paint(Property::Fill),
    Paint::Color([220.0 / 255.0, 20.0 / 255.0, 60.0 / 255.0, 1.0])
);
```

A `StyleTable` holds the module/component and author stylesheets of an output, each with the values of its `env()` names. Use `StyleTable::with_component` for module-level and component-level default stylesheets in `Origin::Component`, which sit above `std:base.css` (`Origin::UserAgent`) and below host themes (`Origin::User`) and author stylesheets (`Origin::Author`). Parse module and component stylesheets with `ParseOptions::scope` (`StylesheetScope::Module` or `StylesheetScope::Component`). Module stylesheets allow `:root` and `chart` rules only for custom properties and scope all other selectors to `:is(component, tool)[module="<module>"]`. Component stylesheets reject `:root` and `@palette` and scope selectors to `<element>[module="<module>"][type="<type_name>"]` (omitting `[module]` for script-local definitions). Both scoped modes reject `std:` imports, `!important` outside `@media (forced-colors: active)`, and `&` escapes inside `:is()`, `:where()`, `:not()`, `:has()`, or `:nth-child(... of ...)`. A table without stylesheets gives every node its initial values, and a stylesheet adds the base stylesheet with `@import 'std:base.css'`. `HostInputs` holds what the host gives a render: the width and the height of the host box, the preferences of the reader (color scheme, contrast, reduced motion, forced colors, print, the text scale, and the system colors), and a host theme, a stylesheet of the user origin. `Cascade::compute` gives the computed style of every node, with typed accessors such as `number`, `color`, `paint`, and `keyword`, and the warnings of the computation. Siblings with the same element, id, classes, and attributes and without inline styles share one computed style, unless a selector reads the positions of nodes among their siblings or their descendants, as `:nth-child()`, `+`, `~`, and `:has()` do. `examples/cascade_bench.rs` times the computation on a chart-sized tree.

The cascade orders the declarations that apply to a node as CSS does, from the lowest precedence to the highest: the normal declarations of the base stylesheet (`Origin::UserAgent`), of module and component stylesheets (`Origin::Component`), of the host theme (`Origin::User`), and of the author stylesheets (`Origin::Author`), then the inline styles, then the important declarations of the author stylesheets, of the host theme, of module and component stylesheets, and of the base stylesheet. The inline styles are the style fields of the chart, so a field wins over every normal declaration, and an important declaration of a stylesheet wins over the field. Within an origin, layers decide first: the layer `avenger` comes first, the other layers come in the order of their first declaration, the declarations of a layer come after those of its sublayers, and declarations outside layers come last. Important declarations reverse the order of the layers. Then specificity decides, and then the order of the declarations. A rule that matches a node through several of its selectors counts at the highest of their specificities.

A property without a declaration takes the value of the parent when it is inherited, and its initial value otherwise.

A custom property computes at the node that declares it, with the custom properties of that node and the `env()` values of its own stylesheet, and the children inherit the computed value. So `--b: var(--a)` on a plot keeps the plot's `--a` in the marks below it, also when a mark declares its own `--a`. Custom properties that refer to each other in a cycle, also through a fallback, are invalid, and an invalid custom property has no value, so a `var()` of it takes its fallback. `initial` removes an inherited custom property, and `inherit` and `unset` keep it. `1rem` is 10 pixels times the text scale, and `em` is the font size of the node, or of its parent for `font-size`. `currentColor` is the `color` of the node, or of its parent for `color`. A node that inherits a color that reads `currentColor`, such as `fill: currentColor` or a `color-mix()` of it, resolves it against its own `color`, as CSS Color 4 specifies.

`auto` paints by the kind of node: `fill: auto` is the `color` of a filled mark or a text, and `stroke: auto` is the `color` of a line, a trail, a rule, a tick, or a grid line. `accent-color: auto` keeps a widget's own accent. Other nodes paint nothing with `auto`. `outline-style: auto` and `outline-color: auto` keep the focus ring of the widget's own style, a solid ring in its focus color, which the ring of an instance of a component also takes, and `outline-style: none` draws no ring. When the reader prefers forced colors and a stylesheet imports the base stylesheet, its important declarations give the system colors, and `forced-color-adjust: none` on a node keeps its own colors.

`ComputedStyles::needs_update` tells whether a render at new host inputs needs new styles: when the preferences or the host theme change, or when a condition changes its outcome. A resize within a breakpoint keeps the styles, so a renderer computes them again only when the host box crosses a breakpoint. Two `StyleTree`s are equal when their nodes have the same elements, ids, classes, attributes, inline styles, and places, so a renderer that builds the tree of an updated chart keeps the old computed styles when the trees are equal and the cascade and the host inputs are the same. On the tree of `examples/cascade_bench.rs`, the comparison takes about 1% of the time of `Cascade::compute`.

## Color picker

Use `component[module="avenger.controls"][type=color_picker]` to scope
rules to the picker. Style `layout#trigger` and `layout.popup-panel` for
the two surfaces, `layout#popup` for the content and `text-box#caption`
and `text-box#value` for the labels. The palette draws an outline at
`mark[role=color-cursor]`. Keep stroke changes on this mark so moving the
cursor leaves the swatches in place.

```css
component#picker layout#trigger { border-color: #46649b; }
component#picker text-box#value { font-weight: bold; }
component#picker mark[role=color-cursor] { stroke: #46649b; }
```

A host below 155 px tall uses two compact rails in place of the saturation
and brightness field. Keep the base stylesheet's display rules when
customizing the picker so Tab reaches the visible controls.

## Palettes

A palette is a named list of colors for the scales of colors, which the `scheme` property names, with an optional count and `reverse`. The built-in palettes are the color schemes of Vega 6 and `okabe-ito`, and they interpolate in sRGB:

- Categorical: `accent`, `category10`, `category20`, `category20b`, `category20c`, `dark2`, `observable10`, `okabe-ito`, `paired`, `pastel1`, `pastel2`, `set1`, `set2`, `set3`, `tableau10`, and `tableau20`
- Sequential: `blues`, `greens`, `greys`, `oranges`, `purples`, `reds`, `bluegreen`, `bluepurple`, `greenblue`, `orangered`, `purpleblue`, `purplebluegreen`, `purplered`, `redpurple`, `yellowgreen`, `yelloworangebrown`, `yelloworangered`, `yellowgreenblue`, `viridis`, `magma`, `inferno`, `plasma`, `cividis`, `rainbow`, `sinebow`, `turbo`, `browns`, `tealblues`, `teals`, `warmgreys`, `goldgreen`, `goldorange`, `goldred`, `lightgreyred`, `lightgreyteal`, `lightmulti`, `lightorange`, `lighttealblue`, `darkblue`, `darkgold`, `darkgreen`, `darkmulti`, and `darkred`
- Diverging: `blueorange`, `brownbluegreen`, `purplegreen`, `purpleorange`, `redblue`, `redgrey`, `redyellowblue`, `redyellowgreen`, `pinkyellowgreen`, and `spectral`

An `@palette` rule defines a palette, and of two rules with one name, the one with the higher cascade precedence wins. The colors of a palette resolve with the host's preferences, so a palette of system colors follows the color scheme. A palette whose colors read `env()` is checked after substitution, as a literal one is when it parses, and an invalid one is a warning and defines no palette. A rule can redefine a built-in name. `ComputedStyles::palette` looks a palette up by its name. A categorical palette fits categorical and ordinal scales, and a sequential or a diverging palette fits ordinal scales and scales of its own kind. An ordinal scale of `n` values samples a sequential or a diverging palette at `k / (n + 1)`, so no value gets an end color.

## Standard stylesheets

`std:base.css` is the base stylesheet. It gives Avenger's default look on a white background with the font Lato, and many of its values, such as the palettes and the ranges of scales, come from Vega-Lite 6, and its `env()` names are `background`, `foreground`, `accent`, and `font-family`. It is in the user-agent origin whichever stylesheet imports it, so the host theme and the author stylesheets win over it, and it reads the `env()` values of the stylesheet that imports it. Its colors that mix the foreground with the background follow `env(background)` in either color scheme, and in the dark color scheme it gives the sphere of a geo plot a dark fill. It counts a plot without a size at 200 pixels each way, and a Cartesian plot that is alone in its chart at a height of 300, 375, or 450 pixels in a host box that is at least 450, 600, or 720 pixels wide, so such a plot is taller in a wider host that leaves its height free. Its import takes no layer. `std:reset.css` sets every property of every node to its inherited or initial value in the layer `avenger.reset`, so a document that imports it removes the normal declarations of the base stylesheet and the host theme. `std:vegalite.css` gives the looks of Vega-Lite 6 that the base stylesheet does not, such as hollow symbols and labels of a discrete x axis that always turn.

## Lists and dropdown fields

Use the component ID to scope the field, for example `dropdown(&market, region, id => 'market')`.
The popup keeps the component's ancestry when it draws above the rest of the chart.

```css
component#market layout#trigger { width: 220px; padding: 6px 10px; border-radius: 8px; }
component#market layout#trigger:open { border-color: #155b83; }
component#market layout.listbox { max-height: 180px; padding: 4px; background: white; }
component#market layout.listbox-option { padding: 8px; }
component#market layout.listbox-option:checked { background: #d9f1ef; }
component#market layout.listbox-option:hover { background: #edf4fa; }
component#market layout.listbox-option:disabled text-box { color: gray; }
```

The SQL dropdown puts `text-box#caption` and `text-box#value` inside the trigger.
For a custom field, give the value text box `min-width: 0` so it can shrink and show an ellipsis when space runs out. This preserves the full value in SQL.
Use `layout.popup-select` for a select trigger and `layout.listbox` for a floating or inline list.
Set `height` for inline lists and `max-height` to limit a floating list.
Use `text-box.listbox-group` for section headings and `text-box.listbox-label` for the rows.
Set `stroke` on `mark[role=listbox-check]` and `mark[role=listbox-cursor]` for the indicators.
Use `:disabled` for an unavailable field or row, `:open` for the expanded trigger and `:checked` for the committed option.
Dynamic rules change paint only. Each option uses the same templates. Positional selectors do not identify individual values.
