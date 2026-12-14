# avenger-sql-web

Include `avenger.toml` at the root of the in-memory files. An empty manifest names the project `project`. Set `name` under `[project]` to override it.

A WebAssembly library for running chart scripts and editing projects in a browser. The host supplies the files in memory.

For local image marks, serve the images at a directory URL and pass it as `imageBaseUrl` to the re-exported `ChartView.create`. Files in an in-memory SQL project do not automatically become browser URLs. For example, serve `images/logos/a.png` at `/assets/logos/a.png` and use `{ imageBaseUrl: "/assets/" }` for `image => 'logos/a.png'`.

## The library

```js
import init, { SqlProject, ChartView, addFonts } from "./pkg/avenger_sql_web.js";

await init();
const project = await SqlProject.open("sales", {
  "avenger.toml": '[project]\nname = "sales"\n',
  "modules/sources.av.sql":
    "MODULE sources; CREATE PUBLIC EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);",
  "data/sales.csv": "region,revenue\neast,10\nwest,20\n",
  "charts/revenue.av.sql": "IMPORT MODULE sources.*; FROM sales |> AGGREGATE mark_bar(x => region, y => revenue) AS chart",
});
const [chart] = await project.charts("charts/revenue.av.sql");
const view = await ChartView.create(canvas, chart, {});

await project.setText("charts/revenue.av.sql", "IMPORT MODULE sources.*; FROM sales |> WHERE ");
const { range, items } = project.completions("charts/revenue.av.sql", 45);
const errors = project.diagnostics("charts/revenue.av.sql");
```

- `SqlProject.open(name, files)` opens a project from a map of relative paths to strings or bytes.
- `chartScripts()` and `modules()` give the paths of scripts and modules.
- `charts(path)` resolves to the bytes of the charts of the chart script's last query, one for each row, which `ChartView` draws, or rejects with the script's error.
- `setText(path, text)` updates a file and its dependents. A module change replaces cached tables.
- `diagnostics(path)`, with each error's quick fixes, `completions(path, at)`, with each item's sort key, `hover(path, at)`, `signatureHelp(path, at)`, `symbols(path)`, `highlights(path)`, `definition(path, at)`, `references(path, at)`, `prepareRename(path, at)`, `rename(path, at, name)`, `formatting(path)`, and `foldingRanges(path)` give avenger-sql-language's answers to an editor's requests as plain objects, for an editor such as Monaco. A rename's edits span files, and the editor sets each file's text after it applies them. Positions and ranges count UTF-16 code units, as the strings of JavaScript do.

`project::SqlProject` is the same project in Rust, natively and in WebAssembly.

## Browser workers

Run `avenger-sql-web/scripts/build-workers.sh OUT_DIR` from the repository root with Node.js, wasm-pack and wasm-opt installed. The build [optimizes both Wasm modules](../avenger-chart-web/README.md#build) before it computes the worker asset digests. Serve the output over HTTPS or on localhost. The page imports the renderer from `avenger_chart_web.js` and the worker client from `sql/client.mjs`. Deploy all files together. Serve Wasm with HTTP compression to reduce transfer size.

```js
import { openProject } from "./sql/client.mjs";

// The user selects a local Parquet file.
const [file] = document.querySelector('input[type="file"]').files;

const project = await openProject("sales", {
  "data/sales.parquet": new Uint8Array(await file.arrayBuffer()),
  "avenger.toml": "",
  "modules/sources.av.sql":
    "MODULE sources; CREATE PUBLIC EXTERNAL TABLE sales OPTIONS (format = 'PARQUET', uris = ['sales.parquet']);",
  "charts/total.av.sql":
    "IMPORT MODULE sources.*; FROM sales |> AGGREGATE mark_text(text => CAST(SUM(amount) AS STRING)) AS chart",
}, {
  onSchemas: paths => refreshDiagnostics(paths),
  onError: error => showError(error),
});
const diagnostics = await project.language("diagnostics", "charts/total.av.sql");
const charts = await project.charts("charts/total.av.sql");
project.close();
```

The language worker starts from text files and data paths. Supply text for the manifest, SQL, styles and Quarto documents. Keep binary files as byte arrays. The query worker loads modules, discovers schemas and runs previews. Both workers use the same SQL package. Each runs in a sandboxed frame with a separate Wasm instance. The host needs to permit sandboxed frames, blob workers and Wasm compilation. The client checks the worker script and Wasm against the digests in the packaged client. Keep the packaged client under host control.

Use `project.language(method, path, ...args)` for the editor methods listed above. The offsets still count UTF-16 code units. `setText` resolves when analysis has the edit. A preview waits for earlier changes to the modules. A superseded preview or language request can reject with `AbortError`. The host can continue to show the last complete chart. Set `fetchImages: false` on the page's `ChartView` to disable image and tile requests for editor previews.

Call `restartLanguage()` or `restartQuery()` to replace a failed worker without discarding edits. Call `close()` when disposing the project. Startup and worker calls expire after 90 seconds.

## Build

```bash
avenger-chart-web/scripts/build.sh avenger-sql-web [OUT_DIR]
```

Over avenger-query-web's module, it holds avenger-sql's parser and analysis, DataFusion's SQL planner, the readers of CSV, JSON, Arrow, and Parquet files, avenger-sql-project's loading of a project, and avenger-sql-language's features of an editor.

## Tests

The project test runs the same editor requests and chart queries natively and in WebAssembly.

```bash
cargo test --release -p avenger-sql-web
```

```bash
wasm-pack test --release --headless --chrome avenger-sql-web
```

With the worker package built, run `node avenger-sql-web/tests/workers.cjs OUT_DIR/sql` with Playwright and the Git LFS flights fixture. The browser test uses installed Chrome by default. Set `ENGINE=firefox` or `ENGINE=webkit` to run the other engines.
