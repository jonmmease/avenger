-- Bricks: Arcade Breakout in pure Avenger SQL (MVI + Bevy-ECS + Streams).
-- Controls: Mouse or Left/Right (A/D) move paddle, Click or Space launch/serve,
--           P/Esc pause, Enter/R restart.
--
-- Architecture (MVI + Bevy-ECS + Streams):
--   1. Types, constants, and static world config (`level_bricks`, `static_bg`)
--   2. Time & MVI intents (`tick`, `intents` -> frame-coalesced `STREAM_REDUCE` `controls`)
--   3. Collisions & domain/FX event streams (`ball_steps`, `brick_hits`, `powerup_steps`,
--      `brick_broken`, `powerup_caught`, `spawn_particles`, `spawn_callouts`)
--   4. Game state reducer & transitions (`game`, `paddle`, `restarted`, `load_level`)
--   5. Entity systems (`bricks`, `balls`, `powerups`, `particles`, `callouts`)
--   6. Pure focusable view component (`stage`) using shared `fx` and `ui` plot helpers

IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;
IMPORT MODULE fx;
IMPORT MODULE ui;

-- ============================================================================
-- 1. Types, Constants & Static World Config
-- ============================================================================

CREATE TYPE BricksPhase AS 'ready' | 'serving' | 'playing' | 'paused' | 'over';
CREATE TYPE PowerupKind AS 'W' | 'F' | 'M';

CREATE TYPE Controls AS STRUCT<left_held BOOL, right_held BOOL, pointer_x FLOAT64, has_pointer BOOL, launch_press BOOL, pause_press BOOL, start_press BOOL,>;

CREATE TYPE PaddleState AS STRUCT<x FLOAT64, w FLOAT64, vx FLOAT64>;

CREATE TYPE GameState AS STRUCT<types.GameBase<BricksPhase>.*, level INT64, lives INT64, combo INT64, expand_t FLOAT64, pierce_t FLOAT64, bricks_left INT64, hit_flash FLOAT64,>;

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 520.0;
DECLARE wall_l FLOAT64 DEFAULT 20.0;
DECLARE wall_r FLOAT64 DEFAULT 460.0;
DECLARE wall_t FLOAT64 DEFAULT 56.0;
DECLARE drain_y FLOAT64 DEFAULT 534.0;

DECLARE brick_w FLOAT64 DEFAULT 40.0;
DECLARE brick_h FLOAT64 DEFAULT 16.0;
DECLARE brick_gap FLOAT64 DEFAULT 3.0;
DECLARE bricks_x FLOAT64 DEFAULT 26.5;
DECLARE bricks_y FLOAT64 DEFAULT 92.0;

DECLARE paddle_y FLOAT64 DEFAULT 476.0;
DECLARE paddle_h FLOAT64 DEFAULT 12.0;
DECLARE base_paddle_w FLOAT64 DEFAULT 74.0;
DECLARE wide_paddle_w FLOAT64 DEFAULT 112.0;
DECLARE paddle_speed FLOAT64 DEFAULT 380.0;

DECLARE ball_r FLOAT64 DEFAULT 5.5;
DECLARE base_speed FLOAT64 DEFAULT 265.0;
DECLARE max_speed FLOAT64 DEFAULT 440.0;

-- Three handcrafted looping level layouts (hp: 1=standard, 2=armored, -1=indestructible bumper).
CREATE TABLE level_bricks (
    level INT64,
    id INT64,
    col INT64,
    row INT64,
    hp INT64,
    pts INT64,
    fill STRING,
    hi STRING,
    lo STRING,
) AS (
    -- Level 1: Classic rainbow (5 rows x 10 cols = 50 bricks)
    FROM UNNEST(generate_array(0, 4)) AS r
    |> CROSS JOIN UNNEST(generate_array(0, 9)) AS c
    |> SELECT
        1 AS level,
        r * 10 + c AS id,
        c AS col,
        r AS row,
        1 AS hp,
        (5 - r) * 10 AS pts,
        CASE r
            WHEN 0 THEN '#f87171'
            WHEN 1 THEN '#fb923c'
            WHEN 2 THEN '#facc15'
            WHEN 3 THEN '#4ade80'
            ELSE '#38bdf8'
        END AS fill,
        CASE r
            WHEN 0 THEN '#fee2e2'
            WHEN 1 THEN '#ffedd5'
            WHEN 2 THEN '#fef9c3'
            WHEN 3 THEN '#dcfce7'
            ELSE '#e0f2fe'
        END AS hi,
        CASE r
            WHEN 0 THEN '#b91c1c'
            WHEN 1 THEN '#c2410c'
            WHEN 2 THEN '#a16207'
            WHEN 3 THEN '#15803d'
            ELSE '#0369a1'
        END AS lo,
    |> UNION ALL (
        -- Level 2: Armored fortress arch with soft interior core
        FROM UNNEST(generate_array(0, 5)) AS r
        |> CROSS JOIN UNNEST(generate_array(0, 9)) AS c
        |> WHERE NOT (r = 5 AND c IN (3, 4, 5, 6))
        |> EXTEND (r = 0 OR r = 4 OR c IN (0, 9)) AS armored
        |> SELECT
            2 AS level,
            100 + r * 10 + c AS id,
            c AS col,
            r AS row,
            if(armored, 2, 1) AS hp,
            if(armored, 50, 25) AS pts,
            if(armored, '#94a3b8', if(mod(c + r, 2) = 0, '#a855f7', '#ec4899')) AS fill,
            if(armored, '#f1f5f9', if(mod(c + r, 2) = 0, '#f3e8ff', '#fce7f3')) AS hi,
            if(armored, '#475569', if(mod(c + r, 2) = 0, '#6b21a8', '#be185d')) AS lo,
       )
    |> UNION ALL (
        -- Level 3: Diamond vault with steel bank-shot bumpers
        FROM UNNEST(generate_array(0, 6)) AS r
        |> CROSS JOIN UNNEST(generate_array(0, 9)) AS c
        |> EXTEND abs(c - 4.5) + abs(r - 3.0) AS d
        |> WHERE d <= 5.5
        |> EXTEND (r = 6 AND c IN (2, 7)) AS bumper
        |> EXTEND (NOT bumper AND r <= 1) AS armored
        |> SELECT
            3 AS level,
            200 + r * 10 + c AS id,
            c AS col,
            r AS row,
            if(bumper, -1, if(armored, 2, 1)) AS hp,
            if(bumper, 0, if(armored, 60, 30)) AS pts,
            CASE
                WHEN bumper THEN '#64748b'
                WHEN armored THEN '#cbd5e1'
                WHEN mod(r, 3) = 0 THEN '#22d3ee'
                WHEN mod(r, 3) = 1 THEN '#facc15'
                ELSE '#fb7185'
            END AS fill,
            CASE
                WHEN bumper THEN '#94a3b8'
                WHEN armored THEN '#f8fafc'
                WHEN mod(r, 3) = 0 THEN '#cffafe'
                WHEN mod(r, 3) = 1 THEN '#fef9c3'
                ELSE '#ffe4e6'
            END AS hi,
            CASE
                WHEN bumper THEN '#334155'
                WHEN armored THEN '#475569'
                WHEN mod(r, 3) = 0 THEN '#0e7490'
                WHEN mod(r, 3) = 1 THEN '#a16207'
                ELSE '#be123c'
            END AS lo,
       )
);

-- Prebuilt static background layers (arena frame, header rail, grid, HUD labels).
CREATE TABLE static_bg AS (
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
                x => wall_l - 3.0,
                y => wall_t - 3.0,
                width => wall_r - wall_l + 6.0,
                height => field_height - wall_t - 8.0,
                corner_radius => 6,
                fill => '#0f172a',
                stroke => '#334155',
                stroke_width => 2.0,
                interactive => FALSE,
            ),
           ) AS frame_marks
    ) CROSS JOIN (
        FROM UNNEST(generate_array(1, 10)) AS i
        |> SELECT 20.0 + i * 40.0 AS x, wall_t AS y, 0.6 AS w, field_height - wall_t - 12.0 AS h
        |> UNION ALL (
            FROM UNNEST(generate_array(1, 11)) AS i
            |> SELECT wall_l AS x, wall_t + i * 38.0 AS y, wall_r - wall_l AS w, 0.6 AS h
           )
        |> AGGREGATE mark_canvas_rect(
            x => x,
            y => y,
            width => w,
            height => h,
            fill => '#1e293b',
            opacity => 0.42,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS grid_marks
    ) CROSS JOIN (
        FROM UNNEST(
            [
                STRUCT(
                    'left' AS align,
                    'SCORE' AS label,
                    24.0 AS x,
                    20.0 AS y,
                    9.5 AS size,
                    '#64748b' AS fill,
                ),
                STRUCT('left', 'BEST', 112.0, 20.0, 9.5, '#64748b'),
                STRUCT('center', 'BRICKS', 240.0, 22.0, 12.5, '#94a3b8'),
                STRUCT('right', 'LVL', 354.0, 20.0, 9.5, '#64748b'),
                STRUCT('right', 'LIVES', 456.0, 20.0, 9.5, '#64748b'),
            ],
        ) AS l
        |> AGGREGATE layer(
            mark_canvas_text(
                x => l.x,
                y => l.y,
                text => if(l.align = 'left', l.label, NULL),
                size => value(l.size),
                fill => value(l.fill),
                align => 'left',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_text(
                x => l.x,
                y => l.y,
                text => if(l.align = 'center', l.label, NULL),
                size => value(l.size),
                fill => value(l.fill),
                align => 'center',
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
    |> SELECT frame_marks, grid_marks, label_marks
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

-- Lift keyboard and pointer events into per-channel intents; PARTITION BY channel
-- suppresses OS key-repeats and stray releases while keeping mouse input independent.
CREATE STREAM intents AS (
    FROM avenger.events
    |> WHERE type IN ('cursor_moved', 'mouse_down', 'pointer_press', 'key_press', 'key_release')
    |> EXTEND
        CASE
            WHEN type = 'cursor_moved' THEN 'pointer'
            WHEN type IN ('mouse_down', 'pointer_press') THEN 'launch'
            WHEN key IN ('ArrowLeft', 'a', 'A') THEN 'left'
            WHEN key IN ('ArrowRight', 'd', 'D') THEN 'right'
            WHEN key IN ('Space', 'ArrowUp', 'w', 'W') THEN 'launch'
            WHEN key IN ('p', 'P', 'Escape') THEN 'pause'
            WHEN key IN ('Enter', 'r', 'R') THEN 'start'
        END AS action,
        inverted.backdrop.x AS ptr_x,
    |> WHERE action IS NOT NULL AND (action != 'pointer' OR ptr_x IS NOT NULL)
    |> EXTEND if(type IN ('mouse_down', 'pointer_press'), 'mouse_launch', action) AS channel
    |> MATCH_RECOGNIZE(
        PARTITION BY channel
        MEASURES classifier() AS phase
        ALL ROWS PER MATCH
        PATTERN ((press hold* release?) | tap | move)
        DEFINE
            press AS type = 'key_press',
            hold AS type = 'key_press',
            release AS type = 'key_release',
            tap AS type IN ('mouse_down', 'pointer_press'),
            move AS type = 'cursor_moved',
       )
    |> WHERE phase IN ('press', 'tap', 'move')
        OR (phase = 'release' AND action IN ('left', 'right'))
    |> SELECT action, phase = 'press' AS down, ptr_x
);

-- Frame-coalesced input fold: resets one-shot edge triggers on quiet ticks.
DECLARE controls Controls DEFAULT NEW Controls {
    left_held: FALSE,
    right_held: FALSE,
    pointer_x: 240.0,
    has_pointer: FALSE,
    launch_press: FALSE,
    pause_press: FALSE,
    start_press: FALSE,
};
SET controls = stream_reduce(
    intents,
    replace_fields(
        avenger.previous.controls,
        FALSE AS has_pointer,
        FALSE AS launch_press,
        FALSE AS pause_press,
        FALSE AS start_press,
    ),
    (s, e) ->
        CASE e.action
            WHEN 'left' THEN replace_fields(s, e.down AS left_held)
            WHEN 'right' THEN replace_fields(s, e.down AS right_held)
            WHEN 'pointer' THEN replace_fields(s, e.ptr_x AS pointer_x, TRUE AS has_pointer)
            WHEN 'launch' THEN replace_fields(s, TRUE AS launch_press)
            WHEN 'pause' THEN replace_fields(s, TRUE AS pause_press)
            WHEN 'start' THEN replace_fields(s, TRUE AS start_press)
            ELSE s
        END,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 3. Collisions & Domain/FX Event Streams (Reactive DAG, No Timers)
-- ============================================================================

DECLARE restarted BOOL DEFAULT FALSE;
SET restarted = tick.now IS NOT NULL
    AND ((avenger.previous.game.phase = 'ready' AND (controls.start_press OR controls.launch_press))
        OR (avenger.previous.game.phase IN ('serving', 'over', 'paused') AND controls.start_press));

DECLARE in_play BOOL DEFAULT FALSE;
SET in_play = tick.now IS NOT NULL
    AND avenger.previous.game.phase IN ('serving', 'playing')
    AND NOT restarted
    AND NOT controls.pause_press;

DECLARE do_serve BOOL DEFAULT FALSE;
SET do_serve = tick.now IS NOT NULL
    AND avenger.previous.game.phase = 'serving'
    AND NOT controls.pause_press
    AND NOT restarted
    AND controls.launch_press;

-- Paddle moves smoothly via either held keyboard keys or direct pointer tracking.
DECLARE paddle PaddleState DEFAULT NEW PaddleState { x: 240.0, w: 74.0, vx: 0.0 };
SET paddle = (
    FROM one_row
    |> EXTEND avenger.previous.paddle AS old
    |> EXTEND
        if(
            avenger.previous.game.expand_t > 0.0 AND NOT restarted,
            wide_paddle_w,
            base_paddle_w,
        ) AS w_next,
        (if(controls.right_held, 1.0, 0.0) - if(controls.left_held, 1.0, 0.0)) AS key_dir,
    |> EXTEND
        CASE
            WHEN restarted THEN 240.0
            WHEN NOT in_play THEN old.x
            WHEN key_dir != 0.0 THEN old.x + key_dir * paddle_speed * tick.dt
            WHEN controls.has_pointer THEN controls.pointer_x
            ELSE old.x
        END AS raw_x,
    |> EXTEND math.clamp(raw_x, wall_l + w_next / 2.0, wall_r - w_next / 2.0) AS x_next
    |> SELECT NEW PaddleState {
        x: x_next,
        w: w_next,
        vx: if(tick.dt > 0.0, (x_next - old.x) / tick.dt, 0.0),
       }
);

-- Unscheduled schema-inferred ball step & collision detection.
CREATE TABLE ball_steps AS (
    FROM avenger.previous.balls AS bl
    |> WHERE tick.now IS NOT NULL AND NOT restarted
    |> EXTEND
        (avenger.previous.game.phase = 'serving') AS is_serving,
        (avenger.previous.game.pierce_t > 0.0) AS is_piercing,
        bl.pos.x + bl.vel.x * tick.dt AS nx0,
        bl.pos.y + bl.vel.y * tick.dt AS ny0,
    |> EXTEND
        if(
            nx0 - ball_r < wall_l,
            wall_l + ball_r,
            if(nx0 + ball_r > wall_r, wall_r - ball_r, nx0),
        ) AS wx,
        if(ny0 - ball_r < wall_t, wall_t + ball_r, ny0) AS wy,
        if(
            nx0 - ball_r < wall_l,
            abs(bl.vel.x),
            if(nx0 + ball_r > wall_r, -abs(bl.vel.x), bl.vel.x),
        ) AS wvx,
        if(ny0 - ball_r < wall_t, abs(bl.vel.y), bl.vel.y) AS wvy,
    |> EXTEND
        wvy > 0.0
            AND wy + ball_r >= paddle_y
            AND wy - ball_r <= paddle_y + paddle_h
            AND wx >= paddle.x - paddle.w / 2.0 - ball_r * 0.7
            AND wx <= paddle.x + paddle.w / 2.0 + ball_r * 0.7 AS p_hit,
        sqrt(wvx * wvx + wvy * wvy) AS spd,
    |> EXTEND math.clamp((wx - paddle.x) / (paddle.w / 2.0), -1.0, 1.0) AS offset_n
    |> EXTEND
        if(p_hit, paddle_y - ball_r, wy) AS py,
        if(p_hit, spd * sin(offset_n * 1.08), wvx) AS pvx,
        if(p_hit, -spd * cos(offset_n * 1.08), wvy) AS pvy,
    |> LEFT JOIN avenger.previous.bricks AS br ON in_play
        AND NOT is_serving
        AND NOT p_hit
        AND wx + ball_r >= br.box.x
        AND wx - ball_r <= br.box.x + br.box.w
        AND py + ball_r >= br.box.y
        AND py - ball_r <= br.box.y + br.box.h
    |> EXTEND
        math.clamp(wx, br.box.x, br.box.x + br.box.w) AS cx,
        math.clamp(py, br.box.y, br.box.y + br.box.h) AS cy,
    |> EXTEND pow(wx - cx, 2) + pow(py - cy, 2) AS d2
    |> EXTEND
        br.id IS NOT NULL AND d2 <= ball_r * ball_r AS hit_ok,
        abs(wx - (br.box.x + br.box.w / 2.0)) / (br.box.w / 2.0) AS rel_x,
        abs(py - (br.box.y + br.box.h / 2.0)) / (br.box.h / 2.0) AS rel_y,
    |> AGGREGATE
        any_value(br.id HAVING MIN if(hit_ok, d2, 1e18)) AS b_id,
        any_value(br.hp HAVING MIN if(hit_ok, d2, 1e18)) AS b_hp,
        any_value(rel_x HAVING MIN if(hit_ok, d2, 1e18)) AS b_rx,
        any_value(rel_y HAVING MIN if(hit_ok, d2, 1e18)) AS b_ry,
        any_value(wx HAVING MIN if(hit_ok, d2, 1e18)) AS b_hx,
        any_value(py HAVING MIN if(hit_ok, d2, 1e18)) AS b_hy,
        countif(hit_ok) > 0 AS b_hit,
       GROUP BY
        bl.id,
        bl.pos,
        bl.vel,
        is_serving,
        is_piercing,
        wx,
        py,
        pvx,
        pvy,
        p_hit,
        spd,
    |> EXTEND b_hit AND (NOT is_piercing OR b_hp < 0) AS bounce_brick, (b_rx > b_ry) AS side_hit
    |> EXTEND
        if(NOT in_play, pos.x, if(is_serving, paddle.x, wx)) AS fx,
        if(NOT in_play, pos.y, if(is_serving, paddle_y - ball_r - 1.0, py)) AS fy,
        if(
            do_serve,
            base_speed * 0.28 + paddle.vx * 0.12,
            if(NOT in_play OR is_serving, vel.x, if(bounce_brick AND side_hit, -pvx, pvx)),
        ) AS fvx,
        if(
            do_serve,
            -least(base_speed + (avenger.previous.game.level - 1) * 22.0, max_speed) * 0.96,
            if(NOT in_play OR is_serving, vel.y, if(bounce_brick AND NOT side_hit, -pvy, pvy)),
        ) AS fvy,
    |> SELECT
        id,
        NEW types.Vec2 { x: fx, y: fy } AS pos,
        NEW types.Vec2 { x: fvx, y: fvy } AS vel,
        if(b_hit, b_id, -1) AS hit_brick_id,
        in_play AND NOT is_serving AND p_hit AS hit_paddle,
        coalesce(b_hx, wx) AS hit_x,
        coalesce(b_hy, py) AS hit_y,
        fy < drain_y AS alive,
);

-- Unscheduled brick-hit summary.
CREATE TABLE brick_hits AS (
    FROM ball_steps
    |> WHERE hit_brick_id >= 0
    |> AGGREGATE count(*) AS hits GROUP BY hit_brick_id AS id
);

-- Unscheduled power-up capsule step & paddle catch detection.
CREATE TABLE powerup_steps AS (
    FROM avenger.previous.powerups
    |> WHERE tick.now IS NOT NULL AND NOT restarted
    |> CALL physics.integrate_y(if(in_play, tick.dt, 0.0))
    |> EXTEND
        in_play
            AND pos.y + 7.0 >= paddle_y
            AND pos.y - 7.0 <= paddle_y + paddle_h
            AND abs(pos.x - paddle.x) <= paddle.w / 2.0 + 11.0 AS caught,
    |> SELECT id, kind, pos, vel, caught, (NOT caught AND pos.y < drain_y) AS alive
);

DECLARE hit_paddle BOOL DEFAULT FALSE;
SET hit_paddle = coalesce(
    (
        FROM ball_steps
        |> AGGREGATE countif(hit_paddle) > 0
    ),
    FALSE,
);

DECLARE frame_hits INT64 DEFAULT 0;
SET frame_hits = coalesce(
    (
        FROM brick_hits
        |> AGGREGATE count(*)
    ),
    0,
);

DECLARE frame_breaks INT64 DEFAULT 0;
SET frame_breaks = coalesce(
    (
        FROM avenger.previous.bricks AS br
        |> JOIN brick_hits AS h ON h.id = br.id
        |> WHERE br.hp > 0 AND br.hp - h.hits <= 0
        |> AGGREGATE count(*)
    ),
    0,
);

DECLARE frame_pts INT64 DEFAULT 0;
SET frame_pts = coalesce(
    (
        FROM avenger.previous.bricks AS br
        |> JOIN brick_hits AS h ON h.id = br.id
        |> WHERE br.hp > 0 AND br.hp - h.hits <= 0
        |> AGGREGATE sum(br.pts)
    ),
    0,
);

DECLARE caught_expand BOOL DEFAULT FALSE;
SET caught_expand = coalesce(
    (
        FROM powerup_steps
        |> AGGREGATE countif(caught AND kind = 'W') > 0
    ),
    FALSE,
);

DECLARE caught_pierce BOOL DEFAULT FALSE;
SET caught_pierce = coalesce(
    (
        FROM powerup_steps
        |> AGGREGATE countif(caught AND kind = 'F') > 0
    ),
    FALSE,
);

DECLARE caught_multi BOOL DEFAULT FALSE;
SET caught_multi = coalesce(
    (
        FROM powerup_steps
        |> AGGREGATE countif(caught AND kind = 'M') > 0
    ),
    FALSE,
);

DECLARE level_cleared BOOL DEFAULT FALSE;
SET level_cleared = tick.now IS NOT NULL
    AND avenger.previous.game.phase = 'playing'
    AND avenger.previous.game.bricks_left - frame_breaks <= 0;

DECLARE ball_drained BOOL DEFAULT FALSE;
SET ball_drained = in_play
    AND avenger.previous.game.phase = 'playing'
    AND (
        FROM ball_steps
        |> AGGREGATE countif(alive) = 0
    );

DECLARE load_level BOOL DEFAULT FALSE;
SET load_level = restarted OR level_cleared;

DECLARE next_level INT64 DEFAULT 1;
SET next_level = if(
    restarted,
    1,
    if(level_cleared, avenger.previous.game.level + 1, avenger.previous.game.level),
);

-- Writable FX streams fed reactively by collision/gameplay producers.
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
FROM avenger.previous.bricks AS br
|> JOIN brick_hits AS h ON h.id = br.id
|> WHERE NOT restarted AND br.hp > 0 AND br.hp - h.hits <= 0
|> CROSS JOIN UNNEST([0, 1, 2]) AS shard
|> SELECT
    NEW types.Vec2 {
        x: br.box.x + (0.2 + shard * 0.3) * br.box.w,
        y: br.box.y + br.box.h / 2.0,
    } AS pos,
    NEW types.Vec2 {
        x: (shard - 1.0) * 75.0 + (rand() - 0.5) * 70.0,
        y: -90.0 - rand() * 110.0,
    } AS vel,
    4.5 + rand() * 2.5 AS size,
    br.fill AS color,
    0.38 + rand() * 0.18 AS max_age,;

INSERT INTO spawn_callouts
FROM one_row
|> WHERE caught_expand OR caught_pierce OR caught_multi OR level_cleared
|> SELECT
    CASE
        WHEN level_cleared THEN concat('LEVEL ', CAST(next_level AS STRING))
        WHEN caught_multi THEN 'MULTI-BALL!'
        WHEN caught_pierce THEN 'FIREBALL!'
        ELSE 'WIDE PADDLE'
    END AS label,
    CASE
        WHEN level_cleared THEN '#38bdf8'
        WHEN caught_multi THEN '#facc15'
        WHEN caught_pierce THEN '#fb923c'
        ELSE '#4ade80'
    END AS color,
    NEW types.Vec2 {
        x: if(level_cleared, 240.0, paddle.x),
        y: if(level_cleared, 260.0, paddle_y - 20.0),
    } AS pos,
    NEW types.Vec2 { x: 0.0, y: -42.0 } AS vel,
    0.85 AS max_age,;

-- ============================================================================
-- 4. Game State (AppState Reducer & Transitions)
-- ============================================================================

DECLARE game GameState DEFAULT NEW GameState {
    phase: 'ready',
    score: 0,
    best: 0,
    level: 1,
    lives: 3,
    combo: 0,
    expand_t: 0.0,
    pierce_t: 0.0,
    bricks_left: 50,
    hit_flash: 0.0,
};
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        coalesce(
            (
                FROM bricks
                |> AGGREGATE countif(hp > 0)
            ),
            0,
        ) AS remaining,
        CASE
            WHEN restarted THEN 'serving'
            WHEN old.phase = 'serving' AND controls.pause_press THEN 'paused'
            WHEN old.phase = 'playing' AND controls.pause_press THEN 'paused'
            WHEN old.phase = 'paused' AND controls.pause_press THEN 'playing'
            WHEN do_serve THEN 'playing'
            WHEN level_cleared THEN 'serving'
            WHEN ball_drained AND old.lives <= 1 THEN 'over'
            WHEN ball_drained THEN 'serving'
            ELSE old.phase
        END AS next_phase,
        if(
            restarted OR hit_paddle OR ball_drained OR level_cleared,
            0,
            old.combo + frame_breaks,
        ) AS next_combo,
    |> EXTEND frame_pts + frame_breaks * 10 * least(old.combo, 8) AS gained
    |> EXTEND
        if(restarted, 0, old.score + gained) AS next_score,
        if(restarted, 3, if(ball_drained, old.lives - 1, old.lives)) AS next_lives,
    |> SELECT replace_fields(
        old,
        next_phase AS phase,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        next_level AS level,
        next_lives AS lives,
        next_combo AS combo,
        if(
            restarted OR level_cleared,
            0.0,
            if(caught_expand, 10.0, greatest(old.expand_t - tick.dt, 0.0)),
        ) AS expand_t,
        if(
            restarted OR level_cleared,
            0.0,
            if(caught_pierce, 5.0, greatest(old.pierce_t - tick.dt, 0.0)),
        ) AS pierce_t,
        remaining AS bricks_left,
        if(
            restarted,
            0.0,
            if(frame_hits > 0, 0.14, greatest(old.hit_flash - tick.dt, 0.0)),
        ) AS hit_flash,
       )
);

-- ============================================================================
-- 5. Entity Systems (Unscheduled Stateful Archetype Tables)
-- ============================================================================

CREATE TABLE powerups (id INT64, kind PowerupKind, pos types.Vec2, vel types.Vec2) AS (
    FROM powerup_steps
    |> WHERE NOT level_cleared AND alive
    |> SELECT id, kind, pos, vel
    |> UNION ALL (
        FROM avenger.previous.bricks AS br
        |> JOIN brick_hits AS h ON h.id = br.id
        |> WHERE NOT restarted
            AND NOT level_cleared
            AND br.hp > 0
            AND br.hp - h.hits <= 0
            AND rand() < 0.22
        |> EXTEND rand() AS p
        |> SELECT
            CAST(floor(clock * 1000.0) AS INT64) * 100 + br.id AS id,
            if(p < 0.38, 'W', if(p < 0.72, 'M', 'F')) AS kind,
            NEW types.Vec2 { x: br.box.x + br.box.w / 2.0, y: br.box.y + br.box.h / 2.0 } AS pos,
            NEW types.Vec2 { x: 0.0, y: 125.0 } AS vel,
       )
);

CREATE TABLE bricks (
    id INT64,
    box types.Box2D,
    hp INT64,
    pts INT64,
    fill STRING,
    hi STRING,
    lo STRING,
) AS (
    FROM level_bricks AS lb
    |> WHERE load_level AND lb.level = mod(next_level - 1, 3) + 1
    |> SELECT
        lb.id AS id,
        NEW types.Box2D {
            x: bricks_x + lb.col * (brick_w + brick_gap),
            y: bricks_y + lb.row * (brick_h + brick_gap),
            w: brick_w,
            h: brick_h,
        } AS box,
        lb.hp AS hp,
        lb.pts AS pts,
        lb.fill AS fill,
        lb.hi AS hi,
        lb.lo AS lo,
    |> UNION ALL (
        FROM avenger.previous.bricks AS br
        |> LEFT JOIN brick_hits AS h ON h.id = br.id
        |> WHERE NOT load_level AND (br.hp < 0 OR br.hp - coalesce(h.hits, 0) > 0)
        |> EXTEND if(br.hp > 0 AND h.hits IS NOT NULL, br.hp - h.hits, br.hp) AS next_hp
        |> SELECT
            br.id AS id,
            br.box AS box,
            next_hp AS hp,
            br.pts AS pts,
            if(br.hp = 2 AND next_hp = 1, '#64748b', br.fill) AS fill,
            br.hi AS hi,
            br.lo AS lo,
       )
);

CREATE TABLE balls (id INT64, pos types.Vec2, vel types.Vec2) AS (
    FROM one_row
    |> WHERE restarted OR level_cleared OR (ball_drained AND avenger.previous.game.lives > 1)
    |> SELECT
        1 AS id,
        NEW types.Vec2 { x: paddle.x, y: paddle_y - ball_r - 1.0 } AS pos,
        NEW types.Vec2 { x: 0.0, y: 0.0 } AS vel,
    |> UNION ALL (
        FROM ball_steps
        |> WHERE NOT restarted AND NOT level_cleared AND alive
        |> SELECT id, pos, vel
       )
    |> UNION ALL (
        FROM (
            FROM ball_steps
            |> WHERE caught_multi AND alive
            |> ORDER BY id
            |> LIMIT 1
        ) AS src
        |> CROSS JOIN UNNEST([-0.38, 0.38]) AS d_ang
        |> EXTEND cos(d_ang) AS c, sin(d_ang) AS s
        |> SELECT
            CAST(floor(clock * 1000.0) AS INT64) * 10 + if(d_ang < 0.0, 1, 2) AS id,
            src.pos AS pos,
            NEW types.Vec2 {
                x: src.vel.x * c - src.vel.y * s,
                y: src.vel.x * s + src.vel.y * c,
            } AS vel,
       )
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
    |> CALL fx.step_particles(420.0, tick.dt)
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
-- 6. Extract & Render (Pure View)
-- ============================================================================

CREATE COMPONENT stage(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    paddle_y FLOAT64 NOT AGGREGATE,
    paddle_h FLOAT64 NOT AGGREGATE,
    ball_r FLOAT64 NOT AGGREGATE,
    paddle STRUCT<PaddleState.*, ...> NOT AGGREGATE,
    game STRUCT<GameState.*, ...> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM static_bg AS bg CROSS JOIN (
        -- Combined beveled rect layer: bricks + paddle + power-ups.
        FROM (
            FROM bricks AS br
            |> SELECT
                br.box.x AS x,
                br.box.y AS y,
                br.box.w AS w,
                br.box.h AS h,
                br.fill AS fill,
                br.hi AS hi,
                br.lo AS lo,
                if(br.hp = -1, 0.9, 1.0) AS op,
            |> UNION ALL (
                FROM one_row
                |> SELECT
                    paddle.x - paddle.w / 2.0 AS x,
                    paddle_y AS y,
                    paddle.w AS w,
                    paddle_h AS h,
                    if(
                        game.pierce_t > 0.0,
                        '#fb923c',
                        if(game.expand_t > 0.0, '#4ade80', '#e2e8f0'),
                    ) AS fill,
                    '#f8fafc' AS hi,
                    '#475569' AS lo,
                    1.0 AS op,
               )
            |> UNION ALL (
                FROM powerups AS pw
                |> SELECT
                    pw.pos.x - 11.0 AS x,
                    pw.pos.y - 7.0 AS y,
                    22.0 AS w,
                    14.0 AS h,
                    CASE pw.kind
                        WHEN 'W' THEN '#4ade80'
                        WHEN 'M' THEN '#facc15'
                        ELSE '#fb923c'
                    END AS fill,
                    '#ffffff' AS hi,
                    '#0f172a' AS lo,
                    1.0 AS op,
               )
        ) AS m
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => m.x,
                y => m.y,
                width => m.w,
                height => m.h,
                corner_radius => 3.0,
                fill => value(m.fill),
                stroke => value(m.lo),
                stroke_width => 1.0,
                opacity => value(m.op),
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => m.x + 2.0,
                y => m.y + 1.8,
                width => greatest(m.w - 4.0, 1.0),
                height => greatest(m.h * 0.34, 1.0),
                corner_radius => 1.2,
                fill => value(m.hi),
                opacity => value(m.op * 0.30),
                interactive => FALSE,
            ),
           ) AS solid_marks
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
        FROM balls AS bl
        |> AGGREGATE mark_canvas_rect(
            x => bl.pos.x - ball_r,
            y => bl.pos.y - ball_r,
            width => ball_r * 2.0,
            height => ball_r * 2.0,
            corner_radius => 5.5,
            fill => value(if(game.pierce_t > 0.0, '#fb923c', '#f8fafc')),
            stroke => value(if(game.pierce_t > 0.0, '#fef08a', '#38bdf8')),
            stroke_width => 1.4,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS ball_marks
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
           ) AS callout_marks
    ) CROSS JOIN (
        -- Dynamic HUD readouts, power-up letters, and serving prompt.
        FROM (
            FROM UNNEST(
                [
                    STRUCT(
                        'left' AS align,
                        CAST(game.score AS STRING) AS label,
                        24.0 AS x,
                        38.0 AS y,
                        15.0 AS size,
                        '#f8fafc' AS fill,
                    ),
                    STRUCT('left', CAST(game.best AS STRING), 112.0, 38.0, 15.0, '#cbd5e1'),
                    STRUCT('right', CAST(game.level AS STRING), 354.0, 38.0, 15.0, '#38bdf8'),
                    STRUCT(
                        'right',
                        repeat('●', greatest(game.lives, 0)),
                        456.0,
                        37.0,
                        12.5,
                        '#f87171',
                    ),
                    STRUCT(
                        'center',
                        if(game.phase = 'serving', 'Click or Space to launch', ''),
                        240.0,
                        432.0,
                        11.5,
                        '#94a3b8',
                    ),
                ],
            ) AS d
            |> WHERE d.label != ''
            |> SELECT d.align, d.label, d.x, d.y, d.size, d.fill
            |> UNION ALL (
                FROM powerups AS pw
                |> SELECT
                    'center' AS align,
                    pw.kind AS label,
                    pw.pos.x AS x,
                    pw.pos.y + 3.5 AS y,
                    9.5 AS size,
                    '#0f172a' AS fill,
               )
        ) AS t
        |> AGGREGATE layer(
            mark_canvas_text(
                x => t.x,
                y => t.y,
                text => if(t.align = 'left', t.label, NULL),
                size => value(t.size),
                fill => value(t.fill),
                align => 'left',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_text(
                x => t.x,
                y => t.y,
                text => if(t.align = 'center', t.label, NULL),
                size => value(t.size),
                fill => value(t.fill),
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => t.x,
                y => t.y,
                text => if(t.align = 'right', t.label, NULL),
                size => value(t.size),
                fill => value(t.fill),
                align => 'right',
                interactive => FALSE,
            ),
           ) AS hud_text
    ) CROSS JOIN (
        FROM one_row
        |> SELECT ui.render_overlay(
            CASE game.phase
                WHEN 'ready' THEN {
                    kind: 'card',
                    title: 'BRICKS',
                    subtitle: 'Click or Space to play',
                    hint: 'Mouse or ←/→ move · P pause',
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
                        '  ·  Level ',
                        CAST(game.level AS STRING),
                    ),
                    hint: 'Press Enter or R to play again',
                    accent: '#f87171',
                }
                ELSE { kind: 'hidden' }
            END,
            field_width,
            field_height,
            card_w => 248.0,
            card_h => 118.0,
            backdrop_opacity => 0.35,
           ) AS overlay
    )
    |> SELECT layer(
        bg.frame_marks,
        bg.grid_marks,
        bg.label_marks,
        solid_marks,
        spark_marks,
        ball_marks,
        callout_marks,
        hud_text,
        overlay,
        width => 624,
        height => 676,
       ) AS chart;
END;

FROM one_row
|> SELECT stage(field_width, field_height, paddle_y, paddle_h, ball_r, paddle, game) AS chart;
