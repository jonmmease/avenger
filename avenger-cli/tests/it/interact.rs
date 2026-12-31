//! Exercise the actual CLI, including its streaming and JSON boundaries.
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};
use tempfile::tempdir;

fn project() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("avenger.toml"), "").unwrap();
    dir
}

fn interact() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_avenger"));
    cmd.arg("interact");
    cmd
}

fn json_lines(output: &str) -> impl Iterator<Item = Value> + '_ {
    output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
}

const SIMPLE: &str = "DECLARE brush SELECTION;
DECLARE offset_x INT64 DEFAULT 17;
DECLARE unused STRING DEFAULT 'still visible';
FROM UNNEST([1, 2, 3]) AS n
|> AGGREGATE mark_symbol(x => n + offset_x, y => n, id => 'dots') AS chart";

#[test]
fn annotation_matches_the_example_and_draws_an_svg() {
    // Use the actual tool and chart with an inline pixel so no network is needed.
    let document = include_str!("../../../examples/quarto-events/reports/events.av.qmd");
    let sql=document.split("## The annotation of an image").nth(1).unwrap()
        .split("```{avenger-sql}").nth(1).unwrap().split("```").next().unwrap()
        .replace("https://upload.wikimedia.org/wikipedia/commons/4/47/PNG_transparency_demonstration_1.png",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=");
    let dir = project();
    let target = dir.path().join("annotate.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target, sql).unwrap();
    fs::create_dir_all("tests/output").unwrap();
    fs::write(
        &script,
        "show variable regions
log changes
move 120 80; down
move 300 200
up
log off
show variable regions
show query FROM UNNEST(regions) AS region |> AGGREGATE COUNT(*) AS n
shot tests/output/annotation.svg",
    )
    .unwrap();
    let out = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .args(["--size", "640x540"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::write("tests/output/annotation.txt", &out.stdout).unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        include_str!("../interact.expected")
    );
    assert!(fs::read_to_string("tests/output/annotation.svg")
        .unwrap()
        .contains("<svg"));
}

#[test]
fn a_stream_answers_before_eof_and_skips_a_bad_line() {
    let dir = project();
    let target = dir.path().join("demo.av.sql");
    fs::write(&target, SIMPLE).unwrap();
    let mut child = interact()
        .arg(target)
        .args(["--json", "--script", "-", "--size", "320x240"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut read = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
    writeln!(input, "show charts").unwrap();
    let report = read();
    assert_eq!(report["charts"][0]["width"], 320.0);
    writeln!(input, "show variable missing").unwrap();
    assert_eq!(read()["kind"], "diagnostic");
    writeln!(input, "show variable offset_x").unwrap();
    let variable = read();
    assert_eq!(report["time"], variable["time"]);
    assert_eq!(variable["variables"]["offset_x"], 17);
    writeln!(input, "show variable unused").unwrap();
    assert_eq!(read()["variables"]["unused"], "still visible");
    // Neither a bad line nor a malformed nested header should let any
    // actions in the outer block through. Resume at the next top-level line.
    for damaged in [
        "repeat 2\nkey Space\nwrong line\nend",
        "repeat 2\nkey Space\nrepeat 0\nkey Space\nend\nkey Space\nend",
        "repeat bad\nkey Space\nend",
    ] {
        writeln!(input, "{damaged}\nshow events").unwrap();
        assert_eq!(read()["kind"], "diagnostic");
        let after = read();
        assert_eq!(after["time"], report["time"]);
        assert!(after["events"].as_array().unwrap().is_empty());
    }
    writeln!(input, "repeat 2\nkey Space +shift\nend\nshow events").unwrap();
    let events = read();
    assert_eq!(events["events"].as_array().unwrap().len(), 4);
    assert_eq!(events["events"][0]["shift"], true);
    writeln!(input, "show events\nshow selection brush").unwrap();
    assert!(read()["events"].as_array().unwrap().is_empty());
    assert!(read()["selections"]["brush"].as_array().unwrap().is_empty());
    drop(input);
    assert_eq!(read()["status"], 1);
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[test]
fn streamed_buttons_use_the_current_position_and_validate_repeat_boundaries() {
    let dir = project();
    let target = dir.path().join("buttons.av.sql");
    fs::write(&target, SIMPLE).unwrap();
    let mut child = interact()
        .arg(target)
        .args(["--json", "--script", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "down
move 45 50
down right +shift
show events
move 75 77
up right
show events
repeat 2
  repeat 1
    down
    up
  end
  leave
end
show events
leave
up
show charts"
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let output = String::from_utf8(out.stdout).unwrap();
    let mut replies = json_lines(&output);
    let mut read = || replies.next().unwrap();
    assert!(read()["message"].as_str().unwrap().contains("move X Y"));
    for (kind, x, y, shift) in [
        ("mouse_down", 45., 50., true),
        ("mouse_up", 75., 77., false),
    ] {
        let report = read();
        let events = report["events"].as_array().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e["type"] == "cursor_moved")
                .count(),
            1
        );
        let event = events.iter().find(|e| e["type"] == kind).unwrap();
        assert_eq!(event["button"], "right");
        assert_eq!(event["shift"].as_bool().unwrap_or(false), shift);
        assert_eq!(event["px"], x);
        assert_eq!(event["py"], y);
    }
    assert!(read()["message"]
        .as_str()
        .unwrap()
        .contains("next repetition"));
    assert!(read()["events"].as_array().unwrap().is_empty());
    assert!(read()["message"].as_str().unwrap().contains("move X Y"));
    assert_eq!(read()["request"], "charts");
}

const BAD_CAST: &str = "show query FROM UNNEST(['oops']) AS n |> SELECT CAST(n AS INT64) AS x";

#[test]
fn a_stream_can_retry_inspections_mid_drag_before_eof() {
    let dir = project();
    fs::write(dir.path().join("chart.av.sql"), SIMPLE).unwrap();
    let mut child = interact()
        .current_dir(dir.path())
        .args(["chart.av.sql", "--json", "--script", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut read = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();

    writeln!(input, "move 45 50; down\nshow charts").unwrap();
    let start = read();
    writeln!(input, "{BAD_CAST}").unwrap();
    let error = read();
    assert_eq!(error["kind"], "diagnostic");
    assert!(error["message"].as_str().unwrap().contains("oops"));
    writeln!(input, "show query FROM avenger.events").unwrap();
    let error = read();
    assert_eq!(error["kind"], "diagnostic");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("STREAM_NEW(avenger.events)"));
    writeln!(input, "show events").unwrap();
    let query = read();
    assert!(query["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "mouse_down" && e["px"] == 45.));
    assert_eq!(query["time"], start["time"]);

    writeln!(input, "shot missing/frame.svg").unwrap();
    let error = read();
    assert_eq!(error["kind"], "diagnostic");
    assert!(error["message"].as_str().unwrap().contains("frame.svg"));
    writeln!(
        input,
        r#"shot "retry #1; mid-drag.svg" # after a failed shot"#
    )
    .unwrap();
    let shot = read();
    assert_eq!(shot["request"], "shot");
    assert_eq!(shot["time"], start["time"]);
    assert_eq!(shot["path"], "retry #1; mid-drag.svg");
    assert!(dir.path().join("retry #1; mid-drag.svg").is_file());

    writeln!(input, "move 75 77; up\nshow events").unwrap();
    let events = read();
    let events = events["events"].as_array().unwrap();
    // The earlier inspection has already drained the press.
    assert!(!events.iter().any(|e| e["type"] == "mouse_down"));
    let up = events.iter().find(|e| e["type"] == "mouse_up").unwrap();
    assert_eq!(up["px"], 75.);
    drop(input);
    assert_eq!(read()["status"], 1);
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[test]
fn a_runtime_inspection_error_skips_only_that_request_in_a_streamed_repeat() {
    let dir = project();
    fs::write(dir.path().join("chart.av.sql"), SIMPLE).unwrap();
    let mut child = interact()
        .current_dir(dir.path())
        .args(["chart.av.sql", "--json", "--script", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "repeat 2\nshot missing/frame.svg\nkey Space\nend\nshow events"
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let lines = String::from_utf8(out.stdout).unwrap();
    let mut replies = json_lines(&lines);
    assert_eq!(replies.next().unwrap()["kind"], "diagnostic");
    assert_eq!(replies.next().unwrap()["kind"], "diagnostic");
    assert_eq!(
        replies.next().unwrap()["events"].as_array().unwrap().len(),
        4
    );
    assert_eq!(replies.next().unwrap()["status"], 1);
}

#[test]
fn a_file_stops_on_runtime_inspection_errors() {
    let dir = project();
    fs::write(dir.path().join("chart.av.sql"), SIMPLE).unwrap();
    for (request, status) in [(BAD_CAST, 1), ("shot missing/frame.svg", 2)] {
        fs::write(
            dir.path().join("steps.txt"),
            format!("show charts\n{request}\nshow variables"),
        )
        .unwrap();
        let out = interact()
            .current_dir(dir.path())
            .args(["chart.av.sql", "--json", "--script", "steps.txt"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(status));
        let lines = String::from_utf8(out.stdout).unwrap();
        let mut replies = json_lines(&lines);
        assert_eq!(replies.next().unwrap()["request"], "charts");
        assert_eq!(replies.next().unwrap()["kind"], "diagnostic");
        let end = replies.next().unwrap();
        assert_eq!(end["kind"], "end");
        assert_eq!(end["status"], status);
    }
}

#[test]
fn a_file_is_checked_before_the_first_action() {
    let dir = project();
    let target = dir.path().join("demo.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target, SIMPLE).unwrap();
    fs::write(
        &script,
        "show charts\nshow query FROM unknown_table\nrepeat 2",
    )
    .unwrap();
    let out = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let errors = String::from_utf8(out.stderr).unwrap();
    assert!(
        errors.contains("unknown_table") && errors.contains("repeat"),
        "{errors}"
    );
}

#[test]
fn inspection_keeps_marks_and_tables_from_later_cells() {
    let dir = tempdir().unwrap();
    let script = dir.path().join("steps.txt");
    // The first cell reads keys.bars from the second. The bird table
    // belongs to a later chart in the same document.
    fs::write(
        &script,
        "key Space
show events
show query FROM bird |> SELECT foot, head",
    )
    .unwrap();
    let out = interact()
        .args([
            "../examples/quarto-events/reports/events.av.qmd",
            "--json",
            "--script",
        ])
        .arg(script)
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{stdout}");
    let mut reports = json_lines(&stdout);
    assert_eq!(
        reports.next().unwrap()["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["type"] == "key_press")
            .count(),
        1
    );
    assert!(reports.next().unwrap()["rows"][0]["foot"].is_number());
}

#[test]
fn inspection_reuses_module_rows_and_follows_the_live_table_in_scripts_and_cells() {
    let dir = project();
    let root = dir.path();
    fs::create_dir(root.join("modules")).unwrap();
    fs::write(
        root.join("modules/measurements.av.sql"),
        "MODULE measurements;
CREATE PUBLIC TABLE points AS (
    FROM UNNEST([1, 2, 3]) AS x
    |> SELECT x, RAND() AS r, UNIX_MICROS(CURRENT_TIMESTAMP()) AS stamp
);",
    )
    .unwrap();
    let setup = "IMPORT MODULE measurements;
DECLARE k INT64 DEFAULT 0;
SET k = avenger.previous.k + 1 OPTIONS (every = 'frame');
CREATE TABLE live AS (FROM measurements.points |> SELECT x, x + k AS y, r);";
    let chart =
        "FROM live |> ORDER BY x |> AGGREGATE mark_symbol(x => x, y => y, size => r) AS chart";
    fs::write(root.join("sample.av.sql"), format!("{setup}\n{chart}")).unwrap();
    // The selected cell gets its import and live table from an earlier cell.
    fs::write(
        root.join("sample.av.qmd"),
        format!(
            "```{{avenger-sql}}
{setup}
```

```{{avenger-sql}}
#| label: fig-sample
{chart}
```"
        ),
    )
    .unwrap();
    let inspect = "show rows\nshow query FROM measurements.points |> ORDER BY x\nshow query FROM live |> ORDER BY x";
    fs::write(
        root.join("steps.txt"),
        format!("{inspect}\nwait 1f\n{inspect}"),
    )
    .unwrap();
    for target in ["sample.av.sql", "sample.av.qmd#fig-sample"] {
        let out = interact()
            .current_dir(root)
            .arg(target)
            .args([
                "--script",
                "steps.txt",
                "--json",
                "--start",
                "2000-01-01T00:00:00Z",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success(), "{target}: {stdout}");
        let replies: Vec<_> = json_lines(&stdout).collect();
        assert_eq!(replies.len(), 7, "{stdout}");
        assert_eq!(
            replies[1]["rows"], replies[4]["rows"],
            "the module table stays fixed"
        );
        for (tick, frame) in replies.chunks_exact(3).enumerate() {
            assert_eq!(
                frame[0]["rows"], frame[2]["rows"],
                "inspection matches the marks"
            );
            let points = frame[1]["rows"].as_array().unwrap();
            assert_eq!(points.len(), 3);
            for (i, point) in points.iter().enumerate() {
                assert_eq!(point["stamp"], 946684800000000_i64);
                assert_eq!(point["x"], i + 1);
                assert_eq!(frame[2]["rows"][i]["r"], point["r"]);
                assert_eq!(frame[2]["rows"][i]["y"], i + 2 + tick);
            }
        }
        assert!(replies[1]["rows"][0]["r"].is_number());
    }
}

#[test]
fn inspection_tracks_the_last_assignment_even_when_only_inspection_reads_it() {
    let dir = project();
    let source = "DECLARE c INT64 DEFAULT 0;
DECLARE hidden, x, earlier INT64;
SET c = avenger.previous.c + 1 OPTIONS (every = 'frame');
SET hidden = c + 100;
SET earlier = x + 10;
SET x = c + 200;
FROM UNNEST([1, 2]) AS n |> AGGREGATE mark_symbol(x => n + x, y => earlier) AS chart";
    fs::write(dir.path().join("state.av.sql"), source).unwrap();
    fs::write(dir.path().join("state.av.qmd"), format!(
        "```{{avenger-sql}}\n#| label: fig-state\n{source}\n```\n\n```{{avenger-sql}}\nDECLARE unrelated INT64 DEFAULT 5;\nFROM UNNEST([1]) AS n |> AGGREGATE mark_symbol(x => n, y => unrelated) AS chart\n```"
    )).unwrap();
    fs::write(
        dir.path().join("steps.txt"),
        "repeat 2
show variables
show query FROM UNNEST([1]) |> SELECT c, hidden, x, earlier
wait 3f
end",
    )
    .unwrap();
    for target in ["state.av.sql", "state.av.qmd#fig-state"] {
        let out = interact()
            .current_dir(dir.path())
            .args([target, "--json", "--script", "steps.txt"])
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            out.status.success(),
            "{stdout} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut reports = json_lines(&stdout);
        for c in [1, 4] {
            let expected = serde_json::json!({"c":c, "hidden":c+100, "x":c+200, "earlier":c+210});
            assert_eq!(reports.next().unwrap()["variables"], expected, "{stdout}");
            assert_eq!(reports.next().unwrap()["rows"][0], expected, "{stdout}");
        }
    }
}

#[test]
fn inspections_follow_a_widget_even_when_no_rows_read_its_value() {
    let dir = project();
    fs::write(
        dir.path().join("input.av.sql"),
        "DECLARE bins_text STRING DEFAULT '20' WITH STREAM;
DECLARE bins INT64;
DECLARE doubled INT64;
IMPORT MODULE avenger.controls.text_input;
SET bins = CAST(bins_text AS INT64);
SET doubled = 2 * bins;
FROM one_row |> SELECT text_input(bins_text, &bins_text) AS controls;",
    )
    .unwrap();
    fs::write(
        dir.path().join("steps.txt"),
        "show variables
log changes
key Tab
type \"45\"
show variable bins
show query FROM UNNEST([1]) |> SELECT bins AS seen, doubled",
    )
    .unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args([
            "input.av.sql",
            "--size",
            "400x300",
            "--json",
            "--script",
            "steps.txt",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{stdout}");
    let replies: Vec<_> = json_lines(&stdout).collect();
    assert_eq!(replies[0]["variables"]["bins"], 20);
    let typed = replies
        .iter()
        .rfind(|r| r["text"] == "type \"45\"" && r["variables"]["bins"].is_number())
        .unwrap();
    assert_eq!(typed["variables"]["bins"], 45, "{stdout}");
    let mut reports = replies.iter().filter(|r| r["kind"] == "report").skip(1);
    assert_eq!(reports.next().unwrap()["variables"]["bins"], 45);
    let report = reports.next().unwrap();
    assert_eq!(report["rows"][0]["seen"], 45);
    assert_eq!(report["rows"][0]["doubled"], 90);
}

#[test]
fn frame_zero_runs_once_and_starts_periods() {
    let dir = project();
    let target = dir.path().join("counter.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(
        &target,
        "DECLARE c INT64 DEFAULT 0;
DECLARE p INT64 DEFAULT 0;
DECLARE c_changes INT64 DEFAULT 0;
SET c = avenger.previous.c + 1 OPTIONS (every = 'frame');
SET p = avenger.previous.p + 1 OPTIONS (every = 100);
SET c_changes = avenger.previous.c_changes + (FROM STREAM_NEW(STREAM_CHANGES(c)) |> AGGREGATE COUNT(*));
FROM UNNEST([1, 2, 3]) AS n |> AGGREGATE mark_symbol(x => n, y => c + p) AS chart",
    )
    .unwrap();
    fs::write(
        &script,
        "show variables\nshow events\nwait 1f\nshow variables\nwait 1f\nshow variables",
    )
    .unwrap();
    let out = interact()
        .arg(target)
        .args(["--fps", "20", "--json", "--profile-render", "--script"])
        .arg(script)
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{stdout}");
    let mut reports = json_lines(&stdout);
    assert_eq!(
        reports.next().unwrap()["variables"],
        serde_json::json!({"c":1,"p":0,"c_changes":0})
    );
    assert_eq!(
        reports.next().unwrap()["events"].as_array().unwrap().len(),
        0
    );
    assert_eq!(
        reports.next().unwrap()["variables"],
        serde_json::json!({"c":2,"p":0,"c_changes":1})
    );
    assert_eq!(
        reports.next().unwrap()["variables"],
        serde_json::json!({"c":3,"p":1,"c_changes":2})
    );
    let profile = reports.next().unwrap();
    assert_eq!(profile["changed_frames"], 2);
    assert_eq!(profile["metrics"]["render_changed"]["count"], 2);
}

#[test]
fn the_bird_table_and_event_log_are_live() {
    let dir = tempdir().unwrap();
    let script = dir.path().join("steps.txt");
    fs::write(
        &script,
        "key Space
wait 50ms
show variable phase
show query FROM bird |> SELECT foot, head
show events
show query FROM pipes |> ORDER BY edge",
    )
    .unwrap();
    let out = interact()
        .args([
            "../examples/quarto-events/reports/events.av.qmd:826",
            "--json",
            "--script",
        ])
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let mut reports = json_lines(&stdout);
    assert_eq!(reports.next().unwrap()["variables"]["phase"], "playing");
    let bird = reports.next().unwrap();
    let row = &bird["rows"][0];
    assert!(row["head"].as_f64().unwrap() > row["foot"].as_f64().unwrap());
    assert!(!reports.next().unwrap()["events"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(reports.next().unwrap()["rows"][0]["middle"].is_number());
}

#[test]
fn initial_expressions_use_the_same_clock_as_queries() {
    let dir = project();
    let target = dir.path().join("clock.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target,"DECLARE instant TIMESTAMP DEFAULT CURRENT_TIMESTAMP();
        FROM UNNEST([1,2]) AS n |> AGGREGATE mark_symbol(x => n, y => unix_seconds(instant)) AS chart").unwrap();
    fs::write(&script,"show variable instant\nwait 100ms\nshow query FROM UNNEST([0]) |> SELECT CURRENT_TIMESTAMP() AS t").unwrap();
    let out = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .args(["--start", "2001-02-03T00:00:00Z"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("2001-02-03T00:00:00Z") && text.contains("2001-02-03T00:00:00.100Z"),
        "{text}"
    );
}

#[test]
fn inspection_reads_the_published_selection_with_strict_bounds() {
    let dir = project();
    let target = dir.path().join("score.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target, "DECLARE picked SELECTION;
        SET picked = score > 1 AND score <= 3;
        FROM UNNEST([1,2,3,4]) AS score
        |> AGGREGATE mark_symbol(x => score, y => score, opacity => IF(picked, value(1.0), value(0.2))) AS chart").unwrap();
    fs::write(
        &script,
        "show selection picked
show query FROM UNNEST([1,2,3,4]) AS score |> WHERE picked |> ORDER BY score",
    )
    .unwrap();
    let out = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let output = String::from_utf8(out.stdout).unwrap();
    let replies: Vec<_> = json_lines(&output).collect();
    assert_eq!(
        replies[0]["selections"]["picked"][0],
        "score > 1 AND score <= 3"
    );
    assert_eq!(
        replies[1]["rows"],
        serde_json::json!([{"score":2},{"score":3}])
    );
}

#[test]
fn a_drag_settles_the_selection_before_the_next_request() {
    let dir = project();
    let target = dir.path().join("brush.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(
        &target,
        "DECLARE brush SELECTION;
        IMPORT MODULE avenger.tools.*;
        FROM UNNEST([1, 2, 3]) AS n
        |> AGGREGATE mark_symbol(x => n, y => n,
          tools => [select(&brush, type => interval())]) AS chart",
    )
    .unwrap();
    fs::write(
        &script,
        "move 80 50
down
move 210 160 over 1s
up
show selection brush
show query FROM UNNEST([1, 2, 3]) AS n |> WHERE brush",
    )
    .unwrap();
    let out = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .args(["--size", "321x241", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = String::from_utf8(out.stdout).unwrap();
    let replies = json_lines(&lines).collect::<Vec<_>>();
    assert!(replies[0]["selections"]["brush"][0]
        .as_str()
        .unwrap()
        .contains("BETWEEN"));
    assert_eq!(replies[1]["rows"], serde_json::json!([{"n":1},{"n":2}]));
    assert_eq!(replies[0]["time"], replies[1]["time"]);
}

#[test]
fn short_help_points_to_the_full_interaction_reference() {
    let help = |flag: &str| {
        let output = interact().arg(flag).output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let short = help("-h");
    let long = help("--help");
    assert!(short.contains("avenger interact --help"));
    assert!(short.contains("--script"));
    assert!(!short.contains("shot dragging.png"));
    for example in [
        "--script -",
        "shot dragging.png",
        r#"shot "frame #1; mid-drag.svg""#,
        "report.av.qmd#sales --chart 2.revenue",
        "show rows 3",
        "show rows previews only the first data table",
        "show query FROM bird |> SELECT foot, head",
        "natural dimensions",
        "move 120 80; down",
        "up [BUTTON]",
        "wait 30f",
        "CURRENT_TIMESTAMP() relative to --start",
        "After wait 10f",
        "click 120 80 +shift",
        "scroll 300 200 2",
        "scroll 300 200 -3 over 1s",
        "two notches per event",
        "PNG snapshots, videos and profiled draws use the CPU by default",
        "--profile-out profile.parquet implies --profile",
        "--profile-render implies --profile",
        "--profile-scale 2 doubles both pixel dimensions",
        "--wgpu to use a WGPU adapter",
        "--video-fps and --video-scale require --record",
        "show query FROM UNNEST(GENERATE_ARRAY(1, 100)) AS n |> ORDER BY n |> LIMIT 25 OFFSET 25",
        "truncated",
        "total_rows",
    ] {
        assert!(long.contains(example), "missing {example} in --help");
    }
}

#[test]
fn json_help_example_matches_a_live_stream() {
    let help = interact().arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let section = help.split_once("JSON replies\n").unwrap().1;
    let mut input = String::new();
    let mut replies = String::new();
    let section = section.split_once("\nRecording\n").unwrap().0;
    for line in section.lines().filter_map(|line| line.strip_prefix("    ")) {
        if let Some(command) = line.strip_prefix("> ") {
            input.push_str(command);
            input.push('\n');
        } else {
            replies.push_str(line);
            replies.push('\n');
        }
    }
    let dir = project();
    let chart = dir.path().join("score.av.sql");
    fs::write(
        &chart,
        "DECLARE score INT64 DEFAULT 7;
FROM UNNEST([1, 2, 3]) AS n |> AGGREGATE mark_symbol(x => n, y => n + score) AS chart",
    )
    .unwrap();
    let mut child = interact()
        .arg(chart)
        .args(["--script", "-", "--json", "--fps", "100"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let expected = serde_json::Deserializer::from_str(&replies)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let actual = json_lines(&stdout).collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn cursor_notice_is_available_without_a_chart() {
    let output = interact().arg("--cursor-license").output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let notice = String::from_utf8(output.stdout).unwrap();
    assert!(notice.contains("The Android Open Source Project"));
    assert!(notice.contains("Apache License"));
    assert!(notice.contains("END OF TERMS AND CONDITIONS"));
}

#[test]
fn playback_still_requires_a_target_and_script() {
    for args in [
        &["--script", "-"][..],
        &["chart.av.sql"],
        &["--cursor-license", "chart.av.sql"],
    ] {
        let output = interact().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Usage: avenger interact"));
    }
}

const MISSING_IMAGE: &str = "FROM UNNEST([1, 2, 3]) AS x
|> AGGREGATE mark_image(x => x, y => x, image => 'logos/gone.png', width => 24, height => 24) AS chart";

#[test]
fn a_missing_image_warns_once_across_shots_without_failing_playback() {
    let dir = project();
    let root = dir.path();
    fs::write(
        root.join("avenger.toml"),
        "[images]\nroot = 'assets/photos'\n",
    )
    .unwrap();
    fs::write(root.join("chart.av.sql"), MISSING_IMAGE).unwrap();
    fs::write(
        root.join("steps.txt"),
        "shot first.png\nshot second.svg\nshot third.pdf",
    )
    .unwrap();
    let mut cmd = interact();
    cmd.current_dir(root)
        .args(["chart.av.sql", "--script", "steps.txt"]);
    let message = "the image 'logos/gone.png' does not draw: no file 'assets/photos/logos/gone.png' in the project";
    let out = cmd.output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!("warning: {message}\n")
    );
    let out = cmd.arg("--json").output().unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let replies: Vec<_> = json_lines(&stdout).collect();
    assert_eq!(replies.len(), 5, "{stdout}");
    let warning = &replies[0];
    assert_eq!(warning["kind"], "diagnostic");
    assert_eq!(warning["severity"], "warning");
    assert_eq!(warning["path"], "chart.av.sql");
    assert_eq!(warning["message"], message);
    assert!(warning["range"].is_null());
    for reply in &replies[1..4] {
        assert_eq!(reply["request"], "shot");
        assert!(root.join(reply["path"].as_str().unwrap()).is_file());
    }
    assert_eq!(replies[4]["status"], 0);
}

// Exceed WGPU's default texture width without needing a GPU on the test host.
#[test]
fn png_shots_use_the_cpu_unless_wgpu_is_requested() {
    let dir = project();
    let root = dir.path();
    fs::write(root.join("demo.av.sql"), SIMPLE).unwrap();
    fs::write(root.join("steps.txt"), "shot wide.png").unwrap();
    let mut cmd = interact();
    cmd.current_dir(root)
        .args(["demo.av.sql", "--script", "steps.txt", "--size", "9000x128"]);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        image::image_dimensions(root.join("wide.png")).unwrap(),
        (9000, 128)
    );

    let out = cmd.arg("--wgpu").output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{error}");
    assert!(error.contains("invalid WGPU PNG size"), "{error}");

    // Vector snapshots still work in the same kind of session.
    fs::write(root.join("steps.txt"), "shot wide.svg\nshot wide.pdf").unwrap();
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn cpu_recording_scales_frames_and_keeps_the_cursor_out_of_snapshots() {
    use std::os::unix::fs::PermissionsExt;

    let dir = project();
    let root = dir.path();
    fs::create_dir(root.join("images")).unwrap();
    let red = [255u8, 0, 0, 255];
    image::RgbaImage::from_pixel(8, 8, image::Rgba(red))
        .save(root.join("images/logo.png"))
        .unwrap();
    fs::write(root.join("demo.av.sql"),
        "FROM UNNEST([STRUCT(1 AS x, 1 AS y)])
         |> AGGREGATE mark_image(x => x, y => y, image => 'logo.png', width => 24, height => 24) AS chart"
    ).unwrap();
    fs::write(
        root.join("steps.txt"),
        "shot before.png\nmove 10 10\nshot after.png\nwait 1f",
    )
    .unwrap();
    // Save ffmpeg's raw input so the test can compare frames without a codec.
    let writer = root.join("writer");
    fs::write(&writer, "#!/bin/sh\nfor path do :; done\ncat > \"$path\"\n").unwrap();
    fs::set_permissions(&writer, fs::Permissions::from_mode(0o700)).unwrap();
    let record = |size: &str, path: &str, extra: &[&str]| {
        interact()
            .current_dir(root)
            .args(["demo.av.sql", "--script", "steps.txt", "--fps", "30"])
            .args(["--size", size, "--record", path, "--video-scale", "2"])
            .arg("--ffmpeg")
            .arg(&writer)
            .args(extra)
            .output()
            .unwrap()
    };
    let out = record("180x120", "frames.rgba", &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let before = root.join("before.png");
    let shot = image::open(&before).unwrap().to_rgba8();
    assert_eq!(shot.dimensions(), (180, 120));
    assert!(shot.pixels().any(|px| px.0 == red));
    assert!(fs::read(before).unwrap() == fs::read(root.join("after.png")).unwrap());

    let pixels = fs::read(root.join("frames.rgba")).unwrap();
    let frame_size = 360 * 240 * 4;
    assert_eq!(pixels.len(), 3 * frame_size);
    let frames: Vec<_> = pixels.chunks_exact(frame_size).collect();
    assert!(frames[0].chunks_exact(4).any(|px| px == red));
    assert!(frames[0] != frames[1]);
    assert!(frames[1] == frames[2]);

    // Scaling takes the video beyond WGPU's texture limit.
    let out = record("4500x120", "wide.rgba", &["--wgpu"]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{error}");
    assert!(error.contains("invalid WGPU PNG size 9000x240"), "{error}");
    assert!(!root.join("wide.rgba").exists());
}

#[cfg(unix)]
#[test]
fn only_completed_playback_publishes_a_recording() {
    use std::os::unix::fs::PermissionsExt;

    let dir = project();
    let root = dir.path();
    let writer = root.join("writer");
    // Stand in for ffmpeg. Successful finalization writes a recognizable file.
    fs::write(
        &writer,
        "#!/bin/sh\nfor path do :; done\ncat >/dev/null\nprintf complete > \"$path\"\n",
    )
    .unwrap();
    fs::set_permissions(&writer, fs::Permissions::from_mode(0o700)).unwrap();
    // A recording with no shots still checks image marks, even on frame zero.
    fs::write(root.join("missing.av.sql"), MISSING_IMAGE).unwrap();
    fs::write(root.join("demo.av.sql"), SIMPLE).unwrap();
    fs::write(
        root.join("fail.av.sql"),
        "DECLARE c INT64 DEFAULT 0;
SET c = CAST(IF(c = 0, '1', 'bad') AS INT64) OPTIONS (every = 'frame');
FROM UNNEST([1, 2]) AS n |> AGGREGATE mark_symbol(x => n, y => c) AS chart",
    )
    .unwrap();
    let movie = root.join("movie.mp4");
    for (target, script, steps, status, publish) in [
        ("demo.av.sql", "steps.txt", "wait 3f", 0, true),
        (
            "missing.av.sql",
            "steps.txt",
            "move 10 10\nmove 80 80 over 12f",
            0,
            true,
        ),
        (
            "demo.av.sql",
            "steps.txt",
            "wait 3f\nshot missing/frame.svg",
            2,
            false,
        ),
        ("demo.av.sql", "steps.txt", BAD_CAST, 1, false),
        ("fail.av.sql", "-", "wait 1f", 1, false),
        ("demo.av.sql", "-", "wait 3f\nrepeat 2\nkey Space", 1, false),
        (
            "demo.av.sql",
            "-",
            "shot missing/frame.svg\nwait 3f",
            1,
            true,
        ),
    ] {
        fs::write(&movie, "original").unwrap();
        fs::write(root.join("steps.txt"), steps).unwrap();
        let out = interact()
            .current_dir(root)
            .args([
                target,
                "--script",
                script,
                "--json",
                "--size",
                "128x128",
                "--record",
                "movie.mp4",
                "--ffmpeg",
            ])
            .arg(&writer)
            .stdin(fs::File::open(root.join("steps.txt")).unwrap())
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(status), "{steps}: {stdout}");
        let replies: Vec<Value> = json_lines(&stdout).collect();
        if target == "missing.av.sql" {
            assert_eq!(replies.len(), 3, "{stdout}");
            assert_eq!(replies[0]["severity"], "warning");
            assert!(replies[0]["message"]
                .as_str()
                .unwrap()
                .contains("images/logos/gone.png"));
            assert_eq!(replies[1]["kind"], "video");
        }
        assert_eq!(replies.last().unwrap()["status"], status);
        assert_eq!(
            replies.iter().any(|v| v["kind"] == "video"),
            publish,
            "{stdout}"
        );
        assert_eq!(
            fs::read_to_string(&movie).unwrap(),
            if publish { "complete" } else { "original" },
            "{steps}"
        );
        assert!(!root.read_dir().unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".avenger-")));
    }
}

#[test]
fn excessive_video_scale_is_rejected_before_opening_the_chart_or_encoder() {
    let dir = tempdir().unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args([
            "missing.av.sql",
            "--script",
            "-",
            "--size",
            "1x1",
            "--record",
            "tiny.mp4",
            "--video-scale",
            "1024",
        ])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{error}");
    assert!(
        error.contains("--video-scale") && error.contains("at most 16"),
        "{error}"
    );
    assert!(!dir.path().join("tiny.mp4").exists());
}

#[test]
fn explicit_video_options_require_record_even_at_their_defaults() {
    for (flag, value) in [
        ("--video-fps", "24"),
        ("--video-fps", "30"),
        ("--video-scale", "2"),
        ("--video-scale", "1"),
    ] {
        let out = interact()
            .args(["chart.av.sql", "--script", "-", flag, value])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{flag} {value}: {error}");
        assert!(error.contains("--record"), "{error}");
        assert!(error.contains("Usage: avenger interact"), "{error}");
    }
}

#[test]
fn timed_moves_need_a_start_before_any_part_of_a_file_runs() {
    let dir = project();
    let target = dir.path().join("move.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target, SIMPLE).unwrap();
    for (steps, reason) in [
        ("move 30 40 over 1s", "timed move"),
        ("move 30 40 over 1f", "timed move"),
        ("move 10 20\nleave\nmove 30 40 over 1ms", "timed move"),
        (
            "move 10 20\nrepeat 2\nrepeat 1\nmove 30 40 over 2f\nend\nleave\nend",
            "next repetition",
        ),
    ] {
        fs::write(&script, format!("show charts\n{steps}")).unwrap();
        let out = interact()
            .arg(&target)
            .arg("--script")
            .arg(&script)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{steps}: {error}");
        assert!(out.stdout.is_empty(), "{steps}");
        assert!(
            error.contains(reason) && error.contains("move X Y"),
            "{error}"
        );
    }
}

#[test]
fn a_stream_can_set_a_start_and_retry_a_timed_move_without_losing_frames() {
    let dir = project();
    let target = dir.path().join("move.av.sql");
    fs::write(&target, SIMPLE).unwrap();
    let mut child = interact()
        .arg(target)
        .args(["--json", "--script", "-", "--fps", "10"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "move 30 40 over 2f
move 10 20
move 30 40 over 2f
show events
leave
move 50 60 over 1f
move 10 20; move 50 60 over 1f
show charts"
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let output = String::from_utf8(out.stdout).unwrap();
    let mut replies = json_lines(&output);
    assert_eq!(replies.next().unwrap()["kind"], "diagnostic");
    let report = replies.next().unwrap();
    assert_eq!(report["time"], 0.4);
    let positions = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "cursor_moved")
        .map(|event| (event["px"].as_f64().unwrap(), event["py"].as_f64().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(positions, [(10., 20.), (20., 30.), (30., 40.)]);
    assert_eq!(replies.next().unwrap()["kind"], "diagnostic");
    assert_eq!(replies.next().unwrap()["time"], 0.6);
    assert_eq!(replies.next().unwrap()["status"], 1);
}

#[test]
fn scroll_replays_both_axes_in_each_wheel_event() {
    let dir = project();
    fs::write(dir.path().join("chart.av.sql"), SIMPLE).unwrap();
    fs::write(
        dir.path().join("steps.txt"),
        "scroll 20 15 3
scroll 20 15 0 dx -2
scroll 20 15 -3 dx 1.5 over 3f +shift
show events",
    )
    .unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args(["chart.av.sql", "--script", "steps.txt", "--json"])
        .output()
        .unwrap();
    let output = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{output}");
    let report = json_lines(&output).next().unwrap();
    let rows: Vec<_> = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "mouse_wheel")
        .collect();
    assert_eq!(rows.len(), 5);
    for (row, (x, y, shift)) in rows.iter().zip([
        (0., 3., false),
        (-2., 0., false),
        (0.5, -1., true),
        (0.5, -1., true),
        (0.5, -1., true),
    ]) {
        assert_eq!(row["wheel_x"], x);
        assert_eq!(row["wheel_y"], y);
        assert_eq!(row["shift"].as_bool().unwrap_or(false), shift);
    }
}

#[test]
fn frame_durations_use_the_virtual_clock() {
    let dir = project();
    let target = dir.path().join("clock.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target, SIMPLE).unwrap();
    fs::write(
        &script,
        "show charts
wait 30f
show charts
move 0 0
move 20 15 over 7f
scroll 20 15 1 over 3f
show charts",
    )
    .unwrap();
    let out = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .args(["--fps", "60", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reports = json_lines(&String::from_utf8(out.stdout).unwrap()).collect::<Vec<_>>();
    assert_eq!(reports.len(), 4); // Three reports and the final status.
    for (report, tick) in reports.iter().zip([1, 31, 42]) {
        assert_eq!(report["time"], f64::from(tick) / 60.);
    }
}

#[test]
fn inspection_reports_truncation_and_honors_the_requested_page() {
    let dir = project();
    let target = dir.path().join("data.av.sql");
    let script = dir.path().join("steps.txt");
    let source = "FROM UNNEST([1,2,3,4,5,6,7,8,9,10,11,12,13]) AS n";
    fs::write(
        &target,
        format!("{source} |> AGGREGATE mark_symbol(x => n, y => n) AS chart"),
    )
    .unwrap();
    fs::write(
        &script,
        format!(
            "show rows
show query {source} |> ORDER BY n
show query {source} |> ORDER BY n |> limit 12 -- explicit page
show query {source} |> ORDER BY n |> LIMIT 10 OFFSET 10
show query {source} |> LIMIT 0
show query FROM ({source} |> LIMIT 12) |> ORDER BY n"
        ),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = interact()
            .arg(&target)
            .arg("--script")
            .arg(&script)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let text = run(&[]);
    assert!(text.contains("showing 10 of 13 rows"), "{text}");
    assert!(text.contains("append `|> LIMIT 10 OFFSET 10`"), "{text}");
    let replies = json_lines(&run(&["--json"])).collect::<Vec<_>>();
    for (i, (shown, omitted)) in [(10, 3), (10, 3), (12, 0), (3, 0), (0, 0), (10, 2)]
        .into_iter()
        .enumerate()
    {
        let r = &replies[i];
        assert_eq!(r["rows"].as_array().unwrap().len(), shown, "{r}");
        assert_eq!(r["total_rows"], shown + omitted);
        assert_eq!(r["more"], omitted);
        assert_eq!(r["truncated"], omitted > 0);
        assert_eq!(r.get("hint").is_some(), omitted > 0);
    }
    assert_eq!(replies[2]["rows"][11]["n"], 12);
    assert_eq!(replies[3]["rows"][0]["n"], 11);
}

#[test]
fn the_first_click_reaches_a_selection_operand_after_the_initial_draw() {
    let dir = project();
    let target = dir.path().join("clicks.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target,"DECLARE picked SELECTION;
        DECLARE clicks INT64 DEFAULT 0; SET clicks = avenger.previous.clicks + (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'click' |> AGGREGATE COUNT(*)); SET picked = x <= clicks;
        FROM UNNEST([1,2,3]) AS x
        |> AGGREGATE mark_symbol(x => x, y => x, opacity => IF(picked, value(1.0), value(0.2))) AS chart").unwrap();
    fs::write(
        &script,
        "click 120 80\nshow selection picked\nshow query FROM UNNEST([1,2,3]) AS x |> WHERE picked",
    )
    .unwrap();
    let output = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .args(["--size", "320x200", "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{text}");
    let replies = json_lines(&text).collect::<Vec<_>>();
    assert_eq!(
        replies[0]["selections"]["picked"],
        serde_json::json!(["x <= 1"])
    );
    assert_eq!(replies[1]["rows"], serde_json::json!([{"x":1}]));
}

#[test]
fn the_sql_range_brush_moves_resizes_cancels_and_clears() {
    let dir = project();
    let script = dir.path().join("steps.txt");
    // Draw right to left, cancel a move, then shift the band to [180, 305].
    // Pull each edge past its opposite, then push the band against the left
    // boundary. The last four pixels of motion still count as a click.
    let birds = "show query FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird";
    fs::write(
        &script,
        format!(
            "move 205 90; down
move 80 90; up
show selection picked
move 145 85; down
move 370 85
show selection picked
key Escape
up
show selection picked
{birds}
move 145 85; down
move 245 85; up
{birds}
move 183 70; down
move 365 70; up
{birds}
move 367 80; down
move 225 80; up
{birds}
move 259 80; down
move 12 80; up
{birds}
move 75 80; down
move 79 80; up
show selection picked"
        ),
    )
    .unwrap();
    let out = interact()
        .arg("../examples/selection-set/reports/ranges.av.qmd#1")
        .arg("--script")
        .arg(script)
        .args(["--size", "420x190", "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{text}");
    let replies = json_lines(&text).collect::<Vec<_>>();
    let clauses = |at: usize| &replies[at]["selections"]["picked"];
    assert_ne!(clauses(0), clauses(1));
    assert_eq!(clauses(0), clauses(2));
    assert_eq!(
        replies[3]["rows"],
        serde_json::json!([{"bird":1},{"bird":2}])
    );
    assert_eq!(
        replies[4]["rows"],
        serde_json::json!([{"bird":2},{"bird":3}])
    );
    assert_eq!(replies[5]["rows"], serde_json::json!([{"bird":4}]));
    assert_eq!(replies[6]["rows"], serde_json::json!([{"bird":3}]));
    assert_eq!(replies[7]["rows"], serde_json::json!([{"bird":1}]));
    assert_eq!(clauses(8), &serde_json::json!([]));
}

#[test]
fn hiding_the_sql_range_brush_restores_its_committed_selection() {
    let dir = project();
    let path = dir.path().join("range.av.sql");
    fs::create_dir(dir.path().join("modules")).unwrap();
    fs::write(
        dir.path().join("modules/filters.av.sql"),
        include_str!("../../../examples/selection-set/modules/filters.av.sql"),
    )
    .unwrap();
    fs::create_dir(dir.path().join("styles")).unwrap();
    fs::write(
        dir.path().join("styles/main.css"),
        "@container (width < 400px) { tool#mass { display: none; } }",
    )
    .unwrap();
    fs::write(
        &path,
        "IMPORT MODULE filters.*;
        DECLARE picked SELECTION;
        FROM birds |> AGGREGATE mark_symbol(
          x => x(grams, scale => scale(domain => [3000, 5500])), y => bird,
          tools => [range_brush(&picked, grams, id => 'mass')]) AS chart",
    )
    .unwrap();
    let script = dir.path().join("steps.txt");
    fs::write(
        &script,
        "move 80 90; down
move 205 90; up
show selection picked
move 145 85; down
move 370 85
show selection picked
resize 390 190
show selection picked
resize 420 190
up
show selection picked
resize 390 190
move 200 90; down
move 300 90; up
show selection picked
resize 400 190
move 200 90; down
move 300 90; up
show selection picked",
    )
    .unwrap();
    let out = interact()
        .arg(path)
        .arg("--script")
        .arg(script)
        .args(["--size", "420x190", "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies = json_lines(&text).collect::<Vec<_>>();
    let picked = |i: usize| &replies[i]["selections"]["picked"];
    assert_ne!(picked(0), &serde_json::json!([]));
    assert_ne!(picked(1), picked(0));
    for i in 2..=4 {
        assert_eq!(picked(i), picked(0), "step {i}: {text}");
    }
    assert_ne!(picked(5), picked(0));
}

#[test]
fn a_grouped_brush_needs_a_facet_to_route_its_events() {
    let dir = project();
    let path = dir.path().join("rows.av.sql");
    let module = include_str!("../../../examples/selection-set/modules/filters.av.sql");
    fs::create_dir(dir.path().join("modules")).unwrap();
    fs::write(dir.path().join("modules/filters.av.sql"), module).unwrap();
    fs::write(
        &path,
        "IMPORT MODULE filters.*;
        DECLARE picked SELECTION;
        FROM birds |> AGGREGATE mark_symbol(x=>grams, y=>bird,
            tools=>[range_brush(&picked,grams,id=>'mass')]) AS chart GROUP BY island",
    )
    .unwrap();
    let script = dir.path().join("input.txt");
    fs::write(&script, "show charts\n").unwrap();
    let out = interact()
        .arg(path)
        .args(["--chart", "1", "--json", "--script"])
        .arg(script)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("mass") && text.contains("facet") && text.contains("island"),
        "{text}"
    );
}

#[test]
fn two_brushes_share_a_mark_id_but_clear_independently() {
    let dir = project();
    let script = dir.path().join("panels.txt");
    fs::write(
        &script,
        "move 86 80
down
move 213 80
up
show selection picked
move 530 80
down
move 720 80
up
show selection picked
show query FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird
dblclick 150 80
show selection picked
show query FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird",
    )
    .unwrap();
    let out = interact()
        .arg("../examples/selection-set/reports/panels.av.qmd#1")
        .arg("--script")
        .arg(script)
        .args(["--size", "780x230", "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{text}");
    let replies = json_lines(&text).collect::<Vec<_>>();
    let clauses = |at: usize| replies[at]["selections"]["picked"].as_array().unwrap();
    assert_eq!(clauses(0).len(), 1);
    assert_eq!(clauses(1).len(), 2);
    assert_eq!(replies[2]["rows"], serde_json::json!([{"bird":2}]));
    assert_eq!(clauses(3).len(), 1);
    assert_ne!(clauses(0), clauses(3));
    assert_eq!(
        replies[4]["rows"],
        serde_json::json!([{"bird":2},{"bird":3},{"bird":4}])
    );
}

#[test]
fn text_input_keeps_a_draft_and_counts_repeated_submissions() {
    let dir = project();
    fs::write(dir.path().join("guess.av.sql"),"IMPORT MODULE avenger.controls.text_input;
        DECLARE guess STRING DEFAULT '' WITH STREAM;
        DECLARE attempts INT64 DEFAULT 0;
        CREATE STREAM submits (value STRING);
        INSERT INTO guess FROM STREAM_NEW(submits) |> SELECT value;
        SET attempts = avenger.previous.attempts + (FROM STREAM_NEW(submits) |> AGGREGATE COUNT(*));
        FROM one_row |> SELECT text_input(value => guess, on_submit => &submits, update => 'submit', clear_on_submit => TRUE) AS chart").unwrap();
    fs::write(
        dir.path().join("keys.txt"),
        "key Tab
key a
show variable guess
key Enter
show variable guess
show variable attempts
key a
key Enter
show variable guess
show variable attempts
key b
key Escape
key Enter
show variable guess
show variable attempts",
    )
    .unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args(["guess.av.sql", "--json", "--script", "keys.txt"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let values = json_lines(&stdout)
        .filter_map(|v| v.get("variables").cloned())
        .collect::<Vec<_>>();
    let expected = serde_json::json!([
        {"guess":""}, {"guess":"a"}, {"attempts":1}, {"guess":"a"},
        {"attempts":2}, {"guess":"a"}, {"attempts":3}
    ]);
    assert_eq!(values, *expected.as_array().unwrap(), "{stdout}");
}

#[test]
fn text_input_filter_recovers_when_no_titles_match() {
    let dir = project();
    fs::write(
        dir.path().join("fields.av.sql"),
        include_str!("../../../examples/text-input/fields.av.sql"),
    )
    .unwrap();
    fs::write(
        dir.path().join("keys.txt"),
        "key Tab\nkey z\nshow rows\nkey Backspace\nshow rows",
    )
    .unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args(["fields.av.sql", "--json", "--script", "keys.txt"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let replies = json_lines(&stdout)
        .take(2)
        .map(|r| r["rows"].to_string())
        .collect::<Vec<_>>();
    assert!(replies[0].contains("No matches"));
    assert!(replies[1].contains("Arrival"));
}

fn todo(script: &str) -> Vec<Value> {
    let dir = project();
    fs::write(
        dir.path().join("todo.av.sql"),
        include_str!("../../../examples/todo/todo.av.sql"),
    )
    .unwrap();
    fs::create_dir(dir.path().join("styles")).unwrap();
    fs::write(
        dir.path().join("styles/main.css"),
        include_str!("../../../examples/todo/styles/main.css"),
    )
    .unwrap();
    fs::write(dir.path().join("keys.txt"), script).unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args([
            "todo.av.sql",
            "--size",
            "314x102",
            "--json",
            "--script",
            "keys.txt",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    json_lines(&stdout)
        .filter_map(|v| v.get("variables").or(v.get("rows")).cloned())
        .collect()
}

#[test]
fn todo_submit_count_survives_remount_and_identical_text() {
    let replies = todo(
        r#"wait 3f
show variable submissions
dblclick 68 50
wait 3f
type "Buy eggs"
key Enter
wait 3f
show query FROM tasks |> ORDER BY task_id |> SELECT description
show variable submissions
dblclick 68 82
wait 3f
type "Buy eggs"
key Enter
wait 3f
show query FROM tasks |> ORDER BY task_id |> SELECT description
show variable submissions
show variable editing"#,
    );
    assert_eq!(
        replies,
        *serde_json::json!([
            {"submissions":0},
            [{"description":"Buy eggs"},{"description":"Buy milk"}],
            {"submissions":1},
            [{"description":"Buy eggs"},{"description":"Buy eggs"}],
            {"submissions":2}, {"editing":null}
        ])
        .as_array()
        .unwrap()
    );
}

#[test]
fn todo_replay_saves_one_title_cancels_the_other_and_keeps_both_ids() {
    let replies = todo(include_str!("../../../examples/todo/edit.txt"));
    assert_eq!(
        replies,
        vec![serde_json::json!([
            {"task_id":1,"description":"Buy eggs","done":true,"pos":1},
            {"task_id":2,"description":"Buy milk","done":false,"pos":2}
        ])]
    );
}

#[test]
fn todo_side_actions_survive_a_draft_and_an_empty_list_can_grow_again() {
    let replies = todo(
        r#"dblclick 68 82
type "Private"
click 10 72
wait 2f
click 295 50
wait 2f
show variable editing
show query FROM tasks
click 295 50
wait 4f
show variable editing
show variable submissions
show query FROM tasks
click 48 18
type "   "
key Enter
wait 2f
type "Pears"
key Enter
wait 2f
type "Pears"
key Enter
wait 2f
show query FROM tasks |> ORDER BY task_id |> SELECT task_id, description"#,
    );
    assert_eq!(
        replies,
        *serde_json::json!([
            {"editing":2}, [{"task_id":2,"description":"Buy milk","done":true,"pos":2}],
            {"editing":null},{"submissions":0},[],
            [{"task_id":4,"description":"Pears"},{"task_id":5,"description":"Pears"}]
        ])
        .as_array()
        .unwrap()
    );
}

#[test]
fn todo_unchanged_and_blank_renames_close_and_keep_the_original() {
    let replies = todo(
        r#"dblclick 68 50
key Enter
wait 3f
show variable submitted_text
show variable editing
dblclick 68 82
type "   "
key Enter
wait 5f
show variable submissions
show variable editing
show query FROM tasks |> SELECT description"#,
    );
    assert_eq!(
        replies,
        *serde_json::json!([
            {"submitted_text":"Buy milk"},{"editing":null},{"submissions":2},{"editing":null},
            [{"description":"Buy milk"},{"description":"Buy milk"}]
        ])
        .as_array()
        .unwrap()
    );
}

#[test]
fn todo_reduces_simultaneous_actions_once_per_frame() {
    let replies = todo(
        r#"dblclick 68 50
type "A"
keydown Enter; keyup Enter; keydown B; keyup B; keydown Enter; keyup Enter; move 70 18; down; up; keydown C; keyup C; keydown Enter; keyup Enter
wait 3f
show variable submissions
show variable adds
show query FROM tasks |> ORDER BY task_id |> SELECT description
dblclick 68 82
type "Discard"
keydown Enter; keyup Enter; move 300 82; down; up
wait 3f
show variable editing
show query FROM tasks |> ORDER BY task_id |> SELECT description
dblclick 68 50
type "Canceled"
keydown Escape; keyup Escape; move 70 82; down; up; down; up
wait 3f
show variable editing
show variable submissions
show query FROM tasks |> ORDER BY task_id |> SELECT description"#,
    );
    assert_eq!(
        replies,
        *serde_json::json!([
            {"submissions":2}, {"adds":1},
            [{"description":"AB"},{"description":"Buy milk"},{"description":"C"}],
            {"editing":null}, [{"description":"AB"},{"description":"C"}],
            {"editing":null}, {"submissions":3}, [{"description":"AB"},{"description":"C"}]
        ])
        .as_array()
        .unwrap()
    );
}

#[test]
fn todo_keeps_the_last_submission_during_idle_frames_and_inspection() {
    let replies=todo("dblclick 68 50\ntype \"Tea\"\nkey Enter\nshow variable submissions\nwait 90f\nshow variable submissions\nshow query FROM tasks |> ORDER BY pos\n");
    assert_eq!(replies[0], serde_json::json!({"submissions":1}));
    assert_eq!(replies[0], replies[1]);
    assert_eq!(replies[2][0]["description"], "Tea");
}

fn replay(sql: &str, steps: &str) -> Vec<Value> {
    replay_at(sql, steps, &[])
}

fn replay_at(sql: &str, steps: &str, options: &[&str]) -> Vec<Value> {
    let dir = project();
    let target = dir.path().join("trace.av.sql");
    let script = dir.path().join("trace.txt");
    fs::write(&target, sql).unwrap();
    fs::write(&script, steps).unwrap();
    let out = interact()
        .arg(target)
        .args(options)
        .args(["--offline", "--json", "--script"])
        .arg(script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    json_lines(std::str::from_utf8(&out.stdout).unwrap()).collect()
}

const PANELS: &str = "-- One large target per plot makes the host's hit testing unambiguous.
CREATE COMPONENT slider(v FLOAT64 COLUMN)
OPTIONS (focusable = TRUE)
BEGIN
  DECLARE hovered STRING DEFAULT '';
  DECLARE seen STRING DEFAULT 'none';
  CREATE STREAM moves AS (
    FROM avenger.events
    |> WHERE event.type IN ('cursor_moved', 'cursor_left')
    |> SELECT event.type AS type, IF(event.type = 'cursor_moved', event.mark_id, CAST(NULL AS STRING)) AS mark_id
  );
  SET hovered = IFNULL((
    FROM STREAM_NEW(moves)
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT IF(type = 'cursor_moved', IFNULL(mark_id, ''), '')
  ), avenger.previous.hovered);

  CREATE STREAM presses AS (
    FROM avenger.events
    |> WHERE event.type = 'key_press'
    |> SELECT event.focused AS mark_id, inverted.thumb.x AS value_at_press
  );
  SET seen = IFNULL((
    FROM STREAM_NEW(presses)
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT CONCAT(IFNULL(mark_id, 'missing'), ' ',
                     IFNULL(CAST(value_at_press AS STRING), 'missing'))
  ), avenger.previous.seen);

  FROM GROUP ROWS
  |> AGGREGATE mark_symbol(
    x => x(v, scale => scale(domain => [0,10])),
    y => y(v, scale => scale(domain => [0,10])),
    size => value(1600), fill => value(IF(hovered = 'thumb', '#cc3311','#007799')),
    id => 'thumb', width => 180, height => 140
  ) AS chart;
END;

FROM UNNEST(['A','B']) AS side CROSS JOIN UNNEST([5.0]) AS val
|> AGGREGATE slider(val, id => 'player') AS chart GROUP BY side
|> AGGREGATE facet_wrap(chart, side, id => 'sides') AS chart;";

#[test]
fn recording_has_independent_frame_and_report_positions() {
    // No SQL reader. Two consumers can inspect the same coalesced rows.
    let trace = replay(SIMPLE, "log frames\nmove 140 135\nlog off\nmove 360 135\nshow events\nshow events\nlog frames\nleave\nshow events");
    let mut frames = trace.iter().filter(|r| r["kind"] == "step");
    let reports: Vec<_> = trace.iter().filter(|r| r["kind"] == "report").collect();
    assert_eq!(reports[0]["events"].as_array().unwrap().len(), 2);
    assert_eq!(frames.next().unwrap()["events"][0], reports[0]["events"][0]);
    assert_eq!(reports[1]["events"], serde_json::json!([]));
    assert_eq!(frames.next().unwrap()["events"], reports[2]["events"]);
    assert_eq!(reports[2]["events"][0]["type"], "cursor_left");
    assert!(frames.next().is_none());
}

#[test]
fn crossing_panels_records_both_hits_and_the_gap() {
    let sql=format!("CREATE TABLE hits(seq INT64,side STRING) AS (
        FROM avenger.previous.hits |> UNION ALL (FROM STREAM_NEW(avenger.events) |> SELECT seq,facet.sides.side)
    );
{PANELS}");
    let trace = replay(&sql,"move 140 110\nmove 360 110\nmove 250 110\nshow events\nshow query FROM hits |> ORDER BY seq");
    assert_eq!(trace[0]["events"].as_array().unwrap().len(), 3);
    assert_eq!(
        trace[1]["rows"],
        serde_json::json!([{"seq":1,"side":"A"},{"seq":2,"side":"B"},{"seq":3,"side":null}])
    );
}

#[test]
fn pager_and_playback_respond_to_real_keys() {
    let pager = "DECLARE page INT64 DEFAULT 0;
        SET page = avenger.previous.page + (FROM STREAM_NEW(avenger.events)
          |> WHERE event.type='key_press' AND event.key='ArrowRight' |> AGGREGATE COUNT(*));
        FROM UNNEST([1,2]) AS n |> AGGREGATE mark_symbol(x=>n,y=>page) AS chart";
    let trace = replay(
        pager,
        "key ArrowRight\nshow variable page\nkey ArrowRight\nshow variable page",
    );
    assert_eq!(trace[0]["variables"]["page"], 1);
    assert_eq!(trace[1]["variables"]["page"], 2);
    let playback = "IMPORT MODULE avenger.controls;
DECLARE yr FLOAT64 DEFAULT 10 WITH STREAM;
FROM UNNEST([10.0, 30.0]) AS col_yr
|> AGGREGATE controls.playback(yr, &yr, col_yr, domain => [10.0, 30.0], step => 5, every => 200, loop => TRUE, id => 'play') AS chart";
    let trace = replay(
        playback,
        "key Tab\nkey ArrowRight\nshow variable yr\nkey End\nshow variable yr",
    );
    assert_eq!(trace[0]["variables"]["yr"], 15.0);
    assert_eq!(trace[1]["variables"]["yr"], 30.0);
}

fn pair(report: &Value, field: &str) -> Vec<Value> {
    let mut entries: Vec<_> = report["variables"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| {
            k.split_once('.').is_some_and(|(_, local)| {
                local == field || local.starts_with(&format!("{field}__panel_"))
            })
        })
        .collect();
    entries.sort_by_key(|(name, _)| *name);
    assert_eq!(entries.len(), 2, "{report}");
    entries.into_iter().map(|(_, v)| v.clone()).collect()
}

#[test]
fn pointer_crossings_and_keys_have_the_same_scope_in_siblings_and_panels() {
    let ordinary = format!(
        "{} FROM UNNEST([5.0]) AS val
        |> AGGREGATE hconcat(slider(val,id=>'first'),slider(val,id=>'second')) AS chart;",
        PANELS.split_once("FROM UNNEST(").unwrap().0
    );
    for (source, a, b, gap) in [
        (ordinary.as_str(), "130 81", "360 81", "230 81"),
        (PANELS, "140 110", "360 110", "250 110"),
    ] {
        let sql = source.replace("BEGIN", "BEGIN
            DECLARE clicks, hits INT64 DEFAULT 0;
            SET clicks = avenger.previous.clicks + (FROM STREAM_NEW(avenger.events) |> WHERE event.type='click' |> AGGREGATE COUNT(*));
            SET hits = avenger.previous.hits + (FROM STREAM_NEW(avenger.events) |> WHERE event.type='click' AND event.mark_id='thumb' |> AGGREGATE COUNT(*));");
        let trace = replay(&sql,&format!("move {a}\nshow variables\nmove {b}\nshow variables\nmove {gap}\nshow variables\nclick {a}\nmove {b}\nkey ArrowRight\nshow variables"));
        assert_eq!(pair(&trace[0], "hovered"), ["thumb", ""]);
        assert_eq!(pair(&trace[1], "hovered"), ["", "thumb"]);
        assert_eq!(pair(&trace[2], "hovered"), ["", ""]);
        assert_eq!(pair(&trace[3], "clicks"), [1, 1]);
        assert_eq!(pair(&trace[3], "hits"), [1, 0]);
        assert_eq!(pair(&trace[3], "seen"), [". missing", "none"]);
    }
}

#[test]
fn repeated_controls_read_only_their_private_timer_rows() {
    let sql = PANELS.replace("DECLARE seen", "DECLARE tick, received, total INT64 DEFAULT 0; DECLARE seen")
          .replace("SET seen", "
          SET tick = avenger.previous.tick + IF(hovered = 'thumb', 2, 1) OPTIONS (every = 100);
          SET received = avenger.previous.received + (FROM STREAM_NEW(STREAM_CHANGES(tick)) |> AGGREGATE COUNT(*));
          SET total = avenger.previous.total + (FROM STREAM_NEW(STREAM_CHANGES(tick)) |> AGGREGATE IFNULL(SUM(value),0));
          SET seen");
    let trace = replay(&sql, "move 140 110\nwait 60f\nshow variables");
    assert_eq!(pair(&trace[0], "tick"), [10, 5]);
    assert_eq!(pair(&trace[0], "received"), [5, 5]);
    assert_eq!(pair(&trace[0], "total"), [30, 15]);
}

#[test]
fn profiling_preserves_replay_and_counts_only_completed_steps() {
    let dir = project();
    let target = dir.path().join("profile.av.sql");
    let script = dir.path().join("steps.txt");
    fs::write(&target, SIMPLE).unwrap();
    fs::write(
        &script,
        "show charts\nrepeat 2\nrepeat 2\nwait 3f\nend\nkey Space\nend\nmove 80 90\nshow events",
    )
    .unwrap();
    let run = |extra: &[&str]| {
        let out = interact()
            .arg(&target)
            .arg("--script")
            .arg(&script)
            .args(["--fps", "60", "--log", "frames", "--json"])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        json_lines(std::str::from_utf8(&out.stdout).unwrap()).collect::<Vec<_>>()
    };
    let mut measured = run(&["--profile"]);
    let summary = measured.remove(measured.len() - 2);
    assert_eq!(measured, run(&[]));
    assert_eq!(summary["kind"], "profile");
    assert_eq!(summary["frames"], 17);
    assert_eq!(summary["metrics"]["wall"]["count"], 17);
    assert!(summary["input_frames"].as_u64().unwrap() > 0);
    assert_eq!(
        summary["metrics"]["with_input"]["count"],
        summary["input_frames"]
    );
    assert!(summary["metrics"].get("recording").is_none());
    let slow = summary["slowest"].as_array().unwrap();
    assert_eq!(slow.len(), 5);
    assert!(slow
        .windows(2)
        .all(|w| w[0]["wall_ms"].as_f64() >= w[1]["wall_ms"].as_f64()));
    for frame in slow {
        assert!(matches!(frame["line"].as_u64(), Some(4 | 6 | 8)));
        let sum: f64 = ["input_ms", "update_ms", "results_ms", "prepare_ms"]
            .iter()
            .map(|&key| frame[key].as_f64().unwrap())
            .sum();
        assert!((frame["wall_ms"].as_f64().unwrap() - sum).abs() < 1e-7);
    }
}

#[test]
fn profiling_an_empty_session_has_no_percentages() {
    let dir = project();
    let target = dir.path().join("profile.av.sql");
    fs::write(&target, SIMPLE).unwrap();
    let run = |extra: &[&str]| {
        interact()
            .arg(&target)
            .args(["--script", "-", "--profile"])
            .args(extra)
            .output()
            .unwrap()
    };
    let out = run(&["--json"]);
    assert!(out.status.success());
    let messages = json_lines(std::str::from_utf8(&out.stdout).unwrap()).collect::<Vec<_>>();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["frames"], 0);
    assert!(messages[0]["over_budget_pct"].is_null());
    assert!(messages[0]["metrics"]["wall"]["p99_ms"].is_null());
    assert_eq!(messages[1]["kind"], "end");
    let out = run(&[]);
    assert!(out.status.success() && out.stdout.is_empty());
    let summary = String::from_utf8(out.stderr).unwrap();
    assert!(summary.contains("0 frames") && !summary.contains('%'));
}

fn profile_rows(path: &std::path::Path) -> arrow::record_batch::RecordBatch {
    use datafusion::parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let builder = ParquetRecordBatchReaderBuilder::try_new(fs::File::open(path).unwrap()).unwrap();
    let schema = builder.schema().clone();
    let batches = builder
        .build()
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    arrow::compute::concat_batches(&schema, &batches).unwrap()
}

#[test]
fn parquet_profile_matches_the_summary_across_batches() {
    use arrow::array::{Array, BooleanArray, Int64Array};
    let dir = project();
    let root = dir.path();
    fs::write(root.join("demo.av.sql"), SIMPLE).unwrap();
    fs::write(
        root.join("script"),
        "repeat 2\nwait 2048f\nend\nshow charts\nmove 4 5",
    )
    .unwrap();
    let out = interact()
        .current_dir(root)
        .args([
            "demo.av.sql",
            "--script",
            "script",
            "--fps",
            "60",
            "--profile-out",
            "frames.parquet",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies = json_lines(std::str::from_utf8(&out.stdout).unwrap()).collect::<Vec<_>>();
    let summary = &replies[1];
    assert_eq!(summary["frames"], 4097);
    assert_eq!(summary["profile_out"], "frames.parquet");
    let rows = profile_rows(&root.join("frames.parquet"));
    assert_eq!(rows.num_rows(), 4097);
    let get = |name: &str| {
        rows.column_by_name(name)
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
    };
    assert_eq!(get("frame").value(4096), 4097);
    assert_eq!(get("line").value(4096), 5);
    assert_eq!(get("step_frame").value(2048), 1);
    assert_eq!(get("virtual_ns").value(59), 1_000_000_000);
    for name in ["recording_ns", "video_samples", "render_ns"] {
        assert_eq!(get(name).null_count(), 4097);
    }
    let over = rows
        .column_by_name("over_budget")
        .unwrap()
        .as_any()
        .downcast_ref::<BooleanArray>()
        .unwrap();
    let mut total = 0;
    for i in 0..rows.num_rows() {
        let wall = get("wall_ns").value(i);
        let sum: i64 = ["input_ns", "update_ns", "results_ns", "prepare_ns"]
            .iter()
            .map(|name| get(name).value(i))
            .sum();
        assert_eq!(wall, sum);
        assert_eq!(over.value(i), wall * 60 > 1_000_000_000);
        total += wall;
    }
    assert_eq!(summary["over_budget"], over.true_count());
    assert!(
        (summary["metrics"]["wall"]["mean_ms"].as_f64().unwrap() - total as f64 / 4097. / 1e6)
            .abs()
            < 1e-8
    );
}

#[test]
fn a_profile_is_published_only_on_completion_and_never_replaces_a_file() {
    let dir = project();
    let root = dir.path();
    fs::write(root.join("demo.av.sql"), SIMPLE).unwrap();
    let path = root.join("frames.parquet");
    let run = |script: &str, name: &str| {
        fs::write(root.join("steps"), script).unwrap();
        interact()
            .current_dir(root)
            .args([
                "demo.av.sql",
                "--script",
                "-",
                "--json",
                "--profile-out",
                name,
            ])
            .stdin(fs::File::open(root.join("steps")).unwrap())
            .output()
            .unwrap()
    };
    for path in [
        "-",
        "https://example.org/out.parquet",
        "missing/out.parquet",
        "file:out.parquet",
        "invalid.parquet/",
        "FILE:out.parquet",
    ] {
        assert_eq!(run("", path).status.code(), Some(2));
    }
    assert_eq!(
        run("wait 1f\nrepeat 2", "frames.parquet").status.code(),
        Some(1)
    );
    assert!(!path.exists());
    let conflict = interact()
        .current_dir(root)
        .args([
            "demo.av.sql",
            "--script",
            "-",
            "--record",
            "frames.parquet",
            "--profile-out",
            "./frames.parquet",
        ])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));
    assert!(!path.exists());
    let out = run("invalid_command\nwait 1f", "frames.parquet");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(profile_rows(&path).num_rows(), 1);
    let first = fs::read(&path).unwrap();
    assert_eq!(run("", "frames.parquet").status.code(), Some(2));
    assert_eq!(fs::read(&path).unwrap(), first);
    assert!(run("", "empty.parquet").status.success());
    assert_eq!(profile_rows(&root.join("empty.parquet")).num_rows(), 0);
}

#[cfg(unix)]
#[test]
fn an_encoder_failure_discards_the_profile() {
    use std::os::unix::fs::PermissionsExt;
    let dir = project();
    let root = dir.path();
    let writer = root.join("writer");
    fs::write(root.join("demo.av.sql"), SIMPLE).unwrap();
    fs::write(root.join("steps"), "wait 2f").unwrap();
    let run = || {
        interact()
            .current_dir(root)
            .args([
                "demo.av.sql",
                "--size",
                "64x64",
                "--script",
                "steps",
                "--record",
                "out.mp4",
                "--video-fps",
                "120",
                "--fps",
                "60",
                "--profile-out",
                "frames.parquet",
                "--json",
                "--ffmpeg",
            ])
            .arg(&writer)
            .output()
            .unwrap()
    };
    fs::write(&writer, "#!/bin/sh\ncat >/dev/null\nexit 9\n").unwrap();
    fs::set_permissions(&writer, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run().status.code(), Some(2));
    assert!(!root.join("frames.parquet").exists());
    fs::write(
        &writer,
        "#!/bin/sh\nfor path do :; done\ncat >/dev/null\nprintf ok > \"$path\"\n",
    )
    .unwrap();
    let out = run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let reports = json_lines(std::str::from_utf8(&out.stdout).unwrap()).collect::<Vec<_>>();
    assert_eq!(reports[0]["kind"], "video");
    assert_eq!(reports[1]["kind"], "profile");
    assert_eq!(reports[2]["kind"], "end");
    let rows = profile_rows(&root.join("frames.parquet"));
    let samples = rows
        .column_by_name("video_samples")
        .unwrap()
        .as_any()
        .downcast_ref::<arrow::array::Int64Array>()
        .unwrap();
    assert_eq!(samples.values().as_ref(), &[2, 2]);
}

#[test]
fn profiled_draws_include_idle_frames_and_follow_resizes() {
    use arrow::array::{Array, Int64Array};
    let dir = project();
    let root = dir.path();
    fs::write(root.join("demo.av.sql"), SIMPLE).unwrap();
    fs::write(
        root.join("steps"),
        "wait 2f\nresize 200 150\nwait 1f\nshot frame.png",
    )
    .unwrap();
    let out = interact()
        .current_dir(root)
        .args([
            "demo.av.sql",
            "--script",
            "steps",
            "--json",
            "--size",
            "160x120",
            "--profile-render",
            "--profile-scale",
            "2",
            "--profile-out",
            "draws.parquet",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies = json_lines(std::str::from_utf8(&out.stdout).unwrap()).collect::<Vec<_>>();
    let profile = &replies[replies.len() - 2];
    assert_eq!(profile["renderer"], "cpu");
    assert_eq!(profile["metrics"]["render"]["count"], 4);
    assert_eq!(profile["metrics"]["update_render"]["count"], 4);
    assert!(profile["metrics"].get("wait").is_none());
    let rows = profile_rows(&root.join("draws.parquet"));
    let get = |name: &str| {
        rows.column_by_name(name)
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
    };
    assert_eq!(get("pixel_width").values().as_ref(), &[320, 320, 400, 400]);
    assert_eq!(get("pixel_height").values().as_ref(), &[240, 240, 300, 300]);
    assert_eq!(get("wait_ns").null_count(), 4);
    for i in 0..4 {
        assert_eq!(
            get("update_render_ns").value(i),
            get("wall_ns").value(i) + get("render_ns").value(i)
        );
    }
    assert_eq!(
        image::image_dimensions(root.join("frame.png")).unwrap(),
        (200, 150)
    );
}

#[test]
fn render_profiling_checks_scale_and_excludes_recording() {
    for args in [
        &["--profile-scale", "1"][..],
        &["--profile-render", "--record", "a.mp4"],
        &["--profile-render", "--profile-scale", "NaN"],
        &["--profile-render", "--profile-scale", "0"],
        &["--profile-render", "--profile-scale", "17"],
    ] {
        let out = interact()
            .args(["missing.av.sql", "--script", "-"])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("--profile-"), "{args:?}: {err}");
    }
}

#[test]
#[ignore = "requires a native WGPU adapter"]
fn wgpu_profile_retains_idle_layers_and_discards_an_invalid_resize() {
    use arrow::array::{BooleanArray, Int64Array};
    let dir = project();
    let root = dir.path();
    fs::write(root.join("demo.av.sql"), SIMPLE).unwrap();
    let run = |steps: &str, path: &str| {
        fs::write(root.join("steps"), steps).unwrap();
        interact()
            .current_dir(root)
            .args([
                "demo.av.sql",
                "--script",
                "steps",
                "--size",
                "320x240",
                "--wgpu",
                "--profile-render",
                "--profile-scale",
                "2",
                "--profile-out",
                path,
            ])
            .output()
            .unwrap()
    };
    let out = run("wait 2f\nresize 200 150\nwait 1f", "gpu.parquet");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let summary = String::from_utf8(out.stderr).unwrap();
    assert!(summary.contains("Update + render") && summary.contains("Render process CPU"));
    let rows = profile_rows(&root.join("gpu.parquet"));
    for name in ["installed", "prepared"] {
        let flags = rows
            .column_by_name(name)
            .unwrap()
            .as_any()
            .downcast_ref::<BooleanArray>()
            .unwrap();
        assert_eq!(
            flags.iter().collect::<Vec<_>>(),
            vec![Some(false), Some(false), Some(true), Some(false)]
        );
    }
    let get = |name: &str| {
        rows.column_by_name(name)
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
    };
    for i in 0..4 {
        assert_eq!(
            get("submit_ns").value(i) + get("wait_ns").value(i),
            get("render_ns").value(i)
        );
    }
    let out = run("wait 1f\nresize 4500 150", "oversized.parquet");
    assert_eq!(out.status.code(), Some(2));
    assert!(!root.join("oversized.parquet").exists());
}

#[test]
fn a_profiled_draw_warns_once_for_an_unavailable_image() {
    let dir = project();
    let root = dir.path();
    fs::write(root.join("demo.av.sql"), MISSING_IMAGE).unwrap();
    fs::write(root.join("steps"), "wait 3f").unwrap();
    let out = interact()
        .current_dir(root)
        .args([
            "demo.av.sql",
            "--script",
            "steps",
            "--profile-render",
            "--json",
        ])
        .output()
        .unwrap();
    let replies = json_lines(std::str::from_utf8(&out.stdout).unwrap()).collect::<Vec<_>>();
    assert!(out.status.success(), "{replies:?}");
    assert_eq!(
        replies
            .iter()
            .filter(|row| row["severity"] == "warning")
            .count(),
        1
    );
    assert_eq!(replies[replies.len() - 2]["metrics"]["render"]["count"], 3);
}

#[test]
fn focus_visits_private_buttons_and_only_one_handles_space() {
    let dir = project();
    let sql = "DECLARE a INT64 DEFAULT 0 WITH STREAM REDUCE (acc, n) -> acc + n;
          DECLARE b INT64 DEFAULT 0 WITH STREAM REDUCE (acc, n) -> acc + n;
          CREATE COMPONENT focus_part(OUT on_press STREAM (value INT64)) OPTIONS (focusable = TRUE)
          BEGIN
            INSERT INTO on_press
            FROM STREAM_NEW(avenger.events)
            |> WHERE event.type = 'key_release' AND event.key = 'Space' AND event.focused = '.'
            |> AGGREGATE COUNT(*) AS value
            |> WHERE value > 0;
            FROM one_row |> SELECT text_box('button') AS chart;
          END;
          CREATE COMPONENT pair(OUT x STREAM (value INT64), OUT y STREAM (value INT64))
          BEGIN
            FROM one_row |> SELECT layout(focus_part(&x, id => 'lo'), focus_part(&y, id => 'hi')) AS chart;
          END;
          FROM one_row |> SELECT pair(&a, &b, id => 'lo') AS chart;";
    fs::write(dir.path().join("pair.av.sql"), sql).unwrap();
    fs::write(
        dir.path().join("keys.txt"),
        "repeat 2\nkey Tab\nkey Space\nshow variables\nend",
    )
    .unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args(["pair.av.sql", "--json", "--script", "keys.txt"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let values = json_lines(&stdout)
        .filter_map(|v| v.get("variables").cloned())
        .map(|v| (v["a"].as_i64().unwrap(), v["b"].as_i64().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(values, [(1, 0), (1, 1)], "{stdout}");
}

#[test]
fn css_interaction_changes_pixels_without_a_sql_event_stream() {
    let component =
        "CREATE COMPONENT focus_part() OPTIONS(focusable=TRUE, activation_keys=['Space'])
        BEGIN FROM one_row |> SELECT layout(padding => 32) AS chart; END;
        FROM one_row |> SELECT focus_part(id => 'button') AS chart;";
    let button = "IMPORT MODULE avenger.controls.button;
        CREATE STREAM clicks (value BOOL);
        FROM one_row |> SELECT button(content => layout(padding => 32), on_click => &clicks, id => 'button') AS chart;";
    for sql in [component, button] {
        check_pressed_colors(sql);
    }
}

fn check_pressed_colors(sql: &str) {
    let dir = project();
    let root = dir.path();
    fs::create_dir(root.join("styles")).unwrap();
    fs::write(
        root.join("styles/main.css"),
        "@import 'std:base.css';
        layout { background: black; }
        layout:hover { background: red; }
        #button:active layout { background: blue; }
        #button:active layout:hover { background: lime; }",
    )
    .unwrap();
    fs::write(root.join("button.av.sql"), sql).unwrap();
    let steps = "shot rest.png
move 20 20
shot over.png
down
shot both.png
move 200 100
shot held.png
move 20 20
shot back.png
up
shot released.png
move 200 100
keydown Space
shot key.png
key Escape
shot cancel.png
keyup Space";
    fs::write(root.join("steps.txt"), steps).unwrap();
    let out = interact()
        .current_dir(root)
        .args([
            "button.av.sql",
            "--script",
            "steps.txt",
            "--size",
            "320x180",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let red = [255, 0, 0];
    let blue = [0, 0, 255];
    let green = [0, 255, 0];
    for (name, want) in [
        ("rest", [0; 3]),
        ("over", red),
        ("both", green),
        ("held", blue),
        ("back", green),
        ("released", red),
        ("key", blue),
        ("cancel", [0; 3]),
    ] {
        let pixels = image::open(root.join(format!("{name}.png")))
            .unwrap()
            .to_rgb8();
        assert_eq!(pixels.get_pixel(20, 20).0, want, "{name}");
    }
}

#[test]
fn radio_wraps_and_clicks_the_label_to_clear() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.*;
         DECLARE n INT64 WITH STREAM;
         FROM one_row |> SELECT radio(n, &n, domain => [30, 10, 20],
             clear_label => 'All', title => '') AS chart",
        "key Tab
key ArrowRight
show variables
key ArrowLeft
key ArrowUp
move 30 12
down
key Escape
up
show variables
click 30 12
show variables",
    );
    let states = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| v.get("n").expect("radio variable").clone())
        .collect::<Vec<_>>();
    assert_eq!(states, [Value::from(30), Value::from(20), Value::Null]);
}

#[test]
fn radio_tabs_between_groups_and_fits_distinct_non_null_values() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.*;
         DECLARE a INT64 WITH STREAM;
         DECLARE b INT64 WITH STREAM;
         FROM UNNEST([4, NULL, 8, 4]) AS x
         |> AGGREGATE layout(radio(a, &a, x, sort => 'descending'),
                             radio(b, &b, domain => [20, 10])) AS chart",
        "key Tab
key ArrowRight
show variables
key ArrowLeft
show variables
key Tab
key ArrowDown
show variables",
    );
    let states = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| (v["a"].as_i64(), v["b"].as_i64()))
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        [(Some(8), None), (Some(4), None), (Some(4), Some(20))]
    );
}

#[test]
fn sql_slider_snaps_from_the_low_end_and_escape_restores_null() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.slider;
         DECLARE n INT64 WITH STREAM;
         FROM one_row |> SELECT slider(n, &n, domain => [1, 23], step => 3) AS chart",
        "move 21 28
down
move 150 28
show variable n
key Escape
up
show variable n
key End
show variable n
key ArrowLeft
show variable n
key PageDown
show variable n",
    );
    let values = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| v.get("n").expect("slider variable").clone())
        .collect::<Vec<_>>();
    assert_eq!(
        values,
        [
            Value::from(16),
            Value::Null,
            Value::from(23),
            Value::from(22),
            Value::from(1)
        ]
    );
}

fn range_edits(initial: &str, options: &str, script: &str) -> serde_json::Value {
    let trace = replay(
        &format!(
            "IMPORT MODULE avenger.controls.range_slider;
         DECLARE n STRUCT<low INT64, high INT64> DEFAULT {initial} WITH STREAM;
         FROM one_row |> SELECT range_slider(n, &n, {options}) AS chart"
        ),
        script,
    );
    serde_json::Value::Array(
        trace
            .iter()
            .filter_map(|r| r.get("variables"))
            .map(|v| v.get("n").expect("range slider variable").clone())
            .collect(),
    )
}

#[test]
fn sql_range_slider_captures_one_end_and_space_switches_once_per_press() {
    let values = range_edits(
        "NULL",
        "domain => [1, 23], step => 3",
        "move 20 28
down
move 150 28
show variable n
key Escape
up
show variable n
move 192 28
down
move 80 28
up
show variable n
keydown Space
keydown Space
keyup Space
key ArrowRight
show variable n
key End
show variable n
key Space
key End
key ArrowLeft
show variable n",
    );
    assert_eq!(
        values,
        serde_json::json!([
            {"low": 16, "high": 23}, null,
            {"low": 1, "high": 10}, {"low": 4, "high": 10},
            {"low": 10, "high": 10}, {"low": 10, "high": 22}
        ])
    );
}

#[test]
fn sql_range_slider_chooses_coincident_thumbs_by_drag_direction() {
    let values = range_edits(
        "(5, 5)",
        "domain => [0, 10]",
        "move 100 28
down
move 150 28
show variable n
move 40 28
up
show variable n
move 105 28
down
move 40 28
up
show variable n",
    );
    assert_eq!(
        values,
        serde_json::json!([
            {"low": 5, "high": 7}, {"low": 5, "high": 5}, {"low": 1, "high": 5}
        ])
    );
}

#[test]
fn sql_range_slider_preserves_the_other_endpoint_outside_the_rail() {
    let values = range_edits(
        "(2, 18)",
        "domain => [0, 10]",
        "key Tab\nkey ArrowRight\nshow variable n",
    );
    assert_eq!(values, serde_json::json!([{"low": 3, "high": 18}]));
}

#[test]
fn checkboxes_preserve_null_until_a_toggle_and_write_in_domain_order() {
    use serde_json::json;
    let trace = replay(
        "IMPORT MODULE avenger.controls.*;
         DECLARE picked ARRAY<INT64> WITH STREAM;
         FROM one_row |> SELECT checkboxes(picked, &picked,
             domain => [30, 10, NULL, 30, 20], title => '') AS chart",
        "key Tab
key ArrowLeft
keydown Space
key Escape
keydown Space
keyup Space
show variables
keydown Space
keydown Space
keyup Space
show variables
click 34 12
show variables
click 12 12
show variables
key ArrowLeft
key Space
show variables",
    );
    let states = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| v.get("picked").expect("checkboxes variable").clone())
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        [
            Value::Null,
            json!([20]),
            json!([30, 20]),
            json!([20]),
            json!([])
        ]
    );
}

#[test]
fn checkbox_cancels_pending_presses_and_routes_space_to_one_child() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.*;
         DECLARE flag BOOL WITH STREAM;
         DECLARE other BOOL DEFAULT FALSE WITH STREAM;
         CREATE COMPONENT switches(
             a BOOL NOT AGGREGATE, OUT on_a STREAM (value BOOL),
             b BOOL NOT AGGREGATE, OUT on_b STREAM (value BOOL)
         )
         BEGIN
            FROM one_row |> SELECT layout(
                checkbox(a, &on_a, label => 'Show grid'), checkbox(b, &on_b, label => ''),
                flex_direction => 'column', gap => 8
            ) AS chart;
         END;
         FROM one_row |> SELECT switches(flag, &flag, other, &other) AS chart",
        "move 12 12
down
key Escape
up
show variables
click 12 12
show variables
down
move 200 40
up
show variables
click 36 12
show variables
keydown Space
key Escape
keyup Space
show variables
key Tab
key Space
show variables
key Tab +shift
key Space
show variables",
    );
    let states = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| (v["flag"].as_bool(), v["other"].as_bool().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        [
            (None, false),
            (Some(true), false),
            (Some(true), false),
            (Some(false), false),
            (Some(false), false),
            (Some(false), true),
            (Some(true), true)
        ],
        "{trace:?}"
    );
}

#[test]
fn checkbox_hit_area_includes_the_gap_and_only_stretches_on_request() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.*;
         DECLARE a BOOL DEFAULT FALSE WITH STREAM;
         DECLARE b BOOL DEFAULT FALSE WITH STREAM;
         FROM one_row |> SELECT layout(
             checkbox(a, &a, label => 'Show grid'),
             item(checkbox(b, &b, label => 'Line'), align_self => 'stretch'),
             text_box('wide', min_width => 160),
             flex_direction => 'column', gap => 8
         ) AS chart",
        "click 145 12\nclick 145 34\nshow variables\nclick 22 12\nshow variables",
    );
    let states = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| (v["a"].as_bool().unwrap(), v["b"].as_bool().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(states, [(false, true), (true, true)], "{trace:?}");
}

#[test]
fn listbox_cancels_a_press_when_rows_reorder_before_release() {
    let trace=replay_at(
        "IMPORT MODULE avenger.controls.listbox;
DECLARE reverse_order BOOL DEFAULT FALSE;
DECLARE order_dir 'ascending' | 'descending' DEFAULT 'ascending';
DECLARE picked STRING DEFAULT 'none' WITH STREAM;
SET reverse_order = IF((FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'mouse_down' |> AGGREGATE COUNT(*)) > 0, NOT avenger.previous.reverse_order, avenger.previous.reverse_order);
SET order_dir = IF(reverse_order, 'descending', 'ascending');
FROM UNNEST(['a','b']) AS code
|> AGGREGATE listbox(picked, &picked, col => code, sort => order_dir, title => '', id=>'sizes') AS chart;",
        "move 40 18\ndown\nup\nshow variables\nkey Home\nkey Enter\nshow variables",
        &["--size","320x260"]);
    let vars = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .collect::<Vec<_>>();
    assert_eq!(vars[0]["reverse_order"], true);
    assert_eq!(vars[0]["picked"], "none");
    assert_eq!(vars[1]["picked"], "b");
}

#[test]
fn listbox_activations_work_inline_in_a_form_and_in_select_mode() {
    let inline = include_str!("../../../examples/popups/sizes.av.sql");
    let trace = replay_at(
        inline,
        "key Tab\nmove 32 88\ndown\nkey End\nkey Enter\nup\nshow variables\nclick 32 88\nshow variables",
        &["--size", "320x240"],
    );
    let values = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| v["size"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(values, ["xl", "s"], "{trace:?}");

    let form_sql = inline
        .replace("listbox(", "popup(text_box('Pick'), listbox(")
        .replace(
            "id => 'sizes'\n     ),",
            "id => 'sizes'\n     ), id => 'menu'),",
        );
    let select_sql = inline
        .replace(
            "IMPORT MODULE avenger.controls.listbox;",
            "IMPORT MODULE avenger.controls.dropdown;",
        )
        .replace("listbox(", "dropdown(");
    for (sql, steps, expected_val, expected) in [
        (
            form_sql,
            "key Enter\nkey End\nkey Enter\nkey Home\nkey Enter\nkey Escape",
            "m",
            vec!["popup_open", "activate", "activate", "popup_close"],
        ),
        (
            select_sql,
            "key e\nkey Enter",
            "xl",
            vec!["popup_open", "activate", "popup_close"],
        ),
    ] {
        let trace = replay_at(
            &sql,
            &format!("key Tab\n{steps}\nshow variables\nshow events"),
            &["--size", "320x300"],
        );
        let value = trace.iter().find_map(|r| r.get("variables")).unwrap();
        assert_eq!(value["size"], expected_val, "{trace:?}");
        let events = trace.iter().find_map(|r| r["events"].as_array()).unwrap();
        let actions = events
            .iter()
            .filter(|row| {
                matches!(
                    row["type"].as_str(),
                    Some("activate" | "popup_open" | "popup_close")
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            actions
                .iter()
                .map(|r| r["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected,
            "{trace:?}"
        );
        let session = &actions[0]["popup_session"];
        assert!(session.is_string() && actions.iter().all(|row| row["popup_session"] == *session));
    }
}

#[test]
fn dropdown_previews_cancel_and_clicks_over_an_editor_belong_to_the_popup() {
    let trace = replay_at(
        include_str!("../../../examples/dropdown/filters.av.sql"),
        "key Tab
key ArrowDown
key Home
key Escape
show variable market
click 40 26
click 70 106
show variable market
key Space
key ArrowDown
key Enter
show variable market
key Home
key Enter
show variable market",
        &["--size", "430x300"],
    );
    let values: Vec<_> = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|vars| vars.get("market").expect("market").clone())
        .collect();
    assert_eq!(
        serde_json::json!(values),
        serde_json::json!(["Pacific", "Atlantic", "Central", null]),
        "{trace:?}"
    );
}

#[test]
fn dropdown_pages_stop_at_the_last_enabled_choice() {
    let trace = replay_at(
        "IMPORT MODULE avenger.controls.dropdown;
         DECLARE n INT64 DEFAULT 2 WITH STREAM;
         FROM UNNEST([1,2,3,4,5]) AS v
         |> AGGREGATE dropdown(n, &n, v, option_disabled => v IN (1,5)) AS chart",
        "key Tab\nkey Enter\nkey PageDown\nkey Enter\nshow variable n\nkey Enter\nkey PageUp\nkey Enter\nshow variable n",
        &["--size", "430x340"],
    );
    let values: Vec<_> = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|v| &v["n"])
        .collect();
    assert_eq!(serde_json::json!(values), serde_json::json!([4, 2]));
}

#[test]
fn dropdown_navigates_grouped_labels_and_skips_disabled_rows() {
    let trace = replay_at(
        include_str!("../../../examples/dropdown/destinations.av.sql"),
        "key Tab
key ArrowDown
key ArrowDown
key Enter
show variable airport
key b
key Enter
show variable airport",
        &["--size", "430x340"],
    );
    let values: Vec<_> = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .map(|vars| vars.get("airport").expect("airport").clone())
        .collect();
    assert_eq!(
        serde_json::json!(values),
        serde_json::json!([4, 1]),
        "{trace:?}"
    );
}

#[test]
fn dropdown_long_labels_fit_the_same_trigger_and_empty_lists_skip_focus() {
    let dir = project();
    let shot = |name: &str| dir.path().join(name);
    let sql="IMPORT MODULE avenger.controls.dropdown;
        DECLARE empty STRING WITH STREAM;
        DECLARE picked STRING WITH STREAM;
        FROM one_row |> SELECT layout(
          dropdown(empty,&empty,domain=>ARRAY<STRING>[],id=>'empty'),
          dropdown(picked,&picked,domain=>['A very long option that cannot possibly fit in one field without truncation'],id=>'field'),
          flex_direction=>'column',align_items=>'start',gap=>8
        ) AS chart";
    let trace = replay_at(
        sql,
        &format!(
            "shot {}\nkey Tab\nkey Enter\nkey Enter\nshow variable picked\nshot {}",
            shot("before.png").display(),
            shot("after.png").display()
        ),
        &["--size", "380x180"],
    );
    let picked = trace
        .iter()
        .find_map(|r| r["variables"]["picked"].as_str())
        .unwrap();
    assert!(picked.ends_with("truncation"));
    for file in ["before.png", "after.png"] {
        let pixels = image::open(shot(file)).unwrap().to_rgb8();
        assert!(
            !pixels
                .enumerate_pixels()
                .any(|(x, _, p)| x > 200 && p[0] < 245),
            "{file}"
        );
    }
}

#[test]
fn dropdown_preview_and_selection_keep_the_same_painted_row_bounds() {
    let dir = project();
    fs::write(
        dir.path().join("field.av.sql"),
        include_str!("../../../examples/dropdown/destinations.av.sql"),
    )
    .unwrap();
    fs::write(
        dir.path().join("steps.txt"),
        "key Tab
key ArrowDown
shot selected.png
key ArrowUp
shot cursor.png
move 80 157
shot hover.png
key Enter
key ArrowDown
shot changed.png",
    )
    .unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args(["field.av.sql", "--size", "410x340", "--script", "steps.txt"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Sample a vertical strip beyond the text. Move the cursor from New York
    // to Boston, hover New York and then commit Boston and reopen the list.
    let span = |file: &str, y: u32| {
        let image = image::open(dir.path().join(file)).unwrap().to_rgb8();
        let painted = |y| image.get_pixel(145, y)[0] < 254;
        let top = (y - 16..=y)
            .rev()
            .take_while(|&v| painted(v))
            .last()
            .unwrap();
        let bottom = (y..y + 16).take_while(|&v| painted(v)).last().unwrap();
        (top, bottom)
    };
    let ny = span("selected.png", 157);
    assert_eq!(ny, span("cursor.png", 157));
    assert_eq!(ny, span("hover.png", 157));
    let boston = span("changed.png", 132);
    assert_eq!(ny.1 - ny.0, boston.1 - boston.0);
}

#[test]
fn color_picker_previews_edits_until_confirmation_and_preserves_equivalent_colors() {
    let trace = replay_at(
        r#"IMPORT MODULE avenger.controls.color_picker;
        DECLARE ink STRING DEFAULT 'red' WITH STREAM;
        FROM one_row |> SELECT color_picker(ink, &ink, palette => ['red', '#F00', 'blue'],
            alpha => TRUE, clear_label => 'Automatic', id => 'pick') AS chart;"#,
        r#"key Tab
key Enter
key Enter
show variables
key Enter
key ArrowRight
show variables
key Escape
show variables
key Enter
key Tab
key Tab
key Tab
key Tab
type "f000"
key Enter
show variables
key Enter
key Tab
key Tab
key Tab
key Tab
type "xy"
key Enter
show variables
key Tab
key Enter
show variables
key Tab
key Tab
key Enter
show variables"#,
        &["--size", "440x480"],
    );
    let vars: Vec<_> = trace.iter().filter_map(|r| r.get("variables")).collect();
    assert_eq!(vars[0]["ink"], "red");
    assert_eq!(
        vars[0]["pick.colors"],
        serde_json::json!(["#ff0000", "#0000ff"])
    );
    assert_eq!(vars[1]["pick.draft"]["paint"], "#0000ff");
    assert_eq!(vars[1]["ink"], "red");
    assert!(vars[2]["pick.draft"].is_null());
    assert_eq!(vars[2]["ink"], "red");
    assert_eq!(vars[3]["ink"], "#ff000000");
    assert_eq!(vars[4]["pick.draft"]["line"], "xy");
    assert_eq!(vars[4]["pick.draft"]["valid"], false);
    assert_eq!(vars[5]["ink"], "#ff000000");
    assert!(vars[5]["pick.draft"]["paint"].is_null());
    assert!(vars[6]["ink"].is_null());
    assert!(vars[6]["pick.draft"].is_null());
}

#[test]
fn color_picker_drag_supersedes_the_last_swatch_and_apply_keeps_opacity() {
    let trace = replay_at(
        r#"IMPORT MODULE avenger.controls.color_picker;
        DECLARE ink STRING DEFAULT '#356ad4' WITH STREAM;
        FROM one_row |> SELECT color_picker(ink, &ink, alpha => TRUE, id => 'pick') AS chart;"#,
        r#"key Tab
key Enter
click 32 90
show variables
move 60 170
down
move 145 206 over 4f
up
show variables
click 115 315
show variables
click 225 389
show variables"#,
        &["--size", "440x480"],
    );
    let vars: Vec<_> = trace.iter().filter_map(|r| r.get("variables")).collect();
    assert_eq!(vars[0]["pick.draft"]["paint"], "#1e293b");
    assert_ne!(
        vars[1]["pick.draft"]["paint"],
        vars[0]["pick.draft"]["paint"]
    );
    assert!(vars[1]["pick.draft"]["drag"].is_null());
    assert_eq!(vars[2]["ink"], "#356ad4");
    let paint = vars[2]["pick.draft"]["paint"].as_str().unwrap();
    assert_eq!(paint.len(), 9);
    assert_eq!(&paint[..7], vars[1]["pick.draft"]["paint"]);
    assert_eq!(vars[3]["ink"], paint);
}

#[test]
fn color_picker_uses_compact_rails_in_a_short_host() {
    let trace = replay_at(
        r#"IMPORT MODULE avenger.controls.color_picker;
        DECLARE ink STRING WITH STREAM;
        FROM one_row |> SELECT color_picker(ink, &ink, palette => [], id => 'pick') AS chart;"#,
        r#"key Tab
key Enter
show variables
key Home
key Tab
key End
key Enter
show variables
show events"#,
        &["--size", "262x64"],
    );
    let vars: Vec<_> = trace.iter().filter_map(|r| r.get("variables")).collect();
    assert!(vars[0]["ink"].is_null());
    assert_eq!(vars[0]["pick.draft"]["line"], "");
    assert_eq!(vars[1]["ink"], "#ffffff");
    let events = trace.iter().find_map(|r| r["events"].as_array()).unwrap();
    assert!(events.iter().any(|e| e["mark"] == "pick.saturation"));
    assert!(events.iter().any(|e| e["mark"] == "pick.brightness"));
}

#[test]
fn color_picker_palette_only_browses_without_committing_until_space() {
    let trace = replay_at(
        include_str!("../../../examples/color-picker/brand.av.sql"),
        "key Tab\nkey Enter\nkey ArrowRight\nshow variables\nkey Space\nshow variables",
        &["--size", "360x240"],
    );
    let vars: Vec<_> = trace.iter().filter_map(|r| r.get("variables")).collect();
    assert_eq!(vars[0]["brand"], "teal");
    assert_eq!(vars[0]["brand_color.draft"]["idx"], 2);
    assert_eq!(vars[1]["brand"], "#0284c7");
    assert!(vars[1]["brand_color.draft"].is_null());
}

#[test]
fn color_field_and_palette_each_have_one_independent_keyboard_stop() {
    let trace = replay_at(
        include_str!("../../../examples/popups/color-field.av.sql"),
        r#"key Tab
key ArrowRight
key ArrowUp
key Tab
key ArrowRight
key ArrowDown
show variables
move 30 115
down
move 220 175 over 5f
up
show variables"#,
        &["--size", "320x300"],
    );
    let vars: Vec<_> = trace.iter().filter_map(|r| r.get("variables")).collect();
    assert_eq!(vars[0]["hue"], 60);
    assert_eq!(vars[0]["saturation"], 61);
    assert_eq!(vars[0]["brightness"], 79);
    assert_eq!(vars[1]["hue"], 60);
    assert!(vars[1]["saturation"].as_i64().unwrap() > 80);
    assert!(vars[1]["brightness"].as_i64().unwrap() < 40);
    assert_eq!(vars[1]["plane.dragging"], false);
}

#[test]
fn controlled_text_keeps_the_caret_until_an_explicit_reset() {
    let trace = replay(
        include_str!("../../../examples/popups/reset.av.sql"),
        r#"key Tab
type "aBc"
key ArrowLeft
type "x"
show variables
key Tab
key Enter
show variables"#,
    );
    let drafts: Vec<_> = trace
        .iter()
        .filter_map(|row| row["variables"]["draft"].as_str())
        .collect();
    assert_eq!(drafts, ["aBxc", "Orders"]);
}

#[test]
fn form_validates_before_dismissing_and_restores_the_trigger() {
    let trace = replay_at(
        include_str!("../../../examples/popups/title.av.sql"),
        r#"key Tab
key Enter
type "New"
show variables
key Enter
show variables
key Enter
type " "
key Tab
key Enter
show variables
key Tab
key Enter
show variables
key Tab
key Enter
show variables
key Enter
type "Discard"
key Escape
key Enter
show variables
show events"#,
        &["--size", "430x330"],
    );
    let vars: Vec<_> = trace.iter().filter_map(|r| r.get("variables")).collect();
    assert_eq!(vars[0]["caption"], "Orders");
    assert_eq!(vars[0]["editor.draft"], "New");
    assert_eq!(vars[1]["caption"], "New");
    assert_eq!(vars[2]["editor.draft"], " ");
    assert!(vars[2]["editor.active"].is_string());
    assert_eq!(vars[3]["editor.draft"], "Orders");
    assert_eq!(vars[3]["caption"], "New");
    assert!(vars[4]["caption"].is_null());
    assert_eq!(vars[5]["editor.draft"], "");
    let events = trace
        .iter()
        .find_map(|row| row["events"].as_array())
        .unwrap();
    assert_eq!(events.iter().filter(|e| e["type"] == "submit").count(), 1);
    assert_eq!(
        events.iter().filter(|e| e["type"] == "popup_close").count(),
        3
    );
}

#[test]
fn popup_settings_edit_and_activate_only_in_the_open_surface() {
    let trace = replay(
        include_str!("../../../examples/popups/settings.av.sql"),
        r#"key Tab
key Enter
key Space
key Tab
type "ABC"
key Tab
key Enter
show variables
key Tab
key Space
key Escape
show variables
show events"#,
    );
    let vars = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .collect::<Vec<_>>();
    assert_eq!(vars[0]["adjustment"], 1);
    let top_level: serde_json::Map<String, Value> = vars[1]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| !k.contains('.'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        Value::Object(top_level),
        serde_json::json!({"labels":true,"prefix":"ABC","adjustment":0,"chart_title":""})
    );
    let actions = trace
        .iter()
        .find_map(|r| r["events"].as_array())
        .unwrap()
        .iter()
        .filter(|row| row["type"] == "activate")
        .map(|row| row["mark"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(actions, ["settings.add.btn", "settings.subtract.btn"]);
}

#[test]
fn scrolling_a_popup_moves_plot_keys_and_inversions_without_clicking_through() {
    let sql="DECLARE hits INT64 DEFAULT 0;
DECLARE picked INT64 DEFAULT 0;
DECLARE last_y FLOAT64 DEFAULT 0.0;
SET picked = IFNULL((FROM STREAM_NEW(avenger.events) |> WHERE event.type='click' AND event.mark_id='front' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT keys.front.i), avenger.previous.picked);
SET last_y = IFNULL((FROM STREAM_NEW(avenger.events) |> WHERE event.type='click' AND event.mark_id='front' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT inverted.front.y), avenger.previous.last_y);
SET hits = avenger.previous.hits + (FROM STREAM_NEW(avenger.events) |> WHERE event.type='click' AND event.mark_id='behind' |> AGGREGATE COUNT(*));
FROM UNNEST([1,2,3]) AS i
|> AGGREGATE layout(
  popup(text_box('Inspect'), mark_canvas_rect(x=>0,y=>(i-1)*80,width=>120,height=>80,fill=>value('#147848'), keys=>['i'],id=>'front',coord=>canvas(view_box=>[120,240])),id=>'menu'),
  mark_canvas_rect(x=>0,y=>(i-1)*80,width=>300,height=>80,fill=>value('#623457'),id=>'behind',coord=>canvas(view_box=>[300,240])),
  flex_direction=>'column',align_items=>'start') AS chart;";
    let trace = replay_at(
        sql,
        "click 25 16
move 100 44
down
move 220 88
up
show events
click 100 44
show variables
scroll 100 44 -2
click 100 44
show variables
click 220 88
show variables
click 220 88
show variables",
        &["--size", "350x160"],
    );
    let vars = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .collect::<Vec<_>>();
    let events = trace.iter().find_map(|r| r["events"].as_array()).unwrap();
    let opening = events.iter().find(|e| e["type"] == "popup_open").unwrap();
    let release = events.last().unwrap();
    assert_eq!(release["type"], "mouse_up");
    assert!(opening["popup_session"].is_string());
    assert_eq!(release["popup_session"], opening["popup_session"]);
    assert!(release["mark"].is_null());
    assert_eq!(vars[0]["picked"], 1, "{trace:?}");
    assert_eq!(vars[1]["picked"], 2, "{trace:?}");
    assert_eq!(
        vars[1]["last_y"].as_f64().unwrap() - vars[0]["last_y"].as_f64().unwrap(),
        72.
    );
    assert_eq!(vars[2]["hits"], 0);
    assert_eq!(vars[3]["hits"], 1);
}

#[test]
fn popup_keyboard_scroll_reaches_the_last_button_then_leaves_for_the_next_editor() {
    let trace = replay_at(
        include_str!("../../../examples/popups/settings.av.sql"),
        r#"key Tab
key Enter
key Tab
key Tab
key Tab
key Enter
key Tab
type "After"
show variables"#,
        &["--size", "300x90"],
    );
    let vars = trace.iter().find_map(|r| r.get("variables")).unwrap();
    assert_eq!(vars["adjustment"], -1);
    assert_eq!(vars["chart_title"], "After");
    assert_eq!(vars["prefix"], "");
}

#[test]
fn popup_presses_stay_with_the_original_button_and_opening() {
    let trace = replay_at(
        include_str!("../../../examples/popups/settings.av.sql"),
        r#"click 25 15
click 30 50
click 45 93
type "Hi"
move 50 121
down
move 50 156
up
click 50 121
click 310 210
key Enter
key Escape
show variables
show events"#,
        &["--size", "430x320"],
    );
    let vars = trace.iter().find_map(|r| r.get("variables")).unwrap();
    let top_level: serde_json::Map<String, Value> = vars
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| !k.contains('.'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        Value::Object(top_level),
        serde_json::json!({"labels":true,"prefix":"Hi","adjustment":1,"chart_title":""})
    );
    let events = trace.iter().find_map(|r| r["events"].as_array()).unwrap();
    let sessions = events
        .iter()
        .filter(|e| {
            matches!(
                e["type"].as_str(),
                Some("popup_open" | "activate" | "popup_close")
            )
        })
        .map(|e| e["popup_session"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(sessions.len(), 5, "{trace:?}");
    assert_ne!(sessions[0], sessions[3]);
    assert_eq!(
        sessions,
        [
            sessions[0],
            sessions[0],
            sessions[0],
            sessions[3],
            sessions[3]
        ]
    );
}

#[test]
fn popup_button_keyboard_activation_supersedes_a_held_press() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.button;
        CREATE STREAM clicks (value BOOL);
        FROM one_row |> SELECT button('Add', &clicks, id => 'add') AS chart",
        "move 10 10\ndown\nkey Enter\nup\nshow events",
    );
    let events = trace.iter().find_map(|r| r["events"].as_array()).unwrap();
    let buttons: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "activate")
        .map(|e| &e["mark"])
        .collect();
    assert_eq!(buttons, ["add.btn"]);
}

#[test]
fn disabled_popup_is_skipped_by_keyboard_and_pointer() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.button;
        CREATE STREAM clicks (value BOOL);
        FROM one_row |> SELECT layout(
      popup(text_box('Off'), button('Hidden', &clicks),disabled=>TRUE),
      button('Next', &clicks, id=>'next')
    ) AS chart",
        "click 18 15\nkey Tab\nkey Enter\nshow events",
    );
    let events = trace.iter().find_map(|r| r["events"].as_array()).unwrap();
    assert!(!events.iter().any(|e| e["type"] == "popup_open"));
    assert!(events
        .iter()
        .any(|e| e["type"] == "activate" && e["mark"] == "next.btn"));
}

#[test]
fn slider_drag_updates_value_with_previous_tick_bounds() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.slider;
         DECLARE n INT64 DEFAULT 10 WITH STREAM;
         FROM one_row |> SELECT slider(n, &n, domain => [0, 20], step => 2) AS chart",
        "move 21 28
down
move 150 28
up
show variable n",
    );
    let n = trace
        .iter()
        .find_map(|r| r.get("variables"))
        .and_then(|v| v.get("n"))
        .expect("slider variable");
    assert_eq!(n, &Value::from(14), "{trace:?}");
}

#[test]
fn checkboxes_cursor_after_upstream_filter_removes_active_item() {
    let trace = replay(
        "IMPORT MODULE avenger.controls.checkboxes;
         DECLARE picked ARRAY<STRING> DEFAULT [] WITH STREAM;
         DECLARE narrow BOOL DEFAULT FALSE;
         SET narrow = IF(
           (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'key_press' AND event.key = 'f' |> AGGREGATE COUNT(*)) > 0,
           TRUE,
           avenger.previous.narrow
         );
         FROM UNNEST(['alpha', 'beta', 'gamma']) AS item
         |> WHERE NOT narrow OR item != 'gamma'
         |> AGGREGATE checkboxes(picked, &picked, col => item, title => '') AS chart",
        "key Tab
key ArrowLeft
show variables
key f
key Space
show variables",
    );
    let states = trace
        .iter()
        .filter_map(|r| r.get("variables"))
        .collect::<Vec<_>>();
    assert_eq!(states.len(), 2, "{trace:?}");
    let after = states[1]["picked"].as_array().expect("picked array");
    // After 'gamma' is filtered out, cursor resets to index 0 ('alpha'), so Space toggles 'alpha'.
    assert_eq!(after, &["alpha"], "{after:?}");
}

#[test]
fn viewport_zero_flash_mount_and_zero_lag_resize() {
    let dir = project();
    let target = dir.path().join("vp.av.sql");
    fs::write(
        &target,
        "DECLARE w FLOAT64;
         DECLARE h FLOAT64;
         SET w = IFNULL((
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'viewport' AND size.frame.width IS NOT NULL
           |> ORDER BY seq DESC |> LIMIT 1
           |> SELECT size.frame.width
         ), avenger.previous.w);
         SET h = IFNULL((
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'viewport' AND size.frame.height IS NOT NULL
           |> ORDER BY seq DESC |> LIMIT 1
           |> SELECT size.frame.height
         ), avenger.previous.h);
         FROM one_row |> SELECT layout(
           text_box(IF(w IS NULL, 'placeholder', CONCAT(CAST(CAST(ROUND(w) AS INT64) AS STRING), 'x', CAST(CAST(ROUND(h) AS INT64) AS STRING)))),
           id => 'frame'
         ) AS chart",
    )
    .unwrap();
    let script = dir.path().join("steps.txt");
    let shot = dir.path().join("frame0.svg");
    fs::write(
        &script,
        format!(
            "show variable w
show variable h
shot {}
resize 500 300
show variable w
show variable h",
            shot.display()
        ),
    )
    .unwrap();
    let out = interact()
        .arg(&target)
        .args(["--json", "--size", "320x240", "--script"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = json_lines(&String::from_utf8(out.stdout).unwrap()).collect();
    assert_eq!(lines[0]["variables"]["w"], Value::from(310.0), "{lines:?}");
    assert!(
        lines[1]["variables"]["h"].as_f64().unwrap() > 0.0,
        "{lines:?}"
    );
    let svg = fs::read_to_string(&shot).unwrap();
    assert!(
        !svg.contains("placeholder"),
        "frame 0 flashed placeholder: {svg}"
    );
    let w_after = lines[3]["variables"]["w"].as_f64().unwrap();
    assert!(
        (w_after - 490.0).abs() < 1.0,
        "expected 490 after resize, got {w_after}: {lines:?}"
    );
}

#[test]
fn viewport_plot_area_and_domain_pair_after_navigate() {
    let dir = project();
    let target = dir.path().join("plot_vp.av.sql");
    fs::write(
        &target,
        "IMPORT MODULE avenger.tools.navigate;
         DECLARE pw FLOAT64;
         DECLARE dx_low FLOAT64;
         SET pw = IFNULL((
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'viewport' AND size.dots.plot_area.width IS NOT NULL
           |> ORDER BY seq DESC |> LIMIT 1
           |> SELECT size.dots.plot_area.width
         ), avenger.previous.pw);
         SET dx_low = IFNULL((
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'viewport' AND domain.dots.x IS NOT NULL
           |> ORDER BY seq DESC |> LIMIT 1
           |> SELECT domain.dots.x[1]
         ), avenger.previous.dx_low);
         FROM UNNEST([1.0, 2.0, 5.0, 10.0]) AS x
         |> AGGREGATE mark_symbol(x => x, y => x, id => 'dots', tools => [navigate()]) AS chart",
    )
    .unwrap();
    let script = dir.path().join("steps.txt");
    fs::write(
        &script,
        "show variable pw
show variable dx_low
scroll 220 150 4
show variable pw
show variable dx_low",
    )
    .unwrap();
    let out = interact()
        .arg(&target)
        .args(["--json", "--size", "400x300", "--script"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = json_lines(&String::from_utf8(out.stdout).unwrap()).collect();
    let pw0 = lines[0]["variables"]["pw"].as_f64().unwrap();
    let dx0 = lines[1]["variables"]["dx_low"].as_f64().unwrap();
    assert!(pw0 > 0.0 && pw0 < 400.0, "got pw0={pw0}");
    let pw1 = lines[2]["variables"]["pw"].as_f64().unwrap();
    let dx1 = lines[3]["variables"]["dx_low"].as_f64().unwrap();
    assert!(pw1 > 0.0 && pw1 < 400.0, "got pw1={pw1}");
    assert!(
        (dx1 - dx0).abs() > 1e-6,
        "domain should update after wheel zoom: {dx0} -> {dx1}"
    );
}

#[test]
fn viewport_oscillation_warns_after_max_settle_passes() {
    let dir = project();
    let target = dir.path().join("osc.av.sql");
    fs::write(
        &target,
        "DECLARE toggle BOOL DEFAULT FALSE;
         SET toggle = IFNULL((
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'viewport' AND size.osc.height IS NOT NULL
           |> ORDER BY seq DESC |> LIMIT 1
           |> SELECT size.osc.height < 25.0
         ), avenger.previous.toggle);
         FROM UNNEST([1, 2, 3, 4]) AS i
         |> WHERE toggle OR i = 1
         |> AGGREGATE layout(
              layout_agg(text_box('line'), flex_direction => 'column', id => 'osc'),
              flex_direction => 'column'
            ) AS chart",
    )
    .unwrap();
    let script = dir.path().join("steps.txt");
    fs::write(&script, "show charts").unwrap();
    let out = interact()
        .arg(&target)
        .args(["--json", "--size", "300x300", "--script"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("viewport layout did not settle after 2 passes for: osc"),
        "expected oscillation warning, got stdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn mark_datashade_interact_scroll_throttle_and_settle() {
    let dir = project();
    let target = dir.path().join("ds.av.sql");
    fs::write(
        &target,
        "IMPORT MODULE avenger.raster.mark_datashade;
         IMPORT MODULE avenger.tools.navigate;
         FROM UNNEST([
           STRUCT(0.0 AS x, 0.0 AS y),
           STRUCT(25.0 AS x, 50.0 AS y),
           STRUCT(50.0 AS x, 25.0 AS y),
           STRUCT(75.0 AS x, 75.0 AS y),
           STRUCT(100.0 AS x, 100.0 AS y)
         ])
         |> AGGREGATE mark_datashade(
              x => x, y => y, scatter_threshold => 0, tools => [navigate()]
            ) AS chart",
    )
    .unwrap();
    let script = dir.path().join("steps.txt");
    fs::write(
        &script,
        "show events
scroll 200 150 4
show events
wait 150ms
show events
move 200 150
down
move 280 150
up
show events",
    )
    .unwrap();
    let out = interact()
        .arg(&target)
        .args(["--json", "--size", "400x300", "--script"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = json_lines(&String::from_utf8(out.stdout).unwrap()).collect();
    let vp_settled = |line: &Value| -> Vec<bool> {
        line["events"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["type"] == "viewport")
            .map(|e| e["settled"].as_bool().unwrap_or(false))
            .collect()
    };
    // Initial mount emits settled=true.
    let mount = vp_settled(&lines[0]);
    assert!(mount.contains(&true), "mount events: {}", lines[0]);
    // Unsettled scroll emits settled=false.
    let scroll_ev = vp_settled(&lines[1]);
    assert!(scroll_ev.contains(&false), "scroll events: {}", lines[1]);
    // After 150ms WheelStop, emits settled=true.
    let settle_ev = vp_settled(&lines[2]);
    assert!(settle_ev.contains(&true), "settle events: {}", lines[2]);
    // Drag pan emits settled=true upon release (and settled=false during drag).
    let drag_ev = vp_settled(&lines[3]);
    assert!(
        drag_ev.contains(&false) && drag_ev.contains(&true),
        "drag events: {}",
        lines[3]
    );
}

#[test]
fn component_tooltip_sparkline_replays_atlas_cedar_blank_leave() {
    let dir = project();
    let target = dir.path().join("tooltip.av.sql");
    fs::write(
        &target,
        "IMPORT MODULE avenger.tools;
CREATE COMPONENT product_details(p STRING NOT AGGREGATE)
BEGIN
    FROM UNNEST([
        STRUCT('Atlas' AS product, 1.0 AS day, 10.0 AS val),
        STRUCT('Atlas' AS product, 2.0 AS day, 40.0 AS val),
        STRUCT('Cedar' AS product, 1.0 AS day, 30.0 AS val),
        STRUCT('Cedar' AS product, 2.0 AS day, 15.0 AS val)
    ]) AS h
    |> WHERE h.product = p
    |> AGGREGATE mark_line(x => h.day, y => h.val, width => 120, height => 60) AS chart;
END;
FROM UNNEST([
    STRUCT('Atlas' AS product, 10.0 AS x, 50.0 AS y),
    STRUCT('Cedar' AS product, 90.0 AS x, 50.0 AS y)
]) AS d
|> AGGREGATE mark_symbol(
    x => d.x,
    y => d.y,
    size => 250,
    tools => [tools.tooltip(nearest => TRUE, max_radius => 60, content => hit -> product_details(hit.data.product))],
) AS chart;",
    )
    .unwrap();
    let out_dir = dir.path().join("shots");
    fs::create_dir_all(&out_dir).unwrap();
    let script = dir.path().join("steps.txt");
    fs::write(
        &script,
        format!(
            "move 75 34
shot {}
move 355 34
shot {}
move 200 200
shot {}
leave
shot {}",
            out_dir.join("atlas.svg").display(),
            out_dir.join("cedar.svg").display(),
            out_dir.join("blank.svg").display(),
            out_dir.join("leave.svg").display(),
        ),
    )
    .unwrap();
    let out = interact()
        .arg(&target)
        .args(["--size", "400x300", "--script"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let atlas = fs::read_to_string(out_dir.join("atlas.svg")).unwrap();
    let cedar = fs::read_to_string(out_dir.join("cedar.svg")).unwrap();
    let blank = fs::read_to_string(out_dir.join("blank.svg")).unwrap();
    let leave = fs::read_to_string(out_dir.join("leave.svg")).unwrap();
    assert!(atlas.contains("<svg"), "expected valid atlas svg");
    assert!(cedar.contains("<svg"), "expected valid cedar svg");
    assert!(blank.contains("<svg"), "expected valid blank svg");
    assert_ne!(atlas, blank, "atlas hover should render tooltip sparkline");
    assert_ne!(cedar, blank, "cedar hover should render tooltip sparkline");
    assert_ne!(
        atlas, cedar,
        "cedar tooltip should differ from atlas tooltip"
    );
    assert_eq!(blank, leave, "leave should stay cleared like blank");
}
