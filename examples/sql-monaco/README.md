# sql-monaco

Monaco edits the Vega project in memory. avenger-sql-web supplies diagnostics, completion, hover, navigation, references, rename and formatting. A module edit refreshes the preview. This preview uses `styles/main.css` as its fixed entry point and ignores `IMPORT STYLESHEET` in SQL.

## Run

Write the fonts, the project's files, and `manifest.json` into `site/`:

```bash
cargo run --release -p sql-monaco --bin build-site
```

Build the library into `site/lib/`:

```bash
avenger-sql-web/scripts/build-workers.sh
```

Serve the site:

```bash
python3 -m http.server 8782 -d examples/sql-monaco/site
```

Then open `http://localhost:8782/` in a browser with WebGPU. The page loads Monaco from jsDelivr. The `sql-monaco` entry of `.claude/launch.json` serves the same directory.

The Vega fixture uses the default roots. The editor gets the roles of `.av.sql` files from `chartScripts()` and `modules()`. The editor disables image and tile requests in previews. The site builder copies the fixture directory, so use only files you intend to serve.

## Workers

Monaco and the chart renderer run on the page. The language worker accepts edits and answers editor requests while the query worker runs previews. Both workers require a secure context or localhost. The example uses Node.js, wasm-pack and wasm-opt to assemble the worker bundle.

The editor lists the project's scripts, modules and stylesheet. It leaves out the Quarto document because the example does not edit its cells.
