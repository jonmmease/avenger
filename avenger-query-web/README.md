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

- `createRuntime({ glue, wasm, worker, views, fonts, onError })` accepts optional URLs for the matching assets and an ordered list of font URLs in place of the bundled faces. Explicit URLs resolve against the document. Wasm and font URLs ending in `.gz` contain gzip data. The worker must be on the page's origin and allowed by `worker-src`. The page shares one drawing library and font registry per glue module.
- `runtime.openGraph(source, { javascript, wasm } = {})` accepts a URL, a URL string, a `Uint8Array` or an `ArrayBuffer`. Each call opens a separate graph and resolves after the initial run. The caller retains its bytes. A failed open rejects the promise. After opening, `onError({ graph, phase, message, recoverable })` identifies the affected graph. A fatal worker failure stops every graph in that runtime.
- `graph.createView(canvas, options)` also accepts [ChartView options](../avenger-chart-web/README.md), including `onChange`, `onFocus` and `onEvents`. Reports default to `"every"`. The returned handle exposes the underlying ChartView as `handle.view`. Call `handle.close()` to detach and free it. Call `graph.close()` to close all its views and release its session, or `runtime.close()` to close all graphs and terminate the worker.
- For a custom renderer, `graph.onUpdate(({ output, bytes, state }) => …)` delivers a copy of each current output immediately, then each changed output. Apply the optional SQL selection `state` even if the chart bytes stayed the same. A missing chart has `bytes === null`. Call the returned function to unsubscribe. Submit inputs with `graph.change(bytes, viewId)` (use a stable ID per view), `graph.focus(viewId, bytes)` (omit bytes to clear focus) and `graph.push(frame)` for a single event frame when `graph.readsEvents` is true. Use integer IDs from 0 through 2³¹ − 1. These calls enqueue work and the worker batches pending inputs. Calling `change` directly updates the queries only. Managed views also share local brush and widget state when a reader interacts with them.

The [chart element](../avenger-chart-web/README.md#graphs-in-a-worker) and `createRuntime` share the worker protocol and view management. The worker owns the graph and runs its queries. The page handles input and draws each view. The Wasm bindings used by the worker are internal.

### Trusted JavaScript

Pass the published bindings when opening a graph that calls trusted JavaScript. One runtime can open graphs with different functions and graphs without JavaScript.

```js
const runtime = await createRuntime();
const flights = await runtime.openGraph("./flights.graph");
const soccer = await runtime.openGraph("./soccer.graph", { javascript: soccerFunctions });
const pool = await runtime.openGraph("./pool.graph", { javascript: poolFunctions });
```

Each `javascript` object supplies a `bridge` URL and a `functions` object keyed by definition ID. Each entry contains the module `url`, `definition` and `signature`. Serve the bridge and functions from the page’s origin with a JavaScript MIME type. The graph must reference exactly the supplied function IDs. It cannot supply module URLs.

The worker binds the functions for each graph and releases those bindings when the graph closes. Graphs that import the same module URL share its module-level state until the runtime closes.

The worker waits for module setup, including top-level `await`, before it opens a graph. Set `javascriptOpenTimeout` in `createRuntime` to limit the time to open a JavaScript graph (default 60000 ms). Graphs that also use Wasm use `wasmOpenTimeout` for the entire open operation. If the deadline expires, the page stops the shared worker. Create another runtime to reopen the graphs.

Only publish code you trust, including its dependencies. Functions run with the worker’s access to the site and network. A function that never returns can stall all queries in that runtime.

### Wasm functions

A graph can use Wasm, JavaScript or both. Pass the bindings for that graph when you open it. For example, given the configuration published with a Quarto report and a graph filename `name`,

```js
const runtime = await createRuntime({ ...config, onError: console.error });
const url = new URL(name, new URL(config.graphs, document.baseURI));
const graph = await runtime.openGraph(url, config.graphBindings[name]);
```

`createRuntime({ wasm })` selects the query library binary. The separate `openGraph(url, { wasm })` option supplies guest functions. Its `functions` object maps each required definition ID to `{ url, definition }`. The host supplies the definitions and same-origin URLs. Serve `.wasm.gz` files as gzip bytes or with `Content-Encoding: gzip`. The worker verifies the uncompressed bytes against each definition before compiling them. It can share compiled code across graphs. Instances belong to one registration.

Publish trusted code only. A failed guest call ends the affected graph. A synchronous infinite loop can block the entire worker. The page terminates it after the deadline (`wasmStepTimeout` in milliseconds, default 30000). All graphs in that runtime then stop. Recreate the runtime and reopen the graphs to recover.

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
