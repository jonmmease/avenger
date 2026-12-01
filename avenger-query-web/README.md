# avenger-query-web

A WebAssembly library that runs a document's queries in a page, so its avenger charts follow the reader's selections and widgets without a server. A host, such as `avenger render` or avenger-cli's Quarto engine, bakes the graph of a document's charts with avenger-query-graph and writes its file: the plans of the charts that read a selection or a variable that a widget sets, the tables that those plans scan, and each chart's rows before anything changes. The page reads the file and runs the plans again when the reader changes a selection or moves a widget, so a chart that a brush filters with `WHERE brush` takes its new rows, and so does a chart that a slider bins with `bin(x, maxbins => bins)`.

The library holds avenger-chart-web's library, whose exports its module holds too, the chart graph that runs the file, and DataFusion's optimizer, planner, and execution, without SQL or readers of files. A run in a page binds the selections' states and the values of the variables, optimizes, plans, and keeps results as a native run of a query graph does. A call of a mark or a widget that reads a variable travels as the declaration of its function, which the page binds after the run bound the variable, as the session of the script does.

## The library

```js
import init, { ChartGraph, ChartView, addFonts } from "./pkg/avenger_query_web.js";

await init();
const graph = new ChartGraph(bytes); // the file of a baked graph
const charts = await graph.run(); // each chart's bytes, or null
const view = await ChartView.create(canvas, charts[0], {
  onChange: async (change) => {
    if (graph.change(change.bytes)) redraw(await graph.run());
  },
  reports: "every",
});
```

- `new ChartGraph(bytes)` reads a document's file, as avenger-cli's Quarto engine writes it. It throws for bytes of no file, or of a file whose plans name a function or a node that the library lacks.
- `reads` gives the names of the selections that the graph's queries read, and `variableReads` the names of the variables that they read, directly or through a value that the document computes from them, as a `SET` does.
- `change(bytes)` takes the selections and the variables of a view's change message and returns whether the graph reads one of them. A change that sets only a variable that no query reads returns false, so the page does not run the graph for it. A change holds one value for each variable that it sets, and the call fails for another count, as a window of `avenger view` does.
- `run()` resolves to each chart's bytes, or `null`, for the clauses and the values that it took. The first run computes nothing, since the file holds each chart's rows for empty selections and the first values of the variables. A value of another type than its variable is no value of a run, which takes the first value of the variable in its place and does not fail.
- `ChartView`, `addFonts`, and the element are avenger-chart-web's.

The `<avenger-chart>` element of avenger-chart-web draws an element with a `graph` attribute from its graph when the page loads this library, through `start`'s `glue` and `wasm`, `avenger_query_web.js` and `avenger_query_web_bg.wasm`, as avenger-chart-web's README describes.

## Build

```bash
avenger-chart-web/scripts/build.sh avenger-query-web [OUT_DIR]
```

## Tests

The tests of the library load the files of the baked graphs of real charts and run them, for a brush and for a value of the variable of a widget, natively and in a browser:

```bash
cargo test --release -p avenger-query-web
```

```bash
wasm-pack test --release --headless --chrome avenger-query-web
```

## Sizes

The build of the Quarto runtime measured these sizes on 2026-11-27, with avenger-sql's library and transforms:

| File | Raw | gzip | Brotli |
|---|---|---|---|
| `avenger_query_web_bg.wasm` | 25.31 MB | 8.76 MB | 5.67 MB |

Over avenger-chart-web's module, which is 2.53 MB as Brotli, it holds DataFusion's logical plans with their decoder, optimizer, and planner, the operators and the functions that the plans of charts reach, the query graph, the functions of avenger's marks and compositions, and the functions of avenger-sql's library and the transforms, which a page builds from their names and state.
