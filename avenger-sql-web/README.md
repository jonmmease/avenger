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

## Remote Parquet files

A trusted host can mount selected HTTPS objects under the project data directory.
The query session receives a logical path, a file ID and a size. The host owns
the URL and serves byte ranges over a dedicated port. SQL uses the same paths
as local files. A mount grants access to the entire file. The server can observe
the ranges and timing of queries.

The server must accept HEAD and single-range GET requests with a strong ETag
and `If-Match`. Configure CORS for the IDE origin, including preflight requests.
Expose `ETag`, `Content-Range` and `Content-Encoding`. Disable HTTP compression.
The host rejects redirects, changed versions and full responses to range
requests. Refresh the project to read a new version. For servers without range
support, explicitly import a local copy.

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
