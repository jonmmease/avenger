# avenger-cli

`avenger`, the command-line program of avenger-sql projects, for people, scripts, CI, and agents. Each command starts, reads the files, answers, and exits, so a command runs the same way in a terminal, in CI, and in an agent's loop.

```sh
avenger check              # the errors and warnings of the project of the current directory
avenger check --run charts # also run the queries of the charts under charts/
avenger check --events     # list event sources, stages and statement triggers
avenger fmt                # format the project's scripts and modules in place
avenger fmt --check        # list the files that need formatting, and change none
avenger lsp                # serve the Language Server Protocol to an editor
avenger interact charts/revenue.av.sql --script - --json  # drive a live chart over stdin
avenger render charts/revenue.av.sql -o revenue.png   # draw a chart to PNG, SVG, or PDF
avenger render charts/revenue.av.sql -o revenue.png --wgpu  # opt into WGPU for PNG
avenger render reports/overview.av.qmd#fig-sales -o sales.svg --size 640x400 --color-scheme dark
avenger view charts/revenue.av.sql                     # a window on the script's queries that reloads as files change
avenger view charts/revenue.av.sql:12                  # the statement at line 12: a query, with those that share its state, or a table
avenger view reports/overview.av.qmd#fig-sales            # a cell, with the cells that share its state
avenger dap                                            # debug a query's stages over the Debug Adapter Protocol
avenger tables                                         # the tables of the project, a query of INFORMATION_SCHEMA
avenger schema datasets.cars                           # the columns and types of a table
avenger query "FROM datasets.cars"                     # its first rows
avenger query "FROM datasets.cars |> AGGREGATE COUNT(*) AS n GROUP BY Origin" --output csv
avenger query -f charts/revenue.av.sql -o revenue.parquet  # every row of a chart script, to Parquet
avenger charts                                         # the charts, as render and view name them
avenger docs mark_bar.x.scale                          # the reference of a function, a constructor, or a parameter
avenger docs search truncate date                      # search the reference
avenger complete charts/revenue.av.sql:4:21            # the completions at a position
```

## Files and projects

Every script, module and Avenger Quarto document belongs to the nearest `avenger.toml` in its directory or an ancestor. To start a project, run `touch avenger.toml` in its root. An empty manifest uses the directory name as the catalog name. Set `name` under `[project]` to override it.

`check` and `fmt` accept paths in several projects at once. With no path they use the current directory. Each path must be in a project, even when it names a directory. Neither command searches for projects below that directory. A nested project owns its files, so select it explicitly to include them.

A visible `.av.sql` file under the modules root is a module. For example, `modules/shop/sales.av.sql` declares `MODULE shop.sales;`. Every other visible `.av.sql` file in a project is a script. The data root affects relative URIs only.

The editor and `check` discover external schemas. A query table in a module keeps its rows after the first scan. Scripts share those rows while the project remains loaded. Views run in their defining scope at each read.

When the editor opens an unowned `.av.sql` file, the language server offers to create an empty `avenger.toml` beside it. For an unowned `.av.qmd` file it offers the fix only when the file contains an Avenger SQL cell. To share a catalog with sibling folders, create the manifest in their common parent instead. The server uses workspace file events to detect a new manifest and keeps unsaved edits. If the editor does not report the change, edit, save or reopen the script to activate the project.

See [Migrating an existing project](../avenger-sql-project/README.md#migrating-an-existing-project) for the previous module and document suffixes, manifest options and path bases.

## Quarto documents

A Quarto document (`.av.qmd`) holds avenger-sql in cells: fenced code blocks whose attributes are `{avenger-sql}`, or `{avenger-sql` and a space or a comma before more attributes, as in `` ```{avenger-sql echo=false} ``. A document's cells, in order, are one chart script of its project, so a cell reads the project's tables, imports its modules, and reads what the cells before it define, and the script's diagnostics are at their places in the document. A cell's value is its last query, and a cell without a query has none. A cell's value runs as a part of the document's script, from one analysis of the whole document: its query with what the query reads, in its own cell and in the cells before it. It fails for an error of a statement that it reads, of another statement of its cell, or of text before it that is no statement, and not for an error of a statement of another cell that it does not read. Ordinary `.qmd` files are ignored. The cell's `#|` option lines are comments to avenger-sql, and `check` and `lsp` report an option of the wrong type. avenger-sql-project finds the cells, and its README gives the rules of the fences.

`avenger quarto2-init [DIR]` sets up a project for Quarto 2 (q2). It creates an empty `avenger.toml` if the destination has no project yet. It installs the engine extension that this avenger embeds with `q2 add`, writes `_quarto.yml` when the project has none, with `output-dir: _output` and `preview: engine: auto`, adds `/.quarto/`, `/_output/`, and `*_files/`, the figures that q2 leaves beside each document, to `.gitignore`, and writes avenger-sql's tree-sitter grammar to `_quarto/grammars/avenger-sql/`, which q2 highlights the cells' code with. `--example` writes `index.av.qmd`, `--dry-run` prints the steps without taking them, and `--force` replaces an extension with local changes, or one from a newer avenger. Run it again after upgrading avenger, to move the extension and the grammar with it. q2 then runs the `{avenger-sql}` cells of a render or a preview through `avenger quarto2-engine`, the extension's interface to avenger, and writes each cell's chart as a figure, with its caption, label, and cross-references. A document whose theme has a dark variant, such as `theme: {light: cosmo, dark: darkly}`, gets each chart in both color schemes, on a transparent background, and the page's toggle shows the chart of its scheme. In `html`, `dashboard`, and `revealjs`, a chart draws in a canvas in place of an image, with the tools that it declares, such as `tools => [navigate(), tooltip()]`, through a WebAssembly build of avenger's renderer, in browsers with WebGPU. Its element keeps the room of the chart, and draws it when the chart is within one screen of the screen. A brush in one chart of a document restyles the document's other charts. When a chart's query filters by the selection, as `WHERE brush` does, the document's charts draw from one graph of their queries, which the engine writes to the project's `_avenger/published/graphs/`, and the chart runs again in the page with the brush's clauses, without a server. A subquery beside the selection, such as `WHERE brush OR k IN (...)`, filters in the page too. A chart whose query reads the selection in a plan that the graph's file cannot hold restyles but does not filter in the page, which the engine warns of. A widget that sets a variable draws in the page and holds its value there, and a chart whose query reads the variable, directly or through a `SET` or a `DEFAULT` of another variable, runs again in the page with the widget's value, as it does in a window of `avenger view`: the charts of the document's cells draw from the same graph, which takes the values of the widgets beside the clauses of the selections, whether the cell of the widget is before the cell of the chart or after it. A variable follows in each place of a query that takes one, a `LIMIT` and an `OFFSET` too. A chart that reads the variable in a plan that the graph's file cannot hold keeps the rows of the variable's `DEFAULT` in the page, which the engine warns of. A chart whose query reads the events of the document's charts, such as the latest click of `avenger.events`, directly or through a `SET` or a temporary table, runs again in the page after the events of the page's charts that change its rows, as it does in a window of `avenger view`. The graph's file holds no event, so the page starts as the document rendered it, before the first event. A cell whose chart holds widgets alone, such as a `vconcat` of sliders, takes the width of its container in the page, and the height that its widgets need at that width, so the items of a radio group stand in a row where they fit and in a column where they do not. A `fig-width` of the cell is its width, and a `fig-height` has no effect on it. A chart takes the width of its container in a page, as it takes its window in `avenger view`, at the height that it needs there: a plot without a size has the height of its styles, which is more for a plot alone in its chart on a wider page, a plot that keeps its aspect grows with its width, and a `facet_wrap` stands its panels in more rows on a narrower page. A cell with `out-width`, a percentage of the width of its container or a length in pixels, narrows its chart to that width. A `fig-width` or a `fig-height` of the cell fixes that dimension. A block `avenger` in the front matter of a document, or in the project's `_quarto.yml`, sets the `out-width` of each cell without its own, and its `static: true` makes every chart of the document an image at its natural size, so its page loads no runtime. A document's `fig-width` and `fig-height` size the charts of its cells without their own. In a dashboard, a chart in a card that fills takes the width and the height of the card. In a dashboard (`format: dashboard`), the cells of widgets below a `{.sidebar}` heading are a panel of controls of the charts of the cards, a cell below a `{.toolbar}` heading puts its widgets in the toolbar, and a cell with `content: card-toolbar` puts them in the header of the next card. A mark or a widget without an `id` takes its number in the document, so two cells that each hold such a widget hold two widgets. The engine writes the runtime to the project's `_avenger/`, which `quarto2-init` adds to the project's `resources:`, as `"_avenger/**"`, and to `.gitignore`, and a page loads it once, without waiting for it, when its first chart is within one screen of the screen. The runtime holds two libraries, and a page loads one of them: the library that runs a graph, about 5.7 MB with brotli, or 8.8 MB with gzip, when one of its charts runs again in it, and otherwise the library that only draws charts, about 2.5 MB with brotli, or 3.6 MB with gzip. The pages need a server, such as `q2 preview --static` or a website's host, which serves `_avenger/` too: GitHub Pages skips a folder whose name begins with `_` unless the site has a `.nojekyll` file. A page opened from disk, a page without scripts, and a browser without WebGPU show empty room for a chart of a canvas, and `static: true` gives a document images for them. A chart whose message is above 100 MB is an image, which the engine warns of. The page fetches the raster tiles of a map and the images of image marks itself, so their servers must allow requests from the page's origin. The machine needs q2 and Node 24 or newer.

### Images in interactive pages

Use `image => 'logos/acme.png'` for a file at `images/logos/acme.png`, including from a document in `reports/`. The image root defaults to `images/` beside `avenger.toml`. The Quarto project determines where the generated `_avenger/` resources go. Keep `"_avenger/**"` under `project.resources` in `_quarto.yml` when rendering to an output directory. `avenger quarto2-init` includes this rule in new configurations.

**Check what will be public.** Interactive documents publish all eligible PNG, JPG, JPEG and SVG files under the image root, even when a chart first selects them after an interaction. Keep private files outside that directory. See [page images](quarto2/README.md#page-images) for exclusions and fallback behavior.

## Disk cache

The CLI stores remote images and map tiles under `images/` and JavaScript dependencies under `npm/jsdelivr/` in the same cache directory. Set `AVENGER_CACHE_DIR` to an absolute path to override the directory for both.

| Platform | Default cache directory |
| --- | --- |
| macOS | `~/Library/Caches/avenger` |
| Windows | `%LOCALAPPDATA%\avenger` |
| Other platforms | `$XDG_CACHE_HOME/avenger` or `~/.cache/avenger` |

## Table functions

A table function can change the row count. For example, a nearest neighbor search returns several edges per input point. Use a window function when each input row needs one new value.

```sql
CREATE TABLE FUNCTION copies(
    src ANY TABLE,
    times COLUMN<INT64> OF src,
    ordinal COLUMN NAME DEFAULT NULL
)
RETURNS TABLE<src.*, COLUMN(ordinal) INT64>
LANGUAGE js AS r"""
  const sourceRows = [], ordinal = [];
  for (let i = 0; i < src.rows; ++i) {
    const count = times.get(i) ?? 0n;
    if (count < 0n || count > 1000n) throw Error("Invalid count");
    for (let j = 1n; j <= count; ++j) {
      sourceRows.push(i);
      ordinal.push(j);
    }
  }
  return { sourceRows, columns: { ordinal } };
""";

CREATE TABLE items AS (FROM UNNEST([2, 0, 1]) AS n);
FROM items |> CALL copies(n, ordinal => copy_number);
FROM copies(TABLE items, times => n);
```

The first query returns `n` and `copy_number`. The second returns only `n`. Both have three rows. Avenger resolves names before execution. An omitted name with `DEFAULT NULL` or an explicit `NULL` removes the field from the SQL schema. The implementation still returns the declared field under its internal name. The host checks the entire result before dropping a field.

A SQL body can use pipe `IF ordinal IS NOT NULL THEN (...)` to choose its output schema. See the [SQL reference](../avenger-sql/SPEC.md) for `COLUMN`, `COLUMNS`, name binding and `src.* EXCEPT`. The [SQL fill example](../avenger-sql/tests/table_functions.rs) compares a custom function with the built-in `impute`. Use the built-in when you only need to fill gaps with a constant.

### External implementations

Use one `ANY TABLE` input or omit it for a generator. Each call processes all input rows together, including an empty input. Order the input before the call if order matters. A column selector takes a field name. Use a preceding `EXTEND` to select an expression. A scalar argument supplies one value for the call. Output names have no runtime argument.

The inline example uses a function body. For setup code, write an inline module with a synchronous default export. Both forms support `OPTIONS (library = [...])`. Use `AS FILE` for a self-contained module with its own bundled dependencies.

JavaScript receives a frozen `{ rows }` object for the table and a column view for each single selector. A group receives a frozen array of views in caller order. An untyped group can mix column types and can be empty. Read a value with `get(i)`. SQL `INT64` uses `BigInt` and a missing value uses `null`. Return a synchronous object. Include `columns` only for added fields and supply equal-length dense arrays. Include `sourceRows` exactly when the return type has a star. Its zero-based integer indices tell Avenger which input rows to copy. Repeats and reordering are allowed. The [soccer report](../examples/quarto-soccer/shape.av.qmd) copies player information to every vertex of a Voronoi cell.

Wasm selectors require explicit types. The [penguin report](../examples/wasm-umap/fixed.av.qmd) passes a row count and columns to a [component export](../examples/wasm-umap/table-component/api.wit). Use `u32` for the row count and `list<u32>` for `source-rows`. A group adds one list around the column type. Use `option` for nullable values. A generator or a function without a star returns a record of columns. With a star, return a record with `source-rows` and, for added fields, a nested `columns` record.

Treat modules and their dependencies as trusted code. Enable each engine separately with `--allow-js` or `--allow-wasm`. Quarto uses `AVENGER_ALLOW_JS=1` and `AVENGER_ALLOW_WASM=1`. A fully baked result needs no browser module. Interactive calls run in the query worker.

Each external call accepts up to 1,000,000 input and output rows. The host checks the retained input, argument data and result against separate 64 MiB budgets. The result includes repeated source values. Bridge framing and engine limits can reduce the usable space. An invalid row index, mismatched lengths or an over-budget result fails the call before it can emit any rows.

## JavaScript function values

Scalar functions receive one logical value per SQL argument for each row. A window receives each ordered partition as one column per varying argument and returns one result per row. An aggregate exports `initialState`, `update`, `merge` and `finalize`. Its `update(state, ...columns)` mutates state once per batch. A `NOT AGGREGATE` parameter stays a single value. Write functions that do not depend on batch boundaries, call order or retained module state.

Read a column with `column.get(i)`, iterate it with `for ... of`, or materialize an ordinary array with `column.toArray()`. Each column has `length`, `nullCount`, `isValid(i)` and a packed `validity` bitmap (null when all rows are valid). Bit zero of the first byte describes row zero. SQL nulls read as `null`. Treat the input buffers as read-only. A dense FLOAT64 or INT64 column has a fast path through `.values` after checking `nullCount === 0`. Booleans expose packed `.bits` and strings expose `.offsets` and UTF-8 `.bytes`.

Return a dense ordinary array from a window. FLOAT64 and INT64 also accept a matching `Float64Array` or `BigInt64Array`, optionally wrapped in `{values, validity}` with a packed `Uint8Array` mask. Logical INT64 inputs are bigints. Ordinary INT64 results can also be safe integers or signed decimal integer strings. JavaScript has already converted values assigned to typed arrays before Avenger can validate them.

BYTES columns expose offsets and bytes. DATE and TIMESTAMP columns have Int32Array and BigInt64Array values and accept the same typed window results as numeric columns. List columns expose offsets and a child column. Struct columns expose named child columns through `.fields`. When a struct is null, each of its fields reads as null at that row. Aggregates skip rows with null inputs by default. Use `RESPECT NULLS` to include them.

| SQL type | JavaScript value |
| --- | --- |
| `BOOL`, `STRING`, `FLOAT64` | Boolean, string, number |
| `INT64` | A `bigint` such as `42n`. Results can also be safe integers or base-10 integer strings. |
| `NUMERIC`, `BIGNUMERIC` | Canonical decimal string, including for integers. Return a string to preserve exact digits. Avenger rejects results that exceed the precision or require rounding. |
| `BYTES` | An independent `Uint8Array`. |
| `DATE` | Integer days since 1970-01-01. |
| `TIMESTAMP` | A bigint count of microseconds since the Unix epoch in UTC. |
| `ARRAY<T>` | A dense array of converted elements. Each list cell is a separate array. |
| `STRUCT<…>` | An object with exactly the declared field names and spelling. Fields and array elements can be null. |

For example, the following window returns a displacement for each position. The first position in each partition has no predecessor.

```sql
CREATE FUNCTION movement(points STRUCT<x FLOAT64, y FLOAT64>) OVER w
RETURNS STRUCT<dx FLOAT64, dy FLOAT64> LANGUAGE js AS r"""
  return points.toArray().map((p, i) => {
    const q = i ? points.get(i - 1) : null;
    if (p?.x == null || p.y == null || q?.x == null || q.y == null) return null;
    return {dx: p.x - q.x, dy: p.y - q.y};
  });
""";

FROM tracking
|> EXTEND movement(STRUCT(x_m AS x, y_m AS y))
          OVER (PARTITION BY player_id ORDER BY frame_id) AS delta
|> SELECT player_id, frame_id, delta.dx, delta.dy;
```

## JavaScript libraries

Inline scalar, aggregate and window functions can use public npm packages. Avenger downloads ES modules from jsDelivr and bundles the selected exports into each function. An aggregate body contains four named exports.

```sql
CREATE FUNCTION distance_km(lon FLOAT64, lat FLOAT64)
RETURNS FLOAT64 LANGUAGE js
OPTIONS (library = ['@turf/distance@7.2.0'])
AS r"""
  const { distance } = libraries["@turf/distance"];
  return distance([0, 0], [lon, lat]);
""";

FROM UNNEST([1.0]) AS lon |> SELECT distance_km(lon, 0.0) AS km;
```

Save the query as `distance.av.sql` beside `avenger.toml`. Run `avenger update` to resolve the dependencies without executing the functions. Review and commit `avenger.lock` with the SQL. Run `avenger query --allow-js --locked -f distance.av.sql` to calculate a distance of about 111.2 km.

**Review the project and its dependencies before using `--allow-js`.** The grant covers imported modules, reloads and third-party JavaScript. In cache mode the first authorized run can resolve missing requests, download code, add pins and execute the functions. A plain `avenger check` and editor analysis require no library downloads. Avenger runs no package installation scripts.

- List up to 16 distinct lowercase names per declaration. Omit the version for a stable release or use `*`, `3`, `3.1`, `3.1.2`, `^3.1.2` or `~3.1.2`. Each function can request its own versions.
- Use the bare name for lookup. Avenger turns `libraries["d3-array"].sum`, `libraries["pkg"].default` and `const { sum: total } = libraries["d3-array"]` into static imports. An imported function receives no namespace as its receiver. Avenger rejects computed names, writes, rest patterns and passing a whole namespace.
- Choose synchronous, browser-compatible modules. Avenger follows exact jsDelivr `+esm` imports. A CommonJS package can work if jsDelivr converts it completely. Node built-ins, dynamic imports and asynchronous functions are unavailable. Keep results independent of earlier calls. Each bundled function has a 256 KiB limit. The publication limit is 4 MiB.
- For private packages, TypeScript, custom transforms or independent registry verification, build a self-contained module with your own tools and use `AS FILE 'js/example.mjs'`. Omit `library` and keep the build inputs and package lock separately.

### Summing decimals in JavaScript

NUMERIC and BIGNUMERIC arrive as exact decimal strings, including integer values. Columns also expose `scale`, `precision` and `coefficient(i)` for scaled bigint arithmetic. Keep large coefficients as strings in saved state because bigint state is limited to signed INT64. The partial state stores the sum as text so that each merge can reconstruct the decimal. The precision of 60 digits covers the two example inputs. For ordinary sums, use SQL `SUM`.

```sql
CREATE AGGREGATE FUNCTION exact_sum(x NUMERIC) RETURNS NUMERIC
LANGUAGE js OPTIONS (library = ['decimal.js@10.6.0']) AS r"""
  const Decimal = libraries["decimal.js"].default.clone({precision: 60});
  export function initialState() { return {total: "0"}; }
  function add(s, x) { s.total = new Decimal(s.total).plus(x).toFixed(); }
  export function update(s, xs) { for (const x of xs) add(s, x); }
  export function merge(s, other) { add(s, other.total); }
  export function finalize(s) { return s.total; }
""";

FROM UNNEST([NUMERIC '9007199254740993', NUMERIC '0.000000001']) AS x
|> AGGREGATE exact_sum(x) AS js_total, SUM(x) AS sql_total;
```

Both columns should contain `9007199254740993.000000001`.

### Pinning and updating modules

Avenger resolves ranges through `data.jsdelivr.com` and downloads exact modules from `cdn.jsdelivr.net`. The first download trusts the CDN transformation. The npm section of `avenger.lock` records requests, exact module IDs, byte counts, SHA-512 digests and static imports. A response can contain code from other packages. The graph shows only imports visible in the transformed files. A digest detects changes to the bytes that Avenger received. Reviewers must also trust the lockfile and the compiler.

| Operation | Effect |
| --- | --- |
| `--locked` | Require pins. Allow downloads of missing, pinned modules in cache mode. |
| `--offline` | Require pins and verified local modules. Disable dependency downloads and lock changes. |
| `avenger update` | Resolve requests in project modules, scripts and Quarto cells again. Prune unused requests, including ad hoc pins. |
| `avenger update npm:d3-array` | Refresh declarations for one package. Preserve the graph of other requests. |
| `avenger vendor` | Copy all locked modules into `vendor/avenger/jsdelivr/` and report unused files for review. Use `--offline` to repair from local copies only. |

Updates and vendor commands authorize dependency access without running SQL or JavaScript. An update rejects `--locked` and `--offline`. Use `--project DIR` to select a project. The flags govern managed JavaScript dependencies only.

If a response changes under the same ID, restore the original from version control or a verified copy. An update reports the old and candidate digests and the available paths for comparison. After review, repeat the update with `--accept-rebuild ID=sha512-BASE64` for each changed module. Use a full update for changes shared by several requests. Review the lock diff before committing.

If an earlier development build wrote `npm.packages`, save the old lock, remove only the npm section and run `avenger update`. Review the new pins. An archive digest cannot verify a jsDelivr response.

### Including dependencies in the project

Run `avenger vendor` with an existing lock, then add this section to `avenger.toml`. You can also set the option first and use `avenger update` to create the lock and the project copy together.

```toml
[npm]
vendor = true
```

Commit the manifest, lock, module files, local `.gitattributes` and required licenses. Keep the files under `vendor/avenger/jsdelivr/` unchanged. Ordinary runs with this option read only the required project copies. If a copy is missing or corrupt, run `avenger vendor` explicitly. Removing the setting restores cache mode and leaves the project copies intact.

For Quarto, set `AVENGER_ALLOW_JS=1` and optionally `AVENGER_LOCKED=1` or `AVENGER_OFFLINE=1`. Live pages run trusted JavaScript in the same query worker as the rest of the graph. Readers receive the bundled functions and need no lock or CDN access. Avenger preserves notices in the code it receives. Check license terms and include any separate notices the CDN omitted before distributing the page.

### Native JavaScript APIs

Native functions run synchronously in QuickJS. Inline code, managed libraries and `AS FILE` modules see the same globals. Published charts use the browser worker’s implementations. The native engine includes the following APIs.

| API | Native support |
| --- | --- |
| `TextEncoder`, `TextDecoder` | LLRT text conversion, including streaming UTF-8 decoding. Pass strings to `encode` and a boolean for `stream`. Native argument coercion differs from browsers. This build omits `encodeInto`. |
| `URL`, `URLSearchParams` | LLRT parsing and query parameters. URL handling can differ from browsers. Creating a URL grants no network access. |
| `Intl.DateTimeFormat` | LLRT provides date formatting, `Intl.supportedValuesOf` and `Date.prototype.toLocaleString` with bundled time zone data. Locale coverage and output can differ from browsers. Specify a time zone for reproducible results. |
| `structuredClone` | The embedded core-js-pure implementation handles cycles, shared references, typed arrays and `ArrayBuffer` transfers. |

The clone implementation can invoke getters and proxy traps. Do not rely on it to reject proxies like a browser. Deeply nested values can exhaust the JavaScript stack. Clone plain data instead of host objects. For example, a native `URL` can clone to an empty object. Transfer only `ArrayBuffer` instances.

Native functions have no timers, DOM, network or filesystem APIs. Dependencies that require these facilities can fail during initialization. Supplying your own bundle does not add host APIs.


## WebAssembly components

See the [component authoring guide](components.md) for WIT types, project setup and browser publication.

Commit a finished WebAssembly component in the same project as the SQL. Run `avenger wasm check functions/math.wasm` to list its WIT exports and memory requirements as JSON. This command reads the file without instantiating it. Use `avenger check` to compare the SQL declarations with the component.

```sql
CREATE FUNCTION square(x FLOAT64) RETURNS FLOAT64
LANGUAGE wasm OPTIONS (entry_point = 'avenger:demo/functions#square')
AS FILE 'functions/math.wasm';

SELECT square(3.0) AS area
```

Paths start at the project root, even inside an imported SQL module. Use an unversioned or versioned interface name exactly as the inspector prints it. Omit `entry_point` when only one export fits the role. A scalar receives batches. A window receives a complete partition and must return one result per input row. An aggregate selects the interface containing `initialize`, `update`, `merge` and `finalize`.

Run trusted queries with `avenger query --allow-wasm -f area.av.sql`. The grant covers imports and reloads. Projects that also execute JavaScript need `--allow-js` separately. The host can reuse idle instances. Keep aggregate state in the WIT values and make each call independent of earlier calls. Set `instance = 'fresh'` in `OPTIONS` to start each invocation with a new instance.

## Commands

`avenger check [PATH ...]` reports syntax, analysis, file schema and stylesheet diagnostics for the selected files and cells. Use `--run` to exercise the queries. A plain check can succeed even when execution would fail, for example on a cast of a value in a file.

Use `avenger check --events` to see the inputs and stages of each stream and when a statement runs. For example, a counter that reads a stream of clicks produces these entries.

```text
charts/hits.av.sql:2:21: events: stream: clicks from avenger.events |> WHERE
charts/hits.av.sql:3:1: events: input: n runs when its inputs change
charts/hits.av.sql:3:19: events: stream: reads new events from clicks
```

Only a stream declaration can read `FROM avenger.events`. In a statement that holds state, use `NEW_EVENTS(avenger.events)` or `NEW_EVENTS(clicks)` for unread rows. Keep rows in an explicit table if a later query needs them.

`avenger fmt [PATH ...]` formats the selected scripts and modules in the style of `avenger-sql/STYLE.md`, by the role of each file, and the cells of the selected documents as chart scripts, with the rest of each document as it is, and prints the files that it changed. A statement with a syntax error stays as written. With `--check`, it changes no file, prints the files that formatting would change, and fails when there is one.

`avenger lsp` serves the Language Server Protocol over standard input and output. It opens the project of each script, module or document. Edits update the analysis of dependent files. Table definitions, references and rename follow imports. The server also completes stylesheet paths and follows them to local files.

`avenger docs NAME` prints the reference of avenger-sql as Markdown, from the library that hover and completion read. A name is a function, such as `date_trunc`, or a constructor by the name that a call writes, such as `pin`, with the places that take it and its unique name, such as `domain_pin`. A name of several constructors, such as `title`, prints each, and a unique name, such as `log_scale`, prints its own. A dotted path walks the parameters: `mark_bar.x.scale` is the `scale` parameter of the channel `x(...)`, and each next name is a parameter of the parameter's own constructor, or else a constructor that the parameter takes. `style:NAME` prints a property of the style language, with its values, its initial value, whether it inherits, and the elements that accept it, or a shorthand, or an element, with its parts and its properties. A syntax form, such as `docs "LOAD DATA"`, prints the section of `avenger-sql/SPEC.md` that holds it. `--brief` prints the forms only, and `--examples` the examples only. A name of no entry prints the entries that match it, and fails when nothing does, and so does a path that does not walk.

`avenger docs search WORDS` lists the entries that match every word, best first: a name, a name of another dialect, such as `strftime` for `format_timestamp`, the start of a name or of a part of it, a name a few edits away, a parameter or a word of the summary, then a word of the description, the notes, or the examples. A result that a name of another dialect found names it, as `format_timestamp ... (for strftime)`. `--kind scalar|aggregate|window|table`, `--family googlesql|mark|widget|constructor|transform|composition`, `--returns TYPE`, and `--takes TYPE` keep some of them, and alone they list every entry that they keep. `avenger docs --at PATH:LINE:COLUMN` prints the hover at a position, and `avenger docs --all` prints the whole reference as one Markdown file: the functions, the constructors, the properties, the shorthands, and the elements of the style language, and the spec.

`avenger complete PATH:LINE:COLUMN` prints the completions at a position, as an editor shows them, that start with what the name or the string has before the position, at most `--limit` of them, 50 by default, and `avenger signature PATH:LINE:COLUMN` prints the forms of the call that holds the position, with the form that it takes marked `>`, and the parameter at the position. A position's lines and columns start at 1, and a column counts characters, as the diagnostics print them. A file of a project is analyzed with its project, as `check` loads it, so the columns of its tables complete. A position of a Quarto document is in the cell that holds it. Nothing at the position fails the command.

`check`, the editor, and every other command suggest a name for a function or a column that a script lacks: `Function not found: date_trunk. Did you mean date_trunc?` from the library, the script's temporary functions, and its modules' functions, and `Unrecognized name: Horsepowr. Did you mean Horsepower?` from the columns in scope, and for the first name of a longer path, such as `ordrs.total`, the range variables. A name of one or two characters suggests nothing.

The server answers hover, completion, signature help, go to definition, references, rename, document symbols, folding ranges, selection ranges, semantic tokens, formatting, and the quick fixes of diagnostics. It indents as the user types, by on-type formatting: Return gives the new line the depth of what most likely comes next, a line's first `)`, `]`, or `|>` moves the line to the depth of its bracket or its query, the space after a clause's keyword at the start of a line, as `GROUP BY` or `ON`, moves the line to the depth of the operator's keyword, and after an `AND` or `OR`, to the depth of its chain, and Return between autoclosed brackets moves the closer below to its depth, with spaces, by the depths of `STYLE.md`. The edits insert or delete spaces at the start of the line, before the cursor, so the cursor moves with the line's text, and they correct the editor's own indentation rules where the rules can't express the style. An insertion never lands at the cursor, since an editor applies it after the cursor. In a cell, a line takes the fence's indent before its depth. At the start of a line where a pipe operator can come, completion offers each with its `|>`, as `|> WHERE`, which inserts `|> WHERE ` and which typing `wh` finds. The strings in a language of their own take no semantic tokens, so an editor's Tree-sitter grammar highlights them by injection: a string of Typst markup, such as a title, which the injection of `tree-sitter-avenger-typst` highlights, a format pattern, of a chart's labels, text, or tooltips or of a function such as `FORMAT_DATE`, and the value of a typed literal, such as `'2024-01-03'` in `DATE '2024-01-03'`. A title of plain syntax is no markup, and keeps its `string` token. The Typst syntax errors of markup are diagnostics. Its positions count UTF-8 bytes when the editor offers them, and UTF-16 code units otherwise.

`avenger render <CHART> -o <OUT>` draws the chart of a chart script, or of a cell of a Quarto document, to PNG, SVG, or PDF, by the extension of `OUT`. It runs the script through its project and draws its chart with the chart app of `avenger view`, offscreen, with the project's stylesheets and the chart's widgets. A cell is `report.av.qmd#NUMBER`, the Nth `{avenger-sql}` cell from 1, or `report.av.qmd#LABEL`, the cell whose leading `#|` lines set `label: LABEL`. A document with one cell with a value needs neither. A script renders the part of its last query: the query with what it reads. The errors of that part report, as `check` does, and render nothing, and an error of a statement that the query does not read does not stop it, which `check` reports.

A target at a line, `FILE:LINE` with lines from 1, names the top-level statement that holds the line, in a chart script or in the cell of a document that holds it, the first where two statements start on the line. The script's last query shows the script's value, as the file alone does. An earlier query shows its rows, as a part of the script: the query with what it reads, whatever the other statements hold. A statement that makes a table, such as `CREATE TABLE t AS ...` or `LOAD DATA INTO t`, shows the table. A line between statements, or on a statement without rows, such as `DECLARE`, is an error that says where the statements are.

A result of one row whose one column holds a chart is that chart. Any other result renders as a table: a header of the column names, then a row for each result row, with each chart in its cell and the other columns as text, and at most `--rows` rows (20 by default), with a note of the rows that it leaves out, or that there are none. A row of text alone is one line of the table's font tall, with less padding than a row of charts, so a result without charts reads as a table of text. `--chart ROW[.COLUMN]` draws one chart of the table alone, with its row from 1 and its column by name, which the only column of charts needs not.

`--size WxH` is the size of a chart, in pixels: of the chart alone, or of each chart of a table. `Wx` and `xH` fix one side. Without it, a chart takes its own width and height, or its natural size, the sizes of its plots and what stands around them, and a table's columns and rows take the largest natural sizes of their charts. `--scale` is the pixel density of PNG, so `--scale 2` doubles its pixels without changing the layout. `--color-scheme light|dark` sets the color scheme that the stylesheets' `prefers-color-scheme` tests and the background that the image draws on, white or `#1e1e1e`, which the stylesheets read as `env(background)`. `--style CSS` adds a stylesheet after the project's, and `--mode NAME`, which repeats, turns on a mode of the chart.

An image mark such as `image => 'logos/acme.png'` reads `images/logos/acme.png` by default. Set `root = "assets/photos"` in `[images]` to use `assets/photos/logos/acme.png` everywhere. Changing `[data]` has no effect on images. Local paths must stay within the image root. Absolute paths and `file:` URLs are invalid. The same [image rules](quarto2/README.md#page-images) apply to native charts and Quarto.

`render` waits up to `--timeout` seconds (30 by default) for images and map tiles. HTTP(S) requests use the program's User-Agent and disk cache. Local images stay out of that cache. If a file or HTTP(S) image fails, its mark draws without a picture. `render` warns once per image on stderr and still succeeds if the rest of the render succeeds. The Quarto engine returns these warnings for still images. Map tiles produce no individual warnings.

The `view` and debugger windows show each failed image once in the diagnostics panel. They refresh local images when files change, appear or disappear, and clear warnings when the images load again.

`avenger render --all -o DIR [PATH]` renders each chart script and cell of the project of `PATH`, or of the current directory, into `DIR`, one image each, in the format of `--format` (`png` by default), named after its path with `/` and `#` as `-`, such as `charts-revenue.av.sql.png` and `reports-overview.av.qmd-2.png`. A chart that does not render reports its error, and the others render.

PNG export defaults to the CPU and needs no display or GPU. Add `--wgpu` to `avenger render` for a single PNG or a PNG batch with `--all`. This requires a working WGPU adapter. If initialization fails, omit the flag to use the CPU. The Quarto engine uses the CPU for static PNGs.

PNG scale must be finite and positive. Each side truncates to whole pixels after scaling and must be at least one pixel. CPU output supports up to 67,108,864 pixels. WGPU output is limited to 8192 pixels per side. Antialiased edges and compressed file sizes can differ between renderers.

`avenger view <CHART>` opens a native window on the result of a chart script, or of a cell, named as `render` names it, and keeps it current. The window shows the result: the chart alone, live, so it pans, zooms, selects, and shows its tooltips, or the table of the result, whose columns and rows resize, whose chart cells open their charts over the table until Back or Escape, and whose cells run their charts' apps with Interactive cells. A table without charts, such as a table of millions of rows, reads its rows a page at a time as it scrolls, with its row count over it, so it shows at once and never collects. Two buttons switch between the light and the dark color scheme, which starts from the system's, or from `--color-scheme light|dark`. A window follows its brushes and its widgets through the live graph of its chart, as a page follows them through the graph of its document: the window builds the graph when the chart runs, and a change runs the graph again, which builds no plan of the script and cuts no graph. The live charts of the window share the script's selections: a brush in one chart restyles the others at once, and when the script's query reads the selection, as `WHERE brush` does, the window runs the graph again with the brush's clauses as the brush reports them, at most once in its tool's `throttle` during a drag and always when it settles. When the pointer rests or presses on a plot whose selection the graph reads, a box that selects cells or a point selection, the window aggregates the rows of the charts that filter by the selection by the cells of the box, or by the keys of the point selection, once. Each move of the brush then reads those cells and not the rows. The charts that the cells cannot answer, such as a chart of rows or a median, filter their rows again at each move, as do all the charts of an `interval(cell => 0)` box. Such a run takes the query that the window's last run analyzed, with its graph, and a change of the chart's files analyzes the chart again. A run takes the clauses that the brushes left, through edits of the files, and each live chart keeps its views and its brushes. The live charts share the script's variables too: a control that sets a variable, as `slider(&bins, domain => [5, 50])` or `text_input(&query)` does after `IMPORT MODULE avenger.controls.*;`, updates the copies in the other charts, and when the script's query reads the variable, directly or through a `SET` or a `DEFAULT` of another variable, the window runs the graph again with the control's value in place of the variable's `DEFAULT`, which computes each such `SET` and `DEFAULT` again. A table without charts holds no brush and no widget, and alone in its window it follows no change.

When an edit rebuilds the live graph, the window keeps compatible variable values, table rows, selections and timer deadlines. Event streams continue numbering rows and start with empty queues and fresh pattern matchers. The window sends one [`reload` event](../avenger-sql/SPEC.md#live-edits) before drawing the new result so controls can end a drag or clear a hover. If the edit fails, the previous graph keeps running.

A window runs the statements with a schedule of its script, each a `SET` or a `CREATE TABLE` with `OPTIONS (every = ...)`, through the same graph: once when the chart runs, and then at each period, a number of milliseconds or each frame of the window, which then draws frame after frame. At a tick, the window gives the graph the events that it holds and the time of the tick, the graph runs the statements that are due at that time, each with the values of that time, and when a value or the rows of a table changed, the graph runs again and the window shows the charts whose rows changed. While the script holds a statement of each frame, a statement with the option `enabled`, or a period of an expression that waits for a number, each frame of the window runs one pass, and nothing runs between the frames: the events wait for the next frame, and a period of milliseconds is due at the first frame at or after its time. The graph keeps the times of the periods, so a tick that runs late does not delay the ticks after it, and it tells the window when it wants its next tick. A frame waits at most 4 ms for the pass of the frame before it and for its charts to prepare, so a pass that ends as a frame starts shows in that frame and not a frame later. A table without charts follows no schedule. A run takes the values that the widgets left, with the clauses of the brushes, through edits of the files, and the chart of each run declares them, so each widget keeps its value. A run takes a value only for a variable that a widget of the script sets. After an edit of the `DECLARE` of such a variable to another type, the next run drops the value that its widget left, which no run casts, and starts from the `DEFAULT`. The live charts hold their layouts across the runs of a brush or a widget, so their plots stay still while their axes and their legends change, and they lay out again at the sizes of their content after a change of a file.

A window shows a query with the queries of its file that change it and that it changes, as a column that scrolls. The queries of a file are the cells of a document that have values, or the queries of a chart script. A query changes another when a native tool or a selection assignment writes a selection that the other filters or restyles by, or when its widget sets a variable that the rows of the other depend on. The column holds the query, the queries that change it, through any chain, and the queries that it changes, in the order of the file. So a chart shows with the slider that filters it and with the chart whose brush filters it, and a chart with a brush shows with the charts that its brush filters, as in the document's page. Two charts that only follow one brush do not show with each other. Each chart of the column takes the width of the window and the height that it needs there, and the charts run from one graph. A table of the column has one height and its own scroll, and a table without charts that reads a selection or a variable of the column follows it. A document's column shows the headings that lead to its cells, without the document's prose, and a cell's `fig-cap` under its chart. The column opens at the query of the target, which carries a mark at its left, and it keeps its place through the edits of the file. The wheel zooms a chart under the pointer while a navigation of the chart is active, and scrolls the column elsewhere. A chart that is far from the visible part of the column frees its app, and keeps its selections, the values of its widgets, its views, and its modes for when it shows again. A query that does not run shows its errors over what it showed before, and the other queries still run. A column whose graph does not build, as when the `DEFAULT` of a widget's variable gives another value in each run, fails the run, with the error in the bar.

A target that names a file alone, as `avenger view charts/revenue.av.sql` and `avenger view reports/overview.av.qmd` do, shows every query of the file in the column, from its top. A query that no other changes and that changes no other shows alone, as one result, and so do a statement that makes a table and a query of a cell that is not the value of its cell.

The window watches the project's files. A script edit reruns the chart. A module change can rerun importers. A data file change reruns readers. A CSS edit restyles the window. A manifest edit reopens the project.

The window opens at once, in front and with focus, and says that the project loads until its result is ready. Its title names its target: the file, and for a target at a line, the statement's line, its cell, and what it shows, as `overview.av.qmd:40 · cell 2 · query 1` or `sales.av.sql:12 · table sales`. A target at a line keeps its statement as lines change around it: the script's value stays its last query, a table keeps its name and its occurrence, and another query its ordinal among the queries, and the title follows the statement's line. A statement that its key no longer finds keeps the result before, with an error that says so, as "`sales.av.sql` has no table `sales` any more". Closing the window exits with status 0.

`avenger dap` is a debug adapter of a query's stages: it speaks the Debug Adapter Protocol on standard input and output, and shows each stop in a window as `view` shows a result. In pipe syntax every prefix of a query is a query, so a stop at a `|>` shows the rows that enter its operator, by running the script's text cut before the `|>`, and a stop at a statement's result shows its rows, its table, or its chart. A `launch` request names the target as `view` takes it, in its configuration's `target`, as `{"target": "charts/revenue.av.sql"}`, `"charts/revenue.av.sql:12"`, or `"report.av.qmd#2"`, and its `stopOnEntry` stops at the first stop. A session walks the target's script in order: each statement with rows through the target's statement, the rows that enter each top-level operator of its query, then its result. A session of a cell walks the statements of the cell's part: those of its own cell, and those of the earlier cells that its statement reads. A breakpoint on a `|>` line binds to its operator's stage, on a statement's first line to its result, and on another line of a statement to the statement's next `|>` line. A breakpoint on a line of no statement, of a statement without rows, such as `DECLARE`, or of another file stays unverified, with its reason. The console also says where a breakpoint of the target's file that moved stops, and why one takes no stop, since an editor may draw a breakpoint at its own line and show no message. `next` and `stepIn` move to the next stop, `stepOut` to the statement's result, `continue` to the next breakpoint or the target's result, `stepBack` to the stop before, and `reverseContinue` to the breakpoint before. A stop's frame names its operator, as `|> WHERE`, or its result, as `result` or `table heavy`, at its line. Its scopes are `Stage`, or at a result `Result`, with the columns and their types, the row count, and the rows in chunks of 100, each row with its fields, where a chart opens into its layers, as `layer 1 (bar)`, or `plot 2 › layer 1 (bar)` in a chart of several plots, and `plot 2 (Origin = Europe) › layer 1 (bar)` in a facet's cell, each with the columns and the rows of the table that its mark draws, where each column names the channels that encode it, as `y: COUNT(*)`, and `Script`, with the variables that the script declares and their values at the stop. A stage that fails shows its errors in the window and in the debugger's console. At a result whose chart fills the window, the scopes also hold the chart's state, which follows the chart as the reader works with it: `Selections`, each selection's clauses, as `Horsepower 80.0 to 140.0`, `Widgets`, each widget's value, `Scale Domains`, each scale's domain as the chart draws it, `50.0 to 200.0` for an interval, the visible one after a pan or a zoom, and `Europe, Japan, USA` for categories, and `Modes`, the modes that are on. When a gesture settles, at the end of a drag, a zoom, or a click, the console names what it changed, as `brush: Horsepower 80.0 to 140.0`, and the client refreshes its panes: with an `invalidated` event when its `initialize` says it supports one, or else with a `stopped` event at the same frame, with the reason `pause`. The debug console runs pipe operators after the stop's rows, as `|> WHERE amount > 100 |> LIMIT 5`, or a query that starts with `FROM`, after the statements before the stop, so it reads their variables and tables, and answers with its size, as `48 rows, 3 columns`, and its rows as a variable, which the window shows. Under the answer, the console prints the first 10 rows as a grid, each value cut to 40 characters, and how many more rows there are. `setVariable` gives a variable of `Script` a value of its type, as `min_weight` to `3500`, which takes the place of its `DECLARE`'s and its `SET`s' values, and the stop runs again; a value of another type is an error that names the type. The variables of the other scopes are read-only, as their `presentationHint` says. The session follows the project's files as `view` does: a change that runs the chart again runs the stop again, found by its operator's ordinal in its statement, or at the target's result when the stop went away, says so in the console, binds the breakpoints again, and stops again with the reason `pause`. `restart` opens the project again at the same stop. `--headless` answers the same requests without a window.

`avenger tables` lists public tables and views. `avenger schema shop.monthly.totals` lists the columns in one. The catalog column holds the module name and the schema column holds the path within it, or an empty string at the top level. Both commands print the corresponding `avenger query` command on standard error. With `--json` the object includes the query text.

`avenger query <SQL>` runs a query in the project's session, as a chart script of the project runs, with direct access to full paths such as `shop.monthly.totals`, and prints its rows. A query of the command line also reads the tables of `INFORMATION_SCHEMA`, BigQuery's views of the project's definitions, as `avenger query "FROM INFORMATION_SCHEMA.COLUMNS |> WHERE table_name = 'cars'"`, and `avenger-sql/SPEC.md` lists them. `-f FILE` takes a project chart script (`.av.sql`), a cell (`.av.qmd#LABEL` or `.av.qmd#NUMBER`), or a statement at a line (`FILE:LINE`) as in `render`. The rows print as a table by default, or by `--output`: `csv`, `json` (an array of objects), `parquet`, or `arrow` (an Arrow IPC file). `-o FILE` writes them to a file, in the format of its extension unless `--output` names one. Parquet and Arrow go to a file or a pipe, and not to a terminal. `--limit N` keeps the first `N` rows, and `--limit all` every row. Without it, rows that print keep the first 10, and rows that `-o` writes keep every row. A limit that cuts rows off says so on standard error. A chart prints as `<chart>`, except in Parquet and Arrow, which keep its bytes, as `render` reads them. The rows collect before anything prints, so a query that fails prints no rows, and its errors print on standard error, as `check` prints them, at their places in the query: `<query>:LINE:COLUMN` for a query of the command line. `--explain` prints DataFusion's logical and physical plans in place of the rows.

`avenger charts` lists the chart scripts of the project and the cells of its documents, by the names that `render` and `view` take, a cell by its label when it has one, each with the columns of charts of its result. The queries plan and do not run. A query that does not plan lists its error and fails the command.

## Scripted interaction

`avenger interact TARGET --script FILE` plays a chart offscreen. Use the same project script, `report.av.qmd#LABEL`, or `FILE:LINE` as for `view`. For example, `avenger interact report.av.qmd#sales --chart 2.revenue --script -` sends input to the chart in row 2 of the `revenue` column of the `sales` cell's result. Rows start at 1. With one chart column, `--chart 2` is enough. Omit `--chart` for a single row with one chart column.

Use `show charts` to see the sizes and 1-based chart numbers across the session. It marks the chart that receives input. Without `--size`, that chart uses its natural dimensions. Use `show rows 3` to inspect the third chart in the session without changing the input chart. The other charts follow changes to shared selections and variables.

For example, from the repository root, save these lines as `bird.txt`.

```text
key Space
show variable phase
wait 250ms
show query FROM bird |> SELECT foot, head
repeat 4
  key Space
  wait 900ms
end
show query FROM pipes |> ORDER BY edge
wait 3s
show variables
```

```sh
avenger interact examples/quarto-events/reports/events.av.qmd:826 --script bird.txt
avenger interact examples/quarto-events/reports/events.av.qmd:826 --script bird.txt --record bird.mp4 --video-scale 2
```

The bird game calls `RAND()` to place each opening. The same script can encounter different pipes on each run.

Each line sends input, asks for a report, or controls playback. Blank lines and comments starting with `#` are ignored. Join single-frame inputs with `;` to deliver them together. Quoted text and the SQL after `show query` keep their own punctuation.

| Script line | Effect |
| --- | --- |
| `move X Y [over DURATION]`, `leave` | Move immediately or in equal steps, or leave the chart. A timed move requires a starting position. |
| `down [BUTTON]`, `up [BUTTON]` | Press or release at the current pointer position. Use `move X Y` first at startup or after `leave`. |
| `click X Y [BUTTON]`, `dblclick X Y [BUTTON]` | Click or double-click at a point. |
| `scroll X Y DY [dx DX] [over DURATION]` | Scroll at a point by `DY` vertical notches and optionally `DX` horizontal notches. |
| `key KEY`, `keydown KEY`, `keyup KEY` | Tap, hold or release a character or named key such as `Space` or `ArrowLeft`. |
| `type "Hello"` | Type a quoted string. |
| `wait 30f`, `wait 250ms`, `resize 640 400` | Advance time or change the input chart's size. Resizing is unavailable during recording. |
| `repeat 3` … `end` | Repeat a block. Blocks can nest. |
| `show charts`, `show rows [N]` | List the charts and their sizes or preview the chosen chart's first data table. |
| `show variables`, `show selections` | List live state. Use `show variable NAME` or `show selection NAME` for one entry. |
| `show events` | Print captured rows since the last request for events. |
| `show query FROM items \|> AGGREGATE COUNT(*) AS n` | Query current values and tables without advancing the clock. |
| `shot PATH` | Save the current input chart as PNG, SVG or PDF. |
| `log off`, `log changes`, `log frames` | Print only requests, also print changes, or print each frame. Set the initial level with `--log`. |

Use `shot chart.png` for a simple path. For spaces, `#` or semicolons, use a JSON string as in `shot "frame #1; mid-drag.svg"`. Quoted paths use the same escapes as `type`.

PNG snapshots, video frames and profiled draws use the CPU by default, so you can run the whole session without a display or GPU. Add `--wgpu` to use a WGPU adapter. SVG and PDF snapshots are unaffected. Recording still requires a video encoder.

Snapshots and recordings use the project's image root. If a local or remote image mark fails to load or exceeds `--timeout`, playback continues and the output may omit the image. The first failure for each URL produces a warning on standard error. With `--json`, look for a `diagnostic` on standard output with `severity` set to `warning`, the chart path and a null `range`. Warnings leave the exit status unchanged.

A timed move requires a known pointer position, even for `over 1f`. Use `move X Y` to set the starting point at startup or after `leave`. A `click`, `dblclick` or `scroll` also sets the position.

Use `--size 800x500` for a fixed canvas. Measure positions from its top left in logical pixels. A PNG shot always has one pixel per logical pixel. To drag, send `move 120 80`, `down`, `move 300 200 over 1s`, and `up` on successive lines. Use `move 120 80; down` to move and press in a single frame. The button can be `left` (default), `middle` or `right`. Add `+shift`, `+ctrl`, `+alt` or `+meta` to a button, wheel or key line. Hold a modifier across several lines with `keydown Shift` and `keyup Shift`.

Positive `DY` moves content down and positive `DX` moves it right. Both amounts can be fractional. Use `over DURATION` to spread both amounts evenly across frames, one wheel event per frame. Read each event’s `wheel_x` and `wheel_y` in `show events` or `avenger.events`.

Built-in navigation adds the two amounts and zooms in around the pointer for a positive sum or out for a negative sum. Navigation uses at most two notches per wheel event. The event log keeps the full amounts.

```text
scroll 300 200 2             # Zoom in two notches at (300, 200)
scroll 300 200 -3 over 1s    # Zoom out three notches over one second
scroll 300 200 0 dx 2        # Scroll horizontally
scroll 300 200 -3 dx 1.5 over 3f  # Send (0.5, -1) each frame
```

Frame zero starts at `2026-01-01T00:00:00Z` and runs without input. Change the start with `--start` and the default 120 ticks per second with `--fps`. A tap takes two ticks. Reports and screenshots take no ticks.

A step's `time` marks the start of its frame. In `show query`, `CURRENT_TIMESTAMP()` reads the start of the last completed frame. A report's `time` counts elapsed seconds through the end of that frame. At `--fps 100`, frame zero starts at `--start` and the first report shows 0.01 seconds. After `wait 10f`, SQL reads 0.10 seconds past `--start` and the report shows 0.11 seconds.

Use a positive whole number followed by `f` to advance an exact number of simulation ticks with `wait`, `move`, or `scroll`. At `--fps 60`, both `wait 30f` and `move 300 200 over 30f` take half a second regardless of `--video-fps`. Durations in milliseconds or seconds round up to whole ticks.

`show variables` and `show query` use the last assignment to each variable before the chart query. They include variables in the script or selected cell even when the chart does not draw them. Reading a value does not advance the clock or run its `SET` again.

A layered chart can have several data tables. `show rows [N]` previews only the first table of chart `N` (the input chart by default). In the bird example above, `show rows` returns the sky's single row, `far = 100`. Use `show query FROM bird |> SELECT foot, head` to inspect the bird's position or `show query FROM pipes |> ORDER BY edge` to inspect the pipes.

`show rows` and `show query` preview up to 10 rows. To choose a different page size, end `show query` with `|> LIMIT N`. For stable pages, order by a unique key and use `OFFSET` before sending more input. For example, these requests read up to 25 events each from the same point in time.

```text
show query FROM UNNEST(GENERATE_ARRAY(1, 100)) AS n |> ORDER BY n |> LIMIT 25
show query FROM UNNEST(GENERATE_ARRAY(1, 100)) AS n |> ORDER BY n |> LIMIT 25 OFFSET 25
```

In JSON, `total_rows` counts rows returned by the SQL query after any limit and offset. A preview that omits rows sets `truncated` to `true`, gives the omitted count in `more`, and includes a paging `hint`. A complete SQL page has `truncated: false` and `more: 0` even if the source has another page.

With `--script -`, send one line at a time. A repeat block runs after its closing `end`. The clock stays still while the command waits for input. Send a request after input to receive a reply. With `--json`, each reply is one JSON object per line with a `version` and `kind` (`step`, `report`, `diagnostic`, `video`, `profile` or `end`). The final `end` has the exit status.

In a stream, invalid commands and failed `show` or `shot` requests print a diagnostic and leave the session open. Retry the request with the same chart state, held inputs and virtual time. The final status is 1 even after a successful retry. If validation fails inside a `repeat`, the entire outer block is skipped. During playback a failed inspection skips only that request. Chart and recording errors stop the session. A script file is checked before playback and stops on any error.

A recording replaces its destination only when playback finishes and encoding succeeds. A stream that recovers from errors saves its video on close, even with exit status 1. A fatal error or closing stdin inside an unfinished `repeat` discards the temporary recording and preserves any existing file.

Recordings use [Android Open Source Project cursors](src/interact/cursors/NOTICE) on every platform. The cursor follows the chart tool and scales with the video. Use `--color-scheme light` (the default) for a black cursor with a white outline, or `--color-scheme dark` for a white cursor with a black outline. To read the artwork credits and Apache 2.0 license, run `avenger interact --cursor-license`.

Both `--video-fps` and `--video-scale` require `--record`. Use `--video-fps` to change the default 30 samples per second. `--video-scale 2` doubles both video dimensions while preserving the chart's input coordinates. The scale must be positive and at most 16, with each scaled dimension between 1 and 16384 pixels. CPU frames support up to 67,108,864 pixels total. WGPU frames support up to 8192 pixels per side. Only the recording shows the cursor, expanding click rings and key labels. End with `wait 700ms` to let them fade. On macOS, MP4 and MOV use native H.264 encoding. Other formats and platforms require ffmpeg. Use `--ffmpeg PATH` to choose an executable, or supply custom output arguments after `--`, for example `--record out.webm -- -c:v libvpx-vp9 -crf 40 -b:v 0`. Both options force ffmpeg. Recording reads the offscreen chart directly and needs no desktop capture permission.

### Profile an interaction

Run `avenger interact chart.av.sql --script drag.txt --fps 60 --profile` to see which frames took longer than 16.67 ms to update. The summary goes to stderr. With `--json`, a single `profile` record follows any video report and precedes `end`. Each of the five slowest frames identifies the input line, global frame and frame within the command. Counts start at 1 after setup. Waits count. Inspections and time waiting for stdin do not.

The wall interval covers input and focus handling, the graph update (including streams and scheduled SQL), result queries and publication, and preparation of the scenes across all linked charts. Recording and reporting appear separately. The budget comes from `--fps`. Replay runs offscreen without waiting for a display, so an overrun does not establish that a window dropped a frame.

The `with_input` and `with_changes` rows show wall time on frames with captured input and frames where the SQL session replaces a chart or publishes a selection to the charts. A frame can belong to both groups. Resizes, local brushes and hover effects can change pixels without a session update. Percentiles use a bounded histogram with three significant digits and nearest ranks. Ranks beyond one hour are unavailable. Counts, sums and maxima remain exact. The CPU ratio divides process CPU time across all threads by wall time for the same valid samples. It can exceed 1. Background work can overlap these intervals. CPU measurements can be coarse or unavailable.

### Inspect individual frames

`--profile-out data/frames.parquet` enables profiling and saves each frame in a new local file after playback completes. Choose an existing directory and an unused file name. An incomplete script or failed encoder discards the file. A live session that reaches EOF after a recoverable command error saves the successful frames. The profiler passes batches of up to 4,096 rows to the Parquet writer. Each row group holds up to 65,536 rows. Parquet metadata grows with the number of row groups.

To read the result in the same project, save this module as `modules/perf.av.sql` under a project with the default data root.

```sql
MODULE perf;
CREATE PUBLIC EXTERNAL TABLE frames
OPTIONS (format = 'PARQUET', uris = ['frames.parquet']);
```

At 60 fps, this query skips three seconds of warmup and finds the slowest updates.

```sh
avenger query 'FROM perf.frames |> WHERE frame > 180 |> ORDER BY wall_ns DESC |> LIMIT 5'
```

`frame` counts simulation frames across repeats. `line` and `step_frame` identify the command and its local frame. `virtual_ns` gives its start time on the replay clock. All columns ending in `_ns` use nanoseconds. Compare `wall_ns` with `input_ns`, `update_ns`, `results_ns` and `prepare_ns`. `over_budget` compares `wall_ns` alone with the frame budget, even when measuring draws. `input_rows` counts captured input and `event_rows` counts recorded events, including timer events. The file omits command text and event contents. Optional measurements are null when disabled.

### Measure offscreen drawing

```sh
avenger interact chart.av.sql --script drag.txt --fps 60 --profile-render
avenger interact chart.av.sql --script drag.txt --fps 60 --profile-render --wgpu --profile-scale 2 --profile-out draws.parquet
```

`--profile-render` draws the selected input chart once per frame, even when nothing changes. Frame zero warms the renderer. Update time still includes all linked charts. The additional `update_render` distribution, budget counts and slowest frames use the sum of update wall time and draw time for each frame. `render_changed` includes draws when the SQL session replaces the selected chart or publishes a selection. The `target_changed` column identifies those frames. `--profile-scale` defaults to 1 and accepts a positive value up to 16. Each scaled dimension must be between 1 and 16,384 pixels. CPU draws allow up to 67,108,864 pixels in total. WGPU allows up to 8,192 pixels per side. The scale leaves logical coordinates and screenshots unchanged. Run video recording separately to measure it with `--profile`.

The probe waits for images in new scenes before starting the draw timer. CPU rendering reuses the combined scene until a layer or the chart size changes and produces pixels in memory. WGPU retains unchanged layers and waits for the submission to complete without copying pixels back. `submit_ns` includes scene installation and command preparation. `wait_ns` measures the subsequent wait, which can include earlier work in the queue. A window can overlap this work across frames. Neither measurement gives GPU execution time or display latency. The Parquet columns `installed`, `prepared`, `texture_upload_bytes` and `texture_bytes` describe the bottom WGPU layer. The last two count image texture uploads and resident image texture bytes.

## Output

Results go to standard output, and the counts of errors and warnings and the errors that keep a command from running go to standard error. Text output has colors on a terminal, and `NO_COLOR` turns them off. A diagnostic prints as `path:line:column: severity: message`, with the line of the text and a marker under its range, and its help after `= help:`. Paths are relative to the current directory when they are under it. Lines and columns start at 1, and a column counts characters. An error of a whole file, such as the failure of a chart's query, has no line and column, and the same error of a cell is at the cell's first line.

`--json` prints one JSON object, whose shape changes only with its `version` field. `check` prints `{"version": 1, "diagnostics": [...]}`, where each diagnostic has `path`, `range` (with `start` and `end` lines and columns and the `bytes` of the range in the file, or `null`), `severity` (`error` or `warning`), `message`, `help`, and `source` (`syntax`, `analysis`, `project`, `loader`, `typst`, `style`, or `run`). A diagnostic can include a `code` such as `raw-stream`. With `--events`, `check` includes an `events` array. Each entry has a `path`, a `range`, an `outcome` (`stream`, `input` or `initial`) and a `text` description. `fmt` prints `{"version": 1, "formatted": [...]}`, or with `--check`, `{"version": 1, "unformatted": [...]}`. `render` prints `{"version": 1, "written": [...]}`, the images that it wrote, and its errors as `check` prints them, with the source `render` for an error of the result or of a picked chart. `tables` and `schema` print the object of `query` with `query`, the text of their query, and `diagnostics`, diagnostics from the listing. `query` prints `{"version": 1, "columns": [...], "rows": [...], "more": false}`, where each column has `name`, `type`, and `chart`, each row is an object, and `more` says whether the limit cut rows off, or with `--explain`, `{"version": 1, "plans": [...]}`, each with `type` and `plan`. `--json` and `--output` both choose what `query` prints, so they don't go together, except with `-o`, where `--json` prints `{"version": 1, "written": [...]}`. A query that fails prints its errors as `check` prints them. `docs` prints `{"version": 1, "entries": [...]}`, where each has `kind`, `name`, and `markdown`, or for a search, `{"version": 1, "results": [...]}`, where each has `name`, `kind`, `summary`, and `alias`, the name of another dialect that found it, or `null`. `complete` prints `{"version": 1, "range": {...}, "items": [...], "more": false}`, where each item has `label`, `kind`, `detail`, and `insert`, and `signature` prints `{"version": 1, "signatures": [...]}`, where each has `label`, `active`, `documentation`, `parameter`, and `parameter_documentation`. `charts` prints `{"version": 1, "charts": [...]}`, where each has `target`, `cell` and `label` (or `null`), `charts`, the names of its columns of charts, and `error`.

## Exit status

| Status | When |
|---|---|
| 0 | The command succeeded: no errors, or no file that needs formatting. Warnings do not change the status. |
| 1 | `check` found errors, `fmt --check` found a file that needs formatting, a chart or a query failed, a chart did not plan for `charts`, nothing matched for `docs`, or nothing was at the position for `docs --at`, `complete`, or `signature`. |
| 2 | The command could not run: a usage error, a path that does not exist, a file that is not a script, a module, or a stylesheet, a file or directory outside every project, a table that the project lacks, or a project whose manifest cannot be read. |

No command prompts.

### Migrating local definitions

Remove `TEMP` or `TEMPORARY` from script definitions. In a load, replace `LOAD DATA INTO TEMP TABLE t` with `LOAD DATA INTO t`. A query table holds one result for its readers. Choose `CREATE VIEW` for a query that should expand at each use. The editor offers both fixes for an untyped query table without a schedule. Use `check --events` to inspect stream dependencies and statement triggers.

## Styles for a script

Write `IMPORT STYLESHEET 'brand.css';` in a script or cell. Bare paths resolve under the styles root, and `./` or `../` paths resolve relative to the declaring `.av.sql` file (matching `OPTIONS (stylesheet = '...')` on modules, components, and tools). CSS files resolve their own `@import` paths relative to the importing file. The project default comes first, then the script imports in order, then command-line overrides. Explicit mark options have priority. All cells in a document share the imports.
