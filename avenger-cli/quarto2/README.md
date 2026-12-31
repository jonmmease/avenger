# The avenger engine of Quarto 2

Use `.av.qmd` for documents with Avenger cells. An HTML render of `report.av.qmd` writes `report.av.html`. `avenger quarto2-init` creates an empty `avenger.toml` when the destination has no project. The engine leaves ordinary `.qmd` documents unchanged.

The engine extension runs the `{avenger-sql}` cells of a Quarto 2 document through `avenger quarto2-engine`, which draws their charts. q2's core writes the cells and their figures from the engine's notebook record of the outputs, so captions, labels, cross-references, and the options that show or hide a cell's code and outputs work as they do for a Python cell. The `avenger` binary embeds the extension, and `avenger quarto2-init` installs it in a project.

- `_extensions/avenger/`: the extension. `src/avenger-engine.ts` is its source, and `dist/avenger-engine.js`, committed, is its bundle, which `q2 call build-ts-extension` builds in this folder, or `npm run build` here.
- `grammars/avenger-sql/`: the grammar that q2 highlights the cells' code with, from tree-sitter-avenger-sql, which `quarto2-init` writes to a project's `_quarto/grammars/avenger-sql/`. `scripts/sync-grammar.mjs --grammar-root PATH` copies it from a checkout of tree-sitter-avenger-sql whose wasm is built (`node scripts/build_wasm.mjs` there), adds the export `tree_sitter_avenger-sql` that q2 looks for, renames the two captures that q2's palette names otherwise, and records the grammar's commit in `UPSTREAM`. `--check` compares a sync with the committed files.
- Compiled Wasm runtime: not checked into Git. `avenger-cli` embeds the 4 plain JS modules directly from `avenger-chart-web/element/` and `avenger-query-web/runtime/`, and loads the 4 compiled files (`avenger_{chart,query}_web.{js,_bg.wasm.gz}`) from `AVENGER_QUARTO2_RUNTIME_DIR`, `target/quarto2-runtime/`, or the user cache (`~/.cache/avenger/quarto2-runtime` / `%LOCALAPPDATA%\avenger\quarto2-runtime`). Run `scripts/fetch-runtime.sh` to download the latest nightly build from the `quarto2-runtime-nightly` GitHub Release (updated by `.github/workflows/runtime.yml` on schedule / `workflow_dispatch`), or `scripts/build-runtime.sh` to build locally into `target/quarto2-runtime/`. Release binaries pass `--features embed-runtime` to embed those 4 files directly. Tests (`quarto2_engine.rs`, `tests/e2e.mjs`) automatically use stub files when no runtime is present.
- `loader.js` reads the page configuration and imports the chart element when the first chart approaches the viewport.
- `tests/avenger-engine.test.ts`: its tests with a fake `avenger`, `node --test tests/*.test.ts` with Node 24, which runs TypeScript by stripping its types.
- `tests/e2e.mjs`: renders of the documents of `tests/fixtures/` in a temporary project that takes the extension by `q2 add` of this folder, with `avenger` from `AVENGER` or `PATH`.

## Shared assets

Interactive pages share immutable files under `_avenger/published/`. The engine names each file by the SHA-256 hash of its contents. The page configuration in the HTML lists the URLs of the runtime files, fonts and any functions it needs. Changing a function gives that module and its graph new URLs. Other chapters can keep using earlier versions.

Keep `"_avenger/**"` in Quarto's `project.resources`. Public sites can serve the hashed files with `Cache-Control: public, max-age=31536000, immutable`. To discard unused files, remove `_avenger/published/` before a full rebuild of the book.

## JavaScript functions

Review the functions and [their dependencies](../README.md#javascript-libraries) before setting `AVENGER_ALLOW_JS=1`. Serve live documents over HTTPS or localhost. Functions run in the ordinary query worker with access to the site and network. The worker imports the bridge and function modules directly from the site. Serve the JavaScript files with a JavaScript MIME type. Readers need no access to jsDelivr.

Quarto puts the function IDs, definitions, signatures and module URLs in the page configuration. When the page opens its graph, the worker binds its functions and checks that the graph uses exactly those IDs. The page trusts the site to serve the published modules.

Use `AVENGER_OFFLINE=1` to require local copies at render time. The [soccer report](../../examples/quarto-soccer/) includes its dependencies in the project so it can render with an empty cache.

## Page images

Use `image => 'logos/acme.png'` for `images/logos/acme.png` beside the project's `avenger.toml`. Scripts, native windows, Quarto stills and interactive pages resolve paths from the same directory. The image root is independent of `[data]`. To change it, configure a subdirectory of the Avenger project in `avenger.toml`. For example, this setting makes the same chart read `assets/photos/logos/acme.png`.

```toml
[images]
root = "assets/photos"
```

**Everything eligible in this directory is public.** A brush or widget can select a filename that the first draw never uses. The engine copies the complete eligible tree into a separate folder per Avenger project under `_avenger/images/`. The page's `imageBaseUrl` points directly to that folder, including from a nested report. Use literal filenames, including spaces, `#` and `%`.

Local images must have a `.png`, `.jpg`, `.jpeg` or `.svg` extension, regardless of case. The image root cannot be the project directory. Absolute paths, `file:` URLs and paths that escape the image root are invalid. Hidden files, child projects, symlinks and generated directories (`_avenger`, `_output`, `_site`, `_book`, `_extensions`, `_quarto` and `*_files`) are excluded. HTTP(S) and `data:` URLs stay unchanged.

An interactive render refreshes its project's copies, including removals. Keep `"_avenger/**"` in Quarto's `project.resources` so the output receives the files. Static renders skip publication. If publication fails, the engine warns and keeps the still images for that page.

## The size of a chart in a page

A chart of a page draws in a canvas and takes the width of its container, as it takes the size of its window in `avenger view`. Its height is the height that it needs at that width. The page gives the chart the dimensions that its container fixes, and the chart decides the rest:

| Container | The page gives | The chart decides |
|---|---|---|
| An article, or a row of a dashboard that flows | The width of the container, or the `out-width` of it | Its height at that width |
| A card of a dashboard that fills | The width and the height | Nothing: it lays out in the card |
| A cell with `fig-width` or `fig-height` | That size, fixed, in that dimension | The other dimension, when it is free |

The sizes of a script and of a stylesheet mean in a page what they mean in a window:

- A plot without a `width` or a `height` takes the width that it gets. Its height is 200 pixels. A plot that is alone in its chart is taller in a wider chart: 300 pixels from a width of 450, 375 from 600, and 450 from 720. These heights are rules of the base stylesheet, and a rule of a project's stylesheet, such as `plot-area { contain-intrinsic-height: 300; }`, takes their place.
- `width => 400` on a mark fixes the width of its plot at every width of the chart. On a page narrower than the chart then needs, the chart scrolls sideways.
- `coord => cartesian(aspect_ratio => 1.5)` keeps the shape of the plot, so its height follows its width. The rule `plot-area { aspect-ratio: 3 / 2 }` of a project's stylesheet does that for every chart.
- A `facet_wrap` takes the columns that fit its width, so its panels stand in more rows on a narrower page.

A cell narrows its chart with `out-width`, a percentage of the width of its container or a length in pixels:

````markdown
```{avenger-sql}
#| out-width: 60%
FROM cars
|> AGGREGATE mark_symbol(x => weight, y => mpg) AS chart
```
````

A document sets the options of its cells in a block `avenger` of its front matter, and a project sets them in its `_quarto.yml`:

```yaml
avenger:
  out-width: 80%
  static: true
```

- `out-width` is the width of the output of each cell without its own.
- `static: true` makes every chart of the document an image at its natural size, and its page loads no runtime.

A document's `fig-width` and `fig-height` size the charts of its cells without their own.

### Images and canvases

A chart of a page is a canvas or an image, and not both:

- A chart that the page's library draws is a canvas, and has no image. Its element keeps the room of the chart, and draws it when the chart is within one screen of the screen, so the chart has drawn when the reader arrives. The element frees its canvas when the chart is farther than a screen and a half, and keeps its room. Until the chart first draws, the room has the height of the chart at its natural size, so the page moves once when a chart draws at another height.
- A chart whose message is above 100 MB is an image at its natural size, which the engine warns of.
- The page fetches the raster tiles of a map and the images of image marks itself, as the reader pans and zooms, so their servers must allow requests from the page's origin.
- Every chart of a document with `static: true` is an image at its natural size: the size of its own widths and heights, where a plot without one counts at 200 pixels each way. q2 gives the image of a cell with its own `out-width` that width, as a picture that it scales, and the `out-width` of the block has no effect on an image. A cell's `fig-format` and `fig-dpi` apply to images alone.

A chart of a canvas shows as empty room where the page cannot draw it: without scripts, in a browser without WebGPU, in a page opened from disk, and in a print of a part of the page that the reader has not scrolled near. `static: true` gives a document images for those readers.

## Widgets and dashboards

A panel can set variables that other cells read directly or through selection assignments. The page reruns dependent queries when the values change. See [filters.av.qmd](../../examples/selection-set/reports/filters.av.qmd).

A brush reaches the charts of every other cell too. When the pointer rests or presses on a plot whose box or point selection the document's queries read, the page aggregates the rows of the charts that filter by the selection once, by the pixels of the box or by the keys of the point selection. Each move of the brush then reads those cells and not the rows, so the charts follow a drag over tables that the page could not filter again at each move. A chart of rows, an aggregate without states such as a median, and the charts of a box with `interval(cell => 0)` filter their rows again at each move. `tests/fixtures/crossfilter.av.qmd` is a document of three histograms that filter each other this way.

`tests/fixtures/dashboard.av.qmd` is an example dashboard: two cells of widgets in a sidebar, a slider in the toolbar of a card, and the card's chart, which reads the variables of all three.

````markdown
---
title: Values
format: dashboard
---

## {.sidebar}

```{avenger-sql}
DECLARE bins INT64 DEFAULT 10;
IMPORT MODULE avenger.controls.*;

FROM one_row
|> SELECT slider(&bins, domain => [2, 40], step => 2, title => 'Bins') AS controls
```

## Column

```{avenger-sql}
#| title: Values in bins
FROM UNNEST(GENERATE_ARRAY(1, 200)) AS n
|> EXTEND MOD(n * 37, 101) AS value
|> AGGREGATE mark_bar(x => bin(value, maxbins => bins), y => COUNT(*)) AS chart
```
````

A cell below a `{.toolbar}` heading puts its widgets in a toolbar, and a cell with `#| content: card-toolbar` puts them in the header of the next card.

Publish the entire `_avenger/` directory with the report. Graph pages use a same-origin module worker with the same version as the element, glue and Wasm. Permit it in `worker-src`. See [worker scheduling and errors](../../avenger-chart-web/README.md#graphs-in-a-worker). Static and chart-only pages never start the worker.

To check the rendered pages with Chrome and Playwright installed, run `node tests/e2e.mjs` and pass the directory it prints to `node tests/query-worker-browser.mjs DIRECTORY packaged`. Use `source` to overlay this checkout's scripts on an existing runtime. For an older CLI, render with `node tests/e2e.mjs --baseline` and use `baseline` to measure it unchanged. Set `STRESS=1` for both commands to include the million-flight brush and a 1.5-million-row slider. Set `PROBE_ONLY=1` for the browser check to run graphs without WebGPU.

A checkout installs the extension in a project, as it is, with `q2 add <PATH_OF_THIS_FOLDER> --no-prompt`.
