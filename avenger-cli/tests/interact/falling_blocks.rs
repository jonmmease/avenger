use super::{interact, json_lines, project};
use serde_json::{json, Value};
use std::fs;

const GAME: &str = include_str!("../../../examples/falling-blocks/game.av.sql");
const DROP: &str = "keydown ArrowUp; keyup ArrowUp; keydown Space; keyup Space
wait 160ms";

fn play(sql: &str, script: &str, fps: &str) -> Vec<Value> {
    let dir = project();
    fs::write(dir.path().join("game.av.sql"), sql).unwrap();
    fs::create_dir(dir.path().join("styles")).unwrap();
    fs::write(
        dir.path().join("styles/main.css"),
        include_str!("../../../examples/falling-blocks/styles/main.css"),
    )
    .unwrap();
    fs::write(dir.path().join("keys.txt"), format!("key Tab\n{script}")).unwrap();
    let out = interact()
        .current_dir(dir.path())
        .args([
            "game.av.sql",
            "--json",
            "--fps",
            fps,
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
        .filter(|r| r["kind"] == "report")
        .map(|r| r["rows"][0].clone())
        .collect()
}

// Substitute only the starting order and occupied cells. Run the game's own update and drawing.
fn setup(occupied: &str) -> String {
    let board = format!(
        "ARRAY(FROM UNNEST(generate_array(0, 199)) AS pos
        |> EXTEND mod(pos, 10) AS x, div(pos, 10) AS y
        |> WHERE {occupied} |> SELECT AS STRUCT x, y, 'S' AS kind)"
    );
    let bag_expr = "if(fresh, new_bag(), bag)";
    let board_expr = "if(fresh, ARRAY<STRUCT<x INT64, y INT64, kind STRING>>[], board)";
    assert!(GAME.contains(bag_expr) && GAME.contains(board_expr));
    GAME.replace(bag_expr, "if(fresh, ['I','O','T','S','Z','J','L'], bag)")
        .replace(board_expr, &format!("if(fresh, {board}, board)"))
}

#[test]
fn preview_survives_refill_then_a_blocked_spawn_freezes_until_enter() {
    let rows = play(
        GAME,
        "key Enter
wait 80ms
repeat 8
show query FROM round_state |> CROSS JOIN status |> SELECT kind, next_kind AS preview, (FROM falling |> WHERE y BETWEEN 0 AND 19 |> AGGREGATE count(*)) AS visible
key Space
wait 100ms
end
repeat 12
key Space
wait 100ms
end
show query FROM round_state |> SELECT board, playing
wait 900ms
show query FROM round_state |> SELECT board, playing
key Enter
wait 100ms
show query FROM round_state |> SELECT board, playing, score, lines",
        "60",
    );
    assert!(rows[..8].iter().all(|r| r["visible"] == 4));
    let mut kinds: Vec<_> = rows[..7]
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    kinds.sort();
    assert_eq!(kinds, ["I", "J", "L", "O", "S", "T", "Z"]);
    for pair in rows[..8].windows(2) {
        assert_eq!(pair[0]["preview"], pair[1]["kind"]);
    }
    assert_eq!(rows[8]["playing"], false);
    assert_eq!(rows[8], rows[9]);
    assert_eq!(
        rows[10],
        json!({"board":[], "playing":true, "score":0, "lines":0})
    );
}

#[test]
fn focus_and_queued_keys_do_not_leak_across_rounds_or_pieces() {
    let rows = play(
        &setup("FALSE"),
        "key Tab
key Enter
show query FROM round_state |> AGGREGATE count(*) AS rounds
click 275 225
keydown Space
key Enter
wait 80ms
keydown Space
key ArrowUp
key ArrowDown
wait 170ms
show query FROM round_state |> SELECT rotation, oy, board
keyup Space
keydown Space; keyup Space; keydown ArrowLeft; keyup ArrowLeft
wait 180ms
show query FROM round_state |> SELECT kind, ox",
        "60",
    );
    assert_eq!(rows[0]["rounds"], 0);
    assert_eq!(rows[1], json!({"rotation":1,"oy":0,"board":[]}));
    assert_eq!(rows[2], json!({"kind":"O","ox":4}));
}

#[test]
fn moving_off_a_ledge_cancels_the_lock_deadline() {
    let rows = play(
        &setup("x = 3 AND y = 1"),
        "key Enter
wait 100ms
show query FROM round_state |> SELECT lock_at IS NOT NULL AS resting
key ArrowRight
wait 800ms
show query FROM round_state |> SELECT kind, ox, oy, lock_at",
        "60",
    );
    assert_eq!(rows[0]["resting"], true);
    assert_eq!(rows[1], json!({"kind":"I","ox":4,"oy":0,"lock_at":null}));
}

#[test]
fn a_vertical_bar_clears_rows_together_and_keeps_gaps() {
    for (count, score) in [(1, 100), (2, 300), (3, 600), (4, 1000)] {
        let cells = if count == 2 {
            "(y IN (16,18) AND x != 5) OR (x = 1 AND y IN (14,17,19))".to_string()
        } else {
            format!("y >= {} AND x != 5", 20 - count)
        };
        let script = format!(
            "key Enter
wait 80ms
{DROP}
show query FROM round_state |> SELECT score, lines, board, kind"
        );
        let rows = play(&setup(&cells), &script, "60");
        let r = &rows[0];
        assert_eq!(r["kind"], "O");
        assert_eq!(r["score"], score);
        assert_eq!(r["lines"], count);
        if count == 2 {
            assert_eq!(
                r["board"],
                json!([
                    {"x":1,"y":16,"kind":"S"},
                    {"x":1,"y":18,"kind":"S"}, {"x":5,"y":18,"kind":"I"},
                    {"x":1,"y":19,"kind":"S"}, {"x":5,"y":19,"kind":"I"}
                ])
            );
        } else {
            assert_eq!(r["board"].as_array().unwrap().len(), 4 - count);
        }
    }
}

#[test]
fn gravity_and_a_drop_onto_a_ledge_agree_at_different_frame_rates() {
    let sql = setup("x = 3 AND y = 8");
    let script = "key Enter
wait 100ms
keydown ArrowLeft
wait 850ms
keyup ArrowLeft
show query FROM round_state |> SELECT ox, oy
key Space
wait 150ms
show query FROM round_state |> SELECT board, kind, score";
    let rows = play(&sql, script, "30");
    assert_eq!(rows, play(&sql, script, "120"));
    assert_eq!(rows[0], json!({"ox":2,"oy":0}));
    assert_eq!(rows[1]["kind"], "O");
    assert_eq!(rows[1]["score"], 0);
    assert_eq!(
        rows[1]["board"],
        json!([
            {"x":2,"y":7,"kind":"I"}, {"x":3,"y":7,"kind":"I"},
            {"x":4,"y":7,"kind":"I"}, {"x":5,"y":7,"kind":"I"},
            {"x":3,"y":8,"kind":"S"}
        ])
    );
}

#[test]
fn blocked_turn_keeps_the_pose_until_lock_then_checks_spawn() {
    let rows = play(
        &setup("x BETWEEN 4 AND 6 AND y = 1"),
        "key Enter
key ArrowUp
wait 140ms
show query FROM round_state |> SELECT rotation, ox, playing
wait 240ms
show query FROM round_state |> SELECT playing, array_length(board) AS tiles",
        "60",
    );
    assert_eq!(rows[0], json!({"rotation":0,"ox":3,"playing":true}));
    assert_eq!(rows[1], json!({"playing":false,"tiles":7}));
}

#[test]
fn a_clear_can_rescue_a_tile_above_the_board_before_the_spawn_check() {
    // The vertical I locks in column 6, from row -1 to row 2. The O enters in columns 4 and 5.
    let script = format!(
        "key Enter
key ArrowRight
wait 90ms
{DROP}
show query FROM round_state |> SELECT playing, lines, kind
show query FROM settled |> AGGREGATE min(y) AS top_row"
    );
    let lost = play(&setup("x = 6 AND y = 3"), &script, "60");
    assert_eq!(lost[0]["playing"], false);
    assert_eq!(lost[1]["top_row"], -1);
    let saved = play(
        &setup("(x = 6 AND y = 3) OR (x != 6 AND y = 2)"),
        &script,
        "60",
    );
    assert_eq!(saved[0], json!({"playing":true,"lines":1,"kind":"O"}));
    assert_eq!(saved[1]["top_row"], 0);
}
