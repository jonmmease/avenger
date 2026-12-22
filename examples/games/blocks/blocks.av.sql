-- Blocks: Guideline Tetris in pure Avenger SQL (MVI + ECS).
-- Controls: Left/Right move (hold for DAS/ARR), Down soft drop, Space hard drop,
--           Up/X rotate CW, Z rotate CCW, C/Tab hold, P pause, Enter/R start/restart.

-- ============================================================================
-- 1. Declarations (Constants & Model State)
-- ============================================================================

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

DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE clock FLOAT64 DEFAULT 0.0;

DECLARE controls STRUCT<left_held BOOL, right_held BOOL, down_held BOOL, left_press BOOL, right_press BOOL, down_press BOOL, rot_cw BOOL, rot_ccw BOOL, hard_drop BOOL, hold_press BOOL, pause_press BOOL, start_press BOOL, click_start BOOL> DEFAULT STRUCT(
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
);

DECLARE das STRUCT<dir INT64, timer FLOAT64, repeating BOOL, step_x INT64> DEFAULT STRUCT(
    0,
    0.0,
    FALSE,
    0,
);

DECLARE active STRUCT<kind INT64, rot INT64, x INT64, y INT64, fall_t FLOAT64, lock_t FLOAT64, lock_resets INT64> DEFAULT STRUCT(
    0,
    0,
    3,
    0,
    0.0,
    0.0,
    0,
);

DECLARE game STRUCT<phase STRING, score INT64, best INT64, level INT64, lines INT64, hold_kind INT64, can_hold BOOL, combo INT64, b2b BOOL, clear_flash FLOAT64> DEFAULT STRUCT(
    'ready',
    0,
    0,
    1,
    0,
    0,
    TRUE,
    -1,
    FALSE,
    0.0,
);

DECLARE restart_game BOOL DEFAULT FALSE;
DECLARE in_play BOOL DEFAULT FALSE;
DECLARE head_kind INT64 DEFAULT 3;
DECLARE second_kind INT64 DEFAULT 1;
DECLARE step_hold STRUCT<kind INT64, rot INT64, x INT64, y INT64, fall_t FLOAT64, lock_t FLOAT64, lock_resets INT64, hold_kind INT64, can_hold BOOL, used_queue BOOL> DEFAULT STRUCT(
    0,
    0,
    3,
    0,
    0.0,
    0.0,
    0,
    0,
    TRUE,
    FALSE,
);
DECLARE step_move STRUCT<kind INT64, rot INT64, x INT64, y INT64, fall_t FLOAT64, lock_t FLOAT64, lock_resets INT64, moved BOOL> DEFAULT STRUCT(
    0,
    0,
    3,
    0,
    0.0,
    0.0,
    0,
    FALSE,
);
DECLARE step_rot STRUCT<kind INT64, rot INT64, x INT64, y INT64, fall_t FLOAT64, lock_t FLOAT64, lock_resets INT64, moved BOOL, rotated BOOL> DEFAULT STRUCT(
    0,
    0,
    3,
    0,
    0.0,
    0.0,
    0,
    FALSE,
    FALSE,
);
DECLARE step_drop STRUCT<kind INT64, rot INT64, x INT64, y INT64, fall_t FLOAT64, lock_t FLOAT64, lock_resets INT64, lock_now BOOL, soft_rows INT64, hard_rows INT64, rem_drop INT64> DEFAULT STRUCT(
    0,
    0,
    3,
    0,
    0.0,
    0.0,
    0,
    FALSE,
    0,
    0,
    0,
);
DECLARE clear_info STRUCT<n INT64, mid_row FLOAT64, locked_above_top BOOL> DEFAULT STRUCT(
    0,
    0.0,
    FALSE,
);
DECLARE spawn_info STRUCT<kind INT64, x INT64, y INT64, topped_out BOOL> DEFAULT STRUCT(
    3,
    3,
    0,
    FALSE,
);
DECLARE ghost_dist INT64 DEFAULT 0;

-- ============================================================================
-- 2. Static Tables (Tetrominoes, SRS Wall Kicks, Palette) & ECS Table Functions
-- ============================================================================

CREATE TABLE one_row (id INT64) AS (
    FROM UNNEST([1]) AS id
    |> SELECT id
);

-- Guideline colors and preview-box centering offsets (cx, cy) per piece kind (1..7).
CREATE TABLE palette (
    kind INT64,
    name STRING,
    fill STRING,
    hi STRING,
    lo STRING,
    cx FLOAT64,
    cy FLOAT64,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                1 AS kind,
                'I' AS name,
                '#22d3ee' AS fill,
                '#cffafe' AS hi,
                '#0e7490' AS lo,
                2.0 AS cx,
                1.5 AS cy,
            ),
            STRUCT(2, 'O', '#facc15', '#fef9c3', '#a16207', 2.0, 1.0),
            STRUCT(3, 'T', '#a855f7', '#f3e8ff', '#6b21a8', 1.5, 1.0),
            STRUCT(4, 'S', '#4ade80', '#dcfce7', '#15803d', 1.5, 1.0),
            STRUCT(5, 'Z', '#f87171', '#fee2e2', '#b91c1c', 1.5, 1.0),
            STRUCT(6, 'J', '#60a5fa', '#dbeafe', '#1d4ed8', 1.5, 1.0),
            STRUCT(7, 'L', '#fb923c', '#ffedd5', '#c2410c', 1.5, 1.0),
        ],
    ) AS p
    |> SELECT p.kind, p.name, p.fill, p.hi, p.lo, p.cx, p.cy
);

-- All 7 Guideline tetrominoes across 4 rotations (0=spawn, 1=R, 2=180, 3=L), +y down.
CREATE TABLE tetrominoes (kind INT64, rot INT64, idx INT64, dx INT64, dy INT64) AS (
    FROM UNNEST(
        [
            -- 1: I (4x4)
            STRUCT(1 AS kind, 0 AS rot, 0 AS idx, 0 AS dx, 1 AS dy),
            STRUCT(1, 0, 1, 1, 1),
            STRUCT(1, 0, 2, 2, 1),
            STRUCT(1, 0, 3, 3, 1),
            STRUCT(1, 1, 0, 2, 0),
            STRUCT(1, 1, 1, 2, 1),
            STRUCT(1, 1, 2, 2, 2),
            STRUCT(1, 1, 3, 2, 3),
            STRUCT(1, 2, 0, 0, 2),
            STRUCT(1, 2, 1, 1, 2),
            STRUCT(1, 2, 2, 2, 2),
            STRUCT(1, 2, 3, 3, 2),
            STRUCT(1, 3, 0, 1, 0),
            STRUCT(1, 3, 1, 1, 1),
            STRUCT(1, 3, 2, 1, 2),
            STRUCT(1, 3, 3, 1, 3),
            -- 2: O (2x2 centered in 4x3)
            STRUCT(2, 0, 0, 1, 0),
            STRUCT(2, 0, 1, 2, 0),
            STRUCT(2, 0, 2, 1, 1),
            STRUCT(2, 0, 3, 2, 1),
            STRUCT(2, 1, 0, 1, 0),
            STRUCT(2, 1, 1, 2, 0),
            STRUCT(2, 1, 2, 1, 1),
            STRUCT(2, 1, 3, 2, 1),
            STRUCT(2, 2, 0, 1, 0),
            STRUCT(2, 2, 1, 2, 0),
            STRUCT(2, 2, 2, 1, 1),
            STRUCT(2, 2, 3, 2, 1),
            STRUCT(2, 3, 0, 1, 0),
            STRUCT(2, 3, 1, 2, 0),
            STRUCT(2, 3, 2, 1, 1),
            STRUCT(2, 3, 3, 2, 1),
            -- 3: T (3x3)
            STRUCT(3, 0, 0, 1, 0),
            STRUCT(3, 0, 1, 0, 1),
            STRUCT(3, 0, 2, 1, 1),
            STRUCT(3, 0, 3, 2, 1),
            STRUCT(3, 1, 0, 1, 0),
            STRUCT(3, 1, 1, 1, 1),
            STRUCT(3, 1, 2, 2, 1),
            STRUCT(3, 1, 3, 1, 2),
            STRUCT(3, 2, 0, 0, 1),
            STRUCT(3, 2, 1, 1, 1),
            STRUCT(3, 2, 2, 2, 1),
            STRUCT(3, 2, 3, 1, 2),
            STRUCT(3, 3, 0, 1, 0),
            STRUCT(3, 3, 1, 0, 1),
            STRUCT(3, 3, 2, 1, 1),
            STRUCT(3, 3, 3, 1, 2),
            -- 4: S (3x3)
            STRUCT(4, 0, 0, 1, 0),
            STRUCT(4, 0, 1, 2, 0),
            STRUCT(4, 0, 2, 0, 1),
            STRUCT(4, 0, 3, 1, 1),
            STRUCT(4, 1, 0, 1, 0),
            STRUCT(4, 1, 1, 1, 1),
            STRUCT(4, 1, 2, 2, 1),
            STRUCT(4, 1, 3, 2, 2),
            STRUCT(4, 2, 0, 1, 1),
            STRUCT(4, 2, 1, 2, 1),
            STRUCT(4, 2, 2, 0, 2),
            STRUCT(4, 2, 3, 1, 2),
            STRUCT(4, 3, 0, 0, 0),
            STRUCT(4, 3, 1, 0, 1),
            STRUCT(4, 3, 2, 1, 1),
            STRUCT(4, 3, 3, 1, 2),
            -- 5: Z (3x3)
            STRUCT(5, 0, 0, 0, 0),
            STRUCT(5, 0, 1, 1, 0),
            STRUCT(5, 0, 2, 1, 1),
            STRUCT(5, 0, 3, 2, 1),
            STRUCT(5, 1, 0, 2, 0),
            STRUCT(5, 1, 1, 1, 1),
            STRUCT(5, 1, 2, 2, 1),
            STRUCT(5, 1, 3, 1, 2),
            STRUCT(5, 2, 0, 0, 1),
            STRUCT(5, 2, 1, 1, 1),
            STRUCT(5, 2, 2, 1, 2),
            STRUCT(5, 2, 3, 2, 2),
            STRUCT(5, 3, 0, 1, 0),
            STRUCT(5, 3, 1, 0, 1),
            STRUCT(5, 3, 2, 1, 1),
            STRUCT(5, 3, 3, 0, 2),
            -- 6: J (3x3)
            STRUCT(6, 0, 0, 0, 0),
            STRUCT(6, 0, 1, 0, 1),
            STRUCT(6, 0, 2, 1, 1),
            STRUCT(6, 0, 3, 2, 1),
            STRUCT(6, 1, 0, 1, 0),
            STRUCT(6, 1, 1, 2, 0),
            STRUCT(6, 1, 2, 1, 1),
            STRUCT(6, 1, 3, 1, 2),
            STRUCT(6, 2, 0, 0, 1),
            STRUCT(6, 2, 1, 1, 1),
            STRUCT(6, 2, 2, 2, 1),
            STRUCT(6, 2, 3, 2, 2),
            STRUCT(6, 3, 0, 1, 0),
            STRUCT(6, 3, 1, 1, 1),
            STRUCT(6, 3, 2, 0, 2),
            STRUCT(6, 3, 3, 1, 2),
            -- 7: L (3x3)
            STRUCT(7, 0, 0, 2, 0),
            STRUCT(7, 0, 1, 0, 1),
            STRUCT(7, 0, 2, 1, 1),
            STRUCT(7, 0, 3, 2, 1),
            STRUCT(7, 1, 0, 1, 0),
            STRUCT(7, 1, 1, 1, 1),
            STRUCT(7, 1, 2, 1, 2),
            STRUCT(7, 1, 3, 2, 2),
            STRUCT(7, 2, 0, 0, 1),
            STRUCT(7, 2, 1, 1, 1),
            STRUCT(7, 2, 2, 2, 1),
            STRUCT(7, 2, 3, 0, 2),
            STRUCT(7, 3, 0, 0, 0),
            STRUCT(7, 3, 1, 1, 0),
            STRUCT(7, 3, 2, 1, 1),
            STRUCT(7, 3, 3, 1, 2),
        ],
    ) AS t
    |> SELECT t.kind, t.rot, t.idx, t.dx, t.dy
);

-- Full Guideline SRS wall-kick table (+y down: dy negated vs math-up convention).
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
            -- JLSTZ kicks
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
            -- I-piece kicks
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

-- Static side-rail cards and 10x20 interior well grid (prebuilt once at startup).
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

-- Static HUD headers and two-column aligned controls legend (prebuilt once at startup).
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

-- Pre-joined tetrominoes + palette (eliminates per-frame palette joins in the view).
CREATE TABLE tetromino_vis (
    kind INT64,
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

-- Prebuilt static background layers (side-rail cards, 10x20 grid, static HUD & 2-col controls).
-- Computed ONCE at startup instead of every frame.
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

-- Reusable ECS table functions using COLUMN selectors (#991) for visual debris & callouts.
CREATE TABLE FUNCTION apply_gravity(
    src ANY TABLE,
    vy COLUMN<FLOAT64> OF src,
    g FLOAT64,
    step_dt FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(vy) = vy + g * step_dt
);

CREATE TABLE FUNCTION integrate_pos(
    src ANY TABLE,
    x COLUMN<FLOAT64> OF src,
    y COLUMN<FLOAT64> OF src,
    vx COLUMN<FLOAT64> OF src,
    vy COLUMN<FLOAT64> OF src,
    step_dt FLOAT64,
) AS (
    FROM src
    |> SET
        COLUMN(x) = x + vx * step_dt,
        COLUMN(y) = y + vy * step_dt,
);

CREATE TABLE FUNCTION age_and_prune(
    src ANY TABLE,
    age COLUMN<FLOAT64> OF src,
    max_age COLUMN<FLOAT64> OF src,
    step_dt FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(age) = age + step_dt
    |> WHERE age < max_age
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Lift raw keyboard and stage-click events into per-action intents; PARTITION BY action
-- suppresses OS key-repeats (protecting DAS/ARR and discrete actions) and stray releases.
CREATE EVENT STREAM inputs AS (
    FROM avenger.events
    |> WHERE type IN ('key_press', 'key_release', 'pointer_press')
    |> EXTEND
        CASE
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
            tap AS type = 'pointer_press'
    )
    |> WHERE phase IN ('press', 'tap')
        OR (phase = 'release' AND action IN ('left', 'right', 'down'))
    |> SELECT action, phase IN ('press', 'tap') AS down
);

-- ============================================================================
-- 4. Model Reducer (Clock, Controls Fold & DAS/ARR Repeat Timer)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);
SET clock = avenger.previous.clock + dt OPTIONS (every = 'frame');

SET controls = (
    FROM new_events(inputs)
    |> AGGREGATE
        any_value(down HAVING MAX if(action = 'left', seq, -1)) AS next_left,
        any_value(down HAVING MAX if(action = 'right', seq, -1)) AS next_right,
        any_value(down HAVING MAX if(action = 'down', seq, -1)) AS next_down,
        countif(action = 'left') > 0 AS has_left,
        countif(action = 'right') > 0 AS has_right,
        countif(action = 'down') > 0 AS has_down,
        countif(action = 'left' AND down) > 0 AS left_press,
        countif(action = 'right' AND down) > 0 AS right_press,
        countif(action = 'down' AND down) > 0 AS down_press,
        countif(action = 'rot_cw') > 0 AS rot_cw,
        countif(action = 'rot_ccw') > 0 AS rot_ccw,
        countif(action = 'hard_drop') > 0 AS hard_drop,
        countif(action = 'hold') > 0 AS hold_press,
        countif(action = 'pause') > 0 AS pause_press,
        countif(action = 'start') > 0 AS start_press,
        countif(action = 'click') > 0 AS click_start,
    |> EXTEND avenger.previous.controls AS old
    |> SELECT AS STRUCT
        if(has_left, next_left, old.left_held) AS left_held,
        if(has_right, next_right, old.right_held) AS right_held,
        if(has_down, next_down, old.down_held) AS down_held,
        left_press,
        right_press,
        down_press,
        rot_cw,
        rot_ccw,
        hard_drop,
        hold_press,
        pause_press,
        start_press,
        click_start,
) OPTIONS (every = 'frame');

-- Delayed Auto-Shift (DAS) + Auto-Repeat Rate (ARR) for responsive horizontal movement.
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
        if(fresh_tap OR next_dir = 0 OR next_dir != old.dir, 0.0, old.timer + dt) AS raw_t,
        if(fresh_tap OR next_dir = 0 OR next_dir != old.dir, FALSE, old.repeating) AS was_rep,
    |> EXTEND
        CASE
            WHEN fresh_tap THEN next_dir
            WHEN next_dir = 0 THEN 0
            WHEN NOT was_rep AND raw_t >= das_delay THEN next_dir
            WHEN was_rep AND raw_t >= arr_rate THEN next_dir
            ELSE 0
        END AS step_x,
        CASE
            WHEN fresh_tap OR next_dir = 0 OR next_dir != old.dir THEN 0.0
            WHEN NOT was_rep AND raw_t >= das_delay THEN raw_t - das_delay
            WHEN was_rep AND raw_t >= arr_rate THEN raw_t - arr_rate
            ELSE raw_t
        END AS final_t,
        CASE
            WHEN fresh_tap OR next_dir = 0 OR next_dir != old.dir THEN FALSE
            WHEN NOT was_rep AND raw_t >= das_delay THEN TRUE
            ELSE was_rep
        END AS final_rep,
    |> SELECT AS STRUCT next_dir AS dir, final_t AS timer, final_rep AS repeating, step_x
) OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (7-Bag Queue, Active Piece Pipeline, Relational Board & FX)
-- ============================================================================

-- Start from Ready (Enter/R/Space/click) or restart from Game Over (Enter/R only,
-- so a late Space hard-drop tap never dismisses the Game Over screen by accident).
SET restart_game = ((avenger.previous.game.phase = 'ready'
    AND (controls.start_press OR controls.hard_drop OR controls.click_start))
    OR (avenger.previous.game.phase IN ('over', 'paused') AND controls.start_press)) OPTIONS (
    every = 'frame',
);

SET in_play = avenger.previous.game.phase = 'playing'
    AND NOT restart_game
    AND NOT controls.pause_press OPTIONS (every = 'frame');

-- Peek the top two pieces in the 7-bag queue (fallback ensures valid kind even on frame 0).
SET head_kind = coalesce(
    (
        FROM avenger.previous.queue
        |> WHERE idx = 0
        |> AGGREGATE any_value(kind)
    ),
    3,
) OPTIONS (every = 'frame');

SET second_kind = coalesce(
    (
        FROM avenger.previous.queue
        |> WHERE idx = 1
        |> AGGREGATE any_value(kind)
    ),
    1,
) OPTIONS (every = 'frame');

-- Step 5a: Hold swap (once per locked piece).
SET step_hold = (
    FROM one_row
    |> EXTEND
        avenger.previous.active AS a,
        avenger.previous.game AS g,
        in_play AND controls.hold_press AND avenger.previous.game.can_hold AS do_hold,
    |> EXTEND
        if(do_hold, if(g.hold_kind > 0, g.hold_kind, head_kind), a.kind) AS k,
    |> SELECT AS STRUCT
        k AS kind,
        if(do_hold, 0, a.rot) AS rot,
        if(do_hold, 3, a.x) AS x,
        if(do_hold, if(k = 1, -1, 0), a.y) AS y,
        if(do_hold, 0.0, a.fall_t) AS fall_t,
        if(do_hold, 0.0, a.lock_t) AS lock_t,
        if(do_hold, 0, a.lock_resets) AS lock_resets,
        if(do_hold, a.kind, g.hold_kind) AS hold_kind,
        if(do_hold, FALSE, g.can_hold) AS can_hold,
        do_hold AND g.hold_kind = 0 AS used_queue,
) OPTIONS (every = 'frame');

-- Step 5b: Horizontal move via relational bounds + board anti-join (0 rows when stationary).
SET step_move = (
    FROM tetrominoes AS t
    |> WHERE in_play AND das.step_x != 0 AND t.kind = step_hold.kind AND t.rot = step_hold.rot
    |> EXTEND step_hold.x + das.step_x + t.dx AS c, step_hold.y + t.dy AS r
    |> LEFT JOIN avenger.previous.board AS b ON b.col = c AND b.row = r
    |> AGGREGATE
        count(*) = 4
            AND countif(c < 0 OR c >= grid_cols OR r >= grid_rows OR b.col IS NOT NULL) = 0 AS ok,
    |> EXTEND in_play AND das.step_x != 0 AND ok AS moved
    |> SELECT AS STRUCT
        step_hold.kind AS kind,
        step_hold.rot AS rot,
        if(moved, step_hold.x + das.step_x, step_hold.x) AS x,
        step_hold.y AS y,
        step_hold.fall_t AS fall_t,
        step_hold.lock_t AS lock_t,
        step_hold.lock_resets AS lock_resets,
        moved,
) OPTIONS (every = 'frame');

-- Step 5c: SRS rotation + 5-attempt wall-kick resolution (0 rows when not rotating).
SET step_rot = (
    FROM one_row
    |> EXTEND
        if(in_play, if(controls.rot_cw, 1, if(controls.rot_ccw, -1, 0)), 0) AS rot_dir,
    |> EXTEND mod(step_move.rot + rot_dir + 4, 4) AS target_rot
    |> CROSS JOIN (
        FROM srs_kicks AS k
        |> WHERE in_play
            AND (controls.rot_cw OR controls.rot_ccw)
            AND step_move.kind != 2
            AND k.is_i = (step_move.kind = 1)
            AND k.from_rot = step_move.rot
            AND k.to_rot
                = mod(
                    step_move.rot
                        + if(in_play, if(controls.rot_cw, 1, if(controls.rot_ccw, -1, 0)), 0)
                        + 4,
                    4,
                )
        |> JOIN tetrominoes AS t ON t.kind = step_move.kind AND t.rot = k.to_rot
        |> EXTEND step_move.x + k.dx + t.dx AS c, step_move.y + k.dy + t.dy AS r
        |> LEFT JOIN avenger.previous.board AS b ON b.col = c AND b.row = r
        |> AGGREGATE countif(c < 0 OR c >= grid_cols OR r >= grid_rows OR b.col IS NOT NULL) AS hits
           GROUP BY k.attempt, k.dx, k.dy
        |> WHERE hits = 0
        |> AGGREGATE
            count(*) > 0 AS found,
            coalesce(any_value(dx HAVING MIN attempt), 0) AS kdx,
            coalesce(any_value(dy HAVING MIN attempt), 0) AS kdy,
       ) AS kick
    |> EXTEND rot_dir != 0 AND step_move.kind != 2 AND kick.found AS rotated
    |> SELECT AS STRUCT
        step_move.kind AS kind,
        if(rotated, target_rot, step_move.rot) AS rot,
        if(rotated, step_move.x + kick.kdx, step_move.x) AS x,
        if(rotated, step_move.y + kick.kdy, step_move.y) AS y,
        step_move.fall_t AS fall_t,
        step_move.lock_t AS lock_t,
        step_move.lock_resets AS lock_resets,
        step_move.moved AS moved,
        rotated,
) OPTIONS (every = 'frame');

-- Step 5d: Single-query vertical clearance (exact ghost drop even under overhangs),
-- gravity, soft/hard drop, and Guideline lock delay.
SET step_drop = (
    FROM tetrominoes AS t
    |> WHERE t.kind = step_rot.kind AND t.rot = step_rot.rot
    |> EXTEND step_rot.x + t.dx AS c, step_rot.y + t.dy AS r
    |> LEFT JOIN avenger.previous.board AS b ON b.col = c AND b.row > r
    |> AGGREGATE coalesce(min(b.row), grid_rows) - 1 - r AS cell_drop GROUP BY t.idx, r
    |> AGGREGATE coalesce(min(cell_drop), 0) AS drop_dist
    |> EXTEND
        greatest(0.06, 0.85 * pow(0.82, avenger.previous.game.level - 1)) AS base_iv,
    |> EXTEND
        if(controls.down_held, least(base_iv / 12.0, 0.045), base_iv) AS eff_iv,
        in_play AND controls.hard_drop AS do_hard,
        in_play AND controls.down_press AND NOT controls.down_held AS tap_down,
    |> EXTEND
        if(in_play AND NOT do_hard, step_rot.fall_t + dt, 0.0) AS raw_fall_t,
    |> EXTEND
        if(
            NOT in_play,
            0,
            if(
                do_hard,
                drop_dist,
                least(
                    CAST(floor(raw_fall_t / eff_iv) AS INT64) + if(tap_down, 1, 0),
                    drop_dist,
                ),
            ),
        ) AS step_rows,
    |> EXTEND
        drop_dist - step_rows AS rem_drop,
        step_rot.y + step_rows AS y_next,
    |> EXTEND
        CASE
            WHEN NOT in_play THEN step_rot.lock_t
            WHEN do_hard THEN lock_delay
            WHEN rem_drop > 0 OR step_rows > 0 THEN 0.0
            WHEN (step_rot.moved OR step_rot.rotated)
                AND step_rot.lock_resets < max_lock_resets THEN 0.0
            ELSE step_rot.lock_t + dt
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
    |> SELECT AS STRUCT
        step_rot.kind AS kind,
        step_rot.rot AS rot,
        step_rot.x AS x,
        y_next AS y,
        if(
            NOT in_play,
            step_rot.fall_t,
            if(
                rem_drop = 0 OR do_hard,
                0.0,
                greatest(0.0, raw_fall_t - CAST(step_rows AS FLOAT64) * eff_iv),
            ),
        ) AS fall_t,
        lock_t_next AS lock_t,
        lock_resets_next AS lock_resets,
        lock_now,
        if(in_play AND NOT do_hard AND (controls.down_held OR tap_down), step_rows, 0) AS soft_rows,
        if(do_hard, drop_dist, 0) AS hard_rows,
        rem_drop,
) OPTIONS (every = 'frame');

-- Step 5e: Relational line-clear detection (only runs on frames when a piece locks).
CREATE TABLE clear_rows (row INT64)
OPTIONS (every = 'frame') AS (
    FROM (
        FROM avenger.previous.board
        |> WHERE step_drop.lock_now
        |> SELECT col, row
        |> UNION ALL (
            FROM tetrominoes AS t
            |> WHERE step_drop.lock_now
                AND t.kind = step_drop.kind
                AND t.rot = step_drop.rot
                AND step_drop.y + t.dy >= 0
            |> SELECT step_drop.x + t.dx AS col, step_drop.y + t.dy AS row
           )
    ) AS m
    |> AGGREGATE count(*) AS n GROUP BY row
    |> WHERE n >= grid_cols
    |> SELECT row
);

SET clear_info = (
    FROM clear_rows
    |> AGGREGATE
        count(*) AS n,
        coalesce(avg(CAST(row AS FLOAT64)), 0.0) AS mid_row,
    |> EXTEND
        step_drop.lock_now
            AND (
                FROM tetrominoes AS t
                |> WHERE t.kind = step_drop.kind AND t.rot = step_drop.rot
                |> AGGREGATE max(step_drop.y + t.dy) < 0
            ) AS locked_above_top,
    |> SELECT AS STRUCT n, mid_row, locked_above_top
) OPTIONS (every = 'frame');

-- Step 5f: Board table (10x20 occupied cells with cached colors) — lock, drop full rows, compact.
CREATE TABLE board (
    col INT64,
    row INT64,
    kind INT64,
    fill STRING,
    hi STRING,
    lo STRING,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.board
    |> WHERE NOT restart_game AND NOT step_drop.lock_now
    |> SELECT col, row, kind, fill, hi, lo
    |> UNION ALL (
        FROM (
            FROM avenger.previous.board
            |> WHERE NOT restart_game AND step_drop.lock_now
            |> SELECT col, row, kind, fill, hi, lo
            |> UNION ALL (
                FROM tetromino_vis AS t
                |> WHERE NOT restart_game
                    AND step_drop.lock_now
                    AND t.kind = step_drop.kind
                    AND t.rot = step_drop.rot
                    AND step_drop.y + t.dy >= 0
                |> SELECT
                    step_drop.x + t.dx AS col,
                    step_drop.y + t.dy AS row,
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

-- Step 5g: Next-piece spawn & top-out collision check (only scans board on lock frames).
SET spawn_info = (
    FROM one_row
    |> EXTEND
        if(restart_game, head_kind, if(step_hold.used_queue, second_kind, head_kind)) AS k,
    |> EXTEND 3 AS sx, if(k = 1, -1, 0) AS sy
    |> CROSS JOIN (
        FROM tetrominoes AS t
        |> WHERE step_drop.lock_now
            AND t.kind
                = if(
                    restart_game,
                    head_kind,
                    if(step_hold.used_queue, second_kind, head_kind),
                )
            AND t.rot = 0
        |> EXTEND
            3 + t.dx AS c,
            if(t.kind = 1, -1, 0) + t.dy AS r,
        |> LEFT JOIN board AS b ON b.col = c AND b.row = r
        |> AGGREGATE countif(b.col IS NOT NULL) > 0 AS blocked
       ) AS chk
    |> SELECT AS STRUCT
        k AS kind,
        sx AS x,
        sy AS y,
        step_drop.lock_now AND (chk.blocked OR clear_info.locked_above_top) AS topped_out,
) OPTIONS (every = 'frame');

-- Commit active piece for this frame.
SET active = (
    FROM one_row
    |> EXTEND
        restart_game OR (step_drop.lock_now AND NOT spawn_info.topped_out) AS do_spawn,
    |> SELECT AS STRUCT
        if(do_spawn, spawn_info.kind, step_drop.kind) AS kind,
        if(do_spawn, 0, step_drop.rot) AS rot,
        if(do_spawn, spawn_info.x, step_drop.x) AS x,
        if(do_spawn, spawn_info.y, step_drop.y) AS y,
        if(do_spawn, 0.0, step_drop.fall_t) AS fall_t,
        if(do_spawn, 0.0, step_drop.lock_t) AS lock_t,
        if(do_spawn, 0, step_drop.lock_resets) AS lock_resets,
) OPTIONS (every = 'frame');

-- Exact ghost drop distance: reuses step_drop.rem_drop on 99% of frames, recomputes on spawn/lock.
SET ghost_dist = if(
    NOT restart_game AND NOT step_drop.lock_now,
    step_drop.rem_drop,
    coalesce(
        (
            FROM tetrominoes AS t
            |> WHERE active.kind > 0 AND t.kind = active.kind AND t.rot = active.rot
            |> EXTEND active.x + t.dx AS c, active.y + t.dy AS r
            |> LEFT JOIN board AS b ON b.col = c AND b.row > r
            |> AGGREGATE coalesce(min(b.row), grid_rows) - 1 - r AS cell_drop GROUP BY t.idx, r
            |> AGGREGATE min(cell_drop)
        ),
        0,
    ),
) OPTIONS (every = 'frame');

-- Step 5h: 7-bag randomizer queue — always keeps 8..14 pieces so the 3-piece Next preview is full.
CREATE TABLE queue (idx INT64, kind INT64)
OPTIONS (every = 'frame') AS (
    FROM (
        FROM one_row
        |> EXTEND
            if(restart_game, 1, 0)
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
                FROM UNNEST([1, 2, 3, 4, 5, 6, 7]) AS k
                |> EXTEND rand() AS r
                |> EXTEND row_number() OVER (ORDER BY r) - 1 AS off
                |> SELECT off AS idx, k AS kind, 1 AS src
               )
        ) AS u
       ) AS q
    |> WHERE (q.src = 0 AND q.idx >= cfg.consumed) OR (q.src = 1 AND rem_n <= 7)
    |> SELECT if(q.src = 0, q.idx - cfg.consumed, rem_n + q.idx) AS idx, q.kind AS kind
);

-- Step 5i: Atomic game state reducer (phase, Guideline scoring, Back-to-Back, Combo, Level).
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        CASE
            WHEN restart_game THEN 'playing'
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
            restart_game,
            -1,
            if(step_drop.lock_now, if(clear_info.n > 0, old.combo + 1, -1), old.combo),
        ) AS next_combo,
        if(
            restart_game,
            FALSE,
            if(
                step_drop.lock_now AND clear_info.n > 0,
                is_tetris,
                old.b2b,
            ),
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
        if(restart_game, 0, old.score + gained) AS next_score,
        if(restart_game, 0, old.lines + if(step_drop.lock_now, clear_info.n, 0)) AS next_lines,
    |> SELECT AS STRUCT
        next_phase AS phase,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        1 + CAST(floor(next_lines / 10.0) AS INT64) AS level,
        next_lines AS lines,
        if(restart_game, 0, step_hold.hold_kind) AS hold_kind,
        if(restart_game OR step_drop.lock_now, TRUE, step_hold.can_hold) AS can_hold,
        next_combo AS combo,
        next_b2b AS b2b,
        if(
            restart_game,
            0.0,
            if(
                step_drop.lock_now AND clear_info.n > 0,
                0.24,
                greatest(old.clear_flash - dt, 0.0),
            ),
        ) AS clear_flash,
) OPTIONS (every = 'frame');

-- Step 5j: Brick-burst particles & floating clear callouts using reusable COLUMN table functions.
CREATE TABLE particles (
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    size FLOAT64,
    fill STRING,
    age FLOAT64,
    max_age FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.particles
    |> WHERE NOT restart_game
    |> CALL apply_gravity(vy, 440.0, dt)
    |> CALL integrate_pos(x, y, vx, vy, dt)
    |> CALL age_and_prune(age, max_age, dt)
    |> SELECT x, y, vx, vy, size, fill, age, max_age
    |> UNION ALL (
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
                    AND step_drop.y + t.dy >= 0
                |> SELECT
                    step_drop.x + t.dx AS col,
                    step_drop.y + t.dy AS row,
                    step_drop.kind AS kind,
               )
        ) AS m
        |> JOIN clear_rows AS f ON f.row = m.row
        |> JOIN palette AS p ON p.kind = m.kind
        |> CROSS JOIN UNNEST([0, 1]) AS shard
        |> SELECT
            board_x + (m.col + 0.25 + shard * 0.5) * cell AS x,
            board_y + (m.row + 0.5) * cell AS y,
            (m.col - 4.5) * 26.0 + (rand() - 0.5) * 90.0 AS vx,
            -80.0 - rand() * 140.0 AS vy,
            5.5 + rand() * 3.5 AS size,
            p.fill AS fill,
            0.0 AS age,
            0.48 + rand() * 0.22 AS max_age,
       )
);

CREATE TABLE callouts (
    label STRING,
    fill STRING,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    age FLOAT64,
    max_age FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.callouts
    |> WHERE NOT restart_game
    |> CALL integrate_pos(x, y, vx, vy, dt)
    |> CALL age_and_prune(age, max_age, dt)
    |> SELECT label, fill, x, y, vx, vy, age, max_age
    |> UNION ALL (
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
            END AS fill,
            board_x + grid_cols * cell / 2.0 AS x,
            board_y + clear_info.mid_row * cell + 8.0 AS y,
            0.0 AS vx,
            -38.0 AS vy,
            0.0 AS age,
            0.95 AS max_age,
       )
);

-- ============================================================================
-- 6. Pure Focusable View (MVI)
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
    active STRUCT<kind INT64, rot INT64, x INT64, y INT64, fall_t FLOAT64, lock_t FLOAT64, lock_resets INT64> NOT AGGREGATE,
    ghost_dist INT64 NOT AGGREGATE,
    game STRUCT<phase STRING, score INT64, best INT64, level INT64, lines INT64, hold_kind INT64, can_hold BOOL, combo INT64, b2b BOOL, clear_flash FLOAT64> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM (
        -- Background canvas and reactive well bezel (flashes cyan on line clear).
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
        -- All beveled minos (ghost + locked board + active piece + Hold & Next) in 2 rect layers.
        FROM (
            -- Ghost piece landing silhouette (drawn first so active/locked minos sit cleanly on top)
            FROM tetromino_vis AS t
            |> WHERE game.phase IN ('playing', 'paused')
                AND active.kind > 0
                AND ghost_dist > 0
                AND t.kind = active.kind
                AND t.rot = active.rot
                AND active.y + ghost_dist + t.dy >= 0
            |> SELECT
                board_x + (active.x + t.dx) * cell + 1.4 AS x,
                board_y + (active.y + ghost_dist + t.dy) * cell + 1.4 AS y,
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
                    AND active.kind > 0
                    AND t.kind = active.kind
                    AND t.rot = active.rot
                    AND active.y + t.dy >= 0
                |> SELECT
                    board_x + (active.x + t.dx) * cell + 0.8 AS x,
                    board_y + (active.y + t.dy) * cell + 0.8 AS y,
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
                |> WHERE game.hold_kind > 0 AND t.kind = game.hold_kind AND t.rot = 0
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
            |> UNION ALL (
                -- Line-clear burst shards
                FROM particles AS pt
                |> SELECT
                    pt.x - pt.size / 2.0 AS x,
                    pt.y - pt.size / 2.0 AS y,
                    pt.size AS sz,
                    pt.fill AS fill,
                    pt.fill AS hi,
                    pt.fill AS lo,
                    greatest(1.0 - pt.age / pt.max_age, 0.0) AS op,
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
        -- Frosted rounded overlay card for Ready / Paused / Game Over (0 rows while playing).
        FROM one_row
        |> WHERE game.phase != 'playing'
        |> AGGREGATE mark_canvas_rect(
            x => 142.0,
            y => 186.0,
            width => 196.0,
            height => 126.0,
            corner_radius => 10,
            fill => '#0f172a',
            stroke => '#475569',
            stroke_width => 1.5,
            opacity => 0.94,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS overlay_card
    ) CROSS JOIN (
        -- Dynamic center-aligned HUD readouts, overlays, and floating line-clear callouts.
        FROM (
            FROM UNNEST(
                [
                    STRUCT(
                        CAST(game.score AS STRING) AS label,
                        65.0 AS x,
                        182.0 AS y,
                        16.0 AS size,
                        '#f8fafc' AS fill,
                        1.0 AS op,
                    ),
                    STRUCT(CAST(game.best AS STRING), 65.0, 248.0, 16.0, '#cbd5e1', 1.0),
                    STRUCT(CAST(game.level AS STRING), 65.0, 314.0, 16.0, '#38bdf8', 1.0),
                    STRUCT(CAST(game.lines AS STRING), 65.0, 380.0, 16.0, '#4ade80', 1.0),
                    STRUCT(if(game.b2b, 'B2B READY', ''), 65.0, 416.0, 10.0, '#22d3ee', 1.0),
                    STRUCT(
                        if(game.combo >= 1, concat('COMBO ×', CAST(game.combo + 1 AS STRING)), ''),
                        65.0,
                        434.0,
                        10.5,
                        '#facc15',
                        1.0,
                    ),
                    STRUCT(
                        CASE game.phase
                            WHEN 'ready' THEN 'BLOCKS'
                            WHEN 'paused' THEN 'PAUSED'
                            WHEN 'over' THEN 'GAME OVER'
                            ELSE ''
                        END,
                        board_x + grid_cols * cell / 2.0,
                        224.0,
                        22.0,
                        CASE game.phase
                            WHEN 'over' THEN '#f87171'
                            WHEN 'paused' THEN '#facc15'
                            ELSE '#38bdf8'
                        END,
                        1.0,
                    ),
                    STRUCT(
                        CASE game.phase
                            WHEN 'ready' THEN 'Press Space, Enter, or Click'
                            WHEN 'paused' THEN 'Press P to resume'
                            WHEN 'over' THEN concat(
                                'Score ',
                                CAST(game.score AS STRING),
                                '  ·  Lines ',
                                CAST(game.lines AS STRING),
                            )
                            ELSE ''
                        END,
                        board_x + grid_cols * cell / 2.0,
                        254.0,
                        11.0,
                        '#e2e8f0',
                        1.0,
                    ),
                    STRUCT(
                        CASE game.phase
                            WHEN 'ready' THEN '7-bag · SRS kicks · Hold · Ghost'
                            WHEN 'paused' THEN 'Press Enter or R to restart'
                            WHEN 'over' THEN 'Press Enter or R to play again'
                            ELSE ''
                        END,
                        board_x + grid_cols * cell / 2.0,
                        278.0,
                        10.5,
                        '#94a3b8',
                        1.0,
                    ),
                ],
            ) AS d
            |> WHERE d.label != ''
            |> SELECT d.label, d.x, d.y, d.size, d.fill, d.op
            |> UNION ALL (
                FROM callouts AS c
                |> SELECT
                    c.label AS label,
                    c.x AS x,
                    c.y AS y,
                    15.0 AS size,
                    c.fill AS fill,
                    greatest(1.0 - c.age / c.max_age, 0.0) AS op,
               )
        ) AS txt
        |> AGGREGATE mark_canvas_text(
            x => txt.x,
            y => txt.y,
            text => txt.label,
            size => value(txt.size),
            fill => value(txt.fill),
            opacity => value(txt.op),
            align => 'center',
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS hud_text
    )
    |> SELECT layer(
        backdrop_marks,
        bg.card_marks,
        bg.grid_marks,
        bg.label_marks,
        mino_marks,
        overlay_card,
        hud_text,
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
