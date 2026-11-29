# The avenger engine of Quarto 2

The engine extension that runs the `{avenger-sql}` cells of a Quarto 2 document through `avenger quarto2-engine`, which draws their charts. q2's core writes the cells and their figures from the engine's notebook record of the outputs, so captions, labels, cross-references, and the options that show or hide a cell's code and outputs work as they do for a Python cell. The `avenger` binary embeds the extension, and `avenger quarto2-init` installs it in a project.

- `_extensions/avenger/`: the extension. `src/avenger-engine.ts` is its source, and `dist/avenger-engine.js`, committed, is its bundle, which `q2 call build-ts-extension` builds in this folder, or `npm run build` here.
- `grammars/avenger-sql/`: the grammar that q2 highlights the cells' code with, from tree-sitter-avenger-sql, which `quarto2-init` writes to a project's `_quarto/grammars/avenger-sql/`. `scripts/sync-grammar.mjs --grammar-root PATH` copies it from a checkout of tree-sitter-avenger-sql whose wasm is built (`node scripts/build_wasm.mjs` there), adds the export `tree_sitter_avenger-sql` that q2 looks for, renames the two captures that q2's palette names otherwise, and records the grammar's commit in `UPSTREAM`. `--check` compares a sync with the committed files.
- `runtime/`: the runtime of interactive charts, which the binary embeds and the engine writes to a project's `_avenger/runtime/`, with its hash, which the pages' URLs carry: the WebAssembly modules of avenger-chart-web, which draws charts, and of avenger-query-web, which holds avenger-chart-web's library and runs the documents' graphs, each as gzip with its glue, of which a page loads avenger-query-web's when one of its charts runs again in it and the smaller avenger-chart-web's otherwise, avenger-chart-web's `<avenger-chart>` element, and `RUNTIME`, the Git trees of the libraries, of the crates that read the graphs, and of the crates that evaluate and draw a chart, which the build saw, DataFusion's version, and the chart format's version, which a test checks against the checkout. `scripts/build-runtime.sh` builds it as one snapshot, after a committed change of those crates or a change of the chart format.
- `loader.js`: the loader that the engine puts in a page's header, with the page's configuration, which imports the runtime when the page's first chart nears the screen.
- `tests/avenger-engine.test.ts`: its tests with a fake `avenger`, `node --test tests/*.test.ts` with Node 24, which runs TypeScript by stripping its types.
- `tests/e2e.mjs`: renders of the documents of `tests/fixtures/` in a temporary project that takes the extension by `q2 add` of this folder, with `avenger` from `AVENGER` or `PATH`.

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

FROM UNNEST(GENERATE_ARRAY(1, 200)) AS n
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
