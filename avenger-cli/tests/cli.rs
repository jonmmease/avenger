//! The `avenger` binary on copies of avenger-sql-project's fixture project: `check` with its
//! text and JSON output and its exit statuses, a stylesheet's errors, `--run`, a loose script,
//! and `fmt`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A copy of the fixture project in a temporary directory, by its canonical root.
fn project() -> (tempfile::TempDir, PathBuf) {
    fn walk(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            match path.is_dir() {
                true => walk(&path, &target),
                false => drop(std::fs::copy(&path, &target).unwrap()),
            }
        }
    }
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-sql-project/tests/projects/vega");
    let directory = tempfile::tempdir().unwrap();
    walk(&fixture, directory.path());
    let root = directory.path().canonicalize().unwrap();
    (directory, root)
}

/// The exit status, standard output, and standard error of `avenger` with `args` in `directory`.
fn avenger(directory: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_avenger"))
        .args(args)
        .current_dir(directory)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn a_project_without_errors_checks_clean() {
    let (_directory, root) = project();
    let (status, stdout, stderr) = avenger(&root, &["check"]);
    assert_eq!((status, stdout.as_str(), stderr.as_str()), (0, "", ""));
    // A subdirectory of the project, and one of its files, check against the whole project.
    let charts = root.join("charts");
    assert_eq!(avenger(&charts, &["check", "."]).0, 0);
    assert_eq!(avenger(&root, &["check", "charts/origins.av.sql"]).0, 0);
}

#[test]
fn a_query_of_the_events_that_does_not_run_incrementally_has_a_warning() {
    let (_directory, root) = project();
    std::fs::write(
        root.join("charts/moves.av.sql"),
        "FROM avenger.events\n\
         |> EXTEND LAG(px) OVER (ORDER BY seq) AS last\n\
         |> AGGREGATE MAX(last) AS last\n",
    )
    .unwrap();
    let (status, stdout, stderr) = avenger(&root, &["check", "charts/moves.av.sql"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert_eq!(
        stdout,
        "charts/moves.av.sql:2:4: warning: This window reads every row of avenger.events, so the query does not run incrementally: each frame of events reads every event again\n \
         2 | |> EXTEND LAG(px) OVER (ORDER BY seq) AS last\n   \
           |    ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^\n  \
         = help: For the row before or after, use PREV or NEXT in a MATCH_RECOGNIZE ordered by seq. A window over the result of a front runs incrementally.\n"
    );
    // A run with a warning of the events names the flag that lists every read.
    assert_eq!(
        stderr,
        "0 errors, 1 warning\n1 of 1 read of avenger.events is not on the fast path: `avenger check --events` lists every read\n"
    );

    // As JSON, the warning holds the kind of its cause, and without the flag, no read is listed.
    let (status, stdout, stderr) = avenger(&root, &["check", "--json", "charts/moves.av.sql"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert_eq!(stderr, "");
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["diagnostics"][0]["code"], "window");
    assert_eq!(value["diagnostics"][0]["severity"], "warning");
    assert!(value.get("events").is_none(), "{value}");
}

#[test]
fn check_with_events_lists_each_read_of_the_events_with_how_it_runs() {
    let (_directory, root) = project();
    std::fs::write(
        root.join("charts/moves.av.sql"),
        "FROM avenger.events\n\
         |> EXTEND LAG(px) OVER (ORDER BY seq) AS last\n\
         |> AGGREGATE MAX(last) AS last\n",
    )
    .unwrap();
    std::fs::write(
        root.join("charts/hits.av.sql"),
        "FROM avenger.events\n|> AGGREGATE COUNT(*) AS n GROUP BY type\n",
    )
    .unwrap();
    let files = ["charts/moves.av.sql", "charts/hits.av.sql"];

    // The lines follow the diagnostics, also for a read on the fast path, and the line of the
    // flag is absent.
    let (status, stdout, stderr) = avenger(&root, &["check", "--events", files[0], files[1]]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines[0].starts_with("charts/moves.av.sql:2:4: warning: This window reads every row"),
        "{stdout}"
    );
    assert_eq!(
        lines[lines.len() - 2..],
        [
            "charts/hits.av.sql:1:6: events: fast: AGGREGATE front by type",
            "charts/moves.av.sql:1:6: events: batch: window at 2:4",
        ],
        "{stdout}"
    );
    assert_eq!(stderr, "0 errors, 1 warning\n");

    // A file without a diagnostic prints only the lines of its reads.
    let (status, stdout, stderr) = avenger(&root, &["check", "--events", files[1]]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    assert_eq!(
        stdout,
        "charts/hits.av.sql:1:6: events: fast: AGGREGATE front by type\n"
    );
    assert_eq!(stderr, "");

    // As JSON, the reads are the array `events` beside the diagnostics.
    let (status, stdout, _) = avenger(&root, &["check", "--events", "--json", files[0], files[1]]);
    assert_eq!(status, 0, "{stdout}");
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["diagnostics"].as_array().unwrap().len(), 1);
    let events = value["events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "{value}");
    let fast = &events[0];
    assert_eq!(fast["path"], "charts/hits.av.sql");
    assert_eq!(fast["range"]["start"]["line"], 1);
    assert_eq!(fast["range"]["start"]["column"], 6);
    assert_eq!(fast["outcome"], "fast");
    assert_eq!(fast["front"], "aggregate");
    assert_eq!(fast["variables"], serde_json::json!([]));
    assert_eq!(fast["bounds"], serde_json::json!([]));
    assert_eq!(fast["causes"], serde_json::json!([]));
    assert_eq!(fast["text"], "fast: AGGREGATE front by type");
    let batch = &events[1];
    assert_eq!(batch["path"], "charts/moves.av.sql");
    assert_eq!(batch["outcome"], "batch");
    assert_eq!(batch["front"], serde_json::Value::Null);
    let cause = &batch["causes"][0];
    assert_eq!(cause["code"], "window");
    assert_eq!(cause["class"], "unsupported");
    assert_eq!(cause["range"]["start"]["line"], 2);
    assert_eq!(cause["range"]["start"]["column"], 4);
    assert_eq!(cause["message"], value["diagnostics"][0]["message"]);
    assert_eq!(cause["help"], value["diagnostics"][0]["help"]);
}

#[test]
fn an_error_has_its_place_its_line_and_exit_status_1() {
    let (_directory, root) = project();
    std::fs::write(
        root.join("charts/bad.av.sql"),
        "FROM vega_datasets.cars\n|> SELECT nope\n",
    )
    .unwrap();
    let (status, stdout, stderr) = avenger(&root, &["check"]);
    assert_eq!(status, 1);
    assert_eq!(
        stdout,
        "charts/bad.av.sql:2:11: error: Unrecognized name: nope\n 2 | |> SELECT nope\n   |           ^^^^\n"
    );
    assert_eq!(stderr, "1 error, 0 warnings\n");

    // The same as JSON.
    let (status, stdout, _) = avenger(&root, &["check", "--json"]);
    assert_eq!(status, 1);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["version"], 1);
    let diagnostic = &value["diagnostics"][0];
    assert_eq!(diagnostic["path"], "charts/bad.av.sql");
    assert_eq!(diagnostic["severity"], "error");
    assert_eq!(diagnostic["source"], "analysis");
    assert_eq!(diagnostic["range"]["start"]["line"], 2);
    assert_eq!(diagnostic["range"]["start"]["column"], 11);
    assert_eq!(diagnostic["range"]["bytes"][0], 34);
}

#[test]
fn a_stylesheet_has_the_errors_of_its_load() {
    let (_directory, root) = project();
    std::fs::write(root.join("styles/main.css"), "mark { fill: ; }\n").unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "--json"]);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let diagnostics = value["diagnostics"].as_array().unwrap();
    assert!(
        (diagnostics.iter()).any(|d| d["path"] == "styles/main.css" && d["source"] == "style"),
        "{stdout}"
    );
    assert_eq!(status, 1, "{stdout}");
}

#[test]
fn run_finds_the_errors_of_a_query_as_it_runs() {
    let (_directory, root) = project();
    let chart = "FROM vega_datasets.cars\n|> SELECT CAST(Name AS INT64) AS n\n|> AGGREGATE mark_text(text => n) AS chart\n";
    std::fs::write(root.join("charts/cast.av.sql"), chart).unwrap();
    assert_eq!(avenger(&root, &["check"]).0, 0);
    let (status, stdout, _) = avenger(&root, &["check", "--run"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with("charts/cast.av.sql: error: the chart's query fails:"),
        "{stdout}"
    );
}

#[test]
fn a_loose_script_checks_alone() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("alone.av.sql"),
        "FROM sales |> SELECT x\n",
    )
    .unwrap();
    let (status, stdout, _) = avenger(directory.path(), &["check"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with("alone.av.sql:1:6: error: Table not found: sales"),
        "{stdout}"
    );
    assert!(
        stdout.contains("= help: The file is in no avenger project"),
        "{stdout}"
    );
    // A path that does not exist, and a file that is no script, can't be checked.
    assert_eq!(avenger(directory.path(), &["check", "nope.av.sql"]).0, 2);
    std::fs::write(directory.path().join("notes.txt"), "").unwrap();
    let (status, _, stderr) = avenger(directory.path(), &["check", "notes.txt"]);
    assert_eq!(status, 2);
    assert!(stderr.contains("not an avenger-sql script"), "{stderr}");
}

#[test]
fn a_loose_file_that_starts_with_module_is_a_module() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("lib.av.sql");
    // A comment before the statement, and the case of the keyword, don't change the role.
    std::fs::write(
        &path,
        "-- Helpers.\nmodule lib;\ncreate public constant one=1;\n",
    )
    .unwrap();
    let (status, stdout, _) = avenger(directory.path(), &["check"]);
    assert_eq!((status, stdout.as_str()), (0, ""));
    // The file formats as a module: a script would keep its `MODULE` statement, an error, as
    // written.
    assert_eq!(avenger(directory.path(), &["fmt"]).0, 0);
    let formatted = std::fs::read_to_string(&path).unwrap();
    assert!(
        formatted.starts_with("-- Helpers.\nMODULE lib;"),
        "{formatted}"
    );
    // Without the statement, the same file is a script, which holds no public constant.
    std::fs::write(&path, "CREATE PUBLIC CONSTANT one = 1;\n").unwrap();
    assert_eq!(avenger(directory.path(), &["check"]).0, 1);
}

#[test]
fn a_module_of_a_project_names_the_path_of_its_file() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("modules/shop")).unwrap();
    std::fs::write(
        root.join("modules/shop/sales.av.sql"),
        "MODULE shop.sale;\nCREATE PUBLIC CONSTANT one = 1;\n",
    )
    .unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "modules/shop"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with(
            "modules/shop/sales.av.sql:1:8: error: The file 'modules/shop/sales.av.sql' is the \
             module shop.sales, and its MODULE statement names shop.sale"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "= help: A module's name is the path of its file under the modules root: write \
             `MODULE shop.sales;`, or move the file to 'modules/shop/sale.av.sql'"
        ),
        "{stdout}"
    );
    // A script that imports the module has the error at its import.
    std::fs::write(
        root.join("charts/one.av.sql"),
        "IMPORT MODULE shop.sales;\nFROM heavy_by_origin |> SELECT cars\n",
    )
    .unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "charts/one.av.sql"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with(
            "charts/one.av.sql:1:15: error: In module shop.sales: Its MODULE statement names \
             shop.sale"
        ),
        "{stdout}"
    );
    // A file under the modules root that starts with no `MODULE` statement is a module still.
    std::fs::write(
        root.join("modules/shop/sales.av.sql"),
        "CREATE PUBLIC CONSTANT one = 1;\n",
    )
    .unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "modules/shop"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with("modules/shop/sales.av.sql:1:1: error: expected `MODULE`"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "= help: A file under the modules root is a module, which starts with its name, \
             `MODULE shop.sales;`"
        ),
        "{stdout}"
    );
    // A `MODULE` statement in a script names the file where the module belongs.
    std::fs::write(
        root.join("charts/one.av.sql"),
        "MODULE shop.orders;\nCREATE PUBLIC CONSTANT one = 1;\n",
    )
    .unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "charts/one.av.sql"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with(
            "charts/one.av.sql:1:1: error: a MODULE statement starts a module, not a script"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "= help: In this project, the module shop.orders is the file \
             'modules/shop/orders.av.sql'"
        ),
        "{stdout}"
    );
}

#[test]
fn fmt_formats_scripts_in_place_and_check_lists_them() {
    let (_directory, root) = project();
    let chart = root.join("charts/origins.av.sql");
    std::fs::write(
        &chart,
        "FROM heavy_by_origin|>AGGREGATE mark_bar(x=>Origin,y=>cars) AS chart\n",
    )
    .unwrap();
    let (status, stdout, stderr) = avenger(&root, &["fmt", "--check", "charts"]);
    assert_eq!(status, 1);
    assert_eq!(stdout, "charts/origins.av.sql\n");
    assert!(stderr.contains("needs formatting"), "{stderr}");
    assert!(std::fs::read_to_string(&chart)
        .unwrap()
        .contains("|>AGGREGATE"));

    let (status, stdout, _) = avenger(&root, &["fmt", "--json", "charts"]);
    assert_eq!(status, 0);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["formatted"][0], "charts/origins.av.sql");
    let formatted = std::fs::read_to_string(&chart).unwrap();
    assert_eq!(
        formatted,
        avenger_sql_syntax::format::format(&formatted, avenger_sql_syntax::Role::Script)
    );
    assert_eq!(avenger(&root, &["fmt", "--check", "charts"]).0, 0);
}

/// A document with an error in a cell after a list, in an indented fence.
const REPORT: &str = "# Report\n\n```{avenger-sql}\nFROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n\n1. Weather\n\n    ```{avenger-sql}\n    FROM wet_days |> SELECT nope\n    ```\n";

#[test]
fn the_cells_of_a_document_check_at_their_places_in_it() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("reports/overview.qmd"), REPORT).unwrap();
    let (status, stdout, _) = avenger(&root, &["check"]);
    assert_eq!(status, 1);
    assert_eq!(
        stdout,
        "reports/overview.qmd:11:29: error: Unrecognized name: nope\n 11 |     FROM wet_days |> SELECT nope\n    |                             ^^^^\n"
    );
    let (_, stdout, _) = avenger(&root, &["check", "--json", "reports/overview.qmd"]);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let range = &value["diagnostics"][0]["range"];
    let start = REPORT.find("nope").unwrap();
    assert_eq!(range["bytes"], serde_json::json!([start, start + 4]));

    // With `--run`, a cell whose query fails has the error at its first line.
    let cast = "```{avenger-sql}\nFROM vega_datasets.cars\n|> SELECT CAST(Name AS INT64) AS n\n|> AGGREGATE mark_text(text => n) AS chart\n```\n";
    std::fs::write(root.join("reports/cast.qmd"), cast).unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "--run", "reports/cast.qmd"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with("reports/cast.qmd:2:1: error: the chart's query fails:"),
        "{stdout}"
    );

    // A document outside every project checks its cells alone.
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("alone.qmd"), REPORT).unwrap();
    let (status, stdout, _) = avenger(directory.path(), &["check"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with("alone.qmd:4:6: error: Table not found: heavy_by_origin"),
        "{stdout}"
    );
}

#[test]
fn an_option_of_a_cell_with_the_wrong_type_checks_at_its_value() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let report = "# Report\n\n```{avenger-sql}\n#| fig-width: wide\nFROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n";
    std::fs::write(root.join("reports/sized.qmd"), report).unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "reports/sized.qmd"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with(
            "reports/sized.qmd:4:15: error: `fig-width` is a number of inches, as `fig-width: 6`, more than 0"
        ),
        "{stdout}"
    );
    // A document outside every project checks its options too.
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("alone.qmd"), report).unwrap();
    let (_, stdout, _) = avenger(directory.path(), &["check"]);
    assert!(
        stdout.contains("alone.qmd:4:15: error: `fig-width`"),
        "{stdout}"
    );
}

#[test]
fn fmt_formats_the_cells_of_a_document() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let document = root.join("reports/overview.qmd");
    let text = "Some  prose.\n\n  ```{avenger-sql}\n  FROM wet_days|>SELECT date\n  ```\n";
    std::fs::write(&document, text).unwrap();
    let (status, stdout, _) = avenger(&root, &["fmt", "reports"]);
    assert_eq!((status, stdout.as_str()), (0, "reports/overview.qmd\n"));
    assert_eq!(
        std::fs::read_to_string(&document).unwrap(),
        "Some  prose.\n\n  ```{avenger-sql}\n  FROM wet_days\n  |> SELECT date\n  ```\n"
    );
    assert_eq!(avenger(&root, &["fmt", "--check", "reports"]).0, 0);
}

/// `render` runs a cell, a chart script, and an earlier query of a chart script as parts of their
/// scripts, from the analysis of the whole text: a part fails for the errors that belong to it,
/// and `check` reports every error.
#[test]
fn render_runs_the_parts_of_a_script_that_have_no_error() {
    let (_directory, root) = project();
    let out = tempfile::tempdir().unwrap();
    let image = out.path().join("chart.svg").to_string_lossy().into_owned();
    let render = |target: &str| avenger(&root, &["render", target, "-o", &image]);
    let bars = "FROM vega_datasets.cars |> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart";
    // A `SET` of a variable that the widget of another cell sets is an error of the whole
    // document at the `SET`: of its cell and of a later cell that reads the variable, and not
    // of the cell of the widget.
    let cells = [
        "DECLARE least INT64 DEFAULT 100;\nIMPORT MODULE avenger.controls.*;\nFROM vega_datasets.cars |> AGGREGATE slider(&least, Horsepower) AS chart".to_string(),
        format!("SET least = 150;\n{bars}"),
        bars.replace("|> AGGREGATE", "|> WHERE Horsepower >= least |> AGGREGATE"),
    ];
    let document: String = (cells.iter())
        .map(|cell| format!("```{{avenger-sql}}\n{cell}\n```\n\n"))
        .collect();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("reports/widget.qmd"), document).unwrap();
    let (status, _, stderr) = render("reports/widget.qmd#1");
    assert_eq!(status, 0, "{stderr}");
    for cell in [2, 3] {
        let (status, stdout, _) = render(&format!("reports/widget.qmd#{cell}"));
        assert_eq!(status, 1, "cell {cell}");
        assert!(stdout.contains("SET can't assign it"), "{stdout}");
    }
    // A chart script renders its last query beside a statement with an error that the query
    // does not read, and `check` reports the error.
    let script = format!("CREATE TEMP TABLE broken AS (FROM nope);\n{bars}\n");
    std::fs::write(root.join("charts/part.av.sql"), script).unwrap();
    let (status, _, stderr) = render("charts/part.av.sql");
    assert_eq!(status, 0, "{stderr}");
    let (status, stdout, _) = avenger(&root, &["check", "charts/part.av.sql"]);
    assert_eq!(status, 1);
    assert!(stdout.contains("part.av.sql:1:35: error:"), "{stdout}");
    // A line at an earlier query runs the part of that query, whatever the later statements
    // hold, and the script's value has its own error.
    std::fs::write(
        root.join("charts/part.av.sql"),
        format!("{bars};\nFROM broken\n"),
    )
    .unwrap();
    let (status, _, stderr) = render("charts/part.av.sql:1");
    assert_eq!(status, 0, "{stderr}");
    let (status, stdout, _) = render("charts/part.av.sql");
    assert_eq!(status, 1);
    assert!(stdout.contains("part.av.sql:2:6: error:"), "{stdout}");
}

/// A document whose cells read what earlier cells define: a temporary table of cell 1, read by
/// cells 2, 4, and 5, a variable that cell 3 declares and cell 4 reads, and a table of cell 3
/// with an error, which only cell 5 reads.
const CELLS: &str = "# Cells\n\n```{avenger-sql}\nCREATE TEMP TABLE t AS (FROM UNNEST([1, 2, 3]) AS a)\n```\n\n```{avenger-sql}\n#| label: fig-all\nFROM t |> AGGREGATE mark_bar(x => a, y => a) AS chart\n```\n\n```{avenger-sql}\nDECLARE n INT64 DEFAULT 2;\nCREATE TEMP TABLE broken AS (FROM t |> WHERE nope)\n```\n\n```{avenger-sql}\nFROM t |> WHERE a >= n |> AGGREGATE mark_bar(x => a, y => a) AS chart\n```\n\n```{avenger-sql}\nFROM broken |> AGGREGATE mark_bar(x => a, y => a) AS chart\n```\n";

#[test]
fn the_cells_of_a_document_read_what_earlier_cells_define() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("reports/cells.qmd"), CELLS).unwrap();
    // The error of cell 3 is the document's, and its `DECLARE` at the start of a cell is none.
    let (status, stdout, _) = avenger(&root, &["check", "reports/cells.qmd"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with("reports/cells.qmd:14:46: error: Unrecognized name: nope"),
        "{stdout}"
    );
    assert!(!stdout.contains("DECLARE"), "{stdout}");
    // The cells with values are listed, and a cell without a query is not.
    let (_, stdout, _) = avenger(&root, &["charts"]);
    // Cell 5's query, which reads cell 3's table, plans with its error.
    for listed in [
        "cells.qmd#fig-all: chart",
        "cells.qmd#4: chart",
        "cells.qmd#5: error",
    ] {
        assert!(stdout.contains(listed), "{stdout}");
    }
    assert!(
        !stdout.contains("cells.qmd#1") && !stdout.contains("cells.qmd#3"),
        "{stdout}"
    );
    // A cell runs with what it reads: cell 4 with cell 1's table and cell 3's variable, and not
    // cell 3's table, whose error stops only cell 5.
    let out = tempfile::tempdir().unwrap();
    let image = |name: &str| out.path().join(name).to_string_lossy().into_owned();
    for (cell, file) in [("fig-all", "two.svg"), ("4", "four.svg")] {
        let target = format!("reports/cells.qmd#{cell}");
        let (status, _, stderr) = avenger(&root, &["render", &target, "-o", &image(file)]);
        assert_eq!(status, 0, "{cell}: {stderr}");
    }
    let (status, stdout, _) = avenger(
        &root,
        &["render", "reports/cells.qmd#5", "-o", &image("five.svg")],
    );
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with(
            "reports/cells.qmd:22:1: error: the cell reads cell 3, whose statement at line 14 has an error: Unrecognized name: nope"
        ),
        "{stdout}"
    );
    let (status, _, stderr) = avenger(
        &root,
        &["render", "reports/cells.qmd#1", "-o", &image("one.svg")],
    );
    assert_eq!(status, 2);
    assert!(
        stderr.contains(
            "cell `1` has no value, since it makes no query; the cells with values are 2, 4, 5"
        ),
        "{stderr}"
    );
}

#[test]
fn a_declare_starts_a_cell() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let late = "```{avenger-sql}\nFROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart;\nDECLARE n INT64 DEFAULT 1;\nFROM heavy_by_origin |> LIMIT n\n```\n";
    std::fs::write(root.join("reports/late.qmd"), late).unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "reports/late.qmd"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with(
            "reports/late.qmd:4:1: error: a DECLARE comes before the other statements of its cell"
        ),
        "{stdout}"
    );
}

/// The variable of a widget takes no `SET`, in any cell of its document: `check` reads the
/// cells as one script, so the widget of one cell checks the `SET` and the widgets of the cells
/// after it, which its own run does not read.
#[test]
fn a_widget_of_one_cell_checks_the_variables_of_the_other_cells() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let cells = "```{avenger-sql}\nDECLARE bins INT64 DEFAULT 20;\nIMPORT MODULE avenger.controls.*;\nFROM vega_datasets.cars |> AGGREGATE slider(&bins, domain => [5, 50]) AS controls\n```\n\n```{avenger-sql}\nSET bins = 30;\nFROM vega_datasets.cars |> AGGREGATE slider(&bins, domain => [5, 50]) AS again\n```\n";
    std::fs::write(root.join("reports/widgets.qmd"), cells).unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "reports/widgets.qmd"]);
    assert_eq!(status, 1);
    let errors: Vec<&str> = (stdout.lines())
        .filter(|line| line.contains(": error: "))
        .collect();
    let [set, widgets] = errors.as_slice() else {
        panic!("two errors: {stdout}");
    };
    assert!(
        set.starts_with(
            "reports/widgets.qmd:8:5: error: the widget `slider_1` sets `bins`, so SET can't \
             assign it"
        ),
        "{stdout}"
    );
    assert!(
        widgets.starts_with(
            "reports/widgets.qmd:9:46: error: the widgets `slider_1` and `slider_2` set `bins`, \
             and one widget sets a variable"
        ),
        "{stdout}"
    );
}

/// An id names one thing in a document: the widget of one cell whose `id` a mark of an earlier
/// cell has is an error at the widget's `id`, since `check` reads the cells as one script.
#[test]
fn a_widget_of_one_cell_takes_no_id_of_a_mark_of_another_cell() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let cells = "```{avenger-sql}\nDECLARE f SELECTION;\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE avenger.controls.*;\nFROM vega_datasets.cars |> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon, tools => [select(&f)], id => 'cars') AS chart\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> AGGREGATE checkboxes(&f, Origin, id => 'cars') AS controls\n```\n";
    std::fs::write(root.join("reports/ids.qmd"), cells).unwrap();
    let (status, stdout, _) = avenger(&root, &["check", "reports/ids.qmd"]);
    assert_eq!(status, 1);
    let errors: Vec<&str> = (stdout.lines())
        .filter(|line| line.contains(": error: "))
        .collect();
    let [id] = errors.as_slice() else {
        panic!("one error: {stdout}");
    };
    assert!(
        id.starts_with(
            "reports/ids.qmd:9:67: error: the id `cars` names a mark and this widget, and an \
             id names one part"
        ),
        "{stdout}"
    );
}
