//! `avenger`, the command-line program of avenger-sql projects. Each command starts, reads the
//! files, answers, and exits: `check` reports the diagnostics of a project's files, and `fmt`
//! formats its scripts, modules, and the `{avenger-sql}` cells of its Quarto documents. `tables`,
//! `schema`, and `query` read the project's data, `charts` lists its charts, `render` draws them,
//! and `view` opens a window on one. `docs` prints the reference of the language, and `complete`
//! and `signature` the completions and the signature help at a position. `lsp` is
//! the exception that an editor starts and stops: the language server of the same files.
//! Results go to standard output, as text or, with `--json`, as JSON, and errors that keep a
//! command from running go to standard error.
//!
//! The exit status is 0 for success, 1 for diagnostics with errors or files that need
//! formatting, and 2 when the command cannot run, such as for a usage error or a manifest that
//! cannot be read.

mod assist;
mod at;
mod cache;
mod cells;
mod charts;
mod check;
mod data;
mod debug;
mod docs;
mod files;
mod fmt;
mod images;
mod interact;
pub mod lsp;
#[cfg(feature = "npm")]
mod npm;
mod project;
mod quarto2_engine;
mod quarto2_images;
mod quarto2_init;
mod quarto2_runtime;
mod query;
mod render;
mod report;
pub mod statement;
#[cfg(feature = "npm")]
mod update;
pub mod view;
mod wasm;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::report::Output;

#[derive(Parser)]
#[command(
    name = "avenger",
    version,
    about = "Check, format, query, render, and look up avenger-sql projects"
)]
struct Cli {
    #[cfg(feature = "npm")]
    /// Require pins in avenger.lock. Missing modules may still download.
    #[arg(long, global = true)]
    locked: bool,
    /// Disable dependency downloads for JavaScript and Wasm builds.
    #[arg(long, global = true)]
    offline: bool,
    /// Trust JavaScript including imports and reloads. Allow jsDelivr downloads and new pins in cache mode.
    #[arg(long, global = true)]
    allow_js: bool,
    /// Execute trusted Wasm functions. With --allow-js, also allow embedded Wasm in all trusted JS dependencies.
    #[arg(long, global = true)]
    allow_wasm: bool,
    /// Print the results as JSON, whose shape changes only with its `version` field.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect or explicitly rebuild Wasm functions.
    #[command(subcommand)]
    Wasm(wasm::Action),
    /// Refresh jsDelivr releases and prune unused requests in avenger.lock.
    #[cfg(feature = "npm")]
    Update {
        /// Refresh only requests for npm:package or npm:@scope/package.
        target: Option<String>,
        /// Accept reviewed bytes for an existing module. Repeat for each changed ID.
        #[arg(long, value_name = "ID=sha512-BASE64")]
        accept_rebuild: Vec<String>,
        /// Directory in the project. Defaults to the current directory.
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Verify and copy all locked modules into vendor/avenger/jsdelivr.
    #[cfg(feature = "npm")]
    Vendor {
        /// Directory in the project. Defaults to the current directory.
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Play a scripted chart interaction offscreen, inspect its state and capture frames.
    #[command(
        override_usage = "avenger interact [OPTIONS] <TARGET> --script <SCRIPT> [-- <FFMPEG_OPTIONS>...]
       avenger interact --cursor-license",
        after_help = "Run `avenger interact --help` for script commands, pagination and examples.",
        after_long_help = include_str!("interact/help.txt")
    )]
    Interact(interact::Options),
    /// Report the errors and warnings of files: of the given files and directories, or of the
    /// project of the current directory.
    Check {
        /// Files or directories in one or more Avenger projects. Without one, the current directory.
        paths: Vec<PathBuf>,
        /// Also run each chart script's query, which finds the errors that appear only when it
        /// runs.
        #[arg(long)]
        run: bool,
        /// Also list each read of `avenger.events` with how it runs at each frame of events:
        /// `fast` with the front that keeps its state, `grows` with the cost that grows, or
        /// `batch` with the causes for which it reads every event again.
        /// Also list statements that keep state on input changes or run only at startup.
        #[arg(long)]
        events: bool,
    },
    /// Serve the Language Server Protocol on standard input and standard output, for an editor.
    Lsp,
    /// Format scripts, modules, and the cells of Quarto documents in place: of the given files
    /// and directories, or of the project of the current directory.
    Fmt {
        /// Files or directories in one or more Avenger projects. Without one, the current directory.
        paths: Vec<PathBuf>,
        /// Change no file, and list the files that formatting would change.
        #[arg(long)]
        check: bool,
    },
    /// Print the reference of a function, a constructor, a parameter path such as
    /// `mark_bar.x.scale`, a standard module such as `avenger.distribution` or a function of one,
    /// a style property or element as `style:NAME`, or a syntax form, or search the reference with
    /// `docs search WORDS`.
    Docs {
        /// A name, a dotted path, a standard module or a function of one by its path, such as
        /// `avenger.distribution.mark_boxplot`, `style:NAME`, a syntax form such as `LOAD DATA`, or
        /// `search` and its words.
        words: Vec<String>,
        /// The hover at a position, `PATH:LINE:COLUMN`.
        #[arg(long, conflicts_with_all = ["words", "all"])]
        at: Option<String>,
        /// The whole reference, as one Markdown file.
        #[arg(long, conflicts_with = "words")]
        all: bool,
        /// The forms only.
        #[arg(long, conflicts_with = "examples")]
        brief: bool,
        /// The examples only.
        #[arg(long)]
        examples: bool,
        /// Keep the functions of a kind.
        #[arg(long, value_enum)]
        kind: Option<docs::Kind>,
        /// Keep the entries of a family.
        #[arg(long, value_enum)]
        family: Option<docs::FamilyName>,
        /// Keep the functions that return a type, such as `INT64`.
        #[arg(long)]
        returns: Option<String>,
        /// Keep the functions that take a type, such as `TIMESTAMP`.
        #[arg(long)]
        takes: Option<String>,
    },
    /// Print the completions at a position, `PATH:LINE:COLUMN`, as an editor shows them.
    Complete {
        /// The position: lines and columns from 1, columns in characters.
        at: String,
        /// The most completions.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Print the signature help at a position, `PATH:LINE:COLUMN`: the forms of the call there,
    /// the form that it takes, and its argument at the position.
    Signature {
        /// The position: lines and columns from 1, columns in characters.
        at: String,
    },
    /// List public module tables and views with their qualified names and kinds.
    /// Print the INFORMATION_SCHEMA query to standard error.
    Tables {
        /// A directory of the project. Without it, the current directory.
        #[arg(long)]
        project: Option<PathBuf>,
        /// The most rows, or `all`. Without it, every row.
        #[arg(long, value_parser = query::Limit::parse)]
        limit: Option<query::Limit>,
        /// The format of the rows: table, csv, json, parquet, or arrow. Without it, the extension
        /// of `-o`, or a table.
        #[arg(long = "output")]
        format: Option<String>,
        /// A file to write the rows to, in place of standard output.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Show column names and types for public module tables and views.
    /// Print the INFORMATION_SCHEMA query to standard error.
    Schema {
        /// Qualified names such as `datasets.cars`. Omit to list all tables and views.
        tables: Vec<String>,
        /// A directory of the project. Without it, the current directory.
        #[arg(long)]
        project: Option<PathBuf>,
        /// The most rows, or `all`. Without it, every row.
        #[arg(long, value_parser = query::Limit::parse)]
        limit: Option<query::Limit>,
        /// The format of the rows: table, csv, json, parquet, or arrow. Without it, the extension
        /// of `-o`, or a table.
        #[arg(long = "output")]
        format: Option<String>,
        /// A file to write the rows to, in place of standard output.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Run a query in the project's session, as a chart script runs, and print its rows. A query
    /// of the command line also reads the tables of `INFORMATION_SCHEMA`, BigQuery's views of the
    /// project's definitions, such as `TABLES`, `COLUMNS`, and `ROUTINES`.
    Query {
        /// The query, avenger-sql. Without it, `-f`.
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        sql: Option<String>,
        /// A file of the query: a chart script, a cell as `report.av.qmd#NUMBER` or
        /// `report.av.qmd#LABEL`, a statement at a line as `FILE:LINE`.
        #[arg(short, long)]
        file: Option<String>,
        /// A directory of the project of the query. Without it, the current directory.
        #[arg(long, conflicts_with = "file")]
        project: Option<PathBuf>,
        /// The most rows, or `all`. Without it, 10 rows that print, and every row that `-o`
        /// writes to a file.
        #[arg(long, value_parser = query::Limit::parse)]
        limit: Option<query::Limit>,
        /// The format of the rows: table, csv, json, parquet, or arrow. Without it, the extension
        /// of `-o`, or a table.
        #[arg(long = "output")]
        format: Option<String>,
        /// Print the logical and the physical plans in place of the rows.
        #[arg(long)]
        explain: bool,
        /// A file to write the rows to, in place of standard output.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// List the chart scripts and the `{avenger-sql}` cells of the project, as `render` and
    /// `view` name them, each with the columns of charts of its result.
    Charts {
        /// A directory of the project. Without it, the current directory.
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Open a window on the result of a chart script, or of a cell of a Quarto document, which
    /// stays current as the project's files change.
    View {
        /// A chart script, a cell as `report.av.qmd#NUMBER` or `report.av.qmd#LABEL`, or the statement
        /// at a line of either as `FILE:LINE`.
        target: String,
        /// The color scheme that the window starts in: light or dark. Without it, the system's.
        #[arg(long)]
        color_scheme: Option<String>,
    },
    /// Debug the stages of a script's queries over the Debug Adapter Protocol, on standard
    /// input and output, with a window that shows the rows of each stop. A `launch` request names
    /// the target as `view` takes it, in its `target`.
    Dap {
        /// Answer the protocol without a window, so the stops show only in the debugger's panes.
        #[arg(long)]
        headless: bool,
    },
    /// The cells of a Quarto 2 document for q2's avenger engine extension: one request on
    /// standard input, one response on standard output, both JSON.
    #[command(hide = true)]
    Quarto2Engine,
    /// Set up a project for Quarto 2. Create an empty avenger.toml if no project owns the
    /// destination. Install the avenger engine extension with
    /// `q2 add`, write `_quarto.yml` when the project has none, and add `/.quarto/` to
    /// `.gitignore`. Run it again after upgrading avenger, to move the extension with it.
    #[command(name = "quarto2-init")]
    Quarto2Init {
        /// The project's folder, or the current folder.
        dir: Option<PathBuf>,
        /// Write `index.av.qmd`, a document with a chart.
        #[arg(long)]
        example: bool,
        /// Print the steps without running `q2 add` or writing a file.
        #[arg(long)]
        dry_run: bool,
        /// Replace an extension with local changes, or one newer than this avenger's.
        #[arg(long)]
        force: bool,
    },
    /// Render the chart of a chart script, or of a cell of a Quarto document, to PNG, SVG, or PDF
    /// by the extension of `-o`, as `avenger view` draws it. A result of several charts renders as
    /// a table.
    Render {
        /// A chart script, a cell as `report.av.qmd#NUMBER` or `report.av.qmd#LABEL`, or the statement
        /// at a line of either as `FILE:LINE`. With `--all`, a directory of the project, or none
        /// for the current directory.
        target: Option<String>,
        /// The image, `.png`, `.svg`, or `.pdf`, or with `--all`, its directory.
        #[arg(short, long)]
        out: PathBuf,
        /// Render every chart script and cell of the project, one file each, into `-o`.
        #[arg(long)]
        all: bool,
        /// The format of the images of `--all`: png, svg, or pdf.
        #[arg(long, default_value = "png")]
        format: String,
        /// The size of a chart, `WxH`, `Wx`, or `xH`, in pixels: of the chart, or of each chart
        /// of a table. Without it, a chart takes its own size or its natural size.
        #[arg(long)]
        size: Option<String>,
        /// The pixel density of PNG.
        #[arg(long, default_value_t = 1.0)]
        scale: f32,
        /// Use WGPU for PNG export. By default, PNG renders on the CPU.
        #[arg(long)]
        wgpu: bool,
        /// The color scheme that the stylesheets' `prefers-color-scheme` tests, and its background:
        /// light or dark.
        #[arg(long, default_value = "light")]
        color_scheme: String,
        /// A stylesheet after the project's.
        #[arg(long)]
        style: Option<PathBuf>,
        /// A mode of the chart to turn on, which repeats.
        #[arg(long = "mode")]
        modes: Vec<String>,
        /// One chart of a table, `ROW[.COLUMN]`, rows from 1.
        #[arg(long)]
        chart: Option<String>,
        /// The most rows of a table.
        #[arg(long, default_value_t = 20)]
        rows: usize,
        /// The seconds to wait for the images of the charts, such as the tiles of a map.
        #[arg(long, default_value_t = 30.0)]
        timeout: f64,
    },
}

/// The size of `--size`: `WxH`, `Wx`, or `xH`, in pixels.
fn parse_size(size: Option<&str>) -> Result<[Option<f32>; 2], String> {
    let Some(size) = size else {
        return Ok([None, None]);
    };
    let error = || format!("`--size {size}`: a size is `WxH`, `Wx`, or `xH`, such as `640x400`");
    let (width, height) = size.split_once(['x', 'X']).ok_or_else(error)?;
    let side = |text: &str| -> Result<Option<f32>, String> {
        match text.trim() {
            "" => Ok(None),
            text => match text.parse::<f32>() {
                Ok(value) if value.is_finite() && value > 0.0 => Ok(Some(value)),
                _ => Err(error()),
            },
        }
    };
    let size = [side(width)?, side(height)?];
    match size {
        [None, None] => Err(error()),
        size => Ok(size),
    }
}

/// Whether a command found what fails it: errors, or files that need formatting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Ok,
    Failed,
}

/// Runs the command of the program's arguments, and gives its exit status.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let trusted = |flag: bool, key: &str| {
        if matches!(cli.command, Command::Quarto2Engine) {
            std::env::var_os(key).as_deref() == Some(std::ffi::OsStr::new("1"))
        } else {
            flag && matches!(
                cli.command,
                Command::Query { .. }
                    | Command::Render { .. }
                    | Command::View { .. }
                    | Command::Interact(_)
                    | Command::Check { run: true, .. }
            )
        }
    };
    let allow = trusted(cli.allow_js, "AVENGER_ALLOW_JS");
    if trusted(cli.allow_wasm, "AVENGER_ALLOW_WASM") {
        #[cfg(not(feature = "wasm-functions"))]
        {
            eprintln!("This build of avenger omits the Wasm engine");
            return ExitCode::FAILURE;
        }
        #[cfg(feature = "wasm-functions")]
        match avenger_wasmtime::Runtime::new() {
            Ok(engine) => {
                #[cfg(feature = "javascript")]
                let _ = COMPILER.set(engine.compiler());
                let _ = WASM.set(avenger_wasm::Policy(std::sync::Arc::new(engine)));
            }
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        }
    }
    if allow && !cfg!(feature = "javascript") {
        eprintln!("This build of avenger omits the JavaScript engine");
        return ExitCode::FAILURE;
    }
    let _ = ALLOW_JS.set(allow);
    #[cfg(feature = "npm")]
    npm::configure(
        cli.locked,
        cli.offline,
        matches!(cli.command, Command::Quarto2Engine),
    );
    if let Command::Lsp = cli.command {
        return match lsp::serve_stdio() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(1)
            }
        };
    }
    if let Command::Dap { headless } = cli.command {
        return match debug::run(headless) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(2)
            }
        };
    }
    if let Command::View {
        target,
        color_scheme,
    } = &cli.command
    {
        let scheme = match color_scheme.as_deref() {
            None => None,
            Some("light") => Some(avenger_style::ColorScheme::Light),
            Some("dark") => Some(avenger_style::ColorScheme::Dark),
            Some(other) => {
                eprintln!("error: `--color-scheme {other}`: the color schemes are light and dark");
                return ExitCode::from(2);
            }
        };
        // The window takes this thread, as a native window needs on macOS.
        return match view::run(target.clone(), scheme) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(2)
            }
        };
    }
    if let Command::Interact(options) = cli.command {
        return interact::run(options, cli.json);
    }
    if let Command::Quarto2Engine = cli.command {
        return quarto2_engine_main();
    }
    let output = Output::new(cli.json);
    // The futures of a loaded project are not `Send`, so they run on this thread.
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
    };
    let result = match cli.command {
        Command::Wasm(action) => runtime.block_on(wasm::run(action, cli.offline)),
        #[cfg(feature = "npm")]
        Command::Update {
            target,
            project,
            accept_rebuild,
        } => runtime.block_on(update::run(
            project.as_deref(),
            Some((target, accept_rebuild)),
            &output,
        )),
        #[cfg(feature = "npm")]
        Command::Vendor { project } => {
            runtime.block_on(update::run(project.as_deref(), None, &output))
        }
        Command::Check { paths, run, events } => {
            runtime.block_on(check::run(&paths, run, events, &output))
        }
        Command::Fmt { paths, check } => runtime.block_on(fmt::run(&paths, check, &output)),
        Command::Render {
            target,
            out,
            all,
            format,
            size,
            scale,
            wgpu,
            color_scheme,
            style,
            modes,
            chart,
            rows,
            timeout,
        } => (|| {
            // The chart apps prepare their charts on a runtime of their own threads.
            let apps = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?;
            let options = render::Options {
                size: parse_size(size.as_deref())?,
                scale,
                wgpu,
                color_scheme: match color_scheme.as_str() {
                    "light" => avenger_style::ColorScheme::Light,
                    "dark" => avenger_style::ColorScheme::Dark,
                    _ => {
                        return Err(format!(
                            "`--color-scheme {color_scheme}`: the color schemes are light and dark"
                        ))
                    }
                },
                transparent: false,
                style,
                modes,
                chart,
                rows,
                timeout: std::time::Duration::from_secs_f64(timeout.max(0.0)),
                runtime: apps.handle().clone(),
            };
            let result = match (all, target) {
                (true, target) => {
                    let path = PathBuf::from(target.unwrap_or_else(|| ".".into()));
                    let format = render::Format::of(Path::new(&format!("image.{format}")))?;
                    runtime.block_on(render::run_all(&path, &out, format, &options, &output))
                }
                (false, Some(target)) => {
                    runtime.block_on(render::run(&target, &out, &options, &output))
                }
                (false, None) => {
                    Err("name a chart script, or render the project with `--all`".into())
                }
            };
            apps.shutdown_background();
            result
        })(),
        Command::Docs {
            words,
            at,
            all,
            brief,
            examples,
            kind,
            family,
            returns,
            takes,
        } => {
            let options = docs::Options {
                words,
                at,
                all,
                brief,
                examples,
                kind,
                family,
                returns,
                takes,
            };
            runtime.block_on(docs::run(&options, &output))
        }
        Command::Complete { at, limit } => runtime.block_on(assist::complete(&at, limit, &output)),
        Command::Signature { at } => runtime.block_on(assist::signature(&at, &output)),
        Command::Tables {
            project,
            limit,
            format,
            out,
        } => {
            let options = data::options(project.as_deref(), limit, format, out);
            runtime.block_on(data::tables(&options, &output))
        }
        Command::Schema {
            tables,
            project,
            limit,
            format,
            out,
        } => {
            let options = data::options(project.as_deref(), limit, format, out);
            runtime.block_on(data::schema(&tables, &options, &output))
        }
        Command::Query {
            sql,
            file,
            project,
            limit,
            format,
            explain,
            out,
        } => {
            let source = match (sql, file) {
                (Some(sql), _) => query::Source::Text(sql),
                (None, Some(file)) => query::Source::File(file),
                (None, None) => unreachable!("clap requires one"),
            };
            let options = query::Options {
                project,
                limit,
                format,
                explain,
                out,
            };
            runtime.block_on(query::run(source, &options, &output))
        }
        Command::Charts { project } => runtime.block_on(charts::run(project.as_deref(), &output)),
        Command::Quarto2Init {
            dir,
            example,
            dry_run,
            force,
        } => quarto2_init::run(&quarto2_init::Options {
            dir,
            example,
            dry_run,
            force,
        }),
        Command::Lsp
        | Command::Interact(_)
        | Command::View { .. }
        | Command::Dap { .. }
        | Command::Quarto2Engine => {
            unreachable!("these run above")
        }
    };
    match result {
        Ok(Status::Ok) => ExitCode::SUCCESS,
        Ok(Status::Failed) => ExitCode::from(1),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}

/// Answers the request of q2's avenger engine on standard input, on standard output, which
/// carries the response alone: status 0 with the cells, and 1 with an error.
fn quarto2_engine_main() -> ExitCode {
    let (response, ok) = quarto2_engine::answer();
    println!("{response}");
    match ok {
        true => ExitCode::SUCCESS,
        false => ExitCode::from(1),
    }
}

#[cfg(all(feature = "wasm-functions", feature = "javascript"))]
static COMPILER: std::sync::OnceLock<avenger_wasmtime::Compiler> = std::sync::OnceLock::new();
static WASM: std::sync::OnceLock<avenger_wasm::Policy> = std::sync::OnceLock::new();
static ALLOW_JS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
fn javascript_policy() -> Option<avenger_js::Policy> {
    #[cfg(feature = "javascript")]
    if ALLOW_JS.get() == Some(&true) {
        #[cfg(feature = "wasm-functions")]
        if let Some(compiler) = COMPILER.get() {
            return Some(avenger_js_quickjs::policy_with_wasm(compiler.clone()));
        }
        return Some(avenger_js_quickjs::policy());
    }
    None
}
fn execution_session(
    mut config: datafusion::prelude::SessionConfig,
) -> datafusion::prelude::SessionContext {
    if let Some(policy) = WASM.get() {
        config.set_extension(std::sync::Arc::new(policy.clone()));
    }
    if let Some(policy) = javascript_policy() {
        config.set_extension(std::sync::Arc::new(policy));
        #[cfg(feature = "npm")]
        {
            let cache = std::sync::Arc::new(npm::SessionCache::default());
            config.set_extension(cache.clone());
            config.set_extension(std::sync::Arc::new(npm::service(cache)));
        }
    }
    datafusion::prelude::SessionContext::new_with_config(config)
}
