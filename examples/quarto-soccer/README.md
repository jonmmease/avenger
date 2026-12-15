# A switch to the wing

Open [the report](shape.av.qmd) to follow a ten-second synthetic passage of play. All coordinates use metres. Each frame has twenty outfield positions and a separate ball position. The area includes the empty space between players.

## Run the example

Use an Avenger CLI that includes JavaScript support. From this directory, run `avenger check shape.av.qmd` to check the declarations. The example includes the generated ES modules and tracking data. To rebuild them with Node.js, run `npm ci` and `npm run build`. The build uses esbuild to bundle the D3 functions without runtime imports.

Only enable JavaScript for a project whose code and dependencies you have reviewed. A native query needs `--allow-js`. To build a CLI that checks function declarations but omits QuickJS, use `cargo build -p avenger-cli --no-default-features`. For an interactive Quarto 2 site, install Avenger’s [Quarto extension](../../avenger-cli/quarto2/README.md) and include `_avenger/**` in the site resources. Set both environment variables in the process that renders the document.

```sh
export AVENGER_ALLOW_JS=1
export AVENGER_JS_PUBLISH_ORIGIN=http://127.0.0.1:8080
```

Serve the result at that exact origin. For deployment, rebuild with the destination HTTPS origin, without a trailing slash. The package includes the source of the functions the browser needs. Keep secrets out of the project code. A sandboxed frame supervises the query worker. It restricts network access and storage, but a reviewed script can still consume memory or start a child blob worker.

## Read the functions

- [The scalar](pressing.js) tests the point against an example zone. The [zone vertices](zone.js) also generate the shaded outline. Red attacks left, so the SQL rotates its inputs and its zone together.
- [The window](hull.js) returns one vertex rank or null per player. SQL chooses the team, frame and player order. Only the line repeats the first vertex to close the outline.
- [The aggregate](area.js) keeps the extreme points of each partial result. Merging two groups takes the hull of their combined vertices. The final area uses the original pitch coordinates.

## Write a function

Use a string for a short scalar body. For example, this expression converts a tracking frame to elapsed seconds at five frames per second.

```sql
CREATE FUNCTION elapsed_seconds(frame_id INT64)
RETURNS FLOAT64 LANGUAGE js AS r"""
  return frame_id === null ? null : Number(frame_id) / 5;
""";

FROM UNNEST([0, 30, 50]) AS frame_id
|> SELECT elapsed_seconds(frame_id) AS seconds
```

Avenger uses the SQL signature to convert arguments. JavaScript receives `BOOL` as `boolean`, `FLOAT64` as `number`, `INT64` as `bigint`, `STRING` as `string` and SQL `NULL` as `null`. Return the matching type or `null`. For example, the window returns `BigInt(rank)` because it declares `RETURNS INT64`. An exception or invalid result fails the query.

For a library function, bundle the dependencies first. The [build script](package.json) writes self-contained ES modules to `js/`. Each `AS FILE` path starts at the directory containing `avenger.toml`. The host checks the declarations without running the module. Native execution uses QuickJS and an interactive page uses the browser’s JavaScript engine in its query worker. Modules can initialize lookup tables and caches when they load. Avenger may reuse a module across calls or load it in a fresh execution context. Keep functions synchronous and make their results independent of call order and earlier calls.

- A scalar module exports a default function. It receives one value per argument for each row.
- A window module also exports a default function. The SQL `OVER` clause partitions and orders the input. Each varying argument is a column. Read nullable values with `xs.get(i)` or iterate the column. Return a dense array with one element per input row, in the same order.
- An aggregate module exports `initialState`, `update`, `merge` and `finalize`. `update` receives a batch of columns after the state. It and `merge` mutate the state in place. A group may span several batches and partitions, so merging partial states must give the same answer in any order. Avenger skips rows with a null input by default. Use `RESPECT NULLS` to pass them through.
