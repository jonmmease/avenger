# avenger-chart-eval

The evaluation of an `avenger-chart` chart to an Avenger scene graph at any size. This version draws
charts of Cartesian, polar, and geo plots: their marks, every scale type with every kind of domain,
axes, polar axes, graticules, symbol legends, colorbars, titles, and attributions, in concats, wraps,
and facets with their titles and labels, with empty cells, the part rules of compositions, and
scales that plots share. Geo plots need the `geo` feature, and without it a geo plot is
`EvalError::Unsupported`.

## Compositions

A concat lays out its children in a row or a column on the tracks of its table, and the plots of a
facet grid, a column of rows, line up in one table. A wrap fills rows with its children and reflows
as the chart resizes. A plot's width or height fixes the length of its track. An empty cell keeps
its track, and the shared axes of the plots in its row and column stand on the edge of the grid past
it. The guides of a scale that plots share follow the part rules of the scale's owner: by default a
concat or a wrap collapses the ticks and the labels of axes and the labels and titles of facets
where they line up, and merges axis titles, legends, colorbars, and attributions into one. A facet
labels the children of its concat, or each child of its wrap, with the values of its column in their
partitions, beside the facet's title. The titles of concats and wraps run along their side,
outermost. Each `EvaluatedPlot` holds the facets around its plot that have an `id`, from the root:
the `id` of the concat or the wrap of each and the facet's column, whose value for the plot is in
the partition of the plot's identity.

## Polar plots

A polar plot draws its part of the circle inside its box, which keeps the shape of the box around
that part: a square for a whole circle, and twice as wide as tall for a half circle. The outer
radius is the largest at which the box holds the circle, the labels of its polar axes, and its
symbols and texts at their points, found by a fixed-point iteration because the labels of the axes
change with the radius. The polar plots that share a scale take the smallest outer radius among
them, so a value draws at one distance from each center. A text lies beside its point as its
computed `text-orient`, `radius-side`, and `theta-side` say, and a tangential text curves along the
circle through its point. A scale of `theta` or `radius` draws a polar axis only when an encoding
sets one, with spokes and rings as its grid lines, and its labels have a halo in the `plot-area`
background color. A transparent area uses the chart background for the halo.
The coordinates of a polar plot are its circle with the scale of `theta` and the scale of `radius`,
or without a scale of `radius`, the map of fractions of the outer radius to pixels.

## GeoPlots

With the `geo` feature, a geo plot projects longitudes and latitudes through an avenger-geo
projection: one of the projection types of the format with its parameters, a custom projection by
its typetag name with its options, or the coordinates of the type `identity`, which reflects its x
and its y axes as its spec says. A conic projection without parallels takes the parallels of d3-geo:
30 and 30 for `conic_conformal`, and 0 and 60 for `conic_equal_area` and `conic_equidistant`. The
geo plots that share a projection fit one view of the sphere, a box, or the data of their layers,
inset by the largest reach of their marks past their places, at the size of their first plot. A geo
plot keeps the aspect of what it fits, or its own, or none. A geo plot whose spec shows a sphere
uses the fill and stroke of `sphere` for the outline of its projection. A visible graticule takes the styles of its `graticule`, `grid`, and
`label`, with its labels in slabs of the plot. The `projection` attribute of the `plot[type=geo]`
names the projection's type, such as `equal_earth` or `identity`, or the name of a custom
projection. Tiles load through
`ChartEvaluator::set_image_resolver`, and a geo plot without a resolver draws without them, with a
warning. A symbol, a text, an image, or a path draws the rows whose places the projection keeps. The
coordinates of a geo plot are its projection, without scales.

## Widgets

A widget draws in one place. A widget of a plot draws where a legend would: on the side that its
declaration or the computed `orient` of its `widget` node gives, `offset` apart from the plot. The
plots of a facet or of a concat that each declare a widget of one id hold one widget, which the
innermost node that holds them all draws once. The widgets on one
side share a line along it, in their order, apart by their largest offset, and a widget that would
pass the side's length starts a new line farther out. Such a widget takes its preferred width: its
computed `width`, which `Widget.width` or a stylesheet sets, or the width of its content.

A widget leaf draws in a cell of its own. It fills the width of its cell, or takes its `width`,
and its height is the height that its control needs at that width: the rail of a slider takes the
width that its label and its readout leave, and the items of a radio group or a check box list
stand in a row where the row fits and in a column where it does not. A track of a concat that holds
widget leaves, and no plot that stands in that track alone, takes the size of its content, and not
a share, unless the `tracks` of the concat give it a size: the preferred width of a leaf in a row,
and the height of a leaf at the width of its column. A plot that spans several tracks, such as a
plot below a row of widgets and a plot, sizes none of them. Where no track of a table takes a share,
the length that the tracks leave stays after them, so a widget beside a plot of a fixed width
keeps the width of its content in a larger box. A concat of widget leaves alone is a panel, which
the format places in one cell of the table around it and in a table of its own, so a column of
widgets beside a plot keeps the width of its widest widget and stacks its widgets from its top,
and the plot stands in one row. The guides
of a plot do not merge past a leaf, and the gap of a concat with a leaf stands between the leaf
and the guides of the plot beside it. A chart of widget leaves alone has a natural size, the
preferred width of its widgets and the height that they need at it, and
`ChartEvaluator::content_size` gives the size that it lays out at for the width of a host. The
`widget` of a leaf stands in the style tree under the `plot` of the concat or the wrap that holds
the leaf, or under the root `chart`, and the `widget` of plots under the `plot` of the node that
holds them. Each has the id of its widget, so `#id` in a stylesheet selects it.

The evaluator fits the domain once, when it prepares the chart: the explicit values, or the
summaries of the declarations of its plots together. A widget reads no table, so its domain is explicit or a summary.
An explicit domain takes no fit: its two values are the ends of a slider, and its values are the
items of a radio group or a check box list, in their order. A summary domain fits by its fit
fields as the domain of a scale fits by the fields of the same names, through the same fit of
avenger-scales:

- The extent of a slider or a range slider is the domain that a linear scale fits from the values,
  or a time scale for dates and timestamps. Without fit fields it runs between the least and the
  greatest value. `zero` holds zero, `nice` rounds the ends, at a count of 10 or at its
  `nice_count`, and `pin` holds a value at the low end, the middle, or the high end. Values that
  coincide take the span that the scale gives them. Without values, the extent is the
  `domain_empty`, and a slider without values and without a `domain_empty` does not draw. A time
  scale fits no `zero` and no `nice`, so a slider over dates or timestamps that sets one does not
  draw, with the reason of the scale in its warning.
- The items of a radio group or a check box list are the categories that an ordinal scale fits
  from the values: the distinct values, ascending, or descending by the `direction` of `sort`,
  or with the `preferred` items that the values hold first, in the order of their list. A null is
  no item.

A slider or a range slider over dates or timestamps runs over the whole numbers that hold them in
the type of its domain: the days of a `Date32`, the milliseconds of a `Date64`, and the units of a
`Timestamp`. The `domain` and the `step` of its `WidgetSpec` and its `WidgetValue` are these
numbers, and the `data_type` of its `WidgetSpec` is the type. Its step is a duration of any unit,
as the nearest whole count of the units of the type, and one unit at the least. Its readout shows
the dates or the timestamps as the label engine formats them, through the pattern of the `readout`
or, without one, in the engine's default format of dates and datetimes, as an axis of a time scale
labels its ticks. A slider over numbers shows a readout only with a pattern. A slider of a
selection over dates or timestamps writes the ends of its range in the type of its domain, and a
slider over numbers writes numbers of 64 bits.

A mode widget of a group lists the group's modes with their labels, and a mode widget of a
toggle is a check box. The `widget` node gives the
font, the color of the text, and with `accent-color`, the color of the checked and filled parts.

A widget's value is the clause of its id in the state of its selection, and its clear state
writes no clause. A mode widget's value is the mode that is on in its group, or whether its toggle
is on. A widget of a variable shows the value of its variable and has no clear state: a slider sets
the value at its thumb in the type of the variable, a range slider a struct of `low` and `high`, a
radio group its chosen item, or a null for the item that clears, a check box list a list of its
checked items in the order of its domain, and a check box a Boolean. A null draws no value: a
slider at the start of its domain, a range slider at its ends, a check box list without a checked
item, and a check box unchecked. The extent of a slider holds a first value outside its domain, a
radio group draws no chosen item for a value that is no item, and a check box list checks the
items of its domain that the list holds. `EvaluatedChart::widgets` holds each
widget that draws, with its id, its target, its spec, its style, and the rectangle of its
drawing.
`ChartEvaluator::widget_value` reads a widget's value, and `ChartEvaluator::write_widget` writes the
clause of a value to its selection, sets its variable, or turns the chart's modes on and off, and
returns the selection or the variable that it wrote. A `Control` is the avenger-widgets
control of a widget's spec over any state, which the evaluator draws over the value alone, and an
app over its own state. `ChartEvaluator::set_draws_widgets(false)` leaves the drawings out of the
scene for an app that draws its own at the widgets' rectangles.

## State and updates

An evaluation reads a state that changes without a new chart. `set_selections` replaces the clauses
of the selections, which the conditional values of encodings take at the next evaluation, and a
scale whose domain reads a selection fits again. `variables` gives the value of each variable of
the chart, which starts from the variable's initial value, and `set_variable` sets one to a scalar
of its type, as a host does to restore a saved value. `set_mode` turns a mode on or off, and `modes` lists the
modes that are on: one mode of each group, the group's first until another turns on, and each
toggle that is on. `is_active` tells whether a tool that names modes is active. `scale_view_mut` gives the view of a continuous
scale of `x` or `y`, which keeps its domain at every size, shows on its axes, and clips its plots,
and `projection_view_mut` gives the view of a geo plot's projection, which scales and moves with the
plot's fit as the plots resize. An evaluation drops a view that did not move. A scale has an
identity from the family of its spec or from the id of its first plot, and a projection from the
family of its spec or from the id of its first geo plot.

`PreparedChart::new` prepares a chart on any thread, and `ChartEvaluator::install` installs it with
`UpdateOptions`: a `Fit` that refits, keeps, or extends the fitted domain of each scale and
projection that carries over by identity, `Views` that keep or drop the views, a `Carry` that
keeps or resets the clauses of each selection, and a `Layout` that holds or refits the layout. A variable keeps its value while the new chart
declares it with the same type, and takes the new chart's initial value otherwise. The modes that a widget or the host turned stay while the new chart declares them. A
chart whose style tree equals the old one keeps the computed styles.

An evaluator holds the layout of its chart, so the plots stay still while the content around them
changes, as during a pan or after a filter. Each strip around the plots, such as a part of an axis,
a legend, a title, the labels of a facet, or a widget, takes at least the largest size that it took
at an earlier evaluation. A strip grows when its content needs more room, which moves the plots
once, and does not shrink again. A polar plot, which fits its axis labels inside its rectangle,
keeps the room of the farthest reach of its contents past its circle on each side, so its circle
keeps its radius and its center. The first evaluation of a chart holds nothing, so a chart that is
evaluated one time has the layout of its content. `ChartEvaluator::refit_layout` gives each strip
the size of its content again, as a new cascade and new preferences of the reader do. Another
size refits the layout too, because a strip that wraps takes another thickness at another length.
A width that the chart asked for is not another size: a host that scrolls gives the chart the width
of `ChartEvaluator::min_size`, and the layout holds at it. A host calls `refit_layout` when it
gives the chart another host theme. An update with `Layout::Hold`, the default, carries the size of each strip to the
strip of the new chart with its identity, and `Layout::Refit` starts the new chart at the sizes of
its content.

## Preparation and evaluation

`ChartEvaluator::new` prepares a chart one time, with the cascade of a style table, a label engine,
and a `Registry` of custom scales. It checks that the label engine has a formatter of each format
syntax of the chart, builds the chart's style tree, finds the rows of each layer that draw an
instance, and reads the initial clauses of the selections.

`ChartEvaluator::evaluate` takes the host inputs of avenger-style and returns an `EvaluatedChart`:

- `scene`, the scene graph of the chart.
- `data`, the rows of each mark's table behind its instances, by the mark's name.
- `plots`, the rectangle of each plot in the scene, its `PlotCoords` from avenger-coords with the
  fitted scales of its first `x` and its first `y`, and its layers with their marks and
  coordinates. A layer with an independent scale of `x` or `y` has coordinates with that scale.
- `warnings`, such as a plot that is too small for its marks.

The chart draws at the host's size, at the chart's `width` and `height` in a dimension where the
host gives none, and at its natural size in a dimension without either, where a plot without a size
counts at its computed `contain-intrinsic-size`, or along a band, a point, or a nested band position
scale with a `step`, at the step times the steps of the scale, so a bar chart of 40 categories draws
wider than one of 3. avenger-layout places the plot and the parts of its axes and legends, each
position scale fits its domain to the plot's length with room for the reach of its marks, and the
marks encode their rows through the fitted scales. A line or an area connects the rows of each
series in the order of its `order` channel, or without one, of their positions along its key, `x`
when vertical and `y` when horizontal, so the rows of its table can come in any order.

```rust
use std::sync::Arc;

use avenger_chart::Chart;
use avenger_chart_eval::{ChartEvaluator, EvalError, Registry};
use avenger_scenegraph::scene_graph::SceneGraph;
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_typst_label::LabelEngine;

/// The cascade of the base stylesheet.
fn base_cascade() -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, _) = Sheet::load(
        "@import 'std:base.css';",
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    Arc::new(Cascade::new(&StyleTable::new().with_author(sheet, Env::new())))
}

/// The scene of `chart` at each of `sizes`.
fn scenes(
    chart: Chart,
    engine: LabelEngine,
    sizes: &[[f32; 2]],
) -> Result<Vec<SceneGraph>, EvalError> {
    let mut evaluator = ChartEvaluator::new(chart, base_cascade(), engine, Registry::new())?;
    sizes
        .iter()
        .map(|[width, height]| {
            Ok(evaluator.evaluate(&HostInputs::sized(*width, *height))?.scene)
        })
        .collect()
}
```

## What recomputes when

The styles of the style tree are computed again only when the host's preferences or theme change,
or when a resize changes the outcome of a condition, such as a `@media` query of the host's width.
The scales, the reach of the marks, the axes and legends, and the layout follow the styles. A resize within a
breakpoint reuses all of them as they were prepared. It solves the layout again, asking the axes and legends
only for the measurements that no longer hold, fits the position scales at the plot's new size, and
encodes the marks. The rows that draw and the selection states never recompute.

## Styles

Each coordinate plot has one `plot-area` alongside its marks and guides. Explicit plot sizes
and coordinate aspect ratios become inline declarations on that area. The evaluator uses
its computed style for sizing and paints its background and frame at the solved drawing
rectangle. Use `plot[role=playback] > plot-area` to cap the width of the playback control.

Every style comes from the style table: the evaluator applies no default of its own. The base
stylesheet, which a table imports with `@import 'std:base.css'`, gives the look of Vega-Lite, and
the initial values of the properties give the rest. The style fields of the format are inline
styles on the nodes of the style tree, which `ChartEvaluator::style_tree` returns, so a stylesheet
selects the parts of a chart as CSS selects the elements of a page:

```css
plot[type=cartesian] > plot-area { aspect-ratio: 3 / 2; }
plot > mark[type=symbol] { size: 60; }
axis[channel=y] > grid { display: none; }
legend { orient: bottom; }
```

`display: none` hides an axis, a legend, or a part of one, as the `display` fields of `Axis`,
`Legend`, `Title`, and `Labels` and the Boolean parts of an axis or a legend, such as `ticks`, do,
and a layer whose `mark` computes it draws nothing and has no rows. A hidden
layer's values still fit its scales, so a breakpoint that hides a layer does not rescale the others.

`ChartEvaluator::styles` returns the computed styles for host inputs, and their warnings are in the
warnings of each evaluation.

## Registry

A scale of a custom type names its implementation, and the `Registry` maps each name to an
`Arc<dyn ScaleImpl>` with `Registry::with_scale`. A name that the registry does not have is
`EvalError::UnknownScale`.

## Warnings and errors

The reader of the format guarantees a valid chart, so the errors are the parts that this version
does not draw, the names that the evaluator resolves, such as custom scales and format syntaxes,
and the failures of the crates that draw a chart. A warning is a part of the chart that draws, but
not as the chart says:

- `EvalWarning::Style`, a value of the styles that does not draw as written.
- `EvalWarning::NotDrawn`, a part that the evaluator draws without, such as a widget whose domain
  holds no values, whose initial clause still applies, a condition on a column that the layer does
  not have, the text of a style
  field that is not a value of its property, such as a color that CSS does not name, a percentage
  `size` of a mark without a band, or an `auto` size of a URL image.
- `EvalWarning::Fit`, marks that reach past the edges of their plot, because the plot is too small
  for them or the producer's summary did not hold their reach.
- `EvalWarning::Domain`, a domain that takes its fallback, such as a selection domain whose
  selection has clauses and none of them gives a range or a set through the domain's channel.
