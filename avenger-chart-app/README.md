# avenger-chart-app

An avenger app that shows an avenger chart and serves the tools that its plots and layers declare.
`ChartApp::new(chart, cascade, engine)` builds an `AvengerApp<ChartAppState>` with four scenes:
the chart, the boxes and lassos of selections above it, the tooltips above them, and the widgets
above all.

## Tools

- A `Navigate` of a plot pans and zooms the scales of its navigated channels, keyed by the plot's
  identity and bounded by the scales' navigation limits, and with the `geo` feature, the projection
  of a geo plot. A double click returns the scales home. A navigation of a scale whose domain
  reads a selection writes a range of the selection.
- A `Select` of a plot or a layer draws boxes, lassos, and clicks through the coordinates of its
  plot, so a box is a rectangle in a Cartesian plot, an annular sector in a polar plot, and ranges
  of longitude and latitude on a geo plot. A layer's selection writes its own clauses and selects the
  instances of its own marks. A box selects whole cells of one pixel, or of its `cell`, and exact
  ranges with a `cell` of 0. A click and a keyed lasso select through the channels of their tool,
  in the layer of the tool, or by the keys of that layer. A click through a channel of lumps
  selects over the column before its lumps, and a click through a channel of spans, such as bins,
  selects a range, which a click with Shift extends or shrinks when the tool toggles. `on_focus`
  tells the host the focus of a box of cells, or of a click through channels that draw neither
  lumps nor spans, a `SelectionFocus`, when the pointer rests or presses on its plot, so the host
  can prepare the rows that the moves of the selection read. A press holds the focus until its
  release.
  `SelectionFocus::focus` gives the focus as a runner of queries takes it, avenger-selection's
  `Focus`, and `to_message` and `from_message` convert it to and from the format's
  `FocusMessage`, as a page sends it.
- A `Tooltip` of a plot or a layer describes the instances of its marks. A tooltip without fields
  titles each column with the title of the first encoding of its layer that reads it and sets one,
  as its axis or its legend shows it, and the others by their names.
- A widget of a plot or of a widget leaf draws at the rectangle that the evaluation
  gave it, and each change of its value writes its clause to its selection, sets its variable, or
  with a mode widget, turns the chart's modes on and off. A
  slider's drag reports as it moves and settles at its end, and each click of a radio group or a
  check box settles at once. A chart update that arrives during a drag keeps the drag. The app
  draws up to `SLOTS` drawings of widgets.
- A tool that names modes of the chart is active only while one of them is on. An inactive
  navigation and
  an inactive tooltip do nothing, and an inactive box or lasso still draws. On a plot whose box or
  lasso is active with its navigation, a drag draws the box or the lasso, and the wheel zooms.

## Updates and reports

A host changes the app only through one `ChartUpdates` handle, which any thread clones and sends
to: a `ChartUpdate` with a new chart, new style inputs, or both, the chart's modes, the states of
selections, the values of variables with `set_variable`, and the reader's preferences, such as the color scheme, which `@media` conditions of the
chart's styles test and which its widgets, tooltips, and brushes follow. The app prepares each new chart as a job of its runtime, so a native host gives the
built app a multi-thread runtime with `AvengerApp::with_runtime`, and it applies the updates and
the commands in the order of the calls. A newer chart overtakes the preparation of an older one,
and a chart that fails to prepare keeps the app's chart, with its error in `ChartUpdates::error`.

The app reports each `ChartChange`, the domains, the projections, the selections, the variables,
and the modes that a gesture changed, to the callback of `ChartApp::on_change`: every change, or
with `Reports::Settled`, the changes when a gesture settles. A change holds each variable that a
widget set, by name, with its value. The reports of a variable that a drag sets are apart by the
throttle of selections, and the end of the drag always reports. A new chart keeps the value of
each variable that it declares with the same type.

A host that gives the chart the height of its content, as an element of a page does, builds the
app with `ChartApp::free_height(true)`. The chart then lays out at the width of the app and at the
height that it needs at that width, and `ChartAppState::content_size` gives the size after each
build. Without it, the chart lays out at the size of the app, and `content_size` gives the size
that a chart of widget leaves alone needs at the width of the app.

A chart can need more width than the app has, as a plot of a fixed width does. It then lays out
past the right edge of the app. `ChartAppState::min_width` gives the smallest width at which the
chart fits, while the app is narrower than it or within a few pixels of it, so a host that scrolls
gives the app at least that width.

The app holds its layout, so its plots stay still while the content around them changes. Each
strip around the plots, such as the labels of an axis, a legend, or a title, keeps at least the
largest size that it took, during a pan or a zoom and across the charts of updates. A strip grows
when its content needs more room, which moves the plots once, and does not shrink again until the
layout refits. The layout refits, so each strip takes the size of its content, in these cases:

- The size of the app changes. A width that the chart asked for through `min_width` is no change.
- The stylesheet or the reader's preferences change.
- A double click returns a plot home, or `ChartUpdates::reset_views` removes the scale views, and
  the chart then shows no view.
- The host calls `ChartUpdates::refit_layout`.
- An update has `ChartUpdate::layout(Layout::Refit)`. A host passes it for a new version of a
  chart, such as after an edit of its source. By default, an update holds the layout.
