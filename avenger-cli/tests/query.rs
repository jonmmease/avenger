//! `tables`, `schema`, `query`, and `charts` on copies of avenger-sql-project's fixture project:
//! their text and JSON output, the formats of `query`, the commands of `query` that `tables` and
//! `schema` print, the errors of a query and of a data script that does not load, and their exit
//! statuses.

use std::path::{Path, PathBuf};
use std::process::Command;

use datafusion::arrow::array::{Array, Int64Array, StringArray};

/// A copy of the fixture project in a temporary directory, by its canonical root, with a chart
/// script of a table of charts and a document of a labeled cell and an unlabeled one.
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
    std::fs::write(
        root.join("charts/by-origin.av.sql"),
        "FROM vega_datasets.cars\n|> AGGREGATE COUNT(*) AS cars, mark_symbol(x => Horsepower, y => Miles_per_Gallon) AS chart GROUP BY Origin\n|> ORDER BY Origin\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(
        root.join("reports/overview.av.qmd"),
        "# Report\n\n```{avenger-sql}\n#| label: fig-weather\nFROM wet_days |> AGGREGATE mark_bar(x => weather, y => COUNT(*)) AS chart\n```\n\n```{avenger-sql}\nFROM wet_days |> AGGREGATE COUNT(*) AS days\n```\n",
    )
    .unwrap();
    (directory, root)
}

/// The exit status, standard output, and standard error of `avenger` with `args` in `directory`.
fn avenger(directory: &Path, args: &[&str]) -> (i32, Vec<u8>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_avenger"))
        .args(args)
        .current_dir(directory)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        output.stdout,
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// `avenger` with `args` in `directory`, with its standard output as text.
fn text(directory: &Path, args: &[&str]) -> (i32, String, String) {
    let (status, stdout, stderr) = avenger(directory, args);
    (status, String::from_utf8(stdout).unwrap(), stderr)
}

/// `avenger --json` with `args` in `directory`, with its standard output as JSON.
fn json(directory: &Path, args: &[&str]) -> (i32, serde_json::Value) {
    let args: Vec<&str> = std::iter::once("--json")
        .chain(args.iter().copied())
        .collect();
    let (status, stdout, stderr) = text(directory, &args);
    let value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout} {stderr}"));
    (status, value)
}

/// The `avenger query` command of standard error `stderr`, run by a shell in `directory` with
/// the binary of the test: its status, standard output, and standard error.
fn printed(directory: &Path, stderr: &str) -> (i32, String, String) {
    let command = stderr.lines().next().unwrap();
    let command = command.replacen("avenger", env!("CARGO_BIN_EXE_avenger"), 1);
    let output = Command::new("sh")
        .args(["-c", &command])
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
fn tables_runs_a_query_of_the_tables_of_information_schema() {
    let (_directory, root) = project();
    let (status, stdout, stderr) = text(&root, &["tables"]);
    let query = "FROM INFORMATION_SCHEMA.TABLES |> SELECT table_schema, table_name, table_type, table_file |> ORDER BY table_schema, table_name";
    assert_eq!(
        (status, stderr.as_str()),
        (
            0,
            format!("avenger query --limit all \"{query}\"\n").as_str()
        )
    );
    assert_eq!(
        stdout,
        "+---------------+-----------------+------------+---------------------------+\n\
         | table_schema  | table_name      | table_type | table_file                |\n\
         +---------------+-----------------+------------+---------------------------+\n\
         | public        | heavy_by_origin | BASE TABLE | data/summaries.av.sql     |\n\
         | public        | wet_days        | VIEW       | data/summaries.av.sql     |\n\
         | vega_datasets | cars            | EXTERNAL   | data/vega_datasets.av.sql |\n\
         | vega_datasets | regions         | BASE TABLE | data/regions.av.sql       |\n\
         | vega_datasets | seattle_weather | BASE TABLE | data/vega_datasets.av.sql |\n\
         +---------------+-----------------+------------+---------------------------+\n"
    );
    // The printed command prints the same rows.
    let (status, again, _) = printed(&root, &stderr);
    assert_eq!((status, again.as_str()), (0, stdout.as_str()));
    let (status, value) = json(&root, &["tables"]);
    assert_eq!((status, value["version"].as_u64()), (0, Some(1)));
    assert_eq!(value["query"], query);
    assert_eq!(
        value["rows"][0],
        serde_json::json!({"table_schema": "public", "table_name": "heavy_by_origin", "table_type": "BASE TABLE", "table_file": "data/summaries.av.sql"})
    );
    assert_eq!(value["diagnostics"], serde_json::json!([]));
    // From a subdirectory, and from another directory with `--project`, which the printed
    // command keeps.
    let (status, below, _) = text(&root.join("charts"), &["tables"]);
    assert_eq!((status, below.as_str()), (0, stdout.as_str()));
    let project = root.to_str().unwrap();
    let parent = root.parent().unwrap();
    let (status, elsewhere, stderr) =
        text(parent, &["tables", "--project", project, "--output", "csv"]);
    assert_eq!(status, 0);
    assert!(
        elsewhere
            .starts_with("table_schema,table_name,table_type,table_file\npublic,heavy_by_origin,"),
        "{elsewhere}"
    );
    assert!(
        stderr.starts_with(&format!(
            "avenger query --project {project} --limit all --output csv "
        )),
        "{stderr}"
    );
    let (status, again, _) = printed(parent, &stderr);
    assert_eq!((status, again.as_str()), (0, elsewhere.as_str()));
}

#[test]
fn a_data_script_that_does_not_load_fails_the_listing_with_its_errors() {
    let (_directory, root) = project();
    let summaries = std::fs::read_to_string(root.join("data/summaries.av.sql")).unwrap();
    let broken = summaries.replace("COUNT(*) AS cars", "COUNT(nope) AS cars");
    std::fs::write(root.join("data/summaries.av.sql"), broken).unwrap();
    for command in ["tables", "schema"] {
        let (status, stdout, stderr) = text(&root, &[command]);
        assert_eq!(status, 1, "{command}");
        assert!(stdout.contains("seattle_weather"), "{stdout}");
        assert!(
            stderr.contains("data/summaries.av.sql:") && stderr.contains("nope"),
            "{stderr}"
        );
        let (status, value) = json(&root, &[command]);
        assert_eq!(status, 1);
        let diagnostic = &value["diagnostics"][0];
        assert_eq!(diagnostic["path"], "data/summaries.av.sql");
        assert_eq!(diagnostic["severity"], "error");
    }
    // The table of the script has no columns, and a name of it is an error that says why.
    let (_, stdout, _) = text(&root, &["schema"]);
    assert!(!stdout.contains("heavy_by_origin"), "{stdout}");
    let (status, _, stderr) = text(&root, &["schema", "heavy_by_origin"]);
    assert_eq!(status, 2);
    assert!(stderr.contains("data/summaries.av.sql"), "{stderr}");
}

#[test]
fn schema_runs_a_query_of_the_columns_of_the_tables_that_it_names() {
    let (_directory, root) = project();
    let (status, stdout, stderr) = text(&root, &["schema", "heavy_by_origin"]);
    assert_eq!(
        (status, stdout.as_str()),
        (
            0,
            "+--------------+-----------------+-------------+-----------+\n\
             | table_schema | table_name      | column_name | data_type |\n\
             +--------------+-----------------+-------------+-----------+\n\
             | public       | heavy_by_origin | Origin      | STRING    |\n\
             | public       | heavy_by_origin | cars        | INT64     |\n\
             +--------------+-----------------+-------------+-----------+\n"
        )
    );
    assert_eq!(
        stderr,
        "avenger query --limit all \"FROM INFORMATION_SCHEMA.COLUMNS |> WHERE (table_schema = 'public' AND table_name = 'heavy_by_origin') |> ORDER BY table_schema, table_name, ordinal_position |> SELECT table_schema, table_name, column_name, data_type\"\n"
    );
    let (status, again, _) = printed(&root, &stderr);
    assert_eq!((status, again.as_str()), (0, stdout.as_str()));
    // By its path in the default schema, and several tables, ordered by schema and name.
    assert_eq!(text(&root, &["schema", "public.heavy_by_origin"]).1, stdout);
    let (status, stdout, _) = text(
        &root,
        &[
            "schema",
            "vega_datasets.regions",
            "wet_days",
            "--output",
            "csv",
        ],
    );
    assert_eq!(status, 0);
    assert!(
        stdout.starts_with(
            "table_schema,table_name,column_name,data_type\npublic,wet_days,date,DATE\n"
        ),
        "{stdout}"
    );
    assert!(
        stdout.ends_with(
            "vega_datasets,regions,Origin,STRING\nvega_datasets,regions,region,STRING\n"
        ),
        "{stdout}"
    );
    // Without a name, every table, with every row.
    let (status, stdout, _) = text(&root, &["schema", "--output", "csv"]);
    assert_eq!(status, 0);
    assert_eq!(stdout.lines().count(), 26, "{stdout}");
    let (status, value) = json(&root, &["schema", "vega_datasets.regions"]);
    assert_eq!(status, 0);
    assert!(value["query"]
        .as_str()
        .unwrap()
        .contains("table_name = 'regions'"));
    assert_eq!(
        value["rows"][1],
        serde_json::json!({"table_schema": "vega_datasets", "table_name": "regions", "column_name": "region", "data_type": "STRING"})
    );
    // A table of another schema by its name alone suggests its path, and a temporary table is
    // no table.
    let (status, stdout, stderr) = text(&root, &["schema", "wet_days", "regions"]);
    assert_eq!((status, stdout.as_str()), (2, ""));
    assert_eq!(
        stderr,
        "error: no table `regions`. Did you mean vega_datasets.regions?\n"
    );
    let (_, _, stderr) = text(&root, &["schema", "wet_day"]);
    assert_eq!(
        stderr,
        "error: no table `wet_day`. Did you mean wet_days?\n"
    );
    let (status, _, stderr) = text(&root, &["schema", "heavy"]);
    assert_eq!(status, 2);
    assert_eq!(
        stderr,
        "error: no table `heavy`: `avenger tables` lists the tables\n"
    );
}

#[test]
fn query_prints_rows_as_a_table_csv_json_or_the_object_of_json() {
    let (_directory, root) = project();
    let sql = "FROM heavy_by_origin |> ORDER BY Origin";
    let (status, stdout, stderr) = text(&root, &["query", sql]);
    assert_eq!((status, stderr.as_str()), (0, ""));
    assert!(
        stdout.starts_with("+--------+------+\n| Origin | cars |\n"),
        "{stdout}"
    );
    assert!(stdout.contains("| Europe | 11   |"), "{stdout}");
    let (_, csv, _) = text(&root, &["query", "--output", "csv", sql]);
    assert_eq!(csv, "Origin,cars\nEurope,11\nUSA,163\n");
    let (_, rows, _) = text(&root, &["query", "--output", "json", "--limit", "1", sql]);
    assert_eq!(rows, r#"[{"Origin":"Europe","cars":11}]"#);
    let (status, value) = json(&root, &["query", sql]);
    assert_eq!(status, 0);
    assert_eq!(
        value["columns"][1],
        serde_json::json!({"name": "cars", "type": "INT64", "chart": false})
    );
    assert_eq!(
        value["rows"][1],
        serde_json::json!({"Origin": "USA", "cars": 163})
    );
    // A result without rows keeps its header.
    let none = "FROM heavy_by_origin |> WHERE cars < 0";
    assert_eq!(
        text(&root, &["query", "--output", "csv", none]).1,
        "Origin,cars\n"
    );
    assert_eq!(text(&root, &["query", "--output", "json", none]).1, "[]");
}

#[test]
fn a_query_of_the_events_gives_the_state_before_any_event() {
    let (_directory, root) = project();
    // A table has no row.
    let rows = "FROM avenger.events |> SELECT seq, type, px";
    let (status, csv, stderr) = text(&root, &["query", "--output", "csv", rows]);
    assert_eq!(
        (status, csv.as_str(), stderr.as_str()),
        (0, "seq,type,px\n", "")
    );
    // A value is NULL, and an aggregate has its value over no row.
    let value = "DECLARE latest STRING;\n\
                 DECLARE clicks INT64;\n\
                 SET latest = (FROM avenger.events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT type);\n\
                 SET clicks = (FROM avenger.events |> WHERE type = 'click' |> AGGREGATE COUNT(*));\n\
                 FROM one_row |> SELECT latest, IFNULL(latest, 'none') AS shown, clicks";
    let (status, json, stderr) = text(&root, &["query", "--output", "json", value]);
    assert_eq!((status, stderr.as_str()), (0, ""));
    assert_eq!(json, r#"[{"latest":null,"shown":"none","clicks":0}]"#);
}

/// A run of `query` happens once, so it runs each table with a schedule once, in the order of
/// the script: a table holds no row of a tick before, and the statements below it read its rows.
#[test]
fn a_query_of_a_table_with_a_schedule_runs_the_table_once() {
    let (_directory, root) = project();
    let script = "DECLARE first INT64 DEFAULT 10;\n\
                  DECLARE most INT64 DEFAULT 0;\n\
                  CREATE TEMP TABLE steps (n INT64) OPTIONS (every = 'frame') AS (\n\
                      FROM avenger.previous.steps\n\
                      |> SELECT n + 1 AS n\n\
                      |> UNION ALL (FROM UNNEST([first, first + 1]) AS n |> SELECT n)\n\
                  );\n\
                  SET most = (FROM steps |> AGGREGATE max(n));\n\
                  FROM steps\n\
                  |> SELECT n, most, (FROM avenger.previous.steps |> AGGREGATE count(*)) AS was\n\
                  |> ORDER BY n";
    let (status, json, stderr) = text(&root, &["query", "--output", "json", script]);
    assert_eq!((status, stderr.as_str()), (0, ""));
    assert_eq!(
        json,
        r#"[{"n":10,"most":11,"was":0},{"n":11,"most":11,"was":0}]"#
    );
}

#[test]
fn query_keeps_the_first_10_rows_unless_its_limit_says_otherwise() {
    let (_directory, root) = project();
    let sql = "FROM wet_days |> SELECT date";
    let (status, csv, stderr) = text(&root, &["query", "--output", "csv", sql]);
    assert_eq!(status, 0);
    assert_eq!(csv.lines().count(), 11, "{csv}");
    assert_eq!(
        stderr,
        "the first 10 rows of more: `--limit N` for more, or `--limit all`\n"
    );
    let (_, csv, stderr) = text(&root, &["query", "--output", "csv", "--limit", "all", sql]);
    assert_eq!((csv.lines().count(), stderr.as_str()), (624, ""));
    // A limit that cuts nothing off says nothing.
    let (_, csv, stderr) = text(&root, &["query", "--output", "csv", "--limit", "623", sql]);
    assert_eq!((csv.lines().count(), stderr.as_str()), (624, ""));
    let (_, value) = json(&root, &["query", "--limit", "2", sql]);
    assert_eq!(
        (value["rows"].as_array().unwrap().len(), &value["more"]),
        (2, &serde_json::json!(true))
    );
    let (_, value) = json(&root, &["query", "--limit", "all", sql]);
    assert_eq!(value["more"], false);
    let (status, _, _) = text(&root, &["query", "--limit", "some", sql]);
    assert_eq!(status, 2);
    // A file that `-o` writes keeps every row, unless `--limit` says otherwise.
    let parquet_rows = |file: &str| -> usize {
        let file = std::fs::File::open(root.join(file)).unwrap();
        let reader =
            datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(
                file,
            )
            .unwrap()
            .build()
            .unwrap();
        reader.map(|batch| batch.unwrap().num_rows()).sum()
    };
    let (status, stdout, stderr) = text(&root, &["query", sql, "-o", "rows.parquet"]);
    assert_eq!(
        (status, stdout.as_str(), stderr.as_str()),
        (0, "rows.parquet\n", "")
    );
    assert_eq!(parquet_rows("rows.parquet"), 623);
    let (status, _, stderr) = text(&root, &["query", sql, "--limit", "5", "-o", "five.parquet"]);
    assert_eq!(status, 0);
    assert_eq!(parquet_rows("five.parquet"), 5);
    assert!(stderr.starts_with("the first 5 rows of more"), "{stderr}");
}

#[test]
fn query_runs_a_chart_script_or_a_cell_with_its_charts_as_text() {
    let (_directory, root) = project();
    let (status, csv, stderr) = text(
        &root,
        &["query", "--output", "csv", "-f", "charts/by-origin.av.sql"],
    );
    assert_eq!((status, stderr.as_str()), (0, ""));
    assert_eq!(
        csv,
        "Origin,cars,chart\nEurope,73,<chart>\nJapan,79,<chart>\nUSA,254,<chart>\n"
    );
    let (_, value) = json(&root, &["query", "-f", "charts/by-origin.av.sql"]);
    assert_eq!(value["columns"][2]["chart"], true);
    let (_, csv, _) = text(
        &root,
        &[
            "query",
            "--output",
            "csv",
            "-f",
            "reports/overview.av.qmd#2",
        ],
    );
    assert_eq!(csv, "days\n623\n");
    let (_, csv, _) = text(
        &root,
        &[
            "query",
            "--output",
            "csv",
            "-f",
            "reports/overview.av.qmd#fig-weather",
        ],
    );
    assert_eq!(csv, "chart\n<chart>\n");
    // Another file of the project runs in it, with its tables.
    std::fs::write(
        root.join("scratch.av.sql"),
        "FROM wet_days |> AGGREGATE COUNT(*) AS days\n",
    )
    .unwrap();
    let (_, csv, _) = text(&root, &["query", "--output", "csv", "-f", "scratch.av.sql"]);
    assert_eq!(csv, "days\n623\n");
}

#[test]
fn query_writes_parquet_and_arrow_that_read_back() {
    let (_directory, root) = project();
    let sql = "FROM heavy_by_origin |> ORDER BY Origin";
    // By the extension of `-o`.
    let (status, stdout, _) = text(&root, &["query", sql, "-o", "rows.parquet"]);
    assert_eq!((status, stdout.as_str()), (0, "rows.parquet\n"));
    let file = std::fs::File::open(root.join("rows.parquet")).unwrap();
    let reader =
        datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
            .unwrap()
            .build()
            .unwrap();
    let batches: Vec<_> = reader.map(Result::unwrap).collect();
    let cars = batches[0]
        .column(1)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(cars.values(), &[11, 163]);
    // To standard output, which is a pipe here.
    let (status, bytes, _) = avenger(&root, &["query", "--output", "arrow", sql]);
    assert_eq!(status, 0);
    let reader =
        datafusion::arrow::ipc::reader::FileReader::try_new(std::io::Cursor::new(bytes), None)
            .unwrap();
    let batch = reader.into_iter().next().unwrap().unwrap();
    let origins = batch
        .column(0)
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!((origins.len(), origins.value(0)), (2, "Europe"));
    // A chart keeps its bytes.
    let (status, _, _) = text(
        &root,
        &[
            "query",
            "-f",
            "charts/by-origin.av.sql",
            "-o",
            "charts.arrow",
        ],
    );
    assert_eq!(status, 0);
    let file = std::fs::File::open(root.join("charts.arrow")).unwrap();
    let reader = datafusion::arrow::ipc::reader::FileReader::try_new(file, None).unwrap();
    let schema = reader.schema();
    assert!(avenger_chart::results::is_chart_field(schema.field(2)));
}

#[test]
fn query_explains_its_plan() {
    let (_directory, root) = project();
    let sql = "FROM wet_days |> AGGREGATE COUNT(*) AS days";
    let (status, stdout, _) = text(&root, &["query", "--explain", sql]);
    assert_eq!(status, 0);
    assert!(stdout.starts_with("logical_plan:\n"), "{stdout}");
    assert!(stdout.contains("physical_plan:\n"), "{stdout}");
    let (status, value) = json(&root, &["query", "--explain", sql]);
    assert_eq!(status, 0);
    assert_eq!(value["plans"][0]["type"], "logical_plan");
}

#[test]
fn a_query_that_fails_writes_no_rows_and_its_errors_at_their_places() {
    let (_directory, root) = project();
    let (status, stdout, stderr) = text(&root, &["query", "FROM heavy_by_origin |> SELECT nope"]);
    assert_eq!((status, stdout.as_str()), (1, ""));
    assert!(
        stderr.starts_with("<query>:1:32: error: Unrecognized name: nope\n"),
        "{stderr}"
    );
    let (status, value) = json(&root, &["query", "FROM heavy_by_origin |> SELECT nope"]);
    assert_eq!(status, 1);
    assert_eq!(value["diagnostics"][0]["range"]["start"]["column"], 32);
    // A file's errors are at their places in the file.
    std::fs::write(
        root.join("scratch.av.sql"),
        "FROM wet_days\n|> SELECT nope\n",
    )
    .unwrap();
    let (status, _, stderr) = text(&root, &["query", "-f", "scratch.av.sql"]);
    assert_eq!(status, 1);
    assert!(
        stderr.starts_with("scratch.av.sql:2:11: error: "),
        "{stderr}"
    );
}

#[test]
fn query_usage_errors_exit_2() {
    let (_directory, root) = project();
    let sql = "FROM wet_days";
    for args in [
        vec!["--json", "query", "--output", "json", sql],
        vec!["query", "--output", "xlsx", sql],
        vec!["query", "--explain", "--output", "csv", sql],
        vec!["query", sql, "-o", "rows.xlsx"],
        vec!["query"],
    ] {
        let (status, stdout, _) = text(&root, &args);
        assert_eq!((status, stdout.as_str()), (2, ""), "{args:?}");
    }
    // Outside a project.
    let outside = tempfile::tempdir().unwrap();
    let (status, _, stderr) = text(outside.path(), &["query", sql]);
    assert_eq!(status, 2);
    assert!(stderr.contains("avenger.toml"), "{stderr}");
}

#[test]
fn charts_lists_the_names_that_render_takes() {
    let (_directory, root) = project();
    let (status, stdout, stderr) = text(&root, &["charts"]);
    assert_eq!((status, stderr.as_str()), (0, ""));
    assert_eq!(
        stdout,
        "charts/by-origin.av.sql: chart\ncharts/origins.av.sql: chart\ncharts/weather/warm-days.av.sql: chart\nreports/linked-cars.av.qmd#1: chart\nreports/linked-cars.av.qmd#2: chart\nreports/linked-cars.av.qmd#3: chart\nreports/linked-cars.av.qmd#4: chart\nreports/linked-cars.av.qmd#5: chart\nreports/overview.av.qmd#fig-weather: chart\nreports/overview.av.qmd#2: no charts\n"
    );
    let (status, value) = json(&root, &["charts"]);
    assert_eq!(status, 0);
    let cell = &value["charts"][8];
    assert_eq!(
        (
            cell["target"].as_str(),
            cell["cell"].as_u64(),
            cell["label"].as_str()
        ),
        (
            Some("reports/overview.av.qmd#fig-weather"),
            Some(1),
            Some("fig-weather")
        )
    );
    // Each name renders.
    for chart in value["charts"].as_array().unwrap() {
        if chart["charts"].as_array().unwrap().is_empty() {
            continue;
        }
        let target = chart["target"].as_str().unwrap();
        let (status, _, stderr) = text(&root, &["render", target, "-o", "chart.svg"]);
        assert_eq!(status, 0, "{target}: {stderr}");
    }
    // A chart whose query does not plan lists its error and fails.
    std::fs::write(
        root.join("charts/bad.av.sql"),
        "FROM wet_days |> SELECT nope\n",
    )
    .unwrap();
    let (status, stdout, _) = text(&root, &["charts"]);
    assert_eq!(status, 1);
    assert!(stdout.starts_with("charts/bad.av.sql: error: "), "{stdout}");
}

/// A chart script of several statements: a `DECLARE`, a query, a temporary table, two queries on
/// one line, and its last query.
const STEPS: &str = "-- Steps toward a chart.
DECLARE limit_rows INT64 DEFAULT 3;

FROM vega_datasets.cars
|> SELECT Name, Origin
|> LIMIT 2;

CREATE TEMP TABLE heavy AS (
  FROM vega_datasets.cars
  |> WHERE Weight_in_lbs > 4500
  |> SELECT Name, Weight_in_lbs
);
FROM heavy |> AGGREGATE COUNT(*) AS n; FROM heavy |> LIMIT 1;

FROM heavy
|> AGGREGATE COUNT(*) AS cars
";

/// The CSV of `query -f TARGET`, after its status and standard error.
fn rows_of(root: &Path, target: &str) -> (i32, String, String) {
    text(
        root,
        &["query", "--output", "csv", "--limit", "all", "-f", target],
    )
}

#[test]
fn a_line_names_the_statement_that_holds_it() {
    let (_directory, root) = project();
    std::fs::write(root.join("charts/steps.av.sql"), STEPS).unwrap();
    let first = "Name,Origin\nchevrolet chevelle malibu,USA\nbuick skylark 320,USA\n";
    // Any line of a query, from its first to its last, names it, and it runs after the
    // statements before it.
    for line in [4, 5, 6] {
        let (status, csv, stderr) = rows_of(&root, &format!("charts/steps.av.sql:{line}"));
        assert_eq!(
            (status, csv.as_str(), stderr.as_str()),
            (0, first, ""),
            "{line}"
        );
    }
    // A statement that makes a table shows the table.
    let (status, csv, _) = rows_of(&root, "charts/steps.av.sql:10");
    assert_eq!(status, 0);
    assert!(csv.starts_with("Name,Weight_in_lbs\n"), "{csv}");
    assert_eq!(csv.lines().count(), 18);
    // Of two statements on one line, the first.
    let (_, csv, _) = rows_of(&root, "charts/steps.av.sql:13");
    assert_eq!(csv, "n\n17\n");
    // The last query is the script's value, as the script without a line.
    let (_, last, _) = rows_of(&root, "charts/steps.av.sql:16");
    let (_, whole, _) = rows_of(&root, "charts/steps.av.sql");
    assert_eq!(
        (last.as_str(), whole.as_str()),
        ("cars\n17\n", "cars\n17\n")
    );
}

#[test]
fn a_line_without_a_statement_of_rows_is_an_error_that_says_where_they_are() {
    let (_directory, root) = project();
    std::fs::write(root.join("charts/steps.av.sql"), STEPS).unwrap();
    for (line, message) in [
        (
            1,
            "no statement holds the line; the first statement starts at line 2",
        ),
        (
            3,
            "no statement holds the line; the statements around it start at lines 2 and 4",
        ),
        (
            40,
            "no statement holds the line; the last statement starts at line 15",
        ),
        (2, "the statement at line 2 has no rows"),
    ] {
        let target = format!("charts/steps.av.sql:{line}");
        let (status, csv, stderr) = rows_of(&root, &target);
        assert_eq!((status, csv.as_str()), (2, ""), "{line}");
        assert_eq!(
            stderr.trim(),
            format!("error: {target}: {message}"),
            "{line}"
        );
    }
}

#[test]
fn a_line_of_a_document_names_its_cell_and_the_statement_in_it() {
    let (_directory, root) = project();
    let (_, second, _) = rows_of(&root, "reports/overview.av.qmd#2");
    let (status, line, stderr) = rows_of(&root, "reports/overview.av.qmd:9");
    assert_eq!(
        (status, line.as_str(), stderr.as_str()),
        (0, second.as_str(), "")
    );
    let (status, _, stderr) = rows_of(&root, "reports/overview.av.qmd:7");
    assert_eq!(status, 2);
    assert_eq!(
        stderr.trim(),
        "error: reports/overview.av.qmd:7: the line is in no `{avenger-sql}` cell; its cells are #1 \
         at lines 4-5, #2 at lines 9-9"
    );
}

#[test]
fn a_target_splits_at_its_last_colon_only_before_digits() {
    use avenger_cli::statement::split_line;
    assert_eq!(
        split_line("charts/a.av.sql:12"),
        Ok(("charts/a.av.sql", Some(12)))
    );
    assert_eq!(split_line("charts/a.av.sql"), Ok(("charts/a.av.sql", None)));
    assert_eq!(split_line(r"C:\p\a.av.sql"), Ok((r"C:\p\a.av.sql", None)));
    assert_eq!(
        split_line(r"C:\p\a.av.sql:3"),
        Ok((r"C:\p\a.av.sql", Some(3)))
    );
    assert!(split_line("charts/a.av.sql:0").is_err());
}

#[test]
fn a_data_script_s_statement_shows_its_table_as_the_project_holds_it() {
    let (_directory, root) = project();
    // Any line of a statement that makes a table, a view, or a table of files.
    let (status, csv, stderr) = rows_of(&root, "data/summaries.av.sql:8");
    // The statement gives its groups no order, so the rows come in any order.
    let (header, rows) = csv.split_once('\n').unwrap_or((&csv, ""));
    let mut rows: Vec<&str> = rows.lines().collect();
    rows.sort();
    assert_eq!(
        (status, header, rows, stderr.as_str()),
        (0, "Origin,cars", vec!["Europe,11", "USA,163"], "")
    );
    let (status, csv, _) = rows_of(&root, "data/summaries.av.sql:12");
    assert_eq!((status, csv.lines().count()), (0, 624));
    let (status, csv, _) = rows_of(&root, "data/vega_datasets.av.sql:7");
    assert!(
        status == 0 && csv.starts_with("date,precipitation,"),
        "{csv}"
    );
    // A table that a later statement loads into again shows after that statement.
    std::fs::write(
        root.join("data/loads.av.sql"),
        "LOAD DATA INTO regions_twice\nFROM FILES (format = 'CSV', uris = ['regions.csv']);\nLOAD DATA INTO regions_twice\nFROM FILES (format = 'CSV', uris = ['regions.csv']);\n",
    )
    .unwrap();
    let (status, csv, _) = rows_of(&root, "data/loads.av.sql:4");
    assert_eq!((status, csv.lines().count()), (0, 7));
    // The first load shows its own rows, as a step that builds the table again.
    let (status, csv, stderr) = rows_of(&root, "data/loads.av.sql:1");
    assert_eq!((status, csv.lines().count(), stderr.as_str()), (0, 4, ""));
    // The project's table is the script's final one.
    let (_, csv, _) = text(
        &root,
        &[
            "query",
            "--output",
            "csv",
            "FROM regions_twice |> AGGREGATE COUNT(*) AS n",
        ],
    );
    assert_eq!(csv, "n\n6\n");
}

#[test]
fn a_data_script_s_target_names_its_tables_and_its_errors() {
    let (_directory, root) = project();
    // A temporary table, which only its script reads, shows its rows as a step.
    let (status, csv, stderr) = rows_of(&root, "data/summaries.av.sql:3");
    assert_eq!((status, stderr.as_str()), (0, ""));
    assert!(csv.starts_with("Acceleration,Cylinders,"), "{csv}");
    let heavy = csv.lines().count() - 1;
    // The statement after it that reads it shows from the project's session, as before.
    let (_, origins, _) = rows_of(&root, "data/summaries.av.sql:7");
    let cars: usize = (origins.lines().skip(1))
        .map(|line| line.rsplit(',').next().unwrap().parse::<usize>().unwrap())
        .sum();
    assert_eq!(cars, heavy);
    // A data script without a line has no value, and lists the lines of its tables.
    let (status, _, stderr) = rows_of(&root, "data/summaries.av.sql");
    assert_eq!(status, 2);
    assert_eq!(
        stderr.trim(),
        "error: data/summaries.av.sql: a data script has no value; name a table by its line: \
         data/summaries.av.sql:2 for `heavy`, data/summaries.av.sql:7 for `heavy_by_origin`, \
         data/summaries.av.sql:12 for `wet_days`"
    );
    // A data script that doesn't load gives its errors at their places, and no rows.
    let summaries = std::fs::read_to_string(root.join("data/summaries.av.sql")).unwrap();
    let broken = summaries.replace("COUNT(*) AS cars", "COUNT(nope) AS cars");
    std::fs::write(root.join("data/summaries.av.sql"), broken).unwrap();
    let (status, csv, stderr) = rows_of(&root, "data/summaries.av.sql:8");
    assert_eq!((status, csv.as_str()), (1, ""));
    assert!(
        stderr.contains("data/summaries.av.sql:9:") && stderr.contains("nope"),
        "{stderr}"
    );
}

#[test]
fn a_path_of_three_names_takes_the_projects_name_as_its_catalog() {
    let (_directory, root) = project();
    let manifest = std::fs::read_to_string(root.join("avenger.toml")).unwrap();
    let manifest = manifest.replace("name = \"vega\"", "name = \"my-vega\"");
    std::fs::write(root.join("avenger.toml"), manifest).unwrap();
    let rows = |sql: &str| {
        let (status, stdout, stderr) = text(&root, &["query", sql, "--output", "csv"]);
        assert_eq!((status, stderr.as_str()), (0, ""), "{sql}");
        stdout
    };
    let two = rows("FROM vega_datasets.regions |> ORDER BY Origin");
    for path in [
        "`my-vega`.vega_datasets.regions",
        "my-vega.vega_datasets.regions",
    ] {
        assert_eq!(
            rows(&format!("FROM {path} |> ORDER BY Origin")),
            two,
            "{path}"
        );
    }
    let one = rows("FROM wet_days |> AGGREGATE COUNT(*) AS days");
    assert_eq!(
        rows("FROM `my-vega`.public.wet_days |> AGGREGATE COUNT(*) AS days"),
        one
    );
    // A data script reads a table by its catalog path, and loads after the script that defines
    // it.
    std::fs::write(
        root.join("data/zz_by_catalog.av.sql"),
        "CREATE VIEW by_catalog AS (FROM `my-vega`.vega_datasets.regions)",
    )
    .unwrap();
    std::fs::write(
        root.join("data/aa_by_catalog.av.sql"),
        "CREATE VIEW first_by_catalog AS (FROM `my-vega`.public.by_catalog)",
    )
    .unwrap();
    assert_eq!(rows("FROM first_by_catalog |> ORDER BY Origin"), two);
    // Another catalog is an error whose help names the project's.
    let (status, _, stderr) = text(&root, &["query", "FROM vega.vega_datasets.regions"]);
    assert_eq!(status, 1);
    assert!(
        stderr.contains("Table not found: vega.vega_datasets.regions"),
        "{stderr}"
    );
    assert!(stderr.contains("`my-vega`"), "{stderr}");
}

#[test]
fn query_reads_the_definitions_of_the_project_in_information_schema() {
    let (_directory, root) = project();
    let rows = |sql: &str| {
        let (status, stdout, stderr) = text(&root, &["query", sql, "--output", "csv"]);
        assert_eq!((status, stderr.as_str()), (0, ""), "{sql}");
        stdout
    };
    let sql = "FROM INFORMATION_SCHEMA.TABLES |> SELECT table_catalog, table_schema, table_name, table_type, table_file |> ORDER BY table_schema, table_name";
    assert_eq!(
        rows(sql),
        "table_catalog,table_schema,table_name,table_type,table_file\n\
         vega,public,heavy_by_origin,BASE TABLE,data/summaries.av.sql\n\
         vega,public,wet_days,VIEW,data/summaries.av.sql\n\
         vega,vega_datasets,cars,EXTERNAL,data/vega_datasets.av.sql\n\
         vega,vega_datasets,regions,BASE TABLE,data/regions.av.sql\n\
         vega,vega_datasets,seattle_weather,BASE TABLE,data/vega_datasets.av.sql\n"
    );
    // The path of one schema reads its rows only, and the project's catalog can come first.
    let names = "|> SELECT table_name |> ORDER BY table_name";
    let public = "table_name\nheavy_by_origin\nwet_days\n";
    for path in [
        "public.INFORMATION_SCHEMA.TABLES",
        "PUBLIC.information_schema.tables",
        "vega.public.INFORMATION_SCHEMA.TABLES",
    ] {
        assert_eq!(rows(&format!("FROM {path} {names}")), public, "{path}");
    }
    assert_eq!(
        rows(&format!("FROM vega.INFORMATION_SCHEMA.TABLES {names}"))
            .lines()
            .count(),
        6
    );
    // Their text is STRING, as every other text is.
    assert_eq!(
        rows("FROM INFORMATION_SCHEMA.VIEWS |> SELECT table_name |> UNION ALL (FROM one_row |> SELECT 'x' AS table_name) |> ORDER BY table_name"),
        "table_name\nwet_days\nx\n"
    );
    // The routines of the fixture's module and of the standard library, and the object of
    // `--json`.
    let sql = "FROM INFORMATION_SCHEMA.ROUTINES |> SELECT routine_schema, routine_name, routine_type, data_type";
    let (status, value) = json(&root, &["query", sql]);
    assert_eq!(status, 0);
    assert_eq!(
        value["rows"],
        serde_json::json!([
            {"routine_schema": "weather", "routine_name": "warm", "routine_type": "FUNCTION", "data_type": "BOOL"},
            {"routine_schema": "avenger.stack", "routine_name": "stack", "routine_type": "WINDOW FUNCTION", "data_type": "STRUCT<start FLOAT64, end FLOAT64>"},
            {"routine_schema": "avenger.distribution", "routine_name": "mark_boxplot", "routine_type": "AGGREGATE FUNCTION", "data_type": null},
        ])
    );
    // A table that INFORMATION_SCHEMA lacks names the tables that it has.
    let (status, _, stderr) = text(&root, &["query", "FROM INFORMATION_SCHEMA.PARTITIONS"]);
    assert_eq!(status, 1);
    assert!(
        stderr.contains("Table not found: INFORMATION_SCHEMA.PARTITIONS")
            && stderr.contains("COLUMN_FIELD_PATHS"),
        "{stderr}"
    );
}

#[test]
fn a_chart_script_reads_no_information_schema() {
    let (_directory, root) = project();
    std::fs::write(
        root.join("charts/definitions.av.sql"),
        "FROM INFORMATION_SCHEMA.TABLES",
    )
    .unwrap();
    for args in [
        &["query", "-f", "charts/definitions.av.sql"][..],
        &["check", "charts/definitions.av.sql"],
    ] {
        // `check` prints its reports on standard output, and `query` on standard error.
        let (status, stdout, stderr) = text(&root, args);
        let reports = stdout + &stderr;
        assert_eq!(status, 1, "{args:?}");
        assert!(
            reports.contains("only a query of `avenger query` reads")
                && reports.contains("avenger query \"FROM INFORMATION_SCHEMA.TABLES\""),
            "{args:?}: {reports}"
        );
    }
}

#[test]
fn a_project_with_data_root_dot_reads_its_own_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::write(root.join("avenger.toml"), "[data]\nroot='.'").unwrap();
    std::fs::write(root.join("sales.csv"), "region,total\neast,3\nwest,5\n").unwrap();
    let script = "CREATE TEMP EXTERNAL TABLE sales OPTIONS (format = 'csv', uris = ['sales.csv']);\nFROM sales |> WHERE total > 3 |> SELECT region, total;\n";
    std::fs::write(root.join("sales.av.sql"), script).unwrap();
    // The URI is relative to the directory of the script, whatever the working directory is.
    let elsewhere = tempfile::tempdir().unwrap();
    let file = root.join("sales.av.sql");
    let args = ["query", "-f", file.to_str().unwrap(), "--output", "csv"];
    let (status, stdout, stderr) = text(elsewhere.path(), &args);
    assert_eq!(
        (status, stdout.as_str()),
        (0, "region,total\nwest,5\n"),
        "{stderr}"
    );
}

#[test]
fn query_file_requires_an_avenger_suffix() {
    let (_dir, root) = project();
    for name in ["scratch.sql", "report.qmd"] {
        std::fs::write(root.join(name), "FROM wet_days").unwrap();
        let (status, _, error) = text(&root, &["query", "-f", name]);
        assert_eq!(status, 2, "{error}");
        assert!(error.contains(".av.sql"), "{error}");
    }
}
