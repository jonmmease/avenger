-- Bricks: Arcade Breakout in pure Avenger SQL (MVI + ECS).
-- Controls: Mouse or Left/Right (A/D) move paddle, Click or Space launch/serve,
--           P/Esc pause, Enter/R restart.

-- ============================================================================
-- 1. Declarations (Constants & Model State)
-- ============================================================================

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 520.0;
DECLARE wall_l FLOAT64 DEFAULT 20.0;
DECLARE wall_r FLOAT64 DEFAULT 460.0;
DECLARE wall_t FLOAT64 DEFAULT 56.0;
DECLARE drain_y FLOAT64 DEFAULT 534.0;

DECLARE grid_cols INT64 DEFAULT 10;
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

DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE clock FLOAT64 DEFAULT 0.0;

DECLARE controls STRUCT<left_held BOOL, right_held BOOL, pointer_x FLOAT64, has_pointer BOOL, launch_press BOOL, pause_press BOOL, start_press BOOL> DEFAULT STRUCT(
    FALSE,
    FALSE,
    240.0,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
);

DECLARE paddle STRUCT<x FLOAT64, w FLOAT64, vx FLOAT64> DEFAULT STRUCT(240.0, 74.0, 0.0);

DECLARE game STRUCT<phase STRING, score INT64, best INT64, level INT64, lives INT64, combo INT64, expand_t FLOAT64, pierce_t FLOAT64, bricks_left INT64, hit_flash FLOAT64> DEFAULT STRUCT(
    'ready',
    0,
    0,
    1,
    3,
    0,
    0.0,
    0.0,
    50,
    0.0,
);

DECLARE restart_game BOOL DEFAULT FALSE;
DECLARE load_level BOOL DEFAULT FALSE;
DECLARE next_level INT64 DEFAULT 1;
DECLARE in_play BOOL DEFAULT FALSE;
DECLARE do_serve BOOL DEFAULT FALSE;
DECLARE caught_expand BOOL DEFAULT FALSE;
DECLARE caught_pierce BOOL DEFAULT FALSE;
DECLARE caught_multi BOOL DEFAULT FALSE;
DECLARE ball_drained BOOL DEFAULT FALSE;
DECLARE level_cleared BOOL DEFAULT FALSE;
DECLARE frame_pts INT64 DEFAULT 0;
DECLARE frame_hits INT64 DEFAULT 0;
DECLARE frame_breaks INT64 DEFAULT 0;
DECLARE hit_paddle BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Static Tables (Levels, Colors, Prebuilt Background) & ECS Table Functions
-- ============================================================================

CREATE TABLE one_row (id INT64) AS (
    FROM UNNEST([1]) AS id
    |> SELECT id
);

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
-- Computed ONCE at startup for consistent 120 fps performance.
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

-- Reusable ECS table functions using COLUMN selectors (#991).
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

-- Lift keyboard and pointer events into per-channel intents; PARTITION BY channel
-- suppresses OS key-repeats and stray releases while keeping mouse input independent.
CREATE EVENT STREAM inputs AS (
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
        inverted.backdrop.x AS ptr_x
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
            move AS type = 'cursor_moved'
    )
    |> WHERE phase IN ('press', 'tap', 'move')
        OR (phase = 'release' AND action IN ('left', 'right'))
    |> SELECT action, phase = 'press' AS down, ptr_x
);

-- ============================================================================
-- 4. Model Reducer (Clock, Controls Fold & Paddle Motion)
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
        any_value(ptr_x HAVING MAX if(action = 'pointer', seq, -1)) AS next_px,
        countif(action = 'left') > 0 AS has_left,
        countif(action = 'right') > 0 AS has_right,
        countif(action = 'pointer') > 0 AS has_ptr,
        countif(action = 'launch') > 0 AS launch_press,
        countif(action = 'pause') > 0 AS pause_press,
        countif(action = 'start') > 0 AS start_press,
    |> EXTEND avenger.previous.controls AS old
    |> SELECT AS STRUCT
        if(has_left, next_left, old.left_held) AS left_held,
        if(has_right, next_right, old.right_held) AS right_held,
        if(has_ptr, next_px, old.pointer_x) AS pointer_x,
        has_ptr AS has_pointer,
        launch_press,
        pause_press,
        start_press,
) OPTIONS (every = 'frame');

SET restart_game = ((avenger.previous.game.phase = 'ready'
    AND (controls.start_press OR controls.launch_press))
    OR (avenger.previous.game.phase IN ('serving', 'over', 'paused')
        AND controls.start_press)) OPTIONS (
    every = 'frame',
);

SET in_play = avenger.previous.game.phase IN ('serving', 'playing')
    AND NOT restart_game
    AND NOT controls.pause_press OPTIONS (every = 'frame');

SET do_serve = avenger.previous.game.phase = 'serving'
    AND NOT controls.pause_press
    AND NOT restart_game
    AND controls.launch_press OPTIONS (every = 'frame');

-- Paddle moves smoothly via either held keyboard keys or direct pointer tracking.
SET paddle = (
    FROM one_row
    |> EXTEND avenger.previous.paddle AS old
    |> EXTEND
        if(
            avenger.previous.game.expand_t > 0.0 AND NOT restart_game,
            wide_paddle_w,
            base_paddle_w,
        ) AS w_next,
        (if(controls.right_held, 1.0, 0.0) - if(controls.left_held, 1.0, 0.0)) AS key_dir,
    |> EXTEND
        CASE
            WHEN restart_game THEN 240.0
            WHEN NOT in_play THEN old.x
            WHEN key_dir != 0.0 THEN old.x + key_dir * paddle_speed * dt
            WHEN controls.has_pointer THEN controls.pointer_x
            ELSE old.x
        END AS raw_x,
    |> EXTEND
        least(greatest(raw_x, wall_l + w_next / 2.0), wall_r - w_next / 2.0) AS x_next,
    |> SELECT AS STRUCT
        x_next AS x,
        w_next AS w,
        if(dt > 0.0, (x_next - old.x) / dt, 0.0) AS vx,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Bricks, Ball Physics, Power-ups, Particles & Game Reducer)
-- ============================================================================

-- Step 5a: Compute per-ball collisions against walls, paddle, and active bricks.
-- Analytical closest-point-on-AABB handles corner hits and side vs top/bottom bounces cleanly.
CREATE TABLE ball_steps (
    id INT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    hit_brick_id INT64,
    hit_paddle BOOL,
    hit_x FLOAT64,
    hit_y FLOAT64,
    alive BOOL,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.balls AS bl
    |> WHERE NOT restart_game
    |> EXTEND
        (avenger.previous.game.phase = 'serving') AS is_serving,
        (avenger.previous.game.pierce_t > 0.0) AS is_piercing,
        bl.x + bl.vx * dt AS nx0,
        bl.y + bl.vy * dt AS ny0,
    |> EXTEND
        -- Wall reflections
        if(
            nx0 - ball_r < wall_l,
            wall_l + ball_r,
            if(nx0 + ball_r > wall_r, wall_r - ball_r, nx0),
        ) AS wx,
        if(ny0 - ball_r < wall_t, wall_t + ball_r, ny0) AS wy,
        if(nx0 - ball_r < wall_l, abs(bl.vx), if(nx0 + ball_r > wall_r, -abs(bl.vx), bl.vx)) AS wvx,
        if(ny0 - ball_r < wall_t, abs(bl.vy), bl.vy) AS wvy,
    |> EXTEND
        -- Paddle collision (only when moving downward)
        wvy
            > 0.0
            AND wy + ball_r >= paddle_y
            AND wy - ball_r <= paddle_y + paddle_h
            AND wx >= paddle.x - paddle.w / 2.0 - ball_r * 0.7
            AND wx <= paddle.x + paddle.w / 2.0 + ball_r * 0.7 AS p_hit,
        sqrt(wvx * wvx + wvy * wvy) AS spd,
    |> EXTEND
        least(greatest((wx - paddle.x) / (paddle.w / 2.0), -1.0), 1.0) AS offset_n,
    |> EXTEND
        if(p_hit, paddle_y - ball_r, wy) AS py,
        if(p_hit, spd * sin(offset_n * 1.08), wvx) AS pvx,
        if(p_hit, -spd * cos(offset_n * 1.08), wvy) AS pvy,
    |> LEFT JOIN avenger.previous.bricks AS br ON in_play
        AND NOT is_serving
        AND NOT p_hit
        AND wx + ball_r >= br.x
        AND wx - ball_r <= br.x + br.w
        AND py + ball_r >= br.y
        AND py - ball_r <= br.y + br.h
    |> EXTEND
        -- Nearest point on brick AABB for accurate axis reflection
        least(greatest(wx, br.x), br.x + br.w) AS cx,
        least(greatest(py, br.y), br.y + br.h) AS cy,
    |> EXTEND
        pow(wx - cx, 2) + pow(py - cy, 2) AS d2,
    |> EXTEND
        br.id IS NOT NULL AND d2 <= ball_r * ball_r AS hit_ok,
        abs(wx - (br.x + br.w / 2.0)) / (br.w / 2.0) AS rel_x,
        abs(py - (br.y + br.h / 2.0)) / (br.h / 2.0) AS rel_y,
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
        bl.x,
        bl.y,
        bl.vx,
        bl.vy,
        is_serving,
        is_piercing,
        wx,
        py,
        pvx,
        pvy,
        p_hit,
        spd,
    |> EXTEND
        b_hit AND (NOT is_piercing OR b_hp < 0) AS bounce_brick,
        (b_rx > b_ry) AS side_hit,
    |> EXTEND
        if(
            NOT in_play,
            x,
            if(is_serving, paddle.x, wx),
        ) AS fx,
        if(
            NOT in_play,
            y,
            if(is_serving, paddle_y - ball_r - 1.0, py),
        ) AS fy,
        if(
            do_serve,
            base_speed * 0.28 + paddle.vx * 0.12,
            if(
                NOT in_play OR is_serving,
                vx,
                if(bounce_brick AND side_hit, -pvx, pvx),
            ),
        ) AS fvx,
        if(
            do_serve,
            -least(base_speed + (avenger.previous.game.level - 1) * 22.0, max_speed) * 0.96,
            if(
                NOT in_play OR is_serving,
                vy,
                if(bounce_brick AND NOT side_hit, -pvy, pvy),
            ),
        ) AS fvy,
    |> SELECT
        id,
        fx AS x,
        fy AS y,
        fvx AS vx,
        fvy AS vy,
        if(b_hit, b_id, -1) AS hit_brick_id,
        in_play AND NOT is_serving AND p_hit AS hit_paddle,
        coalesce(b_hx, wx) AS hit_x,
        coalesce(b_hy, py) AS hit_y,
        fy < drain_y AS alive,
);

-- Step 5b: Aggregate brick-hit events for this frame.
CREATE TABLE brick_hits (id INT64, hits INT64)
OPTIONS (every = 'frame') AS (
    FROM ball_steps
    |> WHERE hit_brick_id >= 0
    |> AGGREGATE count(*) AS hits GROUP BY hit_brick_id AS id
);

SET hit_paddle = coalesce(
    (
        FROM ball_steps
        |> AGGREGATE countif(hit_paddle) > 0
    ),
    FALSE,
) OPTIONS (every = 'frame');

-- Count score, hits, and breaks from bricks struck this frame.
SET frame_hits = coalesce(
    (
        FROM brick_hits
        |> AGGREGATE count(*)
    ),
    0,
) OPTIONS (every = 'frame');

SET frame_breaks = coalesce(
    (
        FROM avenger.previous.bricks AS br
        |> JOIN brick_hits AS h ON h.id = br.id
        |> WHERE br.hp > 0 AND br.hp - h.hits <= 0
        |> AGGREGATE count(*)
    ),
    0,
) OPTIONS (every = 'frame');

SET frame_pts = coalesce(
    (
        FROM avenger.previous.bricks AS br
        |> JOIN brick_hits AS h ON h.id = br.id
        |> WHERE br.hp > 0 AND br.hp - h.hits <= 0
        |> AGGREGATE sum(br.pts)
    ),
    0,
) OPTIONS (every = 'frame');

-- Step 5c: Power-up capsules (W=expand, M=multi-ball, F=pierce/fireball).
CREATE TABLE powerup_steps (
    id INT64,
    kind STRING,
    x FLOAT64,
    y FLOAT64,
    vy FLOAT64,
    caught BOOL,
    alive BOOL,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.powerups
    |> WHERE NOT restart_game
    |> EXTEND if(in_play, y + vy * dt, y) AS ny
    |> EXTEND
        in_play
            AND ny + 7.0 >= paddle_y
            AND ny - 7.0 <= paddle_y + paddle_h
            AND abs(x - paddle.x) <= paddle.w / 2.0 + 11.0 AS caught,
    |> SELECT id, kind, x, ny AS y, vy, caught, (NOT caught AND ny < drain_y) AS alive
);

SET caught_expand = coalesce(
    (
        FROM powerup_steps
        |> AGGREGATE countif(caught AND kind = 'W') > 0
    ),
    FALSE,
) OPTIONS (every = 'frame');

SET caught_pierce = coalesce(
    (
        FROM powerup_steps
        |> AGGREGATE countif(caught AND kind = 'F') > 0
    ),
    FALSE,
) OPTIONS (every = 'frame');

SET caught_multi = coalesce(
    (
        FROM powerup_steps
        |> AGGREGATE countif(caught AND kind = 'M') > 0
    ),
    FALSE,
) OPTIONS (every = 'frame');

-- Detect level clear before updating powerups, bricks, and balls.
SET level_cleared = avenger.previous.game.phase = 'playing'
    AND avenger.previous.game.bricks_left - frame_breaks <= 0 OPTIONS (every = 'frame');

CREATE TABLE powerups (id INT64, kind STRING, x FLOAT64, y FLOAT64, vy FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM powerup_steps
    |> WHERE NOT level_cleared AND alive
    |> SELECT id, kind, x, y, vy
    |> UNION ALL (
        FROM avenger.previous.bricks AS br
        |> JOIN brick_hits AS h ON h.id = br.id
        |> WHERE NOT restart_game
            AND NOT level_cleared
            AND br.hp > 0
            AND br.hp - h.hits <= 0
            AND rand() < 0.22
        |> EXTEND rand() AS p
        |> SELECT
            CAST(floor(clock * 1000.0) AS INT64) * 100 + br.id AS id,
            if(p < 0.38, 'W', if(p < 0.72, 'M', 'F')) AS kind,
            br.x + br.w / 2.0 AS x,
            br.y + br.h / 2.0 AS y,
            125.0 AS vy,
       )
);

-- Detect ball drain transitions.
SET ball_drained = in_play
    AND avenger.previous.game.phase = 'playing'
    AND (
        FROM ball_steps
        |> AGGREGATE countif(alive) = 0
    ) OPTIONS (every = 'frame');

SET load_level = restart_game OR level_cleared OPTIONS (every = 'frame');
SET next_level = if(
    restart_game,
    1,
    if(level_cleared, avenger.previous.game.level + 1, avenger.previous.game.level),
) OPTIONS (
    every = 'frame',
);

-- Step 5d: Active bricks table (spawns new level layout or decrements struck brick HP).
CREATE TABLE bricks (
    id INT64,
    x FLOAT64,
    y FLOAT64,
    w FLOAT64,
    h FLOAT64,
    hp INT64,
    pts INT64,
    fill STRING,
    hi STRING,
    lo STRING,
)
OPTIONS (every = 'frame') AS (
    FROM level_bricks AS lb
    |> WHERE load_level AND lb.level = mod(next_level - 1, 3) + 1
    |> SELECT
        lb.id AS id,
        bricks_x + lb.col * (brick_w + brick_gap) AS x,
        bricks_y + lb.row * (brick_h + brick_gap) AS y,
        brick_w AS w,
        brick_h AS h,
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
            br.x AS x,
            br.y AS y,
            br.w AS w,
            br.h AS h,
            next_hp AS hp,
            br.pts AS pts,
            if(br.hp = 2 AND next_hp = 1, '#64748b', br.fill) AS fill,
            br.hi AS hi,
            br.lo AS lo,
       )
);

-- Step 5e: Active balls table (spawns serve ball, keeps alive balls, splits on Multi-ball).
CREATE TABLE balls (id INT64, x FLOAT64, y FLOAT64, vx FLOAT64, vy FLOAT64)
OPTIONS (every = 'frame') AS (
    -- Respawn single serve ball on start, level clear, or life loss with remaining lives
    FROM one_row
    |> WHERE restart_game OR level_cleared OR (ball_drained AND avenger.previous.game.lives > 1)
    |> SELECT 1 AS id, paddle.x AS x, paddle_y - ball_r - 1.0 AS y, 0.0 AS vx, 0.0 AS vy
    |> UNION ALL (
        FROM ball_steps
        |> WHERE NOT restart_game AND NOT level_cleared AND alive
        |> SELECT id, x, y, vx, vy
       )
    |> UNION ALL (
        -- Multi-ball splits the lead live ball into 2 extra angled balls
        FROM (
            FROM ball_steps
            |> WHERE caught_multi AND alive
            |> ORDER BY id
            |> LIMIT 1
        ) AS src
        |> CROSS JOIN UNNEST([-0.38, 0.38]) AS d_ang
        |> EXTEND
            cos(d_ang) AS c,
            sin(d_ang) AS s,
        |> SELECT
            CAST(floor(clock * 1000.0) AS INT64) * 10 + if(d_ang < 0.0, 1, 2) AS id,
            src.x AS x,
            src.y AS y,
            src.vx * c - src.vy * s AS vx,
            src.vx * s + src.vy * c AS vy,
       )
);

-- Step 5f: Brick-burst particles & floating callouts via reusable COLUMN table functions.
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
    |> CALL apply_gravity(vy, 420.0, dt)
    |> CALL integrate_pos(x, y, vx, vy, dt)
    |> CALL age_and_prune(age, max_age, dt)
    |> SELECT x, y, vx, vy, size, fill, age, max_age
    |> UNION ALL (
        FROM avenger.previous.bricks AS br
        |> JOIN brick_hits AS h ON h.id = br.id
        |> WHERE br.hp > 0 AND br.hp - h.hits <= 0
        |> CROSS JOIN UNNEST([0, 1, 2]) AS shard
        |> SELECT
            br.x + (0.2 + shard * 0.3) * br.w AS x,
            br.y + br.h / 2.0 AS y,
            (shard - 1.0) * 75.0 + (rand() - 0.5) * 70.0 AS vx,
            -90.0 - rand() * 110.0 AS vy,
            4.5 + rand() * 2.5 AS size,
            br.fill AS fill,
            0.0 AS age,
            0.38 + rand() * 0.18 AS max_age,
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
            END AS fill,
            if(level_cleared, 240.0, paddle.x) AS x,
            if(level_cleared, 260.0, paddle_y - 20.0) AS y,
            0.0 AS vx,
            -42.0 AS vy,
            0.0 AS age,
            0.85 AS max_age,
       )
);

-- Step 5g: Atomic game state reducer.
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
            WHEN restart_game THEN 'serving'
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
            restart_game OR hit_paddle OR ball_drained OR level_cleared,
            0,
            old.combo + frame_breaks,
        ) AS next_combo,
    |> EXTEND
        frame_pts + frame_breaks * 10 * least(old.combo, 8) AS gained,
    |> EXTEND
        if(restart_game, 0, old.score + gained) AS next_score,
        if(restart_game, 3, if(ball_drained, old.lives - 1, old.lives)) AS next_lives,
    |> SELECT AS STRUCT
        next_phase AS phase,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        next_level AS level,
        next_lives AS lives,
        next_combo AS combo,
        if(
            restart_game OR level_cleared,
            0.0,
            if(caught_expand, 10.0, greatest(old.expand_t - dt, 0.0)),
        ) AS expand_t,
        if(
            restart_game OR level_cleared,
            0.0,
            if(caught_pierce, 5.0, greatest(old.pierce_t - dt, 0.0)),
        ) AS pierce_t,
        remaining AS bricks_left,
        if(
            restart_game,
            0.0,
            if(frame_hits > 0, 0.14, greatest(old.hit_flash - dt, 0.0)),
        ) AS hit_flash,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 6. Pure Focusable View (MVI)
-- ============================================================================

CREATE COMPONENT stage(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    paddle_y FLOAT64 NOT AGGREGATE,
    paddle_h FLOAT64 NOT AGGREGATE,
    ball_r FLOAT64 NOT AGGREGATE,
    paddle STRUCT<x FLOAT64, w FLOAT64, vx FLOAT64> NOT AGGREGATE,
    game STRUCT<phase STRING, score INT64, best INT64, level INT64, lives INT64, combo INT64, expand_t FLOAT64, pierce_t FLOAT64, bricks_left INT64, hit_flash FLOAT64> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM static_bg AS bg CROSS JOIN (
        -- Combined beveled rect layer: bricks + paddle + power-ups + burst shards.
        FROM (
            FROM bricks AS br
            |> SELECT
                br.x AS x,
                br.y AS y,
                br.w AS w,
                br.h AS h,
                2.5 AS r,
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
                    5.0 AS r,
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
                    pw.x - 11.0 AS x,
                    pw.y - 7.0 AS y,
                    22.0 AS w,
                    14.0 AS h,
                    5.0 AS r,
                    CASE pw.kind
                        WHEN 'W' THEN '#4ade80'
                        WHEN 'M' THEN '#facc15'
                        ELSE '#fb923c'
                    END AS fill,
                    '#ffffff' AS hi,
                    '#0f172a' AS lo,
                    1.0 AS op,
               )
            |> UNION ALL (
                FROM particles AS pt
                |> SELECT
                    pt.x - pt.size / 2.0 AS x,
                    pt.y - pt.size / 2.0 AS y,
                    pt.size AS w,
                    pt.size AS h,
                    1.2 AS r,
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
        -- Balls (glow orange during Fireball piercing buff).
        FROM balls AS bl
        |> AGGREGATE mark_canvas_rect(
            x => bl.x - ball_r,
            y => bl.y - ball_r,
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
        -- Frosted rounded overlay card for Ready / Paused / Game Over (0 rows while playing/serving).
        FROM one_row
        |> WHERE game.phase IN ('ready', 'paused', 'over')
        |> AGGREGATE mark_canvas_rect(
            x => 116.0,
            y => 210.0,
            width => 248.0,
            height => 118.0,
            corner_radius => 10,
            fill => '#0f172a',
            stroke => '#475569',
            stroke_width => 1.5,
            opacity => 0.94,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS overlay_card
    ) CROSS JOIN (
        -- Dynamic HUD readouts, power-up letters, floating callouts, and overlay copy.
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
                        1.0 AS op,
                    ),
                    STRUCT('left', CAST(game.best AS STRING), 112.0, 38.0, 15.0, '#cbd5e1', 1.0),
                    STRUCT('right', CAST(game.level AS STRING), 354.0, 38.0, 15.0, '#38bdf8', 1.0),
                    STRUCT(
                        'right',
                        repeat('●', greatest(game.lives, 0)),
                        456.0,
                        37.0,
                        12.5,
                        '#f87171',
                        1.0,
                    ),
                    STRUCT(
                        'center',
                        CASE game.phase
                            WHEN 'ready' THEN 'BRICKS'
                            WHEN 'paused' THEN 'PAUSED'
                            WHEN 'over' THEN 'GAME OVER'
                            ELSE ''
                        END,
                        240.0,
                        246.0,
                        22.0,
                        CASE game.phase
                            WHEN 'over' THEN '#f87171'
                            WHEN 'paused' THEN '#facc15'
                            ELSE '#38bdf8'
                        END,
                        1.0,
                    ),
                    STRUCT(
                        'center',
                        CASE game.phase
                            WHEN 'ready' THEN 'Click or Space to play'
                            WHEN 'serving' THEN 'Click or Space to launch'
                            WHEN 'paused' THEN 'Press P to resume'
                            WHEN 'over' THEN concat(
                                'Score ',
                                CAST(game.score AS STRING),
                                '  ·  Level ',
                                CAST(game.level AS STRING),
                            )
                            ELSE ''
                        END,
                        240.0,
                        if(game.phase = 'serving', 432.0, 276.0),
                        11.5,
                        if(game.phase = 'serving', '#94a3b8', '#e2e8f0'),
                        1.0,
                    ),
                    STRUCT(
                        'center',
                        CASE game.phase
                            WHEN 'ready' THEN 'Mouse or ←/→ move · P pause'
                            WHEN 'paused' THEN 'Press Enter or R to restart'
                            WHEN 'over' THEN 'Press Enter or R to play again'
                            ELSE ''
                        END,
                        240.0,
                        300.0,
                        10.5,
                        '#94a3b8',
                        1.0,
                    ),
                ],
            ) AS d
            |> WHERE d.label != ''
            |> SELECT d.align, d.label, d.x, d.y, d.size, d.fill, d.op
            |> UNION ALL (
                FROM powerups AS pw
                |> SELECT
                    'center' AS align,
                    pw.kind AS label,
                    pw.x AS x,
                    pw.y + 3.5 AS y,
                    9.5 AS size,
                    '#0f172a' AS fill,
                    1.0 AS op,
               )
            |> UNION ALL (
                FROM callouts AS c
                |> SELECT
                    'center' AS align,
                    c.label AS label,
                    c.x AS x,
                    c.y AS y,
                    13.0 AS size,
                    c.fill AS fill,
                    greatest(1.0 - c.age / c.max_age, 0.0) AS op,
               )
        ) AS t
        |> AGGREGATE layer(
            mark_canvas_text(
                x => t.x,
                y => t.y,
                text => if(t.align = 'left', t.label, NULL),
                size => value(t.size),
                fill => value(t.fill),
                opacity => value(t.op),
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
                opacity => value(t.op),
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => t.x,
                y => t.y,
                text => if(t.align = 'right', t.label, NULL),
                size => value(t.size),
                fill => value(t.fill),
                opacity => value(t.op),
                align => 'right',
                interactive => FALSE,
            ),
           ) AS hud_text
    )
    |> SELECT layer(
        bg.frame_marks,
        bg.grid_marks,
        bg.label_marks,
        solid_marks,
        ball_marks,
        overlay_card,
        hud_text,
        width => 624,
        height => 676,
       ) AS chart;
END;

FROM one_row
|> SELECT stage(field_width, field_height, paddle_y, paddle_h, ball_r, paddle, game) AS chart;
