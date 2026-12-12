# avenger-sql-project

A project starts at the nearest `avenger.toml`. It can live on disk or in an embedded file source. The loader resolves imports, discovers file schemas, runs chart scripts and tracks changes.

```rust
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use datafusion::prelude::SessionContext;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = FileSource::embedded(
        "sales",
        [
            ("avenger.toml", "[project]\nname = \"sales\"\n"),
            ("modules/sources.av.sql", "MODULE sources; CREATE PUBLIC EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);"),
            ("data/sales.csv", "region,revenue\neast,10\n"),
            ("charts/revenue.av.sql", "IMPORT MODULE sources; FROM sources.sales |> AGGREGATE mark_bar(x => region, y => revenue) AS chart"),
            ("styles/main.css", "@import 'std:base.css';"),
        ],
    )
    .await?;
    let project = ProjectFiles::open(source).await?;
    assert_eq!(project.modules()[0].path, "modules/sources.av.sql");
    assert_eq!(project.chart_scripts(), ["charts/revenue.av.sql"]);

    let style = project.load_stylesheet().await?;
    assert!(style.sheet.is_some() && style.diagnostics.is_empty());

    let loaded = LoadedProject::load(project, SessionContext::new()).await?;
    let chart = loaded.files().source().read_text("charts/revenue.av.sql").await?;
    let rows = loaded.run_chart("charts/revenue.av.sql", &chart).await?;
    let rows = rows.collect().await?;
    assert_eq!(rows[0].num_rows(), 1);
    Ok(())
}
```

## The layout

A project using the default roots might have this layout. The `charts/` and `reports/` folders are conventions. A chart script or document can also sit beside `avenger.toml`.

```text
sales/
  avenger.toml
  data/                 table files
    sales.csv
  images/               public image files
    logos/acme.png
  charts/               chart scripts, in folders of any depth
    revenue.av.sql
    regions/
      by-month.av.sql
  styles/
    main.css            the entry stylesheet, which imports the others
    brand.css
  modules/              modules that IMPORT MODULE reads
    sources.av.sql
    stats.av.sql
  reports/              Quarto documents, anywhere
    overview.av.qmd
```

Modules, chart scripts and document cells resolve relative table paths from `data/`. Set `root` in `[data]` to choose another directory or `root = "."` to use the project directory. A disk project can also read absolute table paths and paths such as `../shared/sales.csv`. A project of embedded files can read only files in its store. A plain `.sql` file, such as a dump, is never a script.

Image marks use a separate image root. With this layout, `image => 'logos/acme.png'` reads `sales/images/logos/acme.png` from any script or cell. Set `root = "assets/photos"` in `[images]` to read `sales/assets/photos/logos/acme.png` with the same SQL. The directory must be inside the project. The project root itself (`.`) is invalid.

**Treat the image root as public.** Interactive Quarto pages [publish all eligible images](../avenger-cli/quarto2/README.md#page-images) so a brush or widget can select a different file. Native charts and Quarto accept the same local paths. They exclude absolute paths, `file:` URLs, paths outside the image root, hidden files, symbolic links, nested projects and generated Quarto resources. HTTP(S) and `data:` URLs are independent of the image root.

## Migrating an existing project

1. Put an empty `avenger.toml` at the common root of the files that should share a catalog. Keep an existing `[project] name` if queries use it as a qualifier. A nested manifest starts a separate project.
2. Remove `[charts]`, `data.scripts` and `data.exclude`. Move shared definitions to a module. Declare its exported tables `PUBLIC` and its helpers `PRIVATE`. Import them from scripts and documents. Replace a shared `LOAD DATA OVERWRITE` with a private external table and a public query table. Drop `TEMP` from local script definitions.
3. Rename `modules/shop/sales.av.sqlm` to `modules/shop/sales.av.sql` and start it with `MODULE shop.sales;`. Update any references to the filename. The SQL import is still `IMPORT MODULE shop.sales;`.
4. Rename Avenger reports from `.qmd` to `.av.qmd` and update links, cell targets and render commands. Ordinary Quarto documents stay outside Avenger.
5. Rewrite `uris = ['data/files/sales.csv']` as `uris = ['files/sales.csv']` for the default data root. To retain project-relative table paths set `root = "."` in `[data]`.
6. Move public images to `images/` or point `[images]` at their existing directory. For example, set `root = "data/images"` to keep `data/images/logos/acme.png` in place. Use `image => 'logos/acme.png'` in either layout.
7. For the default entry at `styles/main.css`, remove the old `stylesheet = "styles/main.css"` setting. For a custom entry at `styles/report.css` use `stylesheet = "report.css"` in `[style]`. An explicit entry must exist. CSS `@import` still resolves from the importing file.

Run `avenger check` at the project root. It checks the file schemas needed for chart analysis. Use `avenger check --run` to exercise the chart queries too.

## The manifest

Every project needs an `avenger.toml` at its root. An empty file is valid. On disk the catalog defaults to the directory name. In an embedded project and in `Manifest::parse` it defaults to `project`. An explicit `[project] name` overrides the default. The following example names the catalog `sales` and shows the defaults for the remaining fields.

```toml
[project]
name = "sales"
# The version of the project format. This crate reads format 1 only.
format = 1

[data]
# The data root for relative table paths. "." is the project's root.
root = "data"

[images]
# Relative to the project. Interactive pages publish eligible images in this directory.
root = "images"

[style]
# The styles root, the directory of the entry stylesheet.
root = "styles"
# The entry stylesheet, a path under the styles root, whose @import rules load the project's other stylesheets in cascade order.
stylesheet = "main.css"

[modules]
# The directory whose .av.sql files are modules, where IMPORT MODULE a.b finds a/b.av.sql.
root = "modules"
```

`Manifest::smallest` writes a manifest with just the supplied project name.

The parser rejects unknown keys, including `scripts` and `exclude` in `[data]`.

## The file source

A `FileSource` pairs an object store with a project root URL. `FileSource::directory` uses a local filesystem with absolute keys on native targets. `FileSource::embedded` uses an in-memory store at `memory://{name}/` on every target. `FileSource::new` accepts a store and its root URL. `base` returns the root URL and `register` makes the store available to DataFusion at that scheme and host.

| API | What it resolves |
| --- | --- |
| `FileSource::read`, `read_text` and `list` | Paths relative to the project root, using `/` between names. |
| `ProjectFiles::data_url` | The directory URL used as the base for table paths. |
| `ProjectFiles::data_paths` | Names under the data root, relative to it, for URI completion. |
| `ProjectFiles::data_file_url` and `read_data` | The URL and bytes of a data file. Resolving its name works before the file exists. |

The project loader checks the store before asking DataFusion to read table files. A table in a disk project can use an absolute path or a `file:` URL. An embedded project can use `../shared/sales.csv` from `data/` if the embedded store holds `shared/sales.csv`. It cannot read above the store or switch to the native session's disk store. A literal `#` in a filename stays literal in a path. In a file URL, write `%23`.

A listing leaves out hidden files and directories, whose names start with `.`, such as `.git` and `.DS_Store`, and does not descend into a hidden directory, so a project inside a git checkout never walks `.git`. A directory below the root that holds an `avenger.toml` is the root of a project of its own: the listing leaves out the directory and what is under it, so a copy of a project inside a project gives the outer project no scripts, modules, or stylesheets. A `Listing` holds the paths of the files and the directories that it skipped: a directory under the listed one that the store fails to list, such as one that can't be read, is a `Skipped` with its path and the store's error, and the listing goes on without its files, while a failure to list the listed directory itself is the error. A `LocalFileSystem` leaves out a file whose name ends with `#` and digits, such as `data#1`, and a link that leads nowhere, and a name that a store's path can't hold, such as macOS's `Icon\r` with its carriage return, fails the listing of its directory. In a source of a directory on disk, a directory whose canonical path the listing already reads is skipped, with the error that it links to a folder that the listing already reads, so a link to a directory above it, such as `charts/up` to `..`, or to a directory of the project at another path, adds no files, and the listing reads each directory once, at its shortest path. A link to a directory outside the project is followed.

## Roles

A visible `.av.sql` file under the modules root is a module. Its declaration matches its relative path. Every other visible `.av.sql` file is a script. A nested project keeps its own files.

On disk, `find_root` finds the root of the project of any path under it, the nearest directory from the path up that holds `avenger.toml`, and `ProjectFiles::find` opens that project. A path that does not exist yet, such as that of a file to make, starts from its nearest directory that exists.

## The entry stylesheet

`ProjectFiles::load_stylesheet` loads the entry stylesheet, the file at the path of `stylesheet` of `[style]` under its `root`, the styles root, as `StyleSection::entry` joins them, with `avenger_style::Sheet::load`, and its imports through the file source. An import is a path relative to the stylesheet that holds it, of a stylesheet of the project, or a standard stylesheet such as `std:vegalite.css`. An import that does not load, that leaves the project, or that imports itself through other stylesheets is a diagnostic at the span of its URL. The source id of each stylesheet is the position of its file in `ProjectFiles::stylesheets`, and `ProjectStylesheet::path` gives the file of a diagnostic. The load reads the entry stylesheet and the stylesheets that it reaches through its imports, and no other. A project without a file at the default path of the entry stylesheet, `styles/main.css`, has no stylesheet of its own, and an entry stylesheet that the manifest names and the project lacks is a `ManifestError` at its value, the error of `load_stylesheet`. A manifest that writes `root` alone names no entry stylesheet, so a project without `main.css` under that root has no stylesheet of its own too. `unreached` lists the stylesheets that the entry stylesheet does not reach, which apply to no chart and which the load does not read, for an editor to warn about.

For a script, call `load_script_styles` with its SQL text. It loads the default sheet followed by each `IMPORT STYLESHEET` in source order. Pass the joined cells for a document. See [Stylesheets](../avenger-sql/SPEC.md#stylesheets).

## Loading

`LoadedProject::load` reads module definitions and discovers external schemas. The first query that scans a module table materializes its rows. Concurrent scans share the result. Views keep their defining scope and expand at each read. `load_with_mounts` also exposes host providers under module names. Scripts import them explicitly.

## Running a chart

`LoadedProject::run_chart` plans the last query and returns a `ChartQuery`. Use `run_part` for a single query. Each script keeps its own file tables. A script cannot read another script’s local definitions.

A project holds the log of the events of its charts, which `load` registers in the session as `avenger.events` with `avenger_sql::register_events`, and `LoadedProject::events` gives it. The live graph of a chart that reads the events, in a query or in the value of a variable, follows the log through `ChartGraph::push`, and a `ChartQuery::collect` reads the rows of the log at its run. `LoadedProject::set_events` has the project read the log of another project in place of its own, and `Loader::events` and `Loader::set_events` do the same for a live project, so a tool that opens a project again keeps the events of its charts.

## Reloading

`reload` replaces a module text. `reload_all` reopens the source and checks the mounts again. `scripts_reading` checks file paths and patterns. `reload_files` drops affected plans. A fresh generation of module providers prevents an older scan from replacing the new result.

A `LoadedProject` is `Send` and `Sync`, and the futures of `load`, `reload`, `reload_all`, `reload_files`, `run_chart`, `step`, and `lift` are not `Send`: they hold the syntax trees of scripts, which are not `Send`, across their awaits, and `lower` takes a catalog as a `&dyn` reference that is not `Sync`. A host awaits them on one thread, as a web build does.

## Quarto documents

The `qmd` module finds the cells of a Quarto document with a line scanner of fences, as Pandoc reads them. A block whose attributes are `{avenger-sql}`, or `{avenger-sql` and a space or a comma before more attributes and the closing brace, is a cell, as Quarto reads the cells of a language. Blocks of other languages, `{.avenger-sql}` blocks, fences inside other blocks, and fences in an HTML comment that starts a line are not. A fence that is indented, as in a list, drops its indent, in spaces or tabs, from each line of its cell, and `Cell::to_document` and `Cell::to_cell` convert between the offsets of a cell and of its document line by line. The scanner reads no containers, so a fence in a block quote is not a cell. A document's cells, in order, are one chart script of its project, `DocumentScript`, at the document's path, with a line for each line of the document, so a cell reads the project's tables, imports its modules, and reads what the cells before it define. A cell can start with `DECLARE`s, and a cell with `eval: false` is not part of the script. `Qmd::format` formats each cell's text and leaves the rest of the document as it is. A cell's leading `#|` lines are its options, a YAML block, as Quarto reads the options of an `{avenger-sql}` cell: `CellOptions` holds `label`, `eval`, `fig-width`, `fig-height`, `fig-format`, and `fig-dpi`, and a value of the wrong type is an error of the cell's options at the value. It also holds `fig-cap` when the caption is one string, and leaves its other forms to Quarto. `Qmd::cell` finds a cell by its number, from 1, or by its label. The scanner also finds the headings of a document, `Qmd::headings`: the ATX headings, lines of one to six `#` and a space, outside the front matter, the fenced blocks, and the HTML comments, each with its level and its text, without its closing `#` marks and a trailing block of attributes in braces. A Setext heading is none. `Qmd::outline` gives the outline of a set of cells: the cells and the headings that lead to them, in the order of the document, without the sections that hold none of the cells, for a host that shows those cells without the prose of the document.

## What charts share

The `charts` module holds what the charts of a project share wherever they draw: `label_engine()`, the bundled fonts with GoogleSQL's number and date formats, which the charts of avenger-sql name, and for a reader's color scheme, `preferences(scheme)`, which the stylesheets' `prefers-color-scheme` tests, and `background(scheme)`, the surface that the charts draw on, white or `#1e1e1e`. `cascade(background, sheets)` gives the cascade of the base stylesheet, `std:base.css`, and author stylesheets after it, with the background as their `env(background)`, so a host that draws on a surface of its own passes that color, and `ProjectStylesheet::cascade` gives the cascade of a project's entry stylesheet, with an extra stylesheet after it.

## Keeping a project live

An editor keeps a `Loader` and an `Analysis` for each open project. A `LoadState` supplies the file providers and errors for analysis.

1. Open the files with `Analysis::new`. The analysis includes scripts, modules and documents. Use `Analysis::qmd` for document text and `set_document` to replace, add or remove a document.
2. For each `Analysis::chart_input(path)` that returns SQL, pass it to `Loader::read_chart_files` to read the schemas of the chart's own files without running its queries. Document cells share one SQL input.
3. Pass the resulting `LoadState` to `Analysis::apply` to update the known file schemas.

`charts_to_run` includes file readers and importers affected by a module change.

On a desktop, `watch::Watch` watches a project's root with `notify`. It calls a tool's wake function when a file under the root is created, changes, or is removed, and `Watch::changed` gives the paths of a burst of changes once no change came for `watch::QUIET`, or the time until the burst would end. A file that the tool wrote itself, as `Watch::own` names it, is not a change for a moment. `watch::watched` tells what a changed path is to the project: a file of its own, a script, a module, a stylesheet, or a document, which a tool reads again, or another file under the root, such as a data file, which a tool passes to `Loader::reload_files`. The manifest, a hidden path, and a file that two roles match are neither.

## Adding data files

`add::adding` accepts a destination module. By default the helper writes `MODULE data;` in `data.av.sql` under the modules root. It chooses a free name and adds a `CREATE PUBLIC EXTERNAL TABLE` with a URI relative to the data root.

The helper separates planning, copying files and writing statements so a host can copy files in the background.

## INFORMATION_SCHEMA

`information_schema::tables` builds metadata from the public module definitions. See [query paths](../avenger-sql/SPEC.md#paths-and-information_schema).
