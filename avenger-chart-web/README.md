# avenger-chart-web

A WebAssembly library that renders avenger chart messages in HTML canvases. A server builds a chart, such as with the builders of `avenger-chart` or a script of avenger-sql, and sends the bytes of its message. A page draws the chart with the tools that the chart declares, such as navigation and tooltips. The library holds no DataFusion, no SQL, and no fonts, and draws through the browser's WebGPU. Its `<avenger-chart>` element, plain JavaScript in `element/`, loads it once for a page and draws each chart when it is within one screen of the screen. avenger-query-web builds on this library and runs a document's queries in the page, so its charts follow the reader's selections without a server.

## Build

```bash
avenger-chart-web/scripts/build.sh [CRATE] [OUT_DIR] [OPTIMIZE]
```

The script uses wasm-pack to build `CRATE` (default `avenger-chart-web`) into `OUT_DIR` (default `pkg/` in the crate). It reports the raw, gzip and Brotli sizes of the Wasm module and its JavaScript glue. On macOS, the script uses Homebrew's LLVM for C dependencies when available.

`OPTIMIZE` selects the Rust profile. The default, `size`, uses `release-size`. The CLI uses `speed` (`release-perf`) for `avenger-query-web` because interactive charts can run queries on every frame.

Both profiles and the SQL worker build use [Binaryen 134.a](https://github.com/WebAssembly/binaryen/releases/tag/version_134.a). Extract the release for your platform and set `WASM_OPT` to the path of its `bin/wasm-opt` executable. With no override, `scripts/optimize.sh` looks in `${XDG_CACHE_HOME:-$HOME/.cache}/avenger/binaryen/version_134.a/bin` and then on `PATH`. Run `avenger-chart-web/scripts/optimize.sh --check` to verify the version.

The first pass limits single-caller inlining to reduce peak memory while the browser compiles the module. The second merges similar functions. Binaryen 134.a uses tail calls for the resulting wrappers when enabled, which keeps deeply nested query plans such as playback within WebKit’s call stack. The script lists the supported features explicitly because `--all-features` also enables compact imports. When upgrading Binaryen, check WebKit playback, browser memory and frame rate.

## The element

`element/avenger-chart.js` is an ES module with no build step. A page calls `start(config)` once, which loads the library, adds the fonts, and defines `<avenger-chart>`:

```js
import { start } from "./avenger-chart.js";

start({
  glue: "./lib/avenger_chart_web.js",
  wasm: "./lib/avenger_chart_web_bg.wasm",
  fonts: ["./fonts/Lato-Bold.ttf", "./fonts/Lato-Light.ttf" /* …the faces of avenger-fonts, in order */],
  styles: { entry: "chart.css", files: { "chart.css": "mark { opacity: 0.8; }" } },
  colorSchemes: ["light", "dark"],
});
```

```html
<avenger-chart width="640" height="400">
  <script type="application/vnd.avenger.chart+base64">…the chart's bytes…</script>
</avenger-chart>
```

- `wasm` and the font files load as they are, or as gzip when a URL ends in `.gz`, which the page decompresses with `DecompressionStream` while the module compiles.
- An element holds its chart's bytes as base64 in its inner script, and its size in CSS pixels in `width` and `height`. In a narrower container it takes the width it gets, and the chart lays out again at that width. With the attribute `out-width`, the element takes the size that its container gives it: its width is a percentage of the width of its container, as `out-width="100%"`, or a length in CSS pixels, as `out-width="480"`, and its height is the height that its chart needs at that width. A plot without a size keeps the height of its styles, a plot that keeps its aspect grows with its width, and a wrap stands its panels in more rows in a narrower element. In a card of a Quarto dashboard that fills, the element takes the width and the height of the card, with or without `out-width`, and the height of its `height` where the card has no height of its own, as in a narrow window that stands the cards in a column. The attribute `fixed` names the dimensions that the element keeps at its `width` and its `height` in every container, as `fixed="height"`. Without `out-width`, a chart of widgets alone still takes the height that its widgets need at the element's width, whatever its `height`. A chart that needs more width than the element has, as a plot of a fixed width does on a narrow page, draws in a canvas of the width that it needs, and the element scrolls sideways.
- An element creates its view when it is within one screen of the screen, so its chart has drawn when the reader arrives, and frees it when it is farther than a screen and a half. Without a view, the element keeps the room of its chart, empty: the height of its `height`, or the height that its last view laid the chart out at. So does an element whose view cannot draw, as in a browser without WebGPU, with a warning in the console. The element draws nothing but its canvas, so a page that wants an image of the chart for those readers writes one itself.
- `start` defines the element once the library loads. Until then the element takes the room that the page's styles give it, so a page that loads the library late writes `style="display: block; height: 400px"` on the element, with the height of its `height`.
- In a revealjs deck, which lays every slide out in one place, only the charts of the present slide hold views, and a change of slide creates and frees them. A pointer on a slide that revealjs scales lands in the canvas's own pixels.
- With one color scheme, a chart draws in it on its background. With two, a chart draws on a transparent canvas and follows the `quarto-light` and `quarto-dark` classes of `body`, as the light and dark themes of Quarto switch.
- For a graph, set `graph` to the file name relative to the `graphs` URL and `output` to the zero-based output index. Use the glue and Wasm from `avenger-query-web`. The smaller chart library warns once and leaves graph elements blank. A graph element reports every change unless its `reports` attribute says otherwise. A tool can throttle these reports during a gesture.
- Serve `avenger-views.js` from [the element directory](element/) beside the element for linked views. Elements with their own bytes share their selections and their variables without a graph when they name one `group`: a change of one element's selections restyles the others of its group, and a widget moves its copies there, with either library.
- Once the element is defined (`await customElements.whenDefined("avenger-chart")`), it fires an `avenger-change` event, which bubbles, for each change by the reader, whose `detail` is the view's change, and an `avenger-focus` event for each focus of its view, whose `detail` is the view's focus. Its `reports` attribute picks the changes: `settled`, by default, or `every`, as the view's option names them. `setChart(bytes, options)`, `setState(bytes, parts)`, `setMode(name, on)`, `clearSelection(name)`, `resetViews()`, and `refitLayout()` update it in place, at once or when its next view appears, and `state(parts)` gives the bytes of its state. As its view leaves, the element saves the view's state, its selections, its modes, and its views, and its next view applies it, then the calls since, in order, so a brush survives a scroll away and back.

## Graphs in a worker

Serve `avenger-views.js`, `avenger-query.js` and `avenger-query-worker.js` from the [query build](../avenger-query-web/README.md#build) beside `avenger-chart.js` on the page's origin. To serve the query runtime elsewhere, pass its `runtime` URL to `start`. The views and worker modules load beside the runtime and inherit its version query. Set `worker` to override the worker URL. Permit module workers in the page's content security policy (for example `worker-src 'self'`) and allow the worker to load the matching glue and instantiate WebAssembly. A page of inline charts needs no worker.

The page downloads and compiles the combined module once. The first graph starts one dedicated worker with its own Wasm instance. Each distinct resolved graph URL has one session for the life of the document, including while its views are off screen. The page shares selections and widget values locally, captures events and keeps drawing while queries run. Chart decoding, layout, fonts, images and WebGPU still use the page thread.

The worker takes turns between ready graphs. Each pass applies pending changes and focus updates in order. A new focus can warm the selection's aggregation without replacing any chart. For frame schedules, a task after rendering signals a tick. Multiple signals during a slow query count as one. The next pass pushes the waiting event frames together, ticks once using the page clock and runs the queries if needed. Periodic schedules use a timer. The page applies changed chart bytes as soon as they arrive, preserving the local brush and navigation. A slow query can delay updates to other graphs.

Listen for the bubbling `avenger-graph-error` event on affected elements. Its `detail` contains `graph` (the HTTP path), `phase`, `message` and `recoverable`. A recoverable query failure can be corrected by later input. A failed graph keeps its last drawing or its reserved space. A blocked or crashed worker affects all graphs. The page never runs their queries as a fallback. Reload to restart a failed session or a hung worker.

## The library

```js
import init, { ChartView, addFonts } from "./pkg/avenger_chart_web.js";

await init();
addFonts(latoBold); // each face of avenger-fonts, in order, as bytes
const view = await ChartView.create(canvas, bytes, {
  styles,
  colorScheme: "dark",
  transparent: true,
  onChange: (change) => send(change.bytes), // { bytes, selections, variables, modes, settled }
  reports: "settled",
  freeHeight: true, // the chart lays out at the canvas's width, at the height that it needs
  onLayout: ({ height, minWidth }) => {
    if (height !== undefined) canvas.style.height = `${height}px`;
    canvas.style.width = minWidth === undefined ? "100%" : `max(100%, ${Math.ceil(minWidth)}px)`;
  },
});
view.setChart(newBytes, { fit: "keep" });
view.setState(saved); // a whole state, such as from view.state()
other.setState(change.bytes, { modes: false, views: false }); // a change's selections and variables
view.setMode("pan", true);
view.clearSelection("brush");
view.resetViews();
view.setColorScheme("light");
const diagnostics = view.setStyles(newStyles);
view.free();
```

- `addFonts(bytes)` registers the faces of a font file for the views made after it.
- `ChartView.create(canvas, bytes, options)` decodes the chart message, builds its app at the canvas's CSS size and the display's pixel ratio, and draws it. It rejects with the decoder's error for an invalid message, which includes a message of another format version, and with an error that says so in a browser without WebGPU. `options` gives the project's `styles`, the `colorScheme`, light by default, whether the view is `transparent`, and `wheel`.
- `setChart(bytes, options)` replaces the chart. By default it fits each scale to the new rows, keeps the views of the scales and the selections where the new chart has the same structure, and holds the layout. `options` says otherwise: `fit` is `"refit"`, `"keep"`, or `"extend"`, `views` is `"keep"` or `"drop"`, `selections` is `"keep"` or `"reset"`, and `layout` is `"hold"` or `"refit"`. It throws the decoder's error for an invalid message.
- The view holds its layout, so its plots stay still while the content around them changes: each strip around the plots, such as the labels of an axis or a legend, keeps at least the largest size that it took, during a pan or a zoom and across the charts of `setChart`. The layout refits, so each strip takes the size of its content, when the canvas changes its size, when the style inputs change, when a double click returns the last plot home, at `setChart` with `layout: "refit"`, which a page passes for a new version of a chart, and at `refitLayout()`.
- `onChange` hears each change of the chart by its reader, after the view applies it: `bytes`, a change message of avenger-chart's format, which a Rust server reads with `ChangeMessage`, the names of the `selections` that it wrote, the names of the `variables` that a widget set, whose values the bytes hold, the `modes` that are on when it holds them, and whether it `settled`. `reports: "settled"` reports only the changes when a gesture ends, with the selections that the gesture wrote and the variables that it set before it.
- `onFocus` hears the focus of the chart, `{ bytes, selection }`: the selection that is about to move, where the pointer rests for 150 ms or presses on a plot whose box selects cells or that has a point selection, and no selection, with a `selection` of `null`, when the pointer rests elsewhere or leaves. A press holds its focus until its release. `bytes` is a focus message of avenger-chart's format, which a Rust host reads with `FocusMessage`, and which a graph of avenger-query-web takes, so that the graph answers the moves of the selection from cells.
- When updating to the runtime with `wheel_x` and `wheel_y`, rebuild pages and their baked graphs together. The event log checks the names, order and types of the frame columns against the schema in the graph. A wildcard query over the events now includes two more columns after `py`.
- `onEvents` hears the events of the chart, and starts their capture: after each input of the canvas, one frame of the rows that the chart captured, as the bytes of an Arrow IPC stream of one batch with the columns of `avenger_chart::events`. Successive moves of the pointer that wait for the view are one move. An input without a row gives no frame, and a view without the option captures nothing. A graph of avenger-query-web takes the frames with `push`. The view calls `onEvents` before the `onFocus` and the `onChange` of the same input. The module `events` writes the bytes natively, for the tests of a host.
- `freeHeight: true` leaves the height of the canvas free: the chart lays out at the width of the canvas and at the height that it needs at that width, whatever the height of the canvas. By default, the chart lays out at the width and the height of the canvas.
- `onLayout` hears what the layout of the chart asks of its canvas, `{ width, height, minWidth }` in CSS pixels, when the view first lays the chart out and whenever the layout changes. The view calls it just before the first frame of the layout draws, and draws that frame at the size that the canvas has after the call, so a page that sizes the canvas in the callback shows each layout once, at its own size. A resize that asks nothing new of the page, the same height and the same `minWidth`, draws at once, before the browser paints the canvas at its new size, so a chart does not show its last frame stretched while its page resizes. The drawing buffer has the device pixels of the canvas's content box, where the browser reports them to a resize observer, so a canvas at a fraction of a pixel shows its frame pixel for pixel. `width` and `height` are the width of the canvas and the height that the chart needs at it, whatever the height of the canvas, such as after a resize that stands the panels of a wrap in more rows, or puts the items of a check box list in a column, so that a page can give the canvas that height. With `freeHeight`, it hears them for every chart. Without it, it hears them for a chart of widgets alone, and they are absent for a chart with a plot, which takes the height of its canvas. `minWidth` is the smallest width at which the chart lays out inside its canvas, while the canvas is narrower than it or within a few pixels of it, as for a plot of a fixed width on a narrow page. A page gives the canvas at least that width, in a container that scrolls sideways. It is absent while the chart fits with room.
- `state(parts)` gives the bytes of a change message of the chart's state: every selection's clauses, every variable's value, the modes that are on, and the domain of each scale that a pan or a zoom moved, or the parts that `parts` keeps, `{ selections, variables, modes, views }`, each `true` by default.
- `setState(bytes, parts)` applies a change message, such as `state()` or an `onChange` change, or the parts of it that `parts` names: `selections` is `true`, `false`, or the names of the selections to apply, `variables` is `true`, `false`, or the names of the variables to apply, and `modes` and `views` are `true` or `false`, all `true` by default. A selection that the message holds takes its clauses, with the resolution that this chart gives it, and one without clauses clears. A variable that it holds takes its value, when the value has the type of the variable. Its modes, when it holds them, turn on and turn off the chart's other toggles. A scale whose domain it holds shows the domain, as a pan or a zoom leaves it. What the message does not hold stays as it is, and the selections, the variables, the modes, and the scales that this chart does not declare are left out, so a page can pass one chart's brush to another.
- `setMode(name, on)` turns a mode on or off, as a mode widget does, `clearSelection(name)` clears a selection, `resetViews()` returns every scale to its fit, and `refitLayout()` refits the layout.
- `setColorScheme(scheme)` draws the chart for a reader who prefers `"light"` or `"dark"`: its background, and the rules of its stylesheets' `prefers-color-scheme` conditions.
- `free()` removes the view's listeners and its resize observer, and frees its GPU resources. A page frees the views that it no longer shows.
- The views of a page share one WebGPU device, so their pipelines compile once, and one label engine, with GoogleSQL's number and date formats, whose syntaxes the charts of avenger-sql name.

## Image paths

Pass `{ imageBaseUrl: "../assets/photos/" }` to `ChartView.create(canvas, bytes, options)` or include `imageBaseUrl` in the options to `start`. An individual element can override the page setting with `<avenger-chart image-base-url="other/photos/">`. Each view resolves its directory against the document base URI when created. A final slash is optional. The directory applies to later charts installed in the same view, including changes from a graph.

With a base, `logos/a #1%.png` names a file under that directory. Use literal filenames in the chart. The cache encodes each segment for the request. With a base, local paths must stay inside the image directory and name PNG, JPG, JPEG or SVG files. Absolute paths and `file:` URLs are invalid. HTTP(S) URLs, including tile requests, and inline `data:` images keep their usual meaning. Without a base the browser resolves requests as usual. Serve the files at URLs the page can fetch. A disk path on the author's machine gives a browser no access to that file.

## Styles

The `styles` option and `setStyles(styles)` style the chart with a project's stylesheets: `{ entry, files }`, the path of the entry stylesheet and the text of each stylesheet by its path relative to the project's root. The entry stylesheet imports the others by paths relative to itself, as the stylesheets of an avenger-sql project do, and the `std:` stylesheets. The base stylesheet, `std:base.css`, comes first, and the project's stylesheets after it, so their rules win over the base rules. The chart's own style fields win over both, as inline styles do.

The view builds its cascade with `avenger_style::chart_cascade`, as the CLI builds the cascade of its images. Each stylesheet reads the color scheme's background, `#ffffff` or `#1e1e1e`, as its `env(background)`, which the base stylesheet mixes into the colors of guide lines. A transparent view adds `chart { background: transparent; }` after the base stylesheet, so the chart's own background is the page's, unless the project's stylesheets set one. As in CSS, a rule or a declaration that does not parse is skipped, and the others apply. `view.diagnostics` and `setStyles` give the diagnostics of the project's stylesheets: objects with `severity`, `message`, `file`, `line`, and `column`. `setStyles(null)` returns to the base stylesheet. A restyle keeps the chart's views and selections.

## Input

- A canvas defaults to `tabindex="0"`. Set the attribute explicitly to override it. Tab enters at the first eligible component, tool or widget. Shift+Tab enters at the last. If the browser omits the previous element, keyboard entry starts at the first stop. The next Tab past either end leaves the chart. With no stops the canvas can still receive script keys and the page keeps normal scrolling. Escape cancels an interaction or reverts an edit and keeps keyboard focus on the canvas.
- The `wheel` option is `"focus"` by default: wheel events reach the chart only while its canvas has the focus, so a page scrolls past a chart that the user has not picked. `"always"` sends every wheel event over the canvas to the chart, for a page that does not scroll.
- On touch, one finger scrolls the page, and a tap moves the cursor to its point and clicks there, so tooltips and selections work. Two fingers pan and zoom the chart: the movement of their midpoint is a drag, and the change of their distance is wheel steps at the midpoint. The canvas takes `touch-action: pan-x pan-y`.
- The canvas keeps the pointer during a drag that leaves it, and shows no context menu.

## Fonts

The module embeds no fonts, so the page adds them: the faces that `avenger-fonts` bundles first, in the order of `avenger_fonts::FACES` (Lato Bold and Light before Regular, so that weight ties resolve as CSS resolves them), then its own. Labels name Lato by `sans-serif`, DejaVu Sans Mono by `monospace`, and Lete Sans Math in math, so a chart draws its text as native rendering does. The host that serves the page, such as the gallery's build step, writes the faces from its own copy of `avenger-fonts`, and the fonts keep its licenses. A page's own fonts are TrueType, OpenType, or collection files, such as a Google font by the URL of its full file, which the `google/fonts` repository holds and jsDelivr serves with CORS headers.

## The packages

Three crates build WebAssembly packages, each over the one before it, whose module holds the exports of the ones before it too:

| Package | Input | Adds |
|---|---|---|
| avenger-chart-web | a chart's message | the renderer and the `<avenger-chart>` element |
| avenger-query-web | the file of a document's baked graph, which the Quarto engine writes | `createRuntime`, which runs a document's queries for the reader's selections and widgets |
| avenger-sql-web | a project's files | `SqlProject`, which builds charts from avenger-sql, with the features of an editor |

## The module

The module holds Arrow's compute kernels, the chart evaluator, the label engine, and wgpu's WebGPU interface. It does not hold `wgpu-core` or `naga`, which only WebGL needs, or the fonts.

## Known limitations

- Tooltips draw inside the canvas, so a tooltip near an edge of a small chart is clipped.
- A view fetches the raster tiles of a geo plot and the images of image marks with the browser's `fetch`, so a server of them must allow requests from the page's origin. An image that does not load draws its placeholder.
- A page reads a change's selections and variables only as bytes: the values of their clauses and of the variables need a server, or a decoder that the library does not export yet. A page cannot hear tooltip contents.

### Dropdowns

A focused dropdown uses the canvas as a select-only combobox. Its listbox sits beside the canvas in the same DOM tree and adds no Tab stop. The list reports the positions of visible options in the full set and retains the keyboard candidate during scrolling. Enter and Space confirm a choice. Escape, blur and Tab cancel a preview. Dragging with one finger inside the list scrolls it. A drag that starts outside keeps normal page scrolling.

The native viewer supports keyboard and pointer interaction. Platform screen reader integration remains separate work.
