# avenger-sql-project

Projects of avenger-sql: a directory whose root holds the manifest `avenger.toml`, with data scripts that register the project's tables, chart scripts whose last queries hold charts, modules that `IMPORT MODULE` reads, stylesheets that style every chart, and Quarto documents whose `{avenger-sql}` cells are chart scripts. The crate reads the manifest, gives each file of the project its role, loads the entry stylesheet, loads the data scripts into a DataFusion session, runs the chart scripts against it, and reloads the data scripts and the modules that change. A tool that keeps a project live keeps its loader and its language analysis in step, watches its files, and adds data files to it with the same code. It owns the I/O of a project, through an object store, so that a project reads the same from a directory on disk and from files that a web build embeds.

```rust
use avenger_sql_project::{FileSource, LoadedProject, ProjectFiles};
use datafusion::prelude::SessionContext;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = FileSource::embedded(
        "sales",
        [
            ("avenger.toml", "[project]\nname = \"sales\"\n"),
            ("data/sources.av.sql", "LOAD DATA INTO sales FROM FILES (format = 'CSV', uris = ['sales.csv']);"),
            ("data/sales.csv", "region,revenue\neast,10\n"),
            ("charts/revenue.av.sql", "FROM sales |> AGGREGATE mark_bar(x => region, y => revenue) AS chart"),
            ("styles/main.css", "@import 'std:base.css';"),
        ],
    )
    .await?;
    let project = ProjectFiles::open(source).await?;
    assert_eq!(project.data_scripts(), ["data/sources.av.sql"]);
    assert_eq!(project.chart_scripts(), ["charts/revenue.av.sql"]);

    let style = project.load_stylesheet().await?;
    assert!(style.sheet.is_some() && style.diagnostics.is_empty());

    let loaded = LoadedProject::load(project, SessionContext::new()).await?;
    assert!(loaded.scripts().all(|script| script.loaded().is_some()));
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
  data/                 the data root: the data scripts, and the files that the project reads
    sources.av.sql
    sales.csv
    logos/a.png
  charts/               chart scripts, in folders of any depth
    revenue.av.sql
    regions/
      by-month.av.sql
  styles/
    main.css            the entry stylesheet, which imports the others
    brand.css
  modules/              modules that IMPORT MODULE reads
    stats.av.sql
  reports/              Quarto documents, anywhere
    overview.av.qmd
```

`data/` is the data root: a URI of files is a path from it, in a data script, a chart script, a cell of a document, and a module, wherever the file that writes the URI is. `root` of `[data]` names another directory, and `root = "."` makes the project's root the data root. A URI that leaves the data root, as `../shared/sales.csv` or an absolute path does, is the file source's to read: a project on disk reads the file, and a project of embedded files reads a file of its store, which has no file above its root. A plain `.sql` file, such as a dump, is never a script.

Image marks share the data root with table URIs. With this layout, `image => 'logos/a.png'` reads `sales/data/logos/a.png` from any script or cell. Native file URLs follow the same source restrictions as table URIs. An embedded project cannot read files on the host machine. An interactive Quarto page publishes the [eligible image files](../avenger-cli/quarto2/README.md#page-images) under that root, including files that a query might select later. Choose a data root whose images are safe to share.

## Migrating an existing project

1. Put an empty `avenger.toml` at the common root of the files that should share a catalog. Keep an existing `[project] name` if queries use it as a qualifier. A nested manifest starts a separate project.
2. Remove `[charts]`. The old default exclusion of `data/files/**` is gone. If you used it, set `exclude = ["data/files/**"]` under `[data]`. Excluding a visible `.av.sql` file from data script discovery leaves it a chart script unless it is a module. Use `.sql` for a dump that Avenger should ignore.
3. Rename `modules/shop/sales.av.sqlm` to `modules/shop/sales.av.sql` and start it with `MODULE shop.sales;`. Update any references to the filename. The SQL import is still `IMPORT MODULE shop.sales;`.
4. Rename Avenger reports from `.qmd` to `.av.qmd` and update links, cell targets and render commands. Ordinary Quarto documents stay outside Avenger.
5. Rewrite `uris = ['data/files/sales.csv']` as `uris = ['files/sales.csv']` for the default data root. The same rule applies to local images. To retain project-relative paths set `root = "."` in `[data]`. **Check the publication scope first.** An interactive Quarto page can publish every eligible image under that root. Script patterns such as `data/**/*.av.sql` still start at the project root even if the data root changes.
6. For the default entry at `styles/main.css`, remove the old `stylesheet = "styles/main.css"` setting. For a custom entry at `styles/report.css` use `stylesheet = "report.css"` in `[style]`. An explicit entry must exist. CSS `@import` still resolves from the importing file.

Run `avenger check` at the project root. It checks the file schemas needed for chart analysis. Use `avenger check --run` to exercise the chart queries too.

## The manifest

Every project needs an `avenger.toml` at its root. An empty file is valid. On disk the catalog defaults to the directory name. In an embedded project and in `Manifest::parse` it defaults to `project`. An explicit `[project] name` overrides the default. The following example names the catalog `sales` and shows the defaults for the remaining fields.

```toml
[project]
name = "sales"
# The version of the project format. This crate reads format 1 only.
format = 1

[data]
# The data root, the directory that the URIs of files are relative to. "." is the project's root.
root = "data"
# The data scripts, as patterns relative to the root.
scripts = ["data/**/*.av.sql"]
# The patterns that no data script, stylesheet, or document matches.
exclude = []

[style]
# The styles root, the directory of the entry stylesheet.
root = "styles"
# The entry stylesheet, a path under the styles root, whose @import rules load the project's other stylesheets in cascade order.
stylesheet = "main.css"

[modules]
# The directory whose .av.sql files are modules, where IMPORT MODULE a.b finds a/b.av.sql.
root = "modules"
```

`Manifest::smallest` writes a manifest with just the supplied catalog name.

An unknown section or key, a value of the wrong type, an empty `name`, a `format` other than 1, an invalid pattern, and a path or a pattern that is not relative to the root are a `ManifestError`, with the range of the key or the value in the text and its line. A path or a pattern is relative to the root when it does not start with `/` and has no `..` name and no `\`, and it reads without its `.` names and its empty names, so `./charts//*.av.sql` is `charts/*.av.sql`, and a pattern that names no file, such as `""`, is an error. A pattern is a glob of paths relative to the root, in which `*` and `?` match within a name and `**` as a whole name matches any number of directories, none included, so `data/**/*.av.sql` matches `data/sources.av.sql`. A pattern matches with case, so `charts/*.av.sql` does not match `Charts/a.av.sql`, and `*`, `?`, and `**` match no name that starts with `.`. A `Pattern` keeps the range of its string and its line, so an editor places an error of a pattern at the pattern, and so does `StyleSection` for the entry stylesheet that the manifest names.

## The file source

A `FileSource` pairs an object store with a project root URL. `FileSource::directory` uses a local filesystem with absolute keys on native targets. `FileSource::embedded` uses an in-memory store at `memory://{name}/` on every target. `FileSource::new` accepts a store and its root URL. `base` returns the root URL and `register` makes the store available to DataFusion at that scheme and host.

| API | What it resolves |
| --- | --- |
| `FileSource::read`, `read_text` and `list` | Paths relative to the project root, using `/` between names. |
| `ProjectFiles::data_url` | The directory URL used as the base for table and image paths. |
| `ProjectFiles::data_paths` | Names under the data root, relative to it, for URI completion. |
| `ProjectFiles::data_file_url` and `read_data` | The URL and bytes of one resource, including a native image. Resolving its name works before the file exists. |

The project loader checks the store before asking DataFusion to read table files. Image reads follow the same rule. A disk project can use an absolute path or a `file:` URL. An embedded project can use `../shared/sales.csv` from `data/` if the embedded store holds `shared/sales.csv`. It cannot read above the store or switch to the native session's disk store. A literal `#` in a filename stays literal in a path. In a file URL, write `%23`.

A listing leaves out hidden files and directories, whose names start with `.`, such as `.git` and `.DS_Store`, and does not descend into a hidden directory, so a project inside a git checkout never walks `.git`. A directory below the root that holds an `avenger.toml` is the root of a project of its own: the listing leaves out the directory and what is under it, so a copy of a project inside a project gives the outer project no scripts, modules, or stylesheets. A `Listing` holds the paths of the files and the directories that it skipped: a directory under the listed one that the store fails to list, such as one that can't be read, is a `Skipped` with its path and the store's error, and the listing goes on without its files, while a failure to list the listed directory itself is the error. A `LocalFileSystem` leaves out a file whose name ends with `#` and digits, such as `data#1`, and a link that leads nowhere, and a name that a store's path can't hold, such as macOS's `Icon\r` with its carriage return, fails the listing of its directory. In a source of a directory on disk, a directory whose canonical path the listing already reads is skipped, with the error that it links to a folder that the listing already reads, so a link to a directory above it, such as `charts/up` to `..`, or to a directory of the project at another path, adds no files, and the listing reads each directory once, at its shortest path. A link to a directory outside the project is followed.

## Roles

`ProjectFiles::open` reads the manifest at the root of a source, lists the project's files, and gives each its role by `Manifest::role`, and `skipped` gives the directories that the listing skipped, for a host to show. A hidden file, one with a name on its path that starts with `.`, has no role. Scripts and modules have names that end with `SCRIPT_SUFFIX`, `.av.sql`, which keeps `.sql` for tools that read SQL and tells an editor avenger-sql from other SQL by the name alone, so a plain `.sql` file has no role. A `.av.sql` file under the modules root is a module, whose module path comes from its path: `modules/a/b.av.sql` is `a.b`. The modules root is a directory under the project's root, not the root, whose scripts would all be modules. A module starts with a `MODULE` statement that names its module path, and a module with another name, or without the statement, has an error of the project's analysis with a fix. A `.av.sql` file that a pattern of `[data]` matches, and no pattern of its `exclude`, is a data script. A file matching both the modules root and a data script pattern causes a `RoleConflict`. Every other visible `.av.sql` file is a chart script, including files at the project root. The former `[charts]` section is an unknown section. A module path ignores case, as `IMPORT MODULE` does, so two modules whose paths differ only in case, such as `modules/Geo.av.sql` and `modules/geo.av.sql`, are a `ModuleConflict`, and a project with one does not open. A `.css` file is a stylesheet, unless a pattern of `exclude` of `[data]` matches it, and by the same rule a `.av.qmd` file, `DOCUMENT_SUFFIX`, is a document. A file of no role, such as a data file, is in `files` alone. Each list is in the order of the paths.

On disk, `find_root` finds the root of the project of any path under it, the nearest directory from the path up that holds `avenger.toml`, and `ProjectFiles::find` opens that project. A path that does not exist yet, such as that of a file to make, starts from its nearest directory that exists.

## The entry stylesheet

`ProjectFiles::load_stylesheet` loads the entry stylesheet, the file at the path of `stylesheet` of `[style]` under its `root`, the styles root, as `StyleSection::entry` joins them, with `avenger_style::Sheet::load`, and its imports through the file source. An import is a path relative to the stylesheet that holds it, of a stylesheet of the project, or a standard stylesheet such as `std:vegalite.css`. An import that does not load, that leaves the project, or that imports itself through other stylesheets is a diagnostic at the span of its URL. The source id of each stylesheet is the position of its file in `ProjectFiles::stylesheets`, and `ProjectStylesheet::path` gives the file of a diagnostic. The load reads the entry stylesheet and the stylesheets that it reaches through its imports, and no other. A project without a file at the default path of the entry stylesheet, `styles/main.css`, has no stylesheet of its own, and an entry stylesheet that the manifest names and the project lacks is a `ManifestError` at its value, the error of `load_stylesheet`. A manifest that writes `root` alone names no entry stylesheet, so a project without `main.css` under that root has no stylesheet of its own too. `unreached` lists the stylesheets that the entry stylesheet does not reach, which apply to no chart and which the load does not read, for an editor to warn about.

## Loading

`LoadedProject::load` loads a project into a `SessionContext`: a new session, or a session of the host whose tables the scripts read as they read the project's. It registers avenger-sql's `avenger_sql::register` and the store of the file source in the session, reads the texts of the data scripts and the modules, and loads the data scripts in the order of their `avenger_sql::project::Graph`, each after the scripts whose tables, views, and schemas it reads. For each data script, the loader builds the table of each file read of `file_reads` with `file_table`, analyzes the script with `analyze_data` and a `ProjectCatalog` of the session's tables, the definitions of the scripts that it reads, the tables of its files, and the modules that it imports, directly or through other modules, and registers its tables with `lower`. A table of a script replaces a table of the session of the same name without regard to case, such as a table of the host, and when the script's table leaves the session, at a reload, the host's table comes back. A path of one name is a table of the session's default schema, so `orders` and `public.orders` are one table when the default schema is `public`. A `TEMP` table registers nothing.

`scripts` gives the `ScriptLoad` of each data script, in the order of the load, with its `ScriptStatus` and its diagnostics, each a `ProjectDiagnostic` at a range of the script's text:

- `Loaded`: the script's analysis and what it registered.
- `Failed`: the parse, the analysis, or the lowering of the script has errors, such as a URI that matches no file, which is an error at the URIs of its statement, or a query that fails to run, which is an error at its statement. A script that fails registers nothing. A name that two data scripts define, an error of the graph at the name in each, fails both, so that neither replaces the other's table.
- `NotLoaded`: the script reads a name of a script that did not load, and does not run. Its error is at its first read of a name of each such script, and names the script and the scripts upstream that failed.
- `Blocked`: the script is in a cycle of scripts that read each other's names, and has the graph's error at its read of the next script, or it reads a script of a cycle, and has an error at that read.

The scripts that do not depend on a failed script load as usual. `graph` gives the errors of the graph, which are also the diagnostics of the scripts at their places. A load fails as a whole, with a `ProjectError`, only when the session's query planner can't be replaced or a file of the project can't be read.

The `files` of a `ScriptLoad` hold the table of each set of files that the script read, or the error of reading it, and `file_tables` gives those of every script, and then those of the charts' own tables of files in their last runs, which an editor's analysis of the scripts takes, so that it reads the schemas of the files that the load read. A script that did not run read no files.

## Running a chart

`LoadedProject::run_chart` runs a chart script's text against the session: it analyzes the chart with a catalog of the session's tables that it reads, its own tables of files, and the project's modules that it imports, and gives the `ChartQuery` of its last query, with the values of the variables that the query reads. A chart's own tables of files, its `CREATE TEMP EXTERNAL TABLE` and `LOAD DATA ... TEMP TABLE` statements, read URIs relative to the project's data root, and `avenger_sql::data::ScriptTables` builds their tables, which the chart's plans read and no session registers, so no other chart and no data script sees them. The project keeps a chart's tables by the chart's path, which `run_chart` takes with the text: a run whose statements of files are those of the last run reuses them, so a run that changes only the query reads no files again, and a `LOAD DATA` reads its files once. The rows of a chart's `LOAD DATA` stay in memory while the project is open, as those of a data script do. A statement of files whose table fails to build is an error at the statement, an `avenger_sql::ScriptError`. A read of files that fails, such as of a file that does not exist yet, is not kept, so the next run reads the files again. `reload_all` drops every chart's tables. When the run fails and the chart reads a table of a data script that did not load, or a table in the schema of one, the error is `ChartError::Unloaded`, with an `UnloadedRead` at each such read that names the data script and why it did not load, and the error of the run, which can hold other errors of the chart: its message is the error of each read, and then the run's. A chart can read a table of its own of the same name, such as a `TEMP` table, so the loader looks for these reads only when the run fails, and a read of a name of a pipe `WITH` reads the `WITH` query, and is not such a read. A `ChartQuery` gives the query's `DataFrame`, unrun, which a host reads to take the schema, explain the query, limit its rows, or stream them, and `collect`, which runs the query through the project's store of results, an avenger-query-graph `ResultStore` that the project keeps while it is open. The first collect compiles the query into a graph, with the values of the variables as its parameters, and a clone of the query with other clauses, as `with_clauses` gives, runs the same graph. A run reuses each result of a subplan that an earlier run of the project's charts computed and that reads the same tables and the same values, and a new value of a variable reruns the operators that read it over the kept results below them. The store keeps up to 512 MiB of results, and none larger than 64 MiB. Before it reuses a result that reads a table of files, a run lists the table's files, so a changed file gives the rows that a run of the frame reads, without a reload. A Hive layout's table, which a run can't list, and a `LOAD DATA`'s rows change when a reload registers their tables again, with new providers. A run through the store computes and holds whole results, so a host that reads rows a page at a time, such as a table of many rows, reads the frame. `ChartQuery::chart_graph` gives the live graph of the query's chart, and `ChartQuery::chart_graph_of` the graph of the queries of one document's charts, as avenger-query-graph's `chart_graph` module describes: the graph bakes in avenger-sql's `baked_session` and encodes as a file, from which a page runs the charts' plans for the clauses of a reader's selections and the values of a reader's widgets without a server. The graph names each variable by its name. A variable that a widget of one of the queries sets is a variable of the graph, whose value a run takes, the value of a `SET` or a `DEFAULT` that reads such a variable is a value of the graph, which a run computes again, and every other variable is a constant of the plans that read it. `ChartQuery::reads` names the selections that the query reads, and `ChartQuery::with_clauses` gives the query the clauses that a reader's brushes wrote, as the states of the script's selections, which its frame and its collect bind, so a host runs the query again when one of the selections that it reads changes. A host follows the widgets of a chart through the chart's graph: a run of the graph takes the values that a reader's widgets set, by the names of their variables, and each takes the place of the `DEFAULT` of its variable, so the `SET`s and the `DEFAULT`s that read the variable are computed from it. A value of a variable that no widget of the script sets is no value of the run, and neither is a value of another type than its variable. A run of a live graph lists the files of each table of files before it reuses a kept result, so a host that keeps the graph, as a window of `avenger view` does, shows the rows of a file that changed. `ChartQuery::variable_reads` names the variables that the rows of the query depend on. `ChartQuery::shared_names` gives what a query does with the names that the queries of its file share: the names that it writes, the selections that its tools and its widgets write and the variables that its widgets set, and the names that it reads, the selections that its query filters by or its marks restyle by and the variables that its rows depend on. A query changes another when it writes a name that the other reads. `connected_queries` takes these names of each query of a file, as the cells of a document or the queries of a chart script, and gives the queries that a host shows with one of them: the query, the queries that change it, through any chain, and the queries that it changes. So a chart shows with its controls and with what it controls, and not with a chart that only follows the same controls. `LoadedProject::run_chart_with` runs a chart with overrides, which give a variable a value in place of its `DECLARE` and of each of its `SET`s, as a debugger sets a variable. `LoadedProject::run_part` runs a part of a chart script's text: one query, chosen by the range of its statement, with what it reads, as the value of one cell of a Quarto document runs. The project analyzes a text once, and the runs of its parts share the analysis, so a mark or a widget has one generated id in every part, and the checks over the whole script reach each part. A part fails only for the errors that belong to it, as `avenger_sql::AnalyzedScript::errors` lists them: an error of a statement that it does not read does not stop it, and the part of a cell's value also fails for an error of another statement of its cell. A part evaluates the variables that its query reads and no other, and it builds the tables of files that its plans read and no other, so a table of files that fails to build fails the parts that read it, and two parts that read one table build it once. `run_chart` runs the part of the last query of a text. `LoadedProject::part_text` gives the ranges of the text of a part, so a host tells the errors of its own analysis that belong to the part. `LoadedProject::step` gives the `DataFrame` of a data script's table after one of its statements, by an offset in the script's text: a step of the script, such as a temporary table, or a table that a later statement makes again, which the session doesn't hold as the statement left it. The script's statements through that one build their tables again with `avenger_sql::data::ScriptTables`, and register nothing, so the session keeps the script's final tables. `LoadedProject::lift` gives the lifted form of a chart script at its path, with the project's modules and its own tables of files, as `run_chart` analyzes it, and the text of its statements of files as written. `LoadedProject::read_chart_files` reads the table of each set of files that a chart script reads through its own tables of files, without a run of the chart: the project keeps them by the chart's path, as a run does, so `file_tables` holds them, with the error of a set of files that does not read, and a later run of the same text takes them.

A project holds the log of the events of its charts, which `load` registers in the session as `avenger.events` with `avenger_sql::register_events`, and `LoadedProject::events` gives it. The live graph of a chart that reads the events, in a query or in the value of a variable, follows the log through `ChartGraph::push`, and a `ChartQuery::collect` reads the rows of the log at its run. `LoadedProject::set_events` has the project read the log of another project in place of its own, and `Loader::events` and `Loader::set_events` do the same for a live project, so a tool that opens a project again keeps the events of its charts.

## Reloading

`LoadedProject::reload` loads a data script or a module again with a new text. The scripts that reload are the script, or the scripts that import the module, directly or through other modules, and the scripts downstream of them, in the graph before the change and after it, and the scripts that define a name that one of them also defines. What they registered before leaves the session, including the tables and the schemas that a script no longer defines, and the scripts load again in the order of the new graph. A reload returns a `TableChange` for each table that a reloaded script registered before or after, as `Registered`, `Replaced`, or `Removed`, so that a host runs again the charts that read them, which `avenger_sql::catalog::references` of a chart gives. A table that a script registers again is `Replaced`, since its rows and its files are those of the reload.

`reload_all` opens the project again from its file source, with its manifest, its files, and the texts of its data scripts and modules, and loads every data script again in the same session. The tables of the host stay, as a reload gives back those that the scripts' tables replaced.

`scripts_reading` gives the scripts that read a file or a directory, by its path relative to the root, as a `FileReaders`: the data scripts whose last loads read it, in load order, and the chart scripts whose own tables of files read it in their last runs. A script reads a file when a URI names the file, or a directory or a pattern that holds it, as `avenger_sql::data::file_urls` resolves the URIs and the listing of a table matches its files, and it reads a directory that holds such a file, directory, or pattern, or a directory under the prefix of a Hive layout, since a file watcher reports a moved or removed directory as one change. The match reads the URIs and not the store, so a removed file matches as it did, and a new file matches a directory or a pattern. It compares the spellings of paths, so a URI that names a file with other cases of its letters, or through a symbolic link, does not match the file's path. `reload_files` loads the scripts that read the files or directories at a list of paths again, after they change on disk, with the scripts downstream of them, each once, and returns a `FilesReload`: the changes of the tables as a reload does, and the charts whose own tables read them. Each such chart drops the tables of files that its last run read and built, so a host runs it again, and its next run builds them.

A `LoadedProject` is `Send` and `Sync`, and the futures of `load`, `reload`, `reload_all`, `reload_files`, `run_chart`, `step`, and `lift` are not `Send`: they hold the syntax trees of scripts, which are not `Send`, across their awaits, and `lower` takes a catalog as a `&dyn` reference that is not `Sync`. A host awaits them on one thread, as a web build does.

## Quarto documents

The `qmd` module finds the cells of a Quarto document with a line scanner of fences, as Pandoc reads them. A block whose attributes are `{avenger-sql}`, or `{avenger-sql` and a space or a comma before more attributes and the closing brace, is a cell, as Quarto reads the cells of a language. Blocks of other languages, `{.avenger-sql}` blocks, fences inside other blocks, and fences in an HTML comment that starts a line are not. A fence that is indented, as in a list, drops its indent, in spaces or tabs, from each line of its cell, and `Cell::to_document` and `Cell::to_cell` convert between the offsets of a cell and of its document line by line. The scanner reads no containers, so a fence in a block quote is not a cell. A document's cells, in order, are one chart script of its project, `DocumentScript`, at the document's path, with a line for each line of the document, so a cell reads the project's tables, imports its modules, and reads what the cells before it define. A cell can start with `DECLARE`s, and a cell with `eval: false` is not part of the script. `Qmd::format` formats each cell's text and leaves the rest of the document as it is. A cell's leading `#|` lines are its options, a YAML block, as Quarto reads the options of an `{avenger-sql}` cell: `CellOptions` holds `label`, `eval`, `fig-width`, `fig-height`, `fig-format`, and `fig-dpi`, and a value of the wrong type is an error of the cell's options at the value. It also holds `fig-cap` when the caption is one string, and leaves its other forms to Quarto. `Qmd::cell` finds a cell by its number, from 1, or by its label. The scanner also finds the headings of a document, `Qmd::headings`: the ATX headings, lines of one to six `#` and a space, outside the front matter, the fenced blocks, and the HTML comments, each with its level and its text, without its closing `#` marks and a trailing block of attributes in braces. A Setext heading is none. `Qmd::outline` gives the outline of a set of cells: the cells and the headings that lead to them, in the order of the document, without the sections that hold none of the cells, for a host that shows those cells without the prose of the document.

## What charts share

The `charts` module holds what the charts of a project share wherever they draw: `label_engine()`, the bundled fonts with GoogleSQL's number and date formats, which the charts of avenger-sql name, and for a reader's color scheme, `preferences(scheme)`, which the stylesheets' `prefers-color-scheme` tests, and `background(scheme)`, the surface that the charts draw on, white or `#1e1e1e`. `cascade(background, sheets)` gives the cascade of the base stylesheet, `std:base.css`, and author stylesheets after it, with the background as their `env(background)`, so a host that draws on a surface of its own passes that color, and `ProjectStylesheet::cascade` gives the cascade of a project's entry stylesheet, with an extra stylesheet after it.

## Keeping a project live

An editor keeps a `Loader` and an `Analysis` for each open project. The loader holds a `LoadedProject` behind an async lock. Each load or reload returns a `LoadState` with the data scripts' text, status, errors and tables, plus the schemas and read errors for files. The loader's futures run on one thread. The editor can send the resulting state to the analysis thread while continuing to answer requests.

1. Open the files with `Analysis::new`. The analysis includes scripts, modules and documents. Use `Analysis::qmd` for document text and `set_document` to replace, add or remove a document.
2. For each `Analysis::chart_input(path)` that returns SQL, pass it to `Loader::read_chart_files` to read the schemas of the chart's own files without running its queries. Document cells share one SQL input.
3. Pass the resulting `LoadState` to `Analysis::apply`. It updates changed file schemas and accepts data script diagnostics only when the loaded text still matches. Discard replies from a previous project or a superseded chart edit.

`charts_to_run` gives the chart scripts that run again after a load that changed tables: those that read a changed table, with a path of one name in the session's default schema, those that import a module, whose functions can read tables that the chart's text doesn't name, and those whose own tables of files read files that changed, as `FilesReload::charts` gives them. A tool passes the texts of its charts, so that a chart with unsaved edits counts with its edits.

On a desktop, `watch::Watch` watches a project's root with `notify`. It calls a tool's wake function when a file under the root is created, changes, or is removed, and `Watch::changed` gives the paths of a burst of changes once no change came for `watch::QUIET`, or the time until the burst would end. A file that the tool wrote itself, as `Watch::own` names it, is not a change for a moment. `watch::watched` tells what a changed path is to the project: a file of its own, a script, a module, a stylesheet, or a document, which a tool reads again, or another file under the root, such as a data file, which a tool passes to `Loader::reload_files`. The manifest, a hidden path, and a file that two roles match are neither.

## Adding data files

The `add` module writes the statement that registers a data file as a table: `CREATE EXTERNAL TABLE` in a data script, at its end, or `CREATE TEMP EXTERNAL TABLE` in a chart script, before its query and after its other statements of files, in the style of the formatter. `DataFile::of` takes the format and the compression of a file from its extensions, without regard to case, as `.csv` or `.json.gz`, and `table_name` makes the table's name from the rest of the file's name: in lowercase, with `_` for each character that is not an ASCII letter, a digit, or `_`, without the backticks that a reserved word or a leading digit would need, and with a number when the project has a table of the name, as `table_names` gives them from the graph of the data scripts.

An add is three steps, so that a tool can copy large files in the background. `add::adding` chooses the script, a given data script or chart script, else the first data script by path, else a new `data/tables.av.sql`, and finds each file: a file under the data root keeps its path, and `Adding::copy` copies a file outside the data root, in the project or not, into it, under a name that no file there has. The URI of each statement is the path of its file under the data root. `Copied::add` then writes the statements into the script's text and returns it with the names of the tables, the copies, and the errors of the files that it did not add, such as a file of no format that a data script reads. The tool saves the text, or keeps it in an editor's buffer.

## INFORMATION_SCHEMA

The `information_schema` module builds the fourteen tables of `INFORMATION_SCHEMA` that a query of the command line of `avenger query` reads: `information_schema::tables` takes the `Analysis` and the `LoadState` of a loaded project, its name, and the session's default schema, and gives each table as an in-memory table at the path `INFORMATION_SCHEMA.NAME`. The rows describe the definitions that the project's scripts share: the schemas, the tables, and the views of the data scripts without `TEMP`, with their options, and the modules with their `PUBLIC` functions and constants. The columns of a table that loaded come from the schema that the loader registered, and the types of a module's functions and constants from the analysis of the module's file. With the tables come the schemas of their rows, which a path such as `shop.INFORMATION_SCHEMA.TABLES` names, and any other schema there is an error. A host passes them to `Project::set_information_schema` of its analysis and to `Loader::set_information_schema`, and only for that query: every other script reads no `INFORMATION_SCHEMA`.
