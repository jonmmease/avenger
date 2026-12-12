# sql-monaco

Monaco edits the Vega project in memory. avenger-sql-web supplies diagnostics, completion, hover, navigation, references, rename and formatting. A module edit refreshes the preview. This preview uses `styles/main.css` as its fixed entry point and ignores `IMPORT STYLESHEET` in SQL.

## Run

Write the fonts, the project's files, and `manifest.json` into `site/`:

```bash
cargo run --release -p sql-monaco --bin build-site
```

Build the library into `site/lib/`:

```bash
avenger-chart-web/scripts/build.sh avenger-sql-web examples/sql-monaco/site/lib
```

Serve the site:

```bash
python3 -m http.server 8782 -d examples/sql-monaco/site
```

Then open `http://localhost:8782/` in a browser with WebGPU. The page loads Monaco from jsDelivr. The `sql-monaco` entry of `.claude/launch.json` serves the same directory.

The Vega fixture uses the default roots. The editor gets the roles of `.av.sql` files from `chartScripts()` and `modules()`. A local image path such as `logos/a.png` resolves to `project/images/logos/a.png` in the served copy. If you change the image root for this example, update `imageBaseUrl` in `site/editor.js` too. The site builder copies the fixture directory, so use only files you intend to serve.

## Known limitations

- The page runs avenger-sql-web on its main thread, so a slow query or load holds up typing.
- The editor lists the project's scripts, module, and stylesheet, and leaves out its Quarto document, whose cells avenger-sql-web does not edit.
