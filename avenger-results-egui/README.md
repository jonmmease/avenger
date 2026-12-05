# avenger-results-egui

The results of avenger-sql chart scripts in egui, as the window of `avenger view` shows them: the view of one result, and the view of a column of results. A result of one row whose one column holds a chart shows that chart alone, live, so it pans, zooms, selects, and shows its tooltips. Any other result shows its table: a column for each column of the result, and in each column of charts, the chart of each visible row at the cell's size. `avenger_chart::results::QueryResult` holds the result and decides its shape, so this crate and `avenger render` show a result alike.

```bash
cargo run --release -p avenger-results-egui --example results
```

## The view

`ResultView` is the view of a result. `set_result` shows a new result, as after the chart script runs again: a live chart takes the new chart and keeps its views and selections, and the cells of a table draw again. Its `Layout` says whether the live charts hold their layouts, so their plots stay still, as for a result that a gesture of the reader ran, or refit them to their content, as for a new version of the script. `show` draws the view in the rest of a `Ui` and returns the error of a live chart that fails to build. `restyle` restyles the charts after the color scheme or a stylesheet changes, and `busy` says whether a chart still works, so that the host asks for another frame.

`set_rows` shows a table without charts from a `RowSource`, which reads its rows a page at a time as the table scrolls, so a table of millions of rows shows at once and never collects. A source gives its schema, the count of its rows, which runs beside the reading so the scroll bar knows the table's length, and one stream of its rows in order. The table reads the rows that it shows and a page ahead, `PAGE_ROWS`, and keeps the rows that it has read, so scrolling back shows them without reading. The rows come from one run of the query, read forward, since a query need not give its rows in the same order each time it runs: pages of separate runs, with `OFFSET`, could repeat rows and miss others, as a view with `GROUP BY` does. A line over the table gives the count of the rows, or the rows read while the count runs.

In a table, the columns and the rows resize by dragging: a column by its header's edge, and the rows by the strip along the bottom of a cell. With `ResultView::interactive`, the chart cell under the pointer runs its chart's app. The expand button in the top right corner of a chart cell, or a double click, opens the cell's chart over the table, live, with a bar of the cell's row and a Back button, which Escape also presses.

## The column

`ColumnView` is the view of a column of results: the sections of a file, such as the cells of a Quarto document or the queries of a chart script, one under the other, under the headings that lead to them, in a view that scrolls. `set_outline` gives the column its headings and its sections, each a `ColumnSection` with a key and a caption, and `set_content` shows a `SectionContent` in a section: a result, or the rows of a table without charts, with a `Layout` as `set_result` takes it. A section that keeps its key across outlines keeps what it shows, with the views and the selections of its chart. `set_errors` shows the errors of a section's last run over what the section showed before, which stays.

A section of one chart is a live chart at the width of the view and at the height that the chart needs there, as a chart of a page. A chart that is wider than the view, as a plot of a fixed width, keeps its width, and the column then scrolls sideways. A section of a table shows the table of a `ResultView` at one height, with its own scroll. The live charts of the column share the clauses of their selections and the values of their variables, the charts of the tables' cells too, and `set_on_change` has the host hear each change. `set_on_focus` has the host hear the focus of each live chart, as `ResultView::set_on_focus` does.

The wheel zooms a chart under the pointer while a navigation of the chart is active, and scrolls the column elsewhere. The column keeps the place at the top of its visible part where it is on the screen while the sections above it draw at their heights. A column that had no outline opens at the section that `set_outline` names, under the headings directly above it, and marks that section with a rule. A section builds its chart's app when it comes within a view's height of the visible part, one app in a frame, and frees the app and its texture when it is farther than a view's height and a half. A chart that builds again takes the views of its scales and its modes as they were, and the view of a map's projection starts again.

## The chart's state

`ResultView::set_on_focus` has a host hear the focus of each live chart of the view: the id of the chart in egui, and the selection that is about to move there, where the pointer rests or presses, as avenger-selection's `Focus`, or `None` when none is. A host that runs the charts' queries, such as a chart graph of avenger-query-graph, holds the focus of each chart and gives its runs the latest, so a report that the pointer left one chart does not clear the focus of the chart that it entered. A chart that goes away while it holds a focus reports `None`.

`ResultView::set_on_change` has a host hear the changes of the gestures on the chart that fills the view, as `avenger_chart_app::ChartChange`s, and `ResultView::chart_state` reads the chart's state as text, a `ChartState`: each selection's clauses, each widget's value, each scale's domain as the chart draws it, an interval or its categories, and the visible one of a panned or zoomed position scale, and the modes that are on. `describe_change` names what a change changed, as `brush: Horsepower 80.0 to 140.0` for a selection and `bins: 25` for a variable that a widget set, for a host that shows the state apart from the chart, as a debugger's panes do. The live charts of a view share the clauses of their selections and the values of their variables: a change that one chart reports goes to the others, and to a chart that builds later, so the copies of a widget in two charts show one value.

## The chart's events

`ResultView::capture_events` and `ColumnView::capture_events` start and stop the capture of the events of the live charts of a view, which a host starts while a query of its document reads `avenger.events`. While the capture is on, each live chart gives the rows of its events, as `ChartAppState::take_events` of avenger-chart-app describes them, the chart of a table's cell too. Once in each `show`, the view gives the callback of `set_on_events` one frame of the rows that its charts captured since the `show` before, in the order of their charts, as a batch of `avenger_chart::events`. A `show` without a row gives no frame. The host appends the frame to the log of its document, as `ChartGraph::push` of avenger-query-graph does, and shows the result of the run that follows with `Layout::Hold`.

## What a host gives

The charts of a view share what `Shared` holds: eframe's wgpu `RenderState`, whose device draws the charts into egui textures, an `Exec`, the runtime of the charts' apps and of the cells' background evaluations, natively on a multithreaded tokio runtime and on the web on the page's thread, the cascade and the reader's preferences, the label engine, and `Images`, the caches of the charts' images.

`Surface` gives the charts the background of egui's panels, so that a chart and the panel around it are one surface, and the color scheme of egui's visuals, with the preferences and the cascade of both from avenger-sql-project's `charts` module. `Images::new` takes the `ImageCacheOptions` of the host, so that each host fetches with its own User-Agent and keeps its own disk cache. `StaticChart` is the chart of a table cell, which evaluates without an app at any size.

The host keeps what belongs to it: running the chart script, its project, its tabs, and its controls, such as a switch of `interactive` or of the color scheme.
