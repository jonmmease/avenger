# A switch to the wing

Open [the report](shape.av.qmd) to follow a ten-second synthetic passage of play. All coordinates use metres. Each frame has twenty outfield positions and a separate ball position. The area includes the empty space between players.

## Run the example

[shape.av.qmd](shape.av.qmd) defines all three JavaScript functions inline. Each declares `OPTIONS (library = ['d3-polygon@3'])` and reads the exports from `libraries["d3-polygon"]`. Avenger bundles the release pinned in [avenger.lock](avenger.lock). You can run the report without Node.js or esbuild.

Use the default Avenger CLI build. Only enable JavaScript for a project whose code and dependencies you have reviewed. From this directory, check the report and run the [standalone query](inline.av.sql) to get one row per frame for Blue. Both queries use the verified [project copy](vendor/avenger/jsdelivr/) of the jsDelivr module. A fresh checkout needs no network access for the library.

```sh
avenger check shape.av.qmd
avenger query --allow-js --locked -f inline.av.sql
avenger query --allow-js --offline -f inline.av.sql
```

Use `avenger update npm:d3-polygon` to refresh the pin and the project copy. Run `avenger vendor` to restore missing files from the same pin. Commit the lock, module, Git attributes and [license](d3-polygon.LICENSE) together. See the [CLI guide](../../avenger-cli/README.md#javascript-libraries) for supported syntax and trust settings.

For an interactive report, install Avenger’s [Quarto 2 extension](../../avenger-cli/quarto2/README.md). Include `_avenger/**` in the resources if you publish a site.

```sh
export AVENGER_ALLOW_JS=1
export AVENGER_LOCKED=1
export AVENGER_JS_PUBLISH_ORIGIN=http://127.0.0.1:8080
q2 render shape.av.qmd
```

Serve `shape.av.html` at that exact origin. Use the playback control to scrub, step one frame at a time or play the sequence. The pitch and both time series follow the same clock.

For deployment, rebuild with the destination HTTPS origin, without a trailing slash. The package includes the source of the functions the browser needs. Keep secrets out of the project code. A sandboxed frame supervises the query worker. It restricts network access and storage, but a reviewed script can still consume memory or start a child blob worker.

## Read the functions

- The scalar `in_target_zone` tests a player’s position against the shaded zone. Red attacks left, so the SQL rotates its inputs and its zone together.
- The window `hull_order` returns one vertex rank or null per player. SQL chooses the team, frame and player order. Only the line repeats the first vertex to close the outline.
- The aggregate `hull_area` keeps the extreme points of each partial result. Merging two groups takes the hull of their combined vertices. The final area uses the original pitch coordinates.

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

## Use the separate esbuild example

[esbuild.av.qmd](esbuild.av.qmd) draws the same report using `AS FILE`. With the same publication settings, run `q2 render esbuild.av.qmd`. The project includes the generated ES modules under [esbuild/js/](esbuild/js/). Each path starts at the directory containing `avenger.toml`.

To change the [scalar](esbuild/pressing.js), [window](esbuild/hull.js) or [aggregate](esbuild/area.js), edit the JavaScript sources and rebuild with Node.js. The [build script](esbuild/package.json) uses `package-lock.json` and also regenerates the shared tracking data and [zone vertices](esbuild/zone.js). If you change the zone, update the coordinates in the inline functions too.

```sh
cd esbuild
npm ci
npm run build
```

The host checks the declarations without running the module. Native execution uses QuickJS and an interactive page uses the browser’s JavaScript engine in its query worker. Modules can initialize lookup tables and caches when they load. Avenger may reuse a module across calls or load it in a fresh execution context. Keep functions synchronous and make their results independent of call order and earlier calls.

- A scalar module exports a default function. It receives one value per argument for each row.
- A window module also exports a default function. The SQL `OVER` clause partitions and orders the input. Each varying argument is a column. Read nullable values with `xs.get(i)` or iterate the column. Return a dense array with one element per input row, in the same order.
- An aggregate module exports `initialState`, `update`, `merge` and `finalize`. `update` receives a batch of columns after the state. It and `merge` mutate the state in place. A group may span several batches and partitions, so merging partial states must give the same answer in any order. Avenger skips rows with a null input by default. Use `RESPECT NULLS` to pass them through.
