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

const SIMPLE: &str = "DECLARE brush SELECTION;
DECLARE offset_x INT64 DEFAULT 17;
DECLARE unused STRING DEFAULT 'still visible';
FROM UNNEST([1, 2, 3]) AS n
|> AGGREGATE mark_symbol(x => n + offset_x, y => n, id => 'dots') AS chart";

#[test]
fn annotation_matches_the_example_and_draws_an_svg() {
    // Use the actual tool and chart with an inline pixel so no network is needed.
    let document = include_str!("../../examples/quarto-events/reports/events.av.qmd");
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
down 120 80
move 300 200
up 300 200
log off
show variable regions
show query FROM avenger.events |> AGGREGATE COUNT(*) AS n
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
        include_str!("interact.expected")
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
fn the_bird_table_and_event_log_are_live_and_repeatable() {
    let dir = tempdir().unwrap();
    let script = dir.path().join("steps.txt");
    fs::write(&script,"key Space\nwait 50ms\nshow variable phase\nshow query FROM bird |> SELECT foot, head\nshow query FROM avenger.events |> AGGREGATE COUNT(*) AS n\nshow query FROM pipes |> ORDER BY edge").unwrap();
    let run = || {
        let out = interact()
            .args([
                "../examples/quarto-events/reports/events.av.qmd:826",
                "--seed",
                "7",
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
        String::from_utf8(out.stdout).unwrap()
    };
    let first = run();
    assert!(
        first.contains("phase = 'playing'") && first.contains("foot") && first.contains("middle"),
        "{first}"
    );
    assert_eq!(first, run());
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
        "down 80 50
move 210 160 over 1s
up 210 160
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
    let replies = lines
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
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
        "wait 30f",
        "click 120 80 +shift",
        "show query FROM avenger.events |> ORDER BY seq |> LIMIT 25 OFFSET 25",
        "truncated",
        "total_rows",
    ] {
        assert!(long.contains(example), "missing {example} in --help");
    }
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
move 20 15 over 7f
scroll 20 15 1 over 3f
show charts",
    )
    .unwrap();
    let out = interact()
        .arg(target)
        .arg("--script")
        .arg(script)
        .args(["--fps", "60", "--video-fps", "24", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reports = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), 4); // Three reports and the final status.
    for (report, tick) in reports.iter().zip([1, 31, 41]) {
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
    let replies = run(&["--json"])
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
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
