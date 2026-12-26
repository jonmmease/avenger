-- Blocks: Guideline Tetris in pure Avenger SQL (MVI + Bevy-ECS + Streams).
-- Controls: Left/Right move (hold for DAS/ARR), Down soft drop, Space hard drop,
--           Up/X rotate CW, Z rotate CCW, C/Tab hold, P pause, Enter/R start/restart.
--
-- Architecture (MVI + Bevy-ECS + Streams):
--   1. Types (`ActivePiece.*` expansion!), constants & static Guideline tables
--   2. Time & MVI intents (`tick`, `intents` -> frame-coalesced `STREAM_REDUCE` `controls`, `das`)
--   3. Active-piece pipeline, line-clear detection & writable FX streams
--   4. Game state reducer (`game`)
--   5. Entity systems (`board`, `queue`, `particles`, `callouts`)
--   6. Pure focusable view component (`stage`) using `fx.render_*` and `ui.render_overlay`

IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;
IMPORT MODULE fx;
IMPORT MODULE ui;

-- ============================================================================
-- 1. Types, Constants & Static World Config
-- ============================================================================

CREATE TYPE BlocksPhase AS 'ready' | 'playing' | 'paused' | 'over';
CREATE TYPE PieceKind AS 'I' | 'O' | 'T' | 'S' | 'Z' | 'J' | 'L';

CREATE TYPE Controls AS STRUCT<left_held BOOL, right_held BOOL, down_held BOOL, left_press BOOL, right_press BOOL, down_press BOOL, rot_cw BOOL, rot_ccw BOOL, hard_drop BOOL, hold_press BOOL, pause_press BOOL, start_press BOOL, click_start BOOL,>;

CREATE TYPE DasState AS STRUCT<dir INT64, timer FLOAT64, repeating BOOL, step_x INT64>;

-- Composed active-piece pipeline structs via `ActivePiece.*` expansion (eliminates 28 repeated fields).
CREATE TYPE ActivePiece AS STRUCT<kind PieceKind, rot INT64, pos types.Vec2<INT64>, fall_t FLOAT64, lock_t FLOAT64, lock_resets INT64,>;
CREATE TYPE StepHold AS STRUCT<ActivePiece.*, hold_kind PieceKind, can_hold BOOL, used_queue BOOL>;
CREATE TYPE StepMove AS STRUCT<ActivePiece.*, moved BOOL>;
CREATE TYPE StepRot AS STRUCT<ActivePiece.*, moved BOOL, rotated BOOL>;
CREATE TYPE StepDrop AS STRUCT<ActivePiece.*, lock_now BOOL, soft_rows INT64, hard_rows INT64, rem_drop INT64,>;

CREATE TYPE ClearInfo AS STRUCT<n INT64, mid_row FLOAT64, locked_above_top BOOL>;
CREATE TYPE SpawnInfo AS STRUCT<kind PieceKind, pos types.Vec2<INT64>, topped_out BOOL>;

CREATE TYPE GameState AS STRUCT<types.GameBase<BlocksPhase>.*, level INT64, lines INT64, hold_kind PieceKind, can_hold BOOL, combo INT64, b2b BOOL, clear_flash FLOAT64,>;

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 520.0;
DECLARE grid_cols INT64 DEFAULT 10;
DECLARE grid_rows INT64 DEFAULT 20;
DECLARE cell FLOAT64 DEFAULT 22.0;
DECLARE board_x FLOAT64 DEFAULT 130.0;
DECLARE board_y FLOAT64 DEFAULT 40.0;
DECLARE pcell FLOAT64 DEFAULT 15.0;

DECLARE das_delay FLOAT64 DEFAULT 0.14;
DECLARE arr_rate FLOAT64 DEFAULT 0.04;
DECLARE lock_delay FLOAT64 DEFAULT 0.50;
DECLARE max_lock_resets INT64 DEFAULT 12;

CREATE TABLE palette (
    kind PieceKind,
    fill STRING,
    hi STRING,
    lo STRING,
    cx FLOAT64,
    cy FLOAT64,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                'I' AS kind,
                '#22d3ee' AS fill,
                '#cffafe' AS hi,
                '#0e7490' AS lo,
                2.0 AS cx,
                1.5 AS cy,
            ),
            STRUCT('O', '#facc15', '#fef9c3', '#a16207', 2.0, 1.0),
            STRUCT('T', '#a855f7', '#f3e8ff', '#6b21a8', 1.5, 1.0),
            STRUCT('S', '#4ade80', '#dcfce7', '#15803d', 1.5, 1.0),
            STRUCT('Z', '#f87171', '#fee2e2', '#b91c1c', 1.5, 1.0),
            STRUCT('J', '#60a5fa', '#dbeafe', '#1d4ed8', 1.5, 1.0),
            STRUCT('L', '#fb923c', '#ffedd5', '#c2410c', 1.5, 1.0),
        ],
    ) AS p
    |> SELECT p.kind, p.fill, p.hi, p.lo, p.cx, p.cy
);

CREATE TABLE tetrominoes (kind PieceKind, rot INT64, idx INT64, dx INT64, dy INT64) AS (
    FROM UNNEST(
        [
            STRUCT('I' AS kind, 0 AS rot, 0 AS idx, 0 AS dx, 1 AS dy),
            STRUCT('I', 0, 1, 1, 1),
            STRUCT('I', 0, 2, 2, 1),
            STRUCT('I', 0, 3, 3, 1),
            STRUCT('I', 1, 0, 2, 0),
            STRUCT('I', 1, 1, 2, 1),
            STRUCT('I', 1, 2, 2, 2),
            STRUCT('I', 1, 3, 2, 3),
            STRUCT('I', 2, 0, 0, 2),
            STRUCT('I', 2, 1, 1, 2),
            STRUCT('I', 2, 2, 2, 2),
            STRUCT('I', 2, 3, 3, 2),
            STRUCT('I', 3, 0, 1, 0),
            STRUCT('I', 3, 1, 1, 1),
            STRUCT('I', 3, 2, 1, 2),
            STRUCT('I', 3, 3, 1, 3),
            STRUCT('O', 0, 0, 1, 0),
            STRUCT('O', 0, 1, 2, 0),
            STRUCT('O', 0, 2, 1, 1),
            STRUCT('O', 0, 3, 2, 1),
            STRUCT('O', 1, 0, 1, 0),
            STRUCT('O', 1, 1, 2, 0),
            STRUCT('O', 1, 2, 1, 1),
            STRUCT('O', 1, 3, 2, 1),
            STRUCT('O', 2, 0, 1, 0),
            STRUCT('O', 2, 1, 2, 0),
            STRUCT('O', 2, 2, 1, 1),
            STRUCT('O', 2, 3, 2, 1),
            STRUCT('O', 3, 0, 1, 0),
            STRUCT('O', 3, 1, 2, 0),
            STRUCT('O', 3, 2, 1, 1),
            STRUCT('O', 3, 3, 2, 1),
            STRUCT('T', 0, 0, 1, 0),
            STRUCT('T', 0, 1, 0, 1),
            STRUCT('T', 0, 2, 1, 1),
            STRUCT('T', 0, 3, 2, 1),
            STRUCT('T', 1, 0, 1, 0),
            STRUCT('T', 1, 1, 1, 1),
            STRUCT('T', 1, 2, 2, 1),
            STRUCT('T', 1, 3, 1, 2),
            STRUCT('T', 2, 0, 0, 1),
            STRUCT('T', 2, 1, 1, 1),
            STRUCT('T', 2, 2, 2, 1),
            STRUCT('T', 2, 3, 1, 2),
            STRUCT('T', 3, 0, 1, 0),
            STRUCT('T', 3, 1, 0, 1),
            STRUCT('T', 3, 2, 1, 1),
            STRUCT('T', 3, 3, 1, 2),
            STRUCT('S', 0, 0, 1, 0),
            STRUCT('S', 0, 1, 2, 0),
            STRUCT('S', 0, 2, 0, 1),
            STRUCT('S', 0, 3, 1, 1),
            STRUCT('S', 1, 0, 1, 0),
            STRUCT('S', 1, 1, 1, 1),
            STRUCT('S', 1, 2, 2, 1),
            STRUCT('S', 1, 3, 2, 2),
            STRUCT('S', 2, 0, 1, 1),
            STRUCT('S', 2, 1, 2, 1),
            STRUCT('S', 2, 2, 0, 2),
            STRUCT('S', 2, 3, 1, 2),
            STRUCT('S', 3, 0, 0, 0),
            STRUCT('S', 3, 1, 0, 1),
            STRUCT('S', 3, 2, 1, 1),
            STRUCT('S', 3, 3, 1, 2),
            STRUCT('Z', 0, 0, 0, 0),
            STRUCT('Z', 0, 1, 1, 0),
            STRUCT('Z', 0, 2, 1, 1),
            STRUCT('Z', 0, 3, 2, 1),
            STRUCT('Z', 1, 0, 2, 0),
            STRUCT('Z', 1, 1, 1, 1),
            STRUCT('Z', 1, 2, 2, 1),
            STRUCT('Z', 1, 3, 1, 2),
            STRUCT('Z', 2, 0, 0, 1),
            STRUCT('Z', 2, 1, 1, 1),
            STRUCT('Z', 2, 2, 1, 2),
            STRUCT('Z', 2, 3, 2, 2),
            STRUCT('Z', 3, 0, 1, 0),
            STRUCT('Z', 3, 1, 0, 1),
            STRUCT('Z', 3, 2, 1, 1),
            STRUCT('Z', 3, 3, 0, 2),
            STRUCT('J', 0, 0, 0, 0),
            STRUCT('J', 0, 1, 0, 1),
            STRUCT('J', 0, 2, 1, 1),
            STRUCT('J', 0, 3, 2, 1),
            STRUCT('J', 1, 0, 1, 0),
            STRUCT('J', 1, 1, 2, 0),
            STRUCT('J', 1, 2, 1, 1),
            STRUCT('J', 1, 3, 1, 2),
            STRUCT('J', 2, 0, 0, 1),
            STRUCT('J', 2, 1, 1, 1),
            STRUCT('J', 2, 2, 2, 1),
            STRUCT('J', 2, 3, 2, 2),
            STRUCT('J', 3, 0, 1, 0),
            STRUCT('J', 3, 1, 1, 1),
            STRUCT('J', 3, 2, 0, 2),
            STRUCT('J', 3, 3, 1, 2),
            STRUCT('L', 0, 0, 2, 0),
            STRUCT('L', 0, 1, 0, 1),
            STRUCT('L', 0, 2, 1, 1),
            STRUCT('L', 0, 3, 2, 1),
            STRUCT('L', 1, 0, 1, 0),
            STRUCT('L', 1, 1, 1, 1),
            STRUCT('L', 1, 2, 1, 2),
            STRUCT('L', 1, 3, 2, 2),
            STRUCT('L', 2, 0, 0, 1),
            STRUCT('L', 2, 1, 1, 1),
            STRUCT('L', 2, 2, 2, 1),
            STRUCT('L', 2, 3, 0, 2),
            STRUCT('L', 3, 0, 0, 0),
            STRUCT('L', 3, 1, 1, 0),
            STRUCT('L', 3, 2, 1, 1),
            STRUCT('L', 3, 3, 1, 2),
        ],
    ) AS t
    |> SELECT t.kind, t.rot, t.idx, t.dx, t.dy
);

CREATE TABLE srs_kicks (
    is_i BOOL,
    from_rot INT64,
    to_rot INT64,
    attempt INT64,
    dx INT64,
    dy INT64,
) AS (
    FROM UNNEST(
        [
            STRUCT(FALSE AS is_i, 0 AS from_rot, 1 AS to_rot, 0 AS attempt, 0 AS dx, 0 AS dy),
            STRUCT(FALSE, 0, 1, 1, -1, 0),
            STRUCT(FALSE, 0, 1, 2, -1, -1),
            STRUCT(FALSE, 0, 1, 3, 0, 2),
            STRUCT(FALSE, 0, 1, 4, -1, 2),
            STRUCT(FALSE, 1, 0, 0, 0, 0),
            STRUCT(FALSE, 1, 0, 1, 1, 0),
            STRUCT(FALSE, 1, 0, 2, 1, 1),
            STRUCT(FALSE, 1, 0, 3, 0, -2),
            STRUCT(FALSE, 1, 0, 4, 1, -2),
            STRUCT(FALSE, 1, 2, 0, 0, 0),
            STRUCT(FALSE, 1, 2, 1, 1, 0),
            STRUCT(FALSE, 1, 2, 2, 1, 1),
            STRUCT(FALSE, 1, 2, 3, 0, -2),
            STRUCT(FALSE, 1, 2, 4, 1, -2),
            STRUCT(FALSE, 2, 1, 0, 0, 0),
            STRUCT(FALSE, 2, 1, 1, -1, 0),
            STRUCT(FALSE, 2, 1, 2, -1, -1),
            STRUCT(FALSE, 2, 1, 3, 0, 2),
            STRUCT(FALSE, 2, 1, 4, -1, 2),
            STRUCT(FALSE, 2, 3, 0, 0, 0),
            STRUCT(FALSE, 2, 3, 1, 1, 0),
            STRUCT(FALSE, 2, 3, 2, 1, -1),
            STRUCT(FALSE, 2, 3, 3, 0, 2),
            STRUCT(FALSE, 2, 3, 4, 1, 2),
            STRUCT(FALSE, 3, 2, 0, 0, 0),
            STRUCT(FALSE, 3, 2, 1, -1, 0),
            STRUCT(FALSE, 3, 2, 2, -1, 1),
            STRUCT(FALSE, 3, 2, 3, 0, -2),
            STRUCT(FALSE, 3, 2, 4, -1, -2),
            STRUCT(FALSE, 3, 0, 0, 0, 0),
            STRUCT(FALSE, 3, 0, 1, -1, 0),
            STRUCT(FALSE, 3, 0, 2, -1, 1),
            STRUCT(FALSE, 3, 0, 3, 0, -2),
            STRUCT(FALSE, 3, 0, 4, -1, -2),
            STRUCT(FALSE, 0, 3, 0, 0, 0),
            STRUCT(FALSE, 0, 3, 1, 1, 0),
            STRUCT(FALSE, 0, 3, 2, 1, -1),
            STRUCT(FALSE, 0, 3, 3, 0, 2),
            STRUCT(FALSE, 0, 3, 4, 1, 2),
            STRUCT(TRUE, 0, 1, 0, 0, 0),
            STRUCT(TRUE, 0, 1, 1, -2, 0),
            STRUCT(TRUE, 0, 1, 2, 1, 0),
            STRUCT(TRUE, 0, 1, 3, -2, 1),
            STRUCT(TRUE, 0, 1, 4, 1, -2),
            STRUCT(TRUE, 1, 0, 0, 0, 0),
            STRUCT(TRUE, 1, 0, 1, 2, 0),
            STRUCT(TRUE, 1, 0, 2, -1, 0),
            STRUCT(TRUE, 1, 0, 3, 2, -1),
            STRUCT(TRUE, 1, 0, 4, -1, 2),
            STRUCT(TRUE, 1, 2, 0, 0, 0),
            STRUCT(TRUE, 1, 2, 1, -1, 0),
            STRUCT(TRUE, 1, 2, 2, 2, 0),
            STRUCT(TRUE, 1, 2, 3, -1, -2),
            STRUCT(TRUE, 1, 2, 4, 2, 1),
            STRUCT(TRUE, 2, 1, 0, 0, 0),
            STRUCT(TRUE, 2, 1, 1, 1, 0),
            STRUCT(TRUE, 2, 1, 2, -2, 0),
            STRUCT(TRUE, 2, 1, 3, 1, 2),
            STRUCT(TRUE, 2, 1, 4, -2, -1),
            STRUCT(TRUE, 2, 3, 0, 0, 0),
            STRUCT(TRUE, 2, 3, 1, 2, 0),
            STRUCT(TRUE, 2, 3, 2, -1, 0),
            STRUCT(TRUE, 2, 3, 3, 2, -1),
            STRUCT(TRUE, 2, 3, 4, -1, 2),
            STRUCT(TRUE, 3, 2, 0, 0, 0),
            STRUCT(TRUE, 3, 2, 1, -2, 0),
            STRUCT(TRUE, 3, 2, 2, 1, 0),
            STRUCT(TRUE, 3, 2, 3, -2, 1),
            STRUCT(TRUE, 3, 2, 4, 1, -2),
            STRUCT(TRUE, 3, 0, 0, 0, 0),
            STRUCT(TRUE, 3, 0, 1, 1, 0),
            STRUCT(TRUE, 3, 0, 2, -2, 0),
            STRUCT(TRUE, 3, 0, 3, 1, 2),
            STRUCT(TRUE, 3, 0, 4, -2, -1),
            STRUCT(TRUE, 0, 3, 0, 0, 0),
            STRUCT(TRUE, 0, 3, 1, -1, 0),
            STRUCT(TRUE, 0, 3, 2, 2, 0),
            STRUCT(TRUE, 0, 3, 3, -1, -2),
            STRUCT(TRUE, 0, 3, 4, 2, 1),
        ],
    ) AS k
    |> SELECT k.is_i, k.from_rot, k.to_rot, k.attempt, k.dx, k.dy
);

CREATE TABLE static_cards (x FLOAT64, y FLOAT64, w FLOAT64, h FLOAT64) AS (
    FROM UNNEST(
        [
            STRUCT(16.0 AS x, 40.0 AS y, 98.0 AS w, 86.0 AS h),
            STRUCT(16.0, 140.0, 98.0, 56.0),
            STRUCT(16.0, 206.0, 98.0, 56.0),
            STRUCT(16.0, 272.0, 98.0, 56.0),
            STRUCT(16.0, 338.0, 98.0, 56.0),
            STRUCT(366.0, 40.0, 98.0, 86.0),
            STRUCT(366.0, 140.0, 98.0, 198.0),
        ],
    ) AS c
    |> SELECT c.x, c.y, c.w, c.h
);

CREATE TABLE static_grid (x FLOAT64, y FLOAT64, w FLOAT64, h FLOAT64) AS (
    FROM UNNEST(generate_array(1, 9)) AS i
    |> SELECT 130.0 + i * 22.0 AS x, 40.0 AS y, 0.7 AS w, 440.0 AS h
    |> UNION ALL (
        FROM UNNEST(generate_array(1, 19)) AS i
        |> SELECT 130.0 AS x, 40.0 + i * 22.0 AS y, 220.0 AS w, 0.7 AS h
       )
);

CREATE TABLE static_labels (
    align STRING,
    label STRING,
    x FLOAT64,
    y FLOAT64,
    size FLOAT64,
    fill STRING,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                'center' AS align,
                'BLOCKS' AS label,
                240.0 AS x,
                24.0 AS y,
                15.0 AS size,
                '#94a3b8' AS fill,
            ),
            STRUCT('center', 'HOLD', 65.0, 56.0, 10.0, '#64748b'),
            STRUCT('center', 'SCORE', 65.0, 158.0, 10.0, '#64748b'),
            STRUCT('center', 'BEST', 65.0, 224.0, 10.0, '#64748b'),
            STRUCT('center', 'LEVEL', 65.0, 290.0, 10.0, '#64748b'),
            STRUCT('center', 'LINES', 65.0, 356.0, 10.0, '#64748b'),
            STRUCT('center', 'NEXT', 415.0, 56.0, 10.0, '#64748b'),
            STRUCT('center', 'CONTROLS', 415.0, 158.0, 10.0, '#64748b'),
            STRUCT('left', '← →', 374.0, 180.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Move', 456.0, 180.0, 9.5, '#e2e8f0'),
            STRUCT('left', '↓', 374.0, 198.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Soft drop', 456.0, 198.0, 9.5, '#e2e8f0'),
            STRUCT('left', 'Space', 374.0, 216.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Hard drop', 456.0, 216.0, 9.5, '#e2e8f0'),
            STRUCT('left', '↑ / X', 374.0, 234.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Rotate CW', 456.0, 234.0, 9.5, '#e2e8f0'),
            STRUCT('left', 'Z', 374.0, 252.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Rotate CCW', 456.0, 252.0, 9.5, '#e2e8f0'),
            STRUCT('left', 'C / Tab', 374.0, 270.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Hold', 456.0, 270.0, 9.5, '#e2e8f0'),
            STRUCT('left', 'P', 374.0, 288.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Pause', 456.0, 288.0, 9.5, '#e2e8f0'),
            STRUCT('left', 'R', 374.0, 306.0, 9.5, '#94a3b8'),
            STRUCT('right', 'Restart', 456.0, 306.0, 9.5, '#e2e8f0'),
        ],
    ) AS l
    |> SELECT l.align, l.label, l.x, l.y, l.size, l.fill
);

CREATE TABLE tetromino_vis (
    kind PieceKind,
    rot INT64,
    idx INT64,
    dx INT64,
    dy INT64,
    fill STRING,
    hi STRING,
    lo STRING,
    cx FLOAT64,
    cy FLOAT64,
) AS (
    FROM tetrominoes AS t
    |> JOIN palette AS p ON p.kind = t.kind
    |> SELECT t.kind, t.rot, t.idx, t.dx, t.dy, p.fill, p.hi, p.lo, p.cx, p.cy
);

CREATE TABLE static_bg AS (
    FROM (
        FROM static_cards AS c
        |> AGGREGATE mark_canvas_rect(
            x => c.x,
            y => c.y,
            width => c.w,
            height => c.h,
            corner_radius => 7,
            fill => '#111827',
            stroke => '#1f2937',
            stroke_width => 1.2,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS card_marks
    ) CROSS JOIN (
        FROM static_grid AS g
        |> AGGREGATE mark_canvas_rect(
            x => g.x,
            y => g.y,
            width => g.w,
            height => g.h,
            fill => '#1e293b',
            opacity => 0.55,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS grid_marks
    ) CROSS JOIN (
        FROM static_labels AS l
        |> AGGREGATE layer(
            mark_canvas_text(
                x => l.x,
                y => l.y,
                text => if(l.align = 'center', l.label, NULL),
                size => value(l.size),
                fill => value(l.fill),
                align => 'center',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_text(
                x => l.x,
                y => l.y,
                text => if(l.align = 'left', l.label, NULL),
                size => value(l.size),
                fill => value(l.fill),
                align => 'left',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => l.x,
                y => l.y,
                text => if(l.align = 'right', l.label, NULL),
                size => value(l.size),
                fill => value(l.fill),
                align => 'right',
                interactive => FALSE,
            ),
           ) AS label_marks
    )
    |> SELECT card_marks, grid_marks, label_marks
);

-- ============================================================================
-- 2. Time & MVI Intents
-- ============================================================================

DECLARE tick types.FrameTick DEFAULT NEW types.FrameTick { now: current_timestamp(), dt: 0.0 };
SET tick = (
    FROM one_row
    |> EXTEND current_timestamp() AS now
    |> SELECT NEW types.FrameTick {
        now: now,
        dt: least(timestamp_diff(now, avenger.previous.tick.now, MICROSECOND) / 1e6, 0.05),
       }
) OPTIONS (every = 'frame');

DECLARE clock FLOAT64 DEFAULT 0.0;
SET clock = avenger.previous.clock + tick.dt;

CREATE STREAM intents AS (
    FROM avenger.events
    |> WHERE type IN ('key_press', 'key_release', 'pointer_press')
    |> EXTEND CASE
        WHEN type = 'pointer_press' THEN 'click'
        WHEN key IN ('ArrowLeft', 'a', 'A') THEN 'left'
        WHEN key IN ('ArrowRight', 'd', 'D') THEN 'right'
        WHEN key IN ('ArrowDown', 's', 'S') THEN 'down'
        WHEN key IN ('ArrowUp', 'x', 'X', 'w', 'W') THEN 'rot_cw'
        WHEN key IN ('z', 'Z') THEN 'rot_ccw'
        WHEN key = 'Space' THEN 'hard_drop'
        WHEN key IN ('c', 'C', 'Tab', 'Shift', 'ShiftLeft', 'ShiftRight') THEN 'hold'
        WHEN key IN ('p', 'P', 'Escape') THEN 'pause'
        WHEN key IN ('Enter', 'r', 'R') THEN 'start'
       END AS action
    |> WHERE action IS NOT NULL
    |> MATCH_RECOGNIZE(
        PARTITION BY action
        MEASURES classifier() AS phase
        ALL ROWS PER MATCH
        PATTERN ((press hold* release?) | tap)
        DEFINE
            press AS type = 'key_press',
            hold AS type = 'key_press',
            release AS type = 'key_release',
            tap AS type = 'pointer_press',
       )
    |> WHERE phase IN ('press', 'tap')
        OR (phase = 'release' AND action IN ('left', 'right', 'down'))
    |> SELECT action, phase IN ('press', 'tap') AS down
);

DECLARE controls Controls DEFAULT NEW Controls {
    left_held: FALSE,
    right_held: FALSE,
    down_held: FALSE,
    left_press: FALSE,
    right_press: FALSE,
    down_press: FALSE,
    rot_cw: FALSE,
    rot_ccw: FALSE,
    hard_drop: FALSE,
    hold_press: FALSE,
    pause_press: FALSE,
    start_press: FALSE,
    click_start: FALSE,
};
SET controls = stream_reduce(
    intents,
    replace_fields(
        avenger.previous.controls,
        FALSE AS left_press,
        FALSE AS right_press,
        FALSE AS down_press,
        FALSE AS rot_cw,
        FALSE AS rot_ccw,
        FALSE AS hard_drop,
        FALSE AS hold_press,
        FALSE AS pause_press,
        FALSE AS start_press,
        FALSE AS click_start,
    ),
    (s, e) ->
        CASE e.action
            WHEN 'left' THEN replace_fields(
                s,
                e.down AS left_held,
                s.left_press OR e.down AS left_press,
            )
            WHEN 'right' THEN replace_fields(
                s,
                e.down AS right_held,
                s.right_press OR e.down AS right_press,
            )
            WHEN 'down' THEN replace_fields(
                s,
                e.down AS down_held,
                s.down_press OR e.down AS down_press,
            )
            WHEN 'rot_cw' THEN replace_fields(s, TRUE AS rot_cw)
            WHEN 'rot_ccw' THEN replace_fields(s, TRUE AS rot_ccw)
            WHEN 'hard_drop' THEN replace_fields(s, TRUE AS hard_drop)
            WHEN 'hold' THEN replace_fields(s, TRUE AS hold_press)
            WHEN 'pause' THEN replace_fields(s, TRUE AS pause_press)
            WHEN 'start' THEN replace_fields(s, TRUE AS start_press)
            WHEN 'click' THEN replace_fields(s, TRUE AS click_start)
            ELSE s
        END,
) OPTIONS (every = 'frame');

DECLARE das DasState DEFAULT NEW DasState {
    dir: 0,
    timer: 0.0,
    repeating: FALSE,
    step_x: 0,
};
SET das = (
    FROM one_row
    |> EXTEND avenger.previous.das AS old
    |> EXTEND
        CASE
            WHEN controls.left_press AND NOT controls.right_press THEN -1
            WHEN controls.right_press AND NOT controls.left_press THEN 1
            WHEN old.dir = -1 AND controls.left_held THEN -1
            WHEN old.dir = 1 AND controls.right_held THEN 1
            WHEN controls.left_held AND NOT controls.right_held THEN -1
            WHEN controls.right_held AND NOT controls.left_held THEN 1
            ELSE 0
        END AS next_dir,
        (controls.left_press AND NOT controls.right_press)
            OR (controls.right_press AND NOT controls.left_press) AS fresh_tap,
    |> EXTEND
        if(fresh_tap OR next_dir = 0 OR next_dir != old.dir, 0.0, old.timer + tick.dt) AS raw_t,
        if(fresh_tap OR next_dir = 0 OR next_dir != old.dir, FALSE, old.repeating) AS was_rep,
    |> SELECT NEW DasState {
        dir: next_dir,
        timer: CASE
            WHEN fresh_tap OR next_dir = 0 OR next_dir != old.dir THEN 0.0
            WHEN NOT was_rep AND raw_t >= das_delay THEN raw_t - das_delay
            WHEN was_rep AND raw_t >= arr_rate THEN raw_t - arr_rate
            ELSE raw_t
        END,
        repeating: CASE
            WHEN fresh_tap OR next_dir = 0 OR next_dir != old.dir THEN FALSE
            WHEN NOT was_rep AND raw_t >= das_delay THEN TRUE
            ELSE was_rep
        END,
        step_x: CASE
            WHEN fresh_tap THEN next_dir
            WHEN next_dir = 0 THEN 0
            WHEN NOT was_rep AND raw_t >= das_delay THEN next_dir
            WHEN was_rep AND raw_t >= arr_rate THEN next_dir
            ELSE 0
        END,
       }
);

-- ============================================================================
-- 3. Active-Piece Pipeline, Line Clears & Writable FX Streams (No Timers)
-- ============================================================================

DECLARE restarted BOOL DEFAULT FALSE;
SET restarted = tick.now IS NOT NULL
    AND ((avenger.previous.game.phase = 'ready'
        AND (controls.start_press OR controls.hard_drop OR controls.click_start))
        OR (avenger.previous.game.phase IN ('over', 'paused') AND controls.start_press));

DECLARE in_play BOOL DEFAULT FALSE;
SET in_play = tick.now IS NOT NULL
    AND avenger.previous.game.phase = 'playing'
    AND NOT restarted
    AND NOT controls.pause_press;

DECLARE head_kind PieceKind DEFAULT 'T';
SET head_kind = coalesce(
    (
        FROM avenger.previous.queue
        |> WHERE tick.now IS NOT NULL AND idx = 0
        |> AGGREGATE any_value(kind)
    ),
    'T',
);

DECLARE second_kind PieceKind DEFAULT 'I';
SET second_kind = coalesce(
    (
        FROM avenger.previous.queue
        |> WHERE tick.now IS NOT NULL AND idx = 1
        |> AGGREGATE any_value(kind)
    ),
    'I',
);

DECLARE active ActivePiece DEFAULT NEW ActivePiece {
    kind: NULL,
    rot: 0,
    pos: NEW types.Vec2<INT64> { x: 3, y: 0 },
    fall_t: 0.0,
    lock_t: 0.0,
    lock_resets: 0,
};

DECLARE step_hold StepHold DEFAULT NEW StepHold {
    kind: NULL,
    rot: 0,
    pos: NEW types.Vec2<INT64> { x: 3, y: 0 },
    fall_t: 0.0,
    lock_t: 0.0,
    lock_resets: 0,
    hold_kind: NULL,
    can_hold: TRUE,
    used_queue: FALSE,
};
SET step_hold = (
    FROM one_row
    |> EXTEND
        avenger.previous.active AS a,
        avenger.previous.game AS g,
        tick.now IS NOT NULL
            AND in_play
            AND controls.hold_press
            AND avenger.previous.game.can_hold AS do_hold,
    |> EXTEND if(do_hold, coalesce(g.hold_kind, head_kind), a.kind) AS k
    |> SELECT NEW StepHold {
        kind: k,
        rot: if(do_hold, 0, a.rot),
        pos: if(do_hold, NEW types.Vec2<INT64> { x: 3, y: if(k = 'I', -1, 0) }, a.pos),
        fall_t: if(do_hold, 0.0, a.fall_t),
        lock_t: if(do_hold, 0.0, a.lock_t),
        lock_resets: if(do_hold, 0, a.lock_resets),
        hold_kind: if(do_hold, a.kind, g.hold_kind),
        can_hold: if(do_hold, FALSE, g.can_hold),
        used_queue: do_hold AND g.hold_kind IS NULL,
       }
);

DECLARE step_move StepMove DEFAULT NEW StepMove {
    kind: NULL,
    rot: 0,
    pos: NEW types.Vec2<INT64> { x: 3, y: 0 },
    fall_t: 0.0,
    lock_t: 0.0,
    lock_resets: 0,
    moved: FALSE,
};
SET step_move = (
    FROM tetrominoes AS t
    |> WHERE in_play AND das.step_x != 0 AND t.kind = step_hold.kind AND t.rot = step_hold.rot
    |> EXTEND step_hold.pos.x + das.step_x + t.dx AS c, step_hold.pos.y + t.dy AS r
    |> LEFT JOIN avenger.previous.board AS b ON b.col = c AND b.row = r
    |> AGGREGATE
        count(*) = 4
            AND countif(c < 0 OR c >= grid_cols OR r >= grid_rows OR b.col IS NOT NULL) = 0 AS ok,
    |> EXTEND in_play AND das.step_x != 0 AND ok AS moved
    |> SELECT NEW StepMove {
        kind: step_hold.kind,
        rot: step_hold.rot,
        pos: NEW types.Vec2<INT64> {
            x: if(moved, step_hold.pos.x + das.step_x, step_hold.pos.x),
            y: step_hold.pos.y,
        },
        fall_t: step_hold.fall_t,
        lock_t: step_hold.lock_t,
        lock_resets: step_hold.lock_resets,
        moved: moved,
       }
);

DECLARE step_rot StepRot DEFAULT NEW StepRot {
    kind: NULL,
    rot: 0,
    pos: NEW types.Vec2<INT64> { x: 3, y: 0 },
    fall_t: 0.0,
    lock_t: 0.0,
    lock_resets: 0,
    moved: FALSE,
    rotated: FALSE,
};
SET step_rot = (
    FROM one_row
    |> EXTEND if(in_play, if(controls.rot_cw, 1, if(controls.rot_ccw, -1, 0)), 0) AS rot_dir
    |> EXTEND mod(step_move.rot + rot_dir + 4, 4) AS target_rot
    |> CROSS JOIN (
        FROM srs_kicks AS k
        |> WHERE in_play
            AND (controls.rot_cw OR controls.rot_ccw)
            AND step_move.kind != 'O'
            AND k.is_i = (step_move.kind = 'I')
            AND k.from_rot = step_move.rot
            AND k.to_rot
                = mod(
                    step_move.rot
                        + if(in_play, if(controls.rot_cw, 1, if(controls.rot_ccw, -1, 0)), 0)
                        + 4,
                    4,
                )
        |> JOIN tetrominoes AS t ON t.kind = step_move.kind AND t.rot = k.to_rot
        |> EXTEND step_move.pos.x + k.dx + t.dx AS c, step_move.pos.y + k.dy + t.dy AS r
        |> LEFT JOIN avenger.previous.board AS b ON b.col = c AND b.row = r
        |> AGGREGATE countif(c < 0 OR c >= grid_cols OR r >= grid_rows OR b.col IS NOT NULL) AS hits
           GROUP BY k.attempt, k.dx, k.dy
        |> WHERE hits = 0
        |> AGGREGATE
            count(*) > 0 AS found,
            coalesce(any_value(dx HAVING MIN attempt), 0) AS kdx,
            coalesce(any_value(dy HAVING MIN attempt), 0) AS kdy,
       ) AS kick
    |> EXTEND rot_dir != 0 AND step_move.kind != 'O' AND kick.found AS rotated
    |> SELECT NEW StepRot {
        kind: step_move.kind,
        rot: if(rotated, target_rot, step_move.rot),
        pos: if(
            rotated,
            NEW types.Vec2<INT64> { x: step_move.pos.x + kick.kdx, y: step_move.pos.y + kick.kdy },
            step_move.pos,
        ),
        fall_t: step_move.fall_t,
        lock_t: step_move.lock_t,
        lock_resets: step_move.lock_resets,
        moved: step_move.moved,
        rotated: rotated,
       }
);

DECLARE step_drop StepDrop DEFAULT NEW StepDrop {
    kind: NULL,
    rot: 0,
    pos: NEW types.Vec2<INT64> { x: 3, y: 0 },
    fall_t: 0.0,
    lock_t: 0.0,
    lock_resets: 0,
    lock_now: FALSE,
    soft_rows: 0,
    hard_rows: 0,
    rem_drop: 0,
};
SET step_drop = (
    FROM tetrominoes AS t
    |> WHERE t.kind = step_rot.kind AND t.rot = step_rot.rot
    |> EXTEND step_rot.pos.x + t.dx AS c, step_rot.pos.y + t.dy AS r
    |> LEFT JOIN avenger.previous.board AS b ON b.col = c AND b.row > r
    |> AGGREGATE coalesce(min(b.row), grid_rows) - 1 - r AS cell_drop GROUP BY t.idx, r
    |> AGGREGATE coalesce(min(cell_drop), 0) AS drop_dist
    |> EXTEND greatest(0.06, 0.85 * pow(0.82, avenger.previous.game.level - 1)) AS base_iv
    |> EXTEND
        if(controls.down_held, least(base_iv / 12.0, 0.045), base_iv) AS eff_iv,
        in_play AND controls.hard_drop AS do_hard,
        in_play AND controls.down_press AND NOT controls.down_held AS tap_down,
    |> EXTEND if(in_play AND NOT do_hard, step_rot.fall_t + tick.dt, 0.0) AS raw_fall_t
    |> EXTEND if(
        NOT in_play,
        0,
        if(
            do_hard,
            drop_dist,
            least(CAST(floor(raw_fall_t / eff_iv) AS INT64) + if(tap_down, 1, 0), drop_dist),
        ),
       ) AS step_rows
    |> EXTEND drop_dist - step_rows AS rem_drop, step_rot.pos.y + step_rows AS y_next
    |> EXTEND
        CASE
            WHEN NOT in_play THEN step_rot.lock_t
            WHEN do_hard THEN lock_delay
            WHEN rem_drop > 0 OR step_rows > 0 THEN 0.0
            WHEN (step_rot.moved OR step_rot.rotated)
                AND step_rot.lock_resets < max_lock_resets THEN 0.0
            ELSE step_rot.lock_t + tick.dt
        END AS lock_t_next,
        CASE
            WHEN NOT in_play THEN step_rot.lock_resets
            WHEN step_rows > 0 THEN 0
            WHEN rem_drop = 0
                AND (step_rot.moved OR step_rot.rotated)
                AND step_rot.lock_resets < max_lock_resets THEN step_rot.lock_resets + 1
            ELSE step_rot.lock_resets
        END AS lock_resets_next,
    |> EXTEND
        in_play AND (do_hard OR (rem_drop = 0 AND lock_t_next >= lock_delay)) AS lock_now,
    |> SELECT NEW StepDrop {
        kind: step_rot.kind,
        rot: step_rot.rot,
        pos: NEW types.Vec2<INT64> { x: step_rot.pos.x, y: y_next },
        fall_t: if(
            NOT in_play,
            step_rot.fall_t,
            if(
                rem_drop = 0 OR do_hard,
                0.0,
                greatest(0.0, raw_fall_t - CAST(step_rows AS FLOAT64) * eff_iv),
            ),
        ),
        lock_t: lock_t_next,
        lock_resets: lock_resets_next,
        lock_now: lock_now,
        soft_rows: if(in_play AND NOT do_hard AND (controls.down_held OR tap_down), step_rows, 0),
        hard_rows: if(do_hard, drop_dist, 0),
        rem_drop: rem_drop,
       }
);

-- Unscheduled schema-inferred line-clear detection.
CREATE TABLE clear_rows AS (
    FROM (
        FROM avenger.previous.board
        |> WHERE step_drop.lock_now
        |> SELECT col, row
        |> UNION ALL (
            FROM tetrominoes AS t
            |> WHERE step_drop.lock_now
                AND t.kind = step_drop.kind
                AND t.rot = step_drop.rot
                AND step_drop.pos.y + t.dy >= 0
            |> SELECT step_drop.pos.x + t.dx AS col, step_drop.pos.y + t.dy AS row
           )
    ) AS m
    |> AGGREGATE count(*) AS n GROUP BY row
    |> WHERE n >= grid_cols
    |> SELECT row
);

DECLARE clear_info ClearInfo DEFAULT NEW ClearInfo {
    n: 0,
    mid_row: 0.0,
    locked_above_top: FALSE,
};
SET clear_info = (
    FROM clear_rows
    |> AGGREGATE count(*) AS n, coalesce(avg(CAST(row AS FLOAT64)), 0.0) AS mid_row
    |> EXTEND
        step_drop.lock_now
            AND (
                FROM tetrominoes AS t
                |> WHERE t.kind = step_drop.kind AND t.rot = step_drop.rot
                |> AGGREGATE max(step_drop.pos.y + t.dy) < 0
            ) AS locked_above_top,
    |> SELECT NEW ClearInfo { n: n, mid_row: mid_row, locked_above_top: locked_above_top }
);

-- Writable FX streams fed reactively on line clears.
CREATE STREAM spawn_particles (
    pos types.Vec2,
    vel types.Vec2,
    size FLOAT64,
    color STRING,
    max_age FLOAT64,
);
CREATE STREAM spawn_callouts (
    label STRING,
    color STRING,
    pos types.Vec2,
    vel types.Vec2,
    max_age FLOAT64,
);

INSERT INTO spawn_particles
FROM (
    FROM avenger.previous.board
    |> WHERE step_drop.lock_now AND clear_info.n > 0
    |> SELECT col, row, kind
    |> UNION ALL (
        FROM tetrominoes AS t
        |> WHERE step_drop.lock_now
            AND clear_info.n > 0
            AND t.kind = step_drop.kind
            AND t.rot = step_drop.rot
            AND step_drop.pos.y + t.dy >= 0
        |> SELECT
            step_drop.pos.x + t.dx AS col,
            step_drop.pos.y + t.dy AS row,
            step_drop.kind AS kind,
       )
) AS m
|> JOIN clear_rows AS f ON f.row = m.row
|> JOIN palette AS p ON p.kind = m.kind
|> CROSS JOIN UNNEST([0, 1]) AS shard
|> SELECT
    NEW types.Vec2 {
        x: board_x + (m.col + 0.25 + shard * 0.5) * cell,
        y: board_y + (m.row + 0.5) * cell,
    } AS pos,
    NEW types.Vec2 {
        x: (m.col - 4.5) * 26.0 + (rand() - 0.5) * 90.0,
        y: -80.0 - rand() * 140.0,
    } AS vel,
    5.5 + rand() * 3.5 AS size,
    p.fill AS color,
    0.48 + rand() * 0.22 AS max_age,;

INSERT INTO spawn_callouts
FROM one_row
|> WHERE step_drop.lock_now AND clear_info.n > 0
|> EXTEND
    CASE
        WHEN clear_info.n = 4 AND avenger.previous.game.b2b THEN 'B2B TETRIS!'
        WHEN clear_info.n = 4 THEN 'TETRIS!'
        WHEN clear_info.n = 3 THEN 'TRIPLE!'
        WHEN clear_info.n = 2 THEN 'DOUBLE'
        ELSE 'SINGLE'
    END AS base_lbl,
    if(
        avenger.previous.game.combo >= 0,
        concat('  ×', CAST(avenger.previous.game.combo + 2 AS STRING)),
        '',
    ) AS combo_lbl,
|> SELECT
    concat(base_lbl, combo_lbl) AS label,
    CASE clear_info.n
        WHEN 4 THEN '#22d3ee'
        WHEN 3 THEN '#facc15'
        WHEN 2 THEN '#4ade80'
        ELSE '#e2e8f0'
    END AS color,
    NEW types.Vec2 {
        x: board_x + grid_cols * cell / 2.0,
        y: board_y + clear_info.mid_row * cell + 8.0,
    } AS pos,
    NEW types.Vec2 { x: 0.0, y: -38.0 } AS vel,
    0.95 AS max_age,;

-- ============================================================================
-- 4. Entity Systems (Board, Queue, Active Piece, FX)
-- ============================================================================

CREATE TABLE board (
    col INT64,
    row INT64,
    kind PieceKind,
    fill STRING,
    hi STRING,
    lo STRING,
) AS (
    FROM avenger.previous.board
    |> WHERE tick.now IS NOT NULL AND NOT restarted AND NOT step_drop.lock_now
    |> SELECT col, row, kind, fill, hi, lo
    |> UNION ALL (
        FROM (
            FROM avenger.previous.board
            |> WHERE tick.now IS NOT NULL AND NOT restarted AND step_drop.lock_now
            |> SELECT col, row, kind, fill, hi, lo
            |> UNION ALL (
                FROM tetromino_vis AS t
                |> WHERE NOT restarted
                    AND step_drop.lock_now
                    AND t.kind = step_drop.kind
                    AND t.rot = step_drop.rot
                    AND step_drop.pos.y + t.dy >= 0
                |> SELECT
                    step_drop.pos.x + t.dx AS col,
                    step_drop.pos.y + t.dy AS row,
                    t.kind AS kind,
                    t.fill AS fill,
                    t.hi AS hi,
                    t.lo AS lo,
               )
        ) AS m
        |> LEFT JOIN clear_rows AS f ON f.row = m.row
        |> WHERE f.row IS NULL
        |> LEFT JOIN clear_rows AS below ON below.row > m.row
        |> AGGREGATE count(below.row) AS shift GROUP BY m.col, m.row, m.kind, m.fill, m.hi, m.lo
        |> SELECT col, row + shift AS row, kind, fill, hi, lo
       )
);

DECLARE spawn_info SpawnInfo DEFAULT NEW SpawnInfo {
    kind: 'T',
    pos: NEW types.Vec2<INT64> { x: 3, y: 0 },
    topped_out: FALSE,
};
SET spawn_info = (
    FROM one_row
    |> EXTEND if(restarted, head_kind, if(step_hold.used_queue, second_kind, head_kind)) AS k
    |> EXTEND 3 AS sx, if(k = 'I', -1, 0) AS sy
    |> CROSS JOIN (
        FROM tetrominoes AS t
        |> WHERE step_drop.lock_now
            AND t.kind = if(restarted, head_kind, if(step_hold.used_queue, second_kind, head_kind))
            AND t.rot = 0
        |> EXTEND 3 + t.dx AS c, if(t.kind = 'I', -1, 0) + t.dy AS r
        |> LEFT JOIN board AS b ON b.col = c AND b.row = r
        |> AGGREGATE countif(b.col IS NOT NULL) > 0 AS blocked
       ) AS chk
    |> SELECT NEW SpawnInfo {
        kind: k,
        pos: NEW types.Vec2<INT64> { x: sx, y: sy },
        topped_out: step_drop.lock_now AND (chk.blocked OR clear_info.locked_above_top),
       }
);

SET active = (
    FROM one_row
    |> EXTEND restarted OR (step_drop.lock_now AND NOT spawn_info.topped_out) AS do_spawn
    |> SELECT NEW ActivePiece {
        kind: if(do_spawn, spawn_info.kind, step_drop.kind),
        rot: if(do_spawn, 0, step_drop.rot),
        pos: if(do_spawn, spawn_info.pos, step_drop.pos),
        fall_t: if(do_spawn, 0.0, step_drop.fall_t),
        lock_t: if(do_spawn, 0.0, step_drop.lock_t),
        lock_resets: if(do_spawn, 0, step_drop.lock_resets),
       }
);

DECLARE ghost_dist INT64 DEFAULT 0;
SET ghost_dist = if(
    NOT restarted AND NOT step_drop.lock_now,
    step_drop.rem_drop,
    coalesce(
        (
            FROM tetrominoes AS t
            |> WHERE active.kind IS NOT NULL AND t.kind = active.kind AND t.rot = active.rot
            |> EXTEND active.pos.x + t.dx AS c, active.pos.y + t.dy AS r
            |> LEFT JOIN board AS b ON b.col = c AND b.row > r
            |> AGGREGATE coalesce(min(b.row), grid_rows) - 1 - r AS cell_drop GROUP BY t.idx, r
            |> AGGREGATE min(cell_drop)
        ),
        0,
    ),
);

CREATE TABLE queue (idx INT64, kind PieceKind) AS (
    FROM (
        FROM one_row
        |> WHERE tick.now IS NOT NULL
        |> EXTEND
            if(restarted, 1, 0)
                + if(step_hold.used_queue, 1, 0)
                + if(step_drop.lock_now AND NOT spawn_info.topped_out, 1, 0) AS consumed,
    ) AS cfg
    |> CROSS JOIN (
        FROM avenger.previous.queue
        |> AGGREGATE count(*) AS prev_n
       ) AS cnt
    |> EXTEND greatest(cnt.prev_n - cfg.consumed, 0) AS rem_n
    |> CROSS JOIN (
        FROM (
            FROM avenger.previous.queue
            |> SELECT idx, kind, 0 AS src
            |> UNION ALL (
                FROM UNNEST(ARRAY<PieceKind>['I', 'O', 'T', 'S', 'Z', 'J', 'L']) AS k
                |> EXTEND rand() AS r
                |> EXTEND row_number() OVER (ORDER BY r) - 1 AS off
                |> SELECT off AS idx, k AS kind, 1 AS src
               )
        ) AS u
       ) AS q
    |> WHERE (q.src = 0 AND q.idx >= cfg.consumed) OR (q.src = 1 AND rem_n <= 7)
    |> SELECT if(q.src = 0, q.idx - cfg.consumed, rem_n + q.idx) AS idx, q.kind AS kind
);

CREATE TABLE particles (
    pos types.Vec2,
    vel types.Vec2,
    size FLOAT64,
    color STRING,
    age FLOAT64,
    max_age FLOAT64,
) AS (
    FROM avenger.previous.particles
    |> WHERE NOT restarted
    |> CALL fx.step_particles(440.0, tick.dt)
    |> UNION ALL (
        FROM stream_new(spawn_particles)
        |> SELECT pos, vel, size, color, 0.0 AS age, max_age
       )
);

CREATE TABLE callouts (
    label STRING,
    color STRING,
    pos types.Vec2,
    vel types.Vec2,
    age FLOAT64,
    max_age FLOAT64,
) AS (
    FROM avenger.previous.callouts
    |> WHERE NOT restarted
    |> CALL fx.step_callouts(tick.dt)
    |> UNION ALL (
        FROM stream_new(spawn_callouts)
        |> SELECT label, color, pos, vel, 0.0 AS age, max_age
       )
);

-- ============================================================================
-- 5. Game State (AppState Reducer)
-- ============================================================================

DECLARE game GameState DEFAULT NEW GameState {
    phase: 'ready',
    score: 0,
    best: 0,
    level: 1,
    lines: 0,
    hold_kind: NULL,
    can_hold: TRUE,
    combo: -1,
    b2b: FALSE,
    clear_flash: 0.0,
};
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        CASE
            WHEN restarted THEN 'playing'
            WHEN old.phase = 'playing' AND controls.pause_press THEN 'paused'
            WHEN old.phase = 'paused' AND controls.pause_press THEN 'playing'
            WHEN spawn_info.topped_out THEN 'over'
            ELSE old.phase
        END AS next_phase,
        if(
            step_drop.lock_now,
            CASE clear_info.n
                WHEN 1 THEN 100
                WHEN 2 THEN 300
                WHEN 3 THEN 500
                WHEN 4 THEN 800
                ELSE 0
            END,
            0,
        ) AS base_pts,
        step_drop.lock_now AND clear_info.n = 4 AS is_tetris,
    |> EXTEND
        if(
            restarted,
            -1,
            if(step_drop.lock_now, if(clear_info.n > 0, old.combo + 1, -1), old.combo),
        ) AS next_combo,
        if(
            restarted,
            FALSE,
            if(step_drop.lock_now AND clear_info.n > 0, is_tetris, old.b2b),
        ) AS next_b2b,
        if(is_tetris AND old.b2b, CAST(round(base_pts * 1.5) AS INT64), base_pts) AS line_pts,
    |> EXTEND
        line_pts * old.level
            + if(
                step_drop.lock_now AND clear_info.n > 0 AND old.combo >= 0,
                50 * (old.combo + 1) * old.level,
                0,
            )
            + step_drop.soft_rows
            + step_drop.hard_rows * 2 AS gained,
    |> EXTEND
        if(restarted, 0, old.score + gained) AS next_score,
        if(restarted, 0, old.lines + if(step_drop.lock_now, clear_info.n, 0)) AS next_lines,
    |> SELECT replace_fields(
        old,
        next_phase AS phase,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        1 + CAST(floor(next_lines / 10.0) AS INT64) AS level,
        next_lines AS lines,
        if(restarted, CAST(NULL AS PieceKind), step_hold.hold_kind) AS hold_kind,
        if(restarted OR step_drop.lock_now, TRUE, step_hold.can_hold) AS can_hold,
        next_combo AS combo,
        next_b2b AS b2b,
        if(
            restarted,
            0.0,
            if(
                step_drop.lock_now AND clear_info.n > 0,
                0.24,
                greatest(old.clear_flash - tick.dt, 0.0),
            ),
        ) AS clear_flash,
       )
);

-- ============================================================================
-- 6. Extract & Render (Pure View)
-- ============================================================================

CREATE COMPONENT stage(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    grid_cols INT64 NOT AGGREGATE,
    grid_rows INT64 NOT AGGREGATE,
    cell FLOAT64 NOT AGGREGATE,
    board_x FLOAT64 NOT AGGREGATE,
    board_y FLOAT64 NOT AGGREGATE,
    pcell FLOAT64 NOT AGGREGATE,
    lock_delay FLOAT64 NOT AGGREGATE,
    active STRUCT<ActivePiece.*, ...> NOT AGGREGATE,
    ghost_dist INT64 NOT AGGREGATE,
    game STRUCT<GameState.*, ...> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM (
        FROM one_row
        |> AGGREGATE layer(
            mark_canvas_rect(
                id => 'backdrop',
                x => 0,
                y => 0,
                width => field_width,
                height => field_height,
                fill => '#0b1120',
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => board_x - 4.0,
                y => board_y - 4.0,
                width => grid_cols * cell + 8.0,
                height => grid_rows * cell + 8.0,
                corner_radius => 6,
                fill => '#0f172a',
                stroke => if(game.clear_flash > 0.0, '#38bdf8', '#334155'),
                stroke_width => 2.0,
                interactive => FALSE,
            ),
           ) AS backdrop_marks
    ) CROSS JOIN static_bg AS bg CROSS JOIN (
        FROM (
            FROM tetromino_vis AS t
            |> WHERE game.phase IN ('playing', 'paused')
                AND active.kind IS NOT NULL
                AND ghost_dist > 0
                AND t.kind = active.kind
                AND t.rot = active.rot
                AND active.pos.y + ghost_dist + t.dy >= 0
            |> SELECT
                board_x + (active.pos.x + t.dx) * cell + 1.4 AS x,
                board_y + (active.pos.y + ghost_dist + t.dy) * cell + 1.4 AS y,
                cell - 2.8 AS sz,
                t.fill AS fill,
                t.hi AS hi,
                t.hi AS lo,
                0.24 AS op,
            |> UNION ALL (
                FROM board AS b
                |> SELECT
                    board_x + b.col * cell + 0.8 AS x,
                    board_y + b.row * cell + 0.8 AS y,
                    cell - 1.6 AS sz,
                    b.fill AS fill,
                    b.hi AS hi,
                    b.lo AS lo,
                    if(game.phase = 'over', 0.55, 1.0) AS op,
               )
            |> UNION ALL (
                FROM tetromino_vis AS t
                |> WHERE game.phase IN ('playing', 'paused')
                    AND active.kind IS NOT NULL
                    AND t.kind = active.kind
                    AND t.rot = active.rot
                    AND active.pos.y + t.dy >= 0
                |> SELECT
                    board_x + (active.pos.x + t.dx) * cell + 0.8 AS x,
                    board_y + (active.pos.y + t.dy) * cell + 0.8 AS y,
                    cell - 1.6 AS sz,
                    t.fill AS fill,
                    t.hi AS hi,
                    t.lo AS lo,
                    if(
                        ghost_dist = 0 AND active.lock_t > 0.0,
                        greatest(0.65, 1.0 - 0.30 * (active.lock_t / lock_delay)),
                        1.0,
                    ) AS op,
               )
            |> UNION ALL (
                FROM tetromino_vis AS t
                |> WHERE game.hold_kind IS NOT NULL AND t.kind = game.hold_kind AND t.rot = 0
                |> SELECT
                    65.0 + (t.dx - t.cx) * pcell + 0.6 AS x,
                    92.0 + (t.dy - t.cy) * pcell + 0.6 AS y,
                    pcell - 1.2 AS sz,
                    t.fill AS fill,
                    t.hi AS hi,
                    t.lo AS lo,
                    if(game.can_hold, 0.95, 0.35) AS op,
               )
            |> UNION ALL (
                FROM queue AS q
                |> WHERE q.idx = 0
                |> JOIN tetromino_vis AS t ON t.kind = q.kind AND t.rot = 0
                |> SELECT
                    415.0 + (t.dx - t.cx) * pcell + 0.6 AS x,
                    92.0 + (t.dy - t.cy) * pcell + 0.6 AS y,
                    pcell - 1.2 AS sz,
                    t.fill AS fill,
                    t.hi AS hi,
                    t.lo AS lo,
                    0.95 AS op,
               )
        ) AS m
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => m.x,
                y => m.y,
                width => m.sz,
                height => m.sz,
                corner_radius => 2.5,
                fill => value(m.fill),
                stroke => value(m.lo),
                stroke_width => 1.0,
                opacity => value(m.op),
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => m.x + 2.4,
                y => m.y + 2.4,
                width => greatest(m.sz - 4.8, 1.0),
                height => greatest(m.sz - 4.8, 1.0),
                corner_radius => 1.4,
                fill => value(m.hi),
                opacity => value(m.op * 0.28),
                interactive => FALSE,
            ),
           ) AS mino_marks
    ) CROSS JOIN (
        FROM particles
        |> AGGREGATE fx.render_particles(
            pos,
            size,
            color,
            age,
            max_age,
            field_width,
            field_height,
           ) AS spark_marks
    ) CROSS JOIN (
        FROM callouts
        |> AGGREGATE fx.render_callouts(
            label,
            color,
            pos,
            age,
            max_age,
            field_width,
            field_height,
            15.0,
           ) AS callout_marks
    ) CROSS JOIN (
        FROM UNNEST(
            [
                STRUCT(
                    CAST(game.score AS STRING) AS label,
                    65.0 AS x,
                    182.0 AS y,
                    16.0 AS size,
                    '#f8fafc' AS fill,
                ),
                STRUCT(CAST(game.best AS STRING), 65.0, 248.0, 16.0, '#cbd5e1'),
                STRUCT(CAST(game.level AS STRING), 65.0, 314.0, 16.0, '#38bdf8'),
                STRUCT(CAST(game.lines AS STRING), 65.0, 380.0, 16.0, '#4ade80'),
                STRUCT(if(game.b2b, 'B2B READY', ''), 65.0, 416.0, 10.0, '#22d3ee'),
                STRUCT(
                    if(game.combo >= 1, concat('COMBO ×', CAST(game.combo + 1 AS STRING)), ''),
                    65.0,
                    434.0,
                    10.5,
                    '#facc15',
                ),
            ],
        ) AS d
        |> WHERE d.label != ''
        |> AGGREGATE mark_canvas_text(
            x => d.x,
            y => d.y,
            text => d.label,
            size => value(d.size),
            fill => value(d.fill),
            align => 'center',
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS hud_text
    ) CROSS JOIN (
        FROM one_row
        |> SELECT ui.render_overlay(
            CASE game.phase
                WHEN 'ready' THEN {
                    kind: 'card',
                    title: 'BLOCKS',
                    subtitle: 'Press Space, Enter, or Click',
                    hint: '7-bag · SRS kicks · Hold · Ghost',
                    accent: '#38bdf8',
                }
                WHEN 'paused' THEN {
                    kind: 'card',
                    title: 'PAUSED',
                    subtitle: 'Press P to resume',
                    hint: 'Press Enter or R to restart',
                    accent: '#facc15',
                }
                WHEN 'over' THEN {
                    kind: 'card',
                    title: 'GAME OVER',
                    subtitle: concat(
                        'Score ',
                        CAST(game.score AS STRING),
                        '  ·  Lines ',
                        CAST(game.lines AS STRING),
                    ),
                    hint: 'Press Enter or R to play again',
                    accent: '#f87171',
                }
                ELSE { kind: 'hidden' }
            END,
            field_width,
            field_height,
            card_w => 232.0,
            card_h => 124.0,
            backdrop_opacity => 0.35,
           ) AS overlay
    )
    |> SELECT layer(
        backdrop_marks,
        bg.card_marks,
        bg.grid_marks,
        bg.label_marks,
        mino_marks,
        spark_marks,
        callout_marks,
        hud_text,
        overlay,
        width => 624,
        height => 676,
       ) AS chart;
END;

FROM one_row
|> SELECT stage(
    field_width,
    field_height,
    grid_cols,
    grid_rows,
    cell,
    board_x,
    board_y,
    pcell,
    lock_delay,
    active,
    ghost_dist,
    game,
   ) AS chart;
