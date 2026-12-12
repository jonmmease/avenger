# avenger-sql-web

Include `avenger.toml` at the root of the in-memory files. An empty manifest names the catalog `project`. Set `name` under `[project]` to override it.

A WebAssembly library that builds avenger charts and projects from avenger-sql in a page, for an online editor: a project of files that the page holds in memory, its data scripts loaded into a session of DataFusion with their tables of CSV, JSON, Arrow, and Parquet files, the charts of its chart scripts, and the features of an editor at a position of a file. The library holds avenger-query-web's library, which runs the file of a document's baked graph, and avenger-chart-web's, which draws the charts, so its module holds their exports too.

For local image marks, serve the images at a directory URL and pass it as `imageBaseUrl` to the re-exported `ChartView.create`. Files in an in-memory SQL project do not automatically become browser URLs. For example, serve `data/logos/a.png` at `/assets/logos/a.png` and use `{ imageBaseUrl: "/assets/" }` for `image => 'logos/a.png'`.

## The library

```js
import init, { SqlProject, ChartView, addFonts } from "./pkg/avenger_sql_web.js";

await init();
const project = await SqlProject.open("sales", {
  "avenger.toml": '[project]\nname = "sales"\n',
  "data/sources.av.sql":
    "CREATE EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);",
  "data/sales.csv": "region,revenue\neast,10\nwest,20\n",
  "charts/revenue.av.sql": "FROM sales |> AGGREGATE mark_bar(x => region, y => revenue) AS chart",
});
const [chart] = await project.charts("charts/revenue.av.sql");
const view = await ChartView.create(canvas, chart, {});

await project.setText("charts/revenue.av.sql", "FROM sales |> WHERE ");
const { range, items } = project.completions("charts/revenue.av.sql", 20);
const errors = project.diagnostics("charts/revenue.av.sql");
```

- `SqlProject.open(name, files)` opens the project of `files`, each a file's text or bytes by its path relative to the project's root, in a store in memory named `name`, and loads its data scripts. A session of one partition runs the queries. Opening the project also reads the file schemas declared in chart scripts and joined document cells. Editing such a script refreshes its file diagnostics without calling `charts`. A relative URI starts at `data/` by default. A path such as `../shared/items.csv` can reach another embedded file, but a file URL cannot access the host machine.
- `chartScripts()`, `dataScripts()`, and `modules()` give the paths of the chart scripts, the data scripts, and the modules, which all end with `.av.sql`, and `text(path)` the text of a file.
- `charts(path)` resolves to the bytes of the charts of the chart script's last query, one for each row, which `ChartView` draws, or rejects with the script's error.
- `setText(path, text)` sets the text of a file, as an editor changes it: every file's analysis reads it, and a data script or a module loads again, with the scripts downstream of it.
- `diagnostics(path)`, with each error's quick fixes, `completions(path, at)`, with each item's sort key, `hover(path, at)`, `signatureHelp(path, at)`, `symbols(path)`, `highlights(path)`, `definition(path, at)`, `references(path, at)`, `prepareRename(path, at)`, `rename(path, at, name)`, `formatting(path)`, and `foldingRanges(path)` give avenger-sql-language's answers to an editor's requests as plain objects, for an editor such as Monaco. A rename's edits span files, and the editor sets each file's text after it applies them. Positions and ranges count UTF-16 code units, as the strings of JavaScript do.

`project::SqlProject` is the same project in Rust, natively and in WebAssembly.

## Build

```bash
avenger-chart-web/scripts/build.sh avenger-sql-web [OUT_DIR]
```

Over avenger-query-web's module, it holds avenger-sql's parser and analysis, DataFusion's SQL planner, the readers of CSV, JSON, Arrow, and Parquet files, avenger-sql-project's loading of a project, and avenger-sql-language's features of an editor.

## Tests

The tests open a project of a data script, a CSV file, a Parquet file, and a chart script, build its charts, change files, and ask for each request of an editor, natively and in a browser:

```bash
cargo test --release -p avenger-sql-web
```

```bash
wasm-pack test --release --headless --chrome avenger-sql-web
```
