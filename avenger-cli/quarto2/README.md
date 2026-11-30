# The avenger engine of Quarto 2

The engine extension that runs the `{avenger-sql}` cells of a Quarto 2 document through `avenger quarto2-engine`, which draws their charts. q2's core writes the cells and their figures from the engine's notebook record of the outputs, so captions, labels, cross-references, and the options that show or hide a cell's code and outputs work as they do for a Python cell. The `avenger` binary embeds the extension, and `avenger quarto2-init` installs it in a project.

- `_extensions/avenger/`: the extension. `src/avenger-engine.ts` is its source, and `dist/avenger-engine.js`, committed, is its bundle, which `q2 call build-ts-extension` builds in this folder, or `npm run build` here.
- `grammars/avenger-sql/`: the grammar that q2 highlights the cells' code with, from tree-sitter-avenger-sql, which `quarto2-init` writes to a project's `_quarto/grammars/avenger-sql/`. `scripts/sync-grammar.mjs --grammar-root PATH` copies it from a checkout of tree-sitter-avenger-sql whose wasm is built (`node scripts/build_wasm.mjs` there), adds the export `tree_sitter_avenger-sql` that q2 looks for, renames the two captures that q2's palette names otherwise, and records the grammar's commit in `UPSTREAM`. `--check` compares a sync with the committed files.
- `runtime/`: the runtime of interactive charts, which the binary embeds and the engine writes to a project's `_avenger/runtime/`, with its hash, which the pages' URLs carry: the WebAssembly modules of avenger-chart-web, which draws charts, and of avenger-query-web, which holds avenger-chart-web's library and runs the documents' graphs, each as gzip with its glue, of which a page loads avenger-query-web's when one of its charts runs again in it and the smaller avenger-chart-web's otherwise, avenger-chart-web's `<avenger-chart>` element, and `RUNTIME`, the Git trees of the libraries, of the crates that read the graphs, and of the crates that evaluate and draw a chart, which the build saw, DataFusion's version, and the chart format's version, which a test checks against the checkout. `scripts/build-runtime.sh` builds it as one snapshot, after a committed change of those crates or a change of the chart format.
- `loader.js`: the loader that the engine puts in a page's header, with the page's configuration, which imports the runtime when the page's first chart is within one screen of the screen.
- `tests/avenger-engine.test.ts`: its tests with a fake `avenger`, `node --test tests/*.test.ts` with Node 24, which runs TypeScript by stripping its types.
- `tests/e2e.mjs`: renders of the documents of `tests/fixtures/` in a temporary project that takes the extension by `q2 add` of this folder, with `avenger` from `AVENGER` or `PATH`.

## The size of a chart in a page

A chart keeps its natural size by default: the size of its own widths and heights, where a plot without one counts at the size that the styles give it. A chart at its natural size without a tool or a widget is an image, and a page of such charts loads no runtime. Every other chart draws in a canvas and has no image, as "Images and canvases" states.

A cell opts in to fill with `out-width`, a percentage of the width of its container or a length in pixels:

````markdown
```{avenger-sql}
#| out-width: 100%
FROM cars
|> AGGREGATE mark_symbol(x => weight, y => mpg) AS chart
```
````

The chart then draws in a canvas, which lays it out at the size that it gets. A chart that the page's library does not draw, such as a chart of a geo plot or of image marks, stays an image at its natural size. The page gives the chart the dimensions that its container fixes, and the chart decides the rest:

| Container | The page gives | The chart decides |
|---|---|---|
| An article, or a row of a dashboard that flows, for a chart with `out-width` | That width of the container | Its height at that width |
| A card of a dashboard that fills | The width and the height | Nothing: it lays out in the card |
| A cell with `fig-width` or `fig-height` | That size, fixed, in that dimension | The other dimension, when it is free |
| Any container, for a chart without `out-width` | Nothing | Its natural size |

The sizes of a script and of a stylesheet mean in a page what they mean in a window:

- A plot without a `width` or a `height` takes the width that it gets, and keeps the height that the styles give it.
- `width => 400` on a mark fixes the width of its plot at every width of the chart. On a page narrower than the chart then needs, the chart scrolls sideways.
- `coord => cartesian(aspect_ratio => 1.5)` keeps the shape of the plot, so its height follows its width. The rule `plot { aspect-ratio: 3 / 2 }` of a project's stylesheet does that for every chart.
- A `facet_wrap` takes the columns that fit its width, so its panels stand in more rows on a narrower page.

A document sets the options of its cells in a block `avenger` of its front matter, and a project sets them in its `_quarto.yml`:

```yaml
avenger:
  out-width: 100%
  static: true
```

- `out-width` is the width of the output of each cell without its own.
- `static: true` keeps every chart of the document an image, whatever it declares, and its page loads no runtime.

A document's `fig-width` and `fig-height` size the charts of its cells without their own.

In a dashboard, every chart draws in a canvas, and a chart in a card that fills takes the width and the height of the card without `out-width`. In a row that flows, a chart has its natural size, or the width of its `out-width`.

### Images and canvases

A chart of a page is an image or a canvas, and not both:

- A chart at its natural size without a tool or a widget is an image.
- A chart with a tool or a widget, a chart that follows a selection or a widget of the document, a chart with `out-width`, and each chart of a dashboard draw in canvases. Such a chart has no image. Its element keeps the room of the chart, and draws it when the chart is within one screen of the screen, so the chart has drawn when the reader arrives. The element frees its canvas when the chart is farther than a screen and a half, and keeps its room.
- A chart that the page's library does not draw, and a chart whose message is above 4 MB, are images, whatever they declare.

A chart of a canvas shows as empty room where the page cannot draw it: without scripts, in a browser without WebGPU, and in a print of a part of the page that the reader has not scrolled near. `static: true` gives a document images for those readers. q2 then gives the image of a cell with its own `out-width` that width, and the `out-width` of the block has no effect.

## Widgets and dashboards

A cell whose chart holds widgets alone is a panel of controls. Its element fills the width of its container and takes the height that its widgets need there. The widgets of a document write its selections and set its variables, so a widget in one cell reaches the charts of every other cell: the page runs each chart again when a widget sets a variable or writes a selection that its query reads.

`tests/fixtures/dashboard.qmd` is an example dashboard: two cells of widgets in a sidebar, a slider in the toolbar of a card, and the card's chart, which reads the variables of all three.

````markdown
---
title: Values
format: dashboard
---

## {.sidebar}

```{avenger-sql}
DECLARE bins INT64 DEFAULT 10;

FROM one_row
|> AGGREGATE slider(bins, domain => [2, 40], step => 2, title => 'Bins') AS controls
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

A checkout installs the extension in a project, as it is, with `q2 add <PATH_OF_THIS_FOLDER> --no-prompt`.
