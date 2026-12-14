# avenger-query-web

A WebAssembly library that runs a document's queries in a page, so its avenger charts follow the reader's selections and widgets without a server. A host, such as `avenger render` or avenger-cli's Quarto engine, bakes the graph of a document's charts with avenger-query-graph and writes its file: the plans of the charts that read a selection or a variable that a widget sets, the tables that those plans scan, and each chart's rows before anything changes. The page reads the file and runs the plans again when the reader changes a selection or moves a widget, so a chart that a brush filters with `WHERE brush` takes its new rows, and so does a chart that a slider bins with `bin(x, maxbins => bins)`. A file of a document that reads the events of its charts holds the plans that read them, and the page gives the graph the events of its views, so a chart that reads the latest click takes its new rows after a click.

The library holds avenger-chart-web's library, whose exports its module holds too, the chart graph that runs the file, and DataFusion's optimizer, planner, and execution, without SQL or readers of files. A run in a page binds the selections' states and the values of the variables, optimizes, plans, and keeps results as a native run of a query graph does. A call of a mark or a widget that reads a variable travels as the declaration of its function, which the page binds after the run bound the variable, as the session of the script does.

The re-exported `ChartView.create` accepts `imageBaseUrl`. Give it a directory URL for the image paths that the graph can produce. Serve all the files a selection or widget can reveal. Each view keeps its own base when the graph supplies new chart bytes. See [image paths](../avenger-chart-web/README.md#image-paths).

## Display a graph

Serve the [build output](#build) on the page's origin. Give each canvas a CSS width and height. The runtime loads the library and fonts relative to its own module. The first graph starts a module worker. Queries run there while the page handles input and draws.

```js
import { createRuntime } from "./pkg/avenger-query.js";

const runtime = await createRuntime();
const graph = await runtime.openGraph("/graphs/flights.graph");
const view = await graph.createView(document.querySelector("#chart"));
```

For linked charts, open the graph once. Each view takes a zero-based output, which defaults to 0. For example, add a second canvas with `await graph.createView(otherCanvas, { output: 1 })`. The views share local selections and widget values immediately. For selections written by SQL, the worker merges each gesture with the SQL clauses and returns the accepted state. The runtime forwards changes, focus and event frames, schedules ticks and updates views when the worker replies.

- `createRuntime({ glue, wasm, worker, fonts, onError })` accepts optional URLs for the matching assets and an ordered list of font URLs in place of the bundled faces. Explicit URLs resolve against the document. Wasm and font URLs ending in `.gz` contain gzip data. The worker must be on the page's origin and allowed by `worker-src`. The page shares one drawing library and font registry per glue module.
- `runtime.openGraph(source)` accepts a URL, a URL string, a `Uint8Array` or an `ArrayBuffer`. Each call opens a separate graph and resolves after the initial run. The caller retains its bytes. A failed open rejects the promise. After opening, `onError({ graph, phase, message, recoverable })` identifies the affected graph. A fatal worker failure stops every graph in that runtime.
- `graph.createView(canvas, options)` also accepts [ChartView options](../avenger-chart-web/README.md), including `onChange`, `onFocus` and `onEvents`. Reports default to `"every"`. The returned handle exposes the underlying ChartView as `handle.view`. Call `handle.close()` to detach and free it. Call `graph.close()` to close all its views and release its session, or `runtime.close()` to close all graphs and terminate the worker.
- For a custom renderer, `graph.onUpdate(({ output, bytes, state }) => …)` delivers a copy of each current output immediately, then each changed output. Apply the optional SQL selection `state` even if the chart bytes stayed the same. A missing chart has `bytes === null`. Call the returned function to unsubscribe. Submit inputs with `graph.change(bytes, viewId)` (use a stable ID per view), `graph.focus(viewId, bytes)` (omit bytes to clear focus) and `graph.push(frame)` for a single event frame when `graph.readsEvents` is true. Use integer IDs from 0 through 2³¹ − 1. These calls enqueue work and the worker batches pending inputs. Calling `change` directly updates the queries only. Managed views also share local brush and widget state when a reader interacts with them.

## Direct WebAssembly API

The [chart element](../avenger-chart-web/README.md#graphs-in-a-worker) owns a worker for the document's graphs. It shares the compiled module with the page and instantiates it separately in the worker. The direct `ChartGraph` API below runs on the calling thread, including the work inside its promises. A host using this API directly manages its own scheduling and lifetime.

```js
import init, { ChartGraph, ChartView, addFonts } from "./pkg/avenger_query_web.js";

await init();
const graph = new ChartGraph(bytes); // the file of a baked graph
const charts = await graph.run(); // each chart's bytes, or null
const view = await ChartView.create(canvas, charts[0], {
  onChange: async (change) => {
    if (graph.change(change.bytes, 1)) await refresh();
  },
  // The selection that is about to move: the graph aggregates its rows into cells once.
  onFocus: async (focus) => {
    if (graph.focus(1, focus.bytes)) await graph.warm();
  },
  // The events of the view, for a graph whose queries read them.
  onEvents: graph.readsEvents
    ? async (frame) => {
        if (await graph.push([frame])) await refresh();
      }
    : undefined,
  reports: "every",
});
if (charts.state) view.setState(charts.state);

async function refresh() {
  const next = await graph.run();
  if (!next) return;
  if (next[0]) view.setChart(next[0]);
  if (next.state) view.setState(next.state);
}
```

- `new ChartGraph(bytes)` reads a document's file, as avenger-cli's Quarto engine writes it. It throws for bytes of no file, or of a file whose plans name a function or a node that the library lacks.
- `reads` gives the names of the selections that the graph's queries read, and `variableReads` the names of the variables that they read, directly or through a value that the document computes from them, as a `SET` does.
- `change(bytes, viewId)` takes the selections and the variables of a view's change message and returns whether the graph reads one of them. A change that sets only a variable that no query reads returns false, so the page does not run the graph for it. A change holds one value for each variable that it sets, and the call fails for another count, as a window of `avenger view` does.
- `focus(view, bytes)` takes the focus of a view, the bytes that its `onFocus` gives, with a number that the page gives the view: the selection that is about to move there, where the pointer rests or presses, or none. The graph holds the latest focus and runs with it, and only the view that holds it clears it, so the report that the pointer left one view does not clear the focus of the view that it entered. `undefined` in place of the bytes clears the focus of a view that went away. The call returns whether the latest focus is new and the graph reads its selection. The page calls `warm()` to aggregate the rows that the queries filter by the selection into cells, by the cells of a box or by the keys of a point selection, without replacing the chart. Each run with the focus reads those cells and not the rows, for the charts that the cells answer, as avenger-query-graph's README describes. A change writes a box by its ends alone, and the graph gives the box its cells again from the grid of the focus, and keeps them when the pointer leaves, so the runs with a focus and the runs without one select the same rows.
- `readsEvents` tells whether a query of the graph reads the events of the document. A page then creates its views with `onEvents`, which starts the capture of their events.
- `push(frames)` appends the rows of frames of events, each the bytes that a view's `onEvents` gives, to the log of the document's events, in the order of the array, and resolves to whether a table that the graph's queries read changed, so the page runs the graph only then. The graph's queries take the rows of one push once, so a page that holds several frames gives them in one call, as the element does: the result is the result of a push of each frame, and the queries run once in place of once for each frame. The file holds no event, so the log starts without one. The pushes apply in the order of their calls. A page waits for a push before it runs the graph, and starts no push while a run is in progress, as the element does. The call rejects for bytes of no frame, and then appends none of its frames, and for a graph that reads no event.
- `ticksEachFrame` and `nextTick` tell when the graph next wants a tick of the document's statements on a schedule, each a `SET` or a `CREATE TABLE` with `OPTIONS (every = ...)`. `ticksEachFrame` is true for a graph with a statement of each frame, a statement with the option `enabled`, or a period of an expression that waits for a number, which a page ticks at each of its frames. Otherwise `nextTick` is the time where the earliest period ends, in milliseconds on the clock of the times of `tick`, which is 0 before the first tick, and a page ticks the graph at that time, as the element does. `nextTick` is `undefined` for a graph that wants a tick at each frame, and for one without such a statement. A page asks again after each tick.
- `tick(at)` takes the time of the page, in milliseconds on a clock that does not go back, as `performance.now()` is, and runs the statements that are due at that time, in the order of the document, each with the values of that time: each enabled statement of each frame, and each enabled statement whose period of milliseconds ended. The graph keeps the times of the periods, and computes the conditions and the periods of expressions at the places of their statements. It resolves to whether a statement gave its variable another value or its table other rows, so the page runs the graph only then. The first run or the first tick of a graph runs each statement of each frame and each statement with `immediate`, a statement of a period without it first runs when its first period ends, and a run for another reason runs none. A page gives the graph the frames of events that it holds before a tick, waits for a tick before the next one, and starts no tick while a run is in progress, as the element does.
- `writes` lists the SQL-written selections. For these selections, pass each gesture to `change(bytes, viewId)` and share the accepted state with all views. Give each view a stable numeric ID.
- `run()` resolves to an array with each chart's bytes or `null` for a missing chart. Its optional `state` is a change message for `view.setState`, including clears. Apply it even when the chart bytes stay the same. A superseded run resolves to `null`. When serializing runs, retry with the latest inputs before advancing the next tick. Use `warm()` after a focus change to prepare cells without publishing a new result.
- `ChartView`, `addFonts`, and the element are avenger-chart-web's.

The `<avenger-chart>` element of avenger-chart-web draws an element with a `graph` attribute from its graph when the page loads this library, through `start`'s `glue` and `wasm`, `avenger_query_web.js` and `avenger_query_web_bg.wasm`, as avenger-chart-web's README describes.

## Build

```bash
avenger-chart-web/scripts/build.sh avenger-query-web [OUT_DIR] speed
```

The CLI builds this library with the `release-perf` Rust profile because interactive charts can run queries on every frame. See [the web build instructions](../avenger-chart-web/README.md#build) for the wasm-opt settings.

## Tests

The tests of the library load the files of the baked graphs of real charts and run them, for a brush and for a value of the variable of a widget, natively and in a browser:

```bash
cargo test --release -p avenger-query-web
```

```bash
wasm-pack test --release --headless --chrome avenger-query-web
```

## The module

Over avenger-chart-web's module, it holds DataFusion's logical plans with their decoder, optimizer, and planner, the operators and the functions that the plans of charts reach, the query graph, the functions of avenger's marks and compositions, and the functions of avenger-sql's library and the transforms, which a page builds from their names and state.
