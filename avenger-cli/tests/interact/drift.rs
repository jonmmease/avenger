use super::{interact, json_lines, project};
use serde_json::{json, Value};
use std::fs;

const GAME: &str = include_str!("../../../examples/drift/game.av.sql");

fn play(sql: &str, fps: u32, keys: &str) -> Vec<Value> {
    let dir = project();
    fs::write(dir.path().join("game.av.sql"), sql).unwrap();
    fs::create_dir(dir.path().join("styles")).unwrap();
    fs::write(
        dir.path().join("styles/main.css"),
        include_str!("../../../examples/drift/styles/main.css"),
    )
    .unwrap();
    fs::write(dir.path().join("play.txt"), format!("key Tab\n{keys}")).unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args([
            "game.av.sql",
            "--json",
            "--size",
            "840x600",
            "--fps",
            &fps.to_string(),
            "--script",
            "play.txt",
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
        .filter(|r| r["kind"] == "report")
        .map(|r| r["rows"][0].clone())
        .collect()
}

#[test]
fn thrust_and_coast_use_elapsed_time_even_while_turning() {
    // Put the rocks off the flight path.
    assert!(GAME.contains("FROM launch"));
    let sql = GAME.replace(
        "FROM launch",
        "FROM launch |> SELECT id,tier,40.0 AS x,y,0.0 AS vx,vy,angle,spin",
    );
    for fps in [30, 60, 120] {
        let rows = play(
            &sql,
            fps,
            &format!(
                "key Enter
keydown ArrowUp
wait {n}f
show query FROM ship |> SELECT y,vy
keyup ArrowUp; keydown ArrowRight
wait {n}f
show query FROM ship |> SELECT y,vy,heading
keydown ArrowLeft; keydown ArrowUp
show query FROM ship |> SELECT heading,vy
key Tab
wait 1s
show query FROM ship |> SELECT age,y
keydown Tab
show query FROM ship |> SELECT age,y,thrust
wait 1f
show query FROM ship |> SELECT age",
                n = fps - 1
            ),
        );
        assert!((rows[0]["y"].as_f64().unwrap() - 200.).abs() < 0.001);
        assert!((rows[0]["vy"].as_f64().unwrap() + 200.).abs() < 0.001);
        assert_eq!(rows[1]["vy"], rows[0]["vy"]);
        let y = rows[1]["y"].as_f64().unwrap();
        assert!((0.0..600.0).contains(&y) && y.min(600. - y) < 0.001);
        assert!((rows[1]["heading"].as_f64().unwrap() - 120_f64.to_radians()).abs() < 0.001);
        assert_eq!(rows[1]["heading"], rows[2]["heading"]);
        assert!(rows[2]["vy"].as_f64().unwrap() > -200.);
        assert_eq!(rows[3]["age"], rows[4]["age"]);
        assert_eq!(rows[3]["y"], rows[4]["y"]);
        assert_eq!(rows[4]["thrust"], false);
        let dt = rows[5]["age"].as_f64().unwrap() - rows[4]["age"].as_f64().unwrap();
        assert!((dt - 1. / f64::from(fps)).abs() < 0.000002);
    }
}

#[test]
fn launching_with_a_shot_and_a_short_tap_keeps_both() {
    let rows = play(
        GAME,
        60,
        "key Tab
key Enter
show query FROM ship |> AGGREGATE count(*) AS rounds
click 410 280
keydown Enter; keydown Space; keyup Space; keydown ArrowUp; keyup ArrowUp
show query FROM pulses |> AGGREGATE count(*) AS shots
keyup Enter
wait 2f
show query FROM ship |> SELECT vy,thrust",
    );
    assert_eq!(rows[0]["rounds"], 0);
    assert_eq!(rows[1]["shots"], 1);
    assert_eq!(rows[2]["thrust"], false);
    assert!((rows[2]["vy"].as_f64().unwrap() + 200. / 60.).abs() < 0.001);
}

#[test]
fn fire_button_and_space_share_a_cooldown_and_preserve_thrust() {
    let rows = play(
        GAME,
        60,
        "key Enter
keydown ArrowUp
click 798 572
key Space
show query FROM pulses |> AGGREGATE count(*) AS n, min(vy) AS vy
wait 12f
show query FROM pulses |> AGGREGATE count(*) AS n
wait 5f
show query FROM ship |> SELECT thrust,score
show query FROM rocks |> WHERE tier=2 |> AGGREGATE count(DISTINCT id) AS children
click 770 572
show query FROM pulses |> AGGREGATE count(*) AS n",
    );
    assert_eq!(rows[0]["n"], 1);
    assert!(rows[0]["vy"].as_f64().unwrap() < -540.);
    assert_eq!(rows[1]["n"], 1);
    assert_eq!(rows[2], json!({"thrust":true,"score":10}));
    assert_eq!(rows[3]["children"], 2);
    assert_eq!(rows[4]["n"], 1);
}

// Seed just the first frame. Use the real schedule for contacts, scoring and the next wave.
fn encounter(rocks: &str, pulses: &str) -> String {
    assert!(GAME.contains("FROM launch"));
    let mut sql = GAME.replace(
        "FROM launch",
        "FROM launch |> WHERE (FROM ship |> SELECT wave)>1",
    );
    for (name, rows) in [("rocks", rocks), ("pulses", pulses)] {
        let start = sql.find(&format!("CREATE TABLE {name} (")).unwrap();
        let end = start + sql[start..].find(");").unwrap();
        let seed = format!(
            "|> UNION ALL (
          FROM ship |> WHERE new_wave AND wave=1
          |> CROSS JOIN UNNEST([{rows}]) AS item |> SELECT item.*
        )"
        );
        sql.insert_str(end, &seed);
    }
    sql
}

#[test]
fn pulses_cross_the_seam_before_expiry_and_score_each_rock_once() {
    // At 15 Hz each pulse travels 36 units. Both endpoints miss the small rock.
    let sql = encounter(
        "STRUCT(1 AS id,1 AS tier,0.0 AS x,0.0 AS y,
            0.0 AS vx,0.0 AS vy,0.0 AS angle,0.0 AS spin)",
        "STRUCT(11 AS id,942.0 AS x,0.0 AS y,540.0 AS vx,0.0 AS vy,0.01 AS ttl),
            (12,0.0,582.0,0.0,540.0,0.01)",
    );
    let rows = play(
        &sql,
        15,
        "keydown Enter
show query FROM sprites |> WHERE shape=1 |> AGGREGATE count(*) AS copies
keyup Enter
show query FROM ship |> SELECT score,wave,(FROM rocks |> AGGREGATE count(*)) AS rocks
show query FROM pulses |> AGGREGATE count(*) AS pulses",
    );
    assert_eq!(rows[0]["copies"], 4);
    assert_eq!(rows[1], json!({"score":50,"wave":2,"rocks":5}));
    assert_eq!(rows[2]["pulses"], 0);
}

#[test]
fn a_pulse_wins_a_tie_but_a_later_hit_cannot_undo_a_crash() {
    // Pulse 9 hits at time zero, 10 arrives too late and 11 expires just short.
    let sql = encounter(
        "STRUCT(1 AS id,1 AS tier,480.0 AS x,275.0 AS y,
            0.0 AS vx,0.0 AS vy,0.0 AS angle,0.0 AS spin),
            (11,1,480.0,330.0,0.0,-150.0,0.0,0.0)",
        "STRUCT(9 AS id,480.0 AS x,278.0 AS y,0.0 AS vx,-540.0 AS vy,1.0 AS ttl),
            (10,480.0,370.0,0.0,-540.0,1.0),
            (11,480.0,350.0,0.0,-540.0,0.004)",
    );
    let rows = play(
        &sql,
        15,
        "key Enter
show query FROM ship |> SELECT alive,score,stop_at,(FROM rocks |> SELECT y) AS rock_y
wait 1s
show query FROM ship |> SELECT alive,score,stop_at,(FROM rocks |> SELECT y) AS rock_y
keydown Enter
show query FROM ship |> SELECT alive,score,age",
    );
    assert_eq!(rows[0]["score"], 50);
    assert_eq!(rows[0]["alive"], false);
    assert!((rows[0]["stop_at"].as_f64().unwrap() - 0.5).abs() < 0.001);
    assert_eq!(rows[0]["rock_y"], 325.);
    assert_eq!(rows[0], rows[1]);
    assert_eq!(rows[2], json!({"alive":true,"score":0,"age":0.0}));
}
