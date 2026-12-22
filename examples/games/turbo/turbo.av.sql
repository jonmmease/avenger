-- Turbo: Atari / Out Run style pseudo-3D road racer in pure Avenger SQL (MVI + ECS).
-- Controls: Left/Right (A/D) steer, Up/W accelerate, Down/S brake,
--           Space start/nitro boost, P/Esc pause, Enter/R restart.

-- ============================================================================
-- 1. Declarations (Constants & Model State)
-- ============================================================================

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 520.0;
DECLARE horizon_y FLOAT64 DEFAULT 204.0;
DECLARE player_y FLOAT64 DEFAULT 458.0;

DECLARE base_cruise FLOAT64 DEFAULT 130.0;
DECLARE max_speed FLOAT64 DEFAULT 255.0;
DECLARE boost_speed FLOAT64 DEFAULT 330.0;
DECLARE stage_len FLOAT64 DEFAULT 1800.0;
DECLARE stage_time FLOAT64 DEFAULT 32.0;

DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE clock FLOAT64 DEFAULT 0.0;

DECLARE controls STRUCT<left_held BOOL, right_held BOOL, gas_held BOOL, brake_held BOOL, boost_press BOOL, pause_press BOOL, start_press BOOL, click_press BOOL> DEFAULT STRUCT(
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
);

DECLARE player STRUCT<x FLOAT64, vx FLOAT64, speed FLOAT64, boost_t FLOAT64, nitro FLOAT64, safe_t FLOAT64, steer FLOAT64, offroad BOOL> DEFAULT STRUCT(
    0.0,
    0.0,
    0.0,
    0.0,
    0.5,
    0.0,
    0.0,
    FALSE,
);

DECLARE road STRUCT<dist FLOAT64, curve FLOAT64, target_curve FLOAT64, seg_t FLOAT64, mountain_x FLOAT64> DEFAULT STRUCT(
    0.0,
    0.0,
    0.0,
    3.0,
    0.0,
);

DECLARE game STRUCT<phase STRING, score INT64, bonus INT64, best INT64, stage INT64, time_left FLOAT64, next_goal FLOAT64, passed INT64, hit_flash FLOAT64> DEFAULT STRUCT(
    'ready',
    0,
    0,
    0,
    1,
    32.0,
    1800.0,
    0,
    0.0,
);

DECLARE restart_game BOOL DEFAULT FALSE;
DECLARE in_play BOOL DEFAULT FALSE;
DECLARE stage_up BOOL DEFAULT FALSE;
DECLARE hit_car BOOL DEFAULT FALSE;
DECLARE near_miss_count INT64 DEFAULT 0;
DECLARE spawn_ok BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Static Tables (Perspective Slices, Stage Palettes, Chrome) & ECS Functions
-- ============================================================================

CREATE TABLE one_row (id INT64) AS (
    FROM UNNEST([1]) AS id
    |> SELECT id
);

-- Prebuilt perspective trapezoid band endpoints (0 = horizon far, 11 = bottom near).
CREATE TABLE road_slices (
    idx INT64,
    y0 FLOAT64,
    y1 FLOAT64,
    e0 FLOAT64,
    e1 FLOAT64,
    hw0 FLOAT64,
    hw1 FLOAT64,
    curb0 FLOAT64,
    curb1 FLOAT64,
    lw0 FLOAT64,
    lw1 FLOAT64,
    depth_d FLOAT64,
) AS (
    FROM UNNEST(generate_array(0, 11)) AS i
    |> EXTEND
        CAST(i AS FLOAT64) / 12.0 AS t0,
        CAST(i + 1 AS FLOAT64) / 12.0 AS t1,
    |> EXTEND
        pow(t0, 1.55) AS e0,
        pow(t1, 1.55) AS e1,
    |> SELECT
        i AS idx,
        horizon_y + e0 * (field_height - horizon_y) AS y0,
        horizon_y + e1 * (field_height - horizon_y) + 1.0 AS y1,
        e0 AS e0,
        e1 AS e1,
        24.0 + e0 * 188.0 AS hw0,
        24.0 + e1 * 188.0 AS hw1,
        3.0 + e0 * 14.0 AS curb0,
        3.0 + e1 * 14.0 AS curb1,
        1.0 + e0 * 4.2 AS lw0,
        1.0 + e1 * 4.2 AS lw1,
        10.0 / (0.09 + (e0 + e1) * 0.455) AS depth_d,
);

-- Four distinct atmospheric stage palettes (Daylight, Golden Sunset, Night Synthwave, Dawn).
CREATE TABLE stage_palettes (
    idx INT64,
    name STRING,
    sky_top STRING,
    sky_mid STRING,
    sky_bot STRING,
    sun STRING,
    mtn STRING,
    grass_a STRING,
    grass_b STRING,
    road_a STRING,
    road_b STRING,
    curb_a STRING,
    curb_b STRING,
    lane STRING,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                0 AS idx,
                'DAYLIGHT' AS name,
                '#1d4ed8' AS sky_top,
                '#38bdf8' AS sky_mid,
                '#bae6fd' AS sky_bot,
                '#fef08a' AS sun,
                '#334155' AS mtn,
                '#15803d' AS grass_a,
                '#166534' AS grass_b,
                '#334155' AS road_a,
                '#3f4d63' AS road_b,
                '#ef4444' AS curb_a,
                '#f8fafc' AS curb_b,
                '#f8fafc' AS lane,
            ),
            STRUCT(
                1,
                'SUNSET',
                '#4c1d95',
                '#db2777',
                '#fb923c',
                '#fde047',
                '#312e81',
                '#78350f',
                '#451a03',
                '#292524',
                '#3b3533',
                '#f97316',
                '#fef3c7',
                '#fde68a',
            ),
            STRUCT(
                2,
                'SYNTHWAVE',
                '#020617',
                '#1e1b4b',
                '#701a75',
                '#f43f5e',
                '#0f172a',
                '#0c0a2e',
                '#171242',
                '#0f172a',
                '#1e293b',
                '#22d3ee',
                '#e879f9',
                '#38bdf8',
            ),
            STRUCT(
                3,
                'DAWN',
                '#0f172a',
                '#3b82f6',
                '#fbcfe8',
                '#fed7aa',
                '#1e293b',
                '#14532d',
                '#064e3b',
                '#27303f',
                '#334155',
                '#fb7185',
                '#f8fafc',
                '#e2e8f0',
            ),
        ],
    ) AS p
    |> SELECT
        p.idx,
        p.name,
        p.sky_top,
        p.sky_mid,
        p.sky_bot,
        p.sun,
        p.mtn,
        p.grass_a,
        p.grass_b,
        p.road_a,
        p.road_b,
        p.curb_a,
        p.curb_b,
        p.lane,
);

-- Prebuilt jagged mountain range silhouette across the horizon (zero per-frame ST_Buffer).
CREATE TABLE mountain_poly (geom GEOMETRY) AS (
    FROM one_row
    |> SELECT st_geomfromtext(
        'POLYGON((-160 208, -100 162, -45 186, 20 132, 90 176, 150 148, 225 184, 295 122, 365 170, 425 144, 495 178, 560 138, 640 208, -160 208))',
       ) AS geom
);

-- Prebuilt static HUD chrome & labels (computed ONCE at startup for 120 fps speed).
CREATE TABLE static_bg AS (
    FROM (
        FROM one_row
        |> AGGREGATE layer(
            -- Top dark arcade telemetry strip
            mark_canvas_rect(
                id => 'backdrop',
                x => 0,
                y => 0,
                width => field_width,
                height => 50.0,
                fill => '#020617',
                opacity => 0.86,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            -- Nitro boost bezel (bottom right)
            mark_canvas_rect(
                x => 348.0,
                y => 486.0,
                width => 116.0,
                height => 14.0,
                corner_radius => 4.0,
                fill => '#0f172a',
                stroke => '#475569',
                stroke_width => 1.2,
                interactive => FALSE,
            ),
           ) AS hud_chrome
    ) CROSS JOIN (
        FROM UNNEST(
            [
                STRUCT(
                    'left' AS align,
                    'SCORE' AS label,
                    18.0 AS x,
                    17.0 AS y,
                    9.0 AS size,
                    '#94a3b8' AS fill,
                ),
                STRUCT('left', 'STAGE', 124.0, 17.0, 9.0, '#94a3b8'),
                STRUCT('center', 'TIME', 240.0, 17.0, 9.0, '#94a3b8'),
                STRUCT('right', 'SPEED', 376.0, 17.0, 9.0, '#94a3b8'),
                STRUCT('right', 'BEST', 462.0, 17.0, 9.0, '#94a3b8'),
                STRUCT('right', 'NITRO', 342.0, 497.0, 9.0, '#e2e8f0'),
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
           ) AS hud_labels
    )
    |> SELECT hud_chrome, hud_labels
);

-- Reusable ECS table functions using COLUMN selectors (#991).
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

CREATE EVENT STREAM inputs AS (
    FROM avenger.events
    |> WHERE type IN ('key_press', 'key_release', 'mouse_down', 'pointer_press')
    |> EXTEND
        CASE
            WHEN type IN ('mouse_down', 'pointer_press') THEN 'click'
            WHEN key IN ('ArrowLeft', 'a', 'A') THEN 'left'
            WHEN key IN ('ArrowRight', 'd', 'D') THEN 'right'
            WHEN key IN ('ArrowUp', 'w', 'W') THEN 'gas'
            WHEN key IN ('ArrowDown', 's', 'S') THEN 'brake'
            WHEN key = 'Space' AND type = 'key_press' THEN 'boost'
            WHEN key IN ('p', 'P', 'Escape') AND type = 'key_press' THEN 'pause'
            WHEN key IN ('Enter', 'r', 'R') AND type = 'key_press' THEN 'start'
        END AS action,
        type = 'key_press' AS down,
    |> WHERE action IS NOT NULL
    |> SELECT action, down
);

-- ============================================================================
-- 4. Model Reducer (Clock, Controls Fold, Road Curves & Player Physics)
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
        any_value(down HAVING MAX if(action = 'gas', seq, -1)) AS next_gas,
        any_value(down HAVING MAX if(action = 'brake', seq, -1)) AS next_brake,
        countif(action = 'left') > 0 AS has_left,
        countif(action = 'right') > 0 AS has_right,
        countif(action = 'gas') > 0 AS has_gas,
        countif(action = 'brake') > 0 AS has_brake,
        countif(action = 'boost') > 0 AS boost_press,
        countif(action = 'pause') > 0 AS pause_press,
        countif(action = 'start') > 0 AS start_press,
        countif(action = 'click') > 0 AS click_press,
    |> EXTEND avenger.previous.controls AS old
    |> SELECT AS STRUCT
        if(has_left, next_left, old.left_held) AS left_held,
        if(has_right, next_right, old.right_held) AS right_held,
        if(has_gas, next_gas, old.gas_held) AS gas_held,
        if(has_brake, next_brake, old.brake_held) AS brake_held,
        boost_press,
        pause_press,
        start_press,
        click_press,
) OPTIONS (every = 'frame');

SET restart_game = ((avenger.previous.game.phase = 'ready'
    AND (controls.start_press OR controls.boost_press OR controls.click_press))
    OR (avenger.previous.game.phase IN ('playing', 'over', 'paused') AND controls.start_press)
    OR (avenger.previous.game.phase = 'over' AND controls.boost_press)) OPTIONS (
    every = 'frame',
);

SET in_play = avenger.previous.game.phase = 'playing'
    AND NOT restart_game
    AND NOT controls.pause_press OPTIONS (every = 'frame');

-- Road curve generator: sweeps smoothly through straights and escalating left/right bends.
SET road = (
    FROM one_row
    |> EXTEND avenger.previous.road AS old
    |> EXTEND
        if(in_play, old.seg_t - dt, old.seg_t) AS next_seg_raw,
        least(0.65 + (avenger.previous.game.stage - 1) * 0.14, 1.35) AS max_c,
    |> EXTEND
        if(
            restart_game,
            0.0,
            if(
                in_play AND next_seg_raw <= 0.0,
                if(rand() < 0.25, 0.0, (rand() * 2.0 - 1.0) * max_c),
                old.target_curve,
            ),
        ) AS next_target,
        if(
            restart_game,
            3.0,
            if(in_play AND next_seg_raw <= 0.0, 2.8 + rand() * 3.2, next_seg_raw),
        ) AS next_seg_t,
    |> EXTEND
        if(
            restart_game,
            0.0,
            old.curve + (next_target - old.curve) * least(dt * 1.4, 1.0),
        ) AS next_curve,
        if(
            restart_game,
            0.0,
            old.dist + if(in_play, avenger.previous.player.speed * dt, 0.0),
        ) AS next_dist,
        if(
            restart_game,
            0.0,
            (old.mountain_x
                - if(in_play, old.curve * avenger.previous.player.speed * dt * 0.14, 0.0))
                - floor(
                    (old.mountain_x
                        - if(in_play, old.curve * avenger.previous.player.speed * dt * 0.14, 0.0))
                        / 560.0,
                )
                    * 560.0,
        ) AS next_mtn,
    |> SELECT AS STRUCT
        next_dist AS dist,
        next_curve AS curve,
        next_target AS target_curve,
        next_seg_t AS seg_t,
        next_mtn AS mountain_x,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Traffic, Collisions, Near-Misses, Player, FX & Game Reducer)
-- ============================================================================

-- Step 5a: Advance traffic cars in normalized road coordinates (z: 1=horizon -> 0=camera).
CREATE TABLE traffic_steps (
    id INT64,
    lane_x FLOAT64,
    z FLOAT64,
    prev_z FLOAT64,
    speed FLOAT64,
    kind STRING,
    fill STRING,
    hi STRING,
    missed BOOL,
    crashed BOOL,
    near_miss BOOL,
    alive BOOL,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.traffic AS c
    |> WHERE NOT restart_game
    |> EXTEND
        if(
            in_play,
            c.z - greatest(avenger.previous.player.speed - c.speed, -20.0) * dt / 360.0,
            c.z,
        ) AS nz,
        if(c.kind = 'truck', 0.30, 0.23) AS hit_w,
    |> EXTEND
        -- Collision window when car crosses the player's depth plane (z ~ 0.06..0.14).
        in_play
            AND avenger.previous.player.safe_t <= 0.0
            AND nz <= 0.135
            AND nz >= 0.045
            AND abs(avenger.previous.player.x - c.lane_x) < hit_w AS crashed,
        -- Near-miss awarded once when passing tightly past a car without crashing.
        in_play
            AND NOT c.missed
            AND c.z > 0.06
            AND nz <= 0.06
            AND abs(avenger.previous.player.x - c.lane_x) < hit_w + 0.28
            AND abs(avenger.previous.player.x - c.lane_x) >= hit_w AS near_miss,
    |> SELECT
        c.id AS id,
        c.lane_x AS lane_x,
        nz AS z,
        c.z AS prev_z,
        c.speed AS speed,
        c.kind AS kind,
        c.fill AS fill,
        c.hi AS hi,
        c.missed OR near_miss AS missed,
        crashed,
        near_miss,
        nz > -0.08 AS alive,
);

SET hit_car = coalesce(
    (
        FROM traffic_steps
        |> AGGREGATE countif(crashed) > 0
    ),
    FALSE,
) OPTIONS (every = 'frame');

SET near_miss_count = coalesce(
    (
        FROM traffic_steps
        |> AGGREGATE countif(near_miss)
    ),
    0,
) OPTIONS (every = 'frame');

-- Decide whether to spawn a new traffic wave near the horizon (keeps lanes fair and passable).
SET spawn_ok = in_play
    AND rand() < least(1.25 + (avenger.previous.game.stage - 1) * 0.25, 2.2) * dt
    AND coalesce(
        (
            FROM traffic_steps
            |> AGGREGATE count(*) < 6 AND countif(z > 0.72) = 0
        ),
        TRUE,
    ) OPTIONS (every = 'frame');

CREATE TABLE traffic (
    id INT64,
    lane_x FLOAT64,
    z FLOAT64,
    speed FLOAT64,
    kind STRING,
    fill STRING,
    hi STRING,
    missed BOOL,
)
OPTIONS (every = 'frame') AS (
    FROM traffic_steps
    |> WHERE alive
    |> SELECT id, lane_x, z, speed, kind, fill, hi, missed
    |> UNION ALL (
        FROM one_row
        |> WHERE spawn_ok
        |> EXTEND
            CAST(floor(rand() * 3) AS INT64) AS lane_idx,
            rand() AS k_roll,
        |> EXTEND
            if(lane_idx = 0, -0.58, if(lane_idx = 1, 0.0, 0.58)) AS lx,
            if(k_roll < 0.24, 'truck', if(k_roll < 0.62, 'coupe', 'sedan')) AS k,
        |> SELECT
            CAST(floor(clock * 1000.0) AS INT64) AS id,
            lx AS lane_x,
            1.02 AS z,
            CASE k WHEN 'truck' THEN 74.0 WHEN 'coupe' THEN 118.0 ELSE 96.0 END AS speed,
            k AS kind,
            CASE k
                WHEN 'truck' THEN '#f59e0b'
                WHEN 'coupe' THEN '#a855f7'
                ELSE '#38bdf8'
            END AS fill,
            CASE k WHEN 'truck' THEN '#fef3c7' WHEN 'coupe' THEN '#f3e8ff' ELSE '#e0f2fe' END AS hi,
            FALSE AS missed,
       )
);

-- Step 5b: Player steering, centrifugal curve drift, acceleration, shoulder drag & nitro boost.
SET player = (
    FROM one_row
    |> EXTEND avenger.previous.player AS old
    |> EXTEND
        (if(controls.right_held, 1.0, 0.0) - if(controls.left_held, 1.0, 0.0)) AS steer_in,
        (abs(old.x) > 0.96) AS offroad_now,
        in_play AND controls.boost_press AND old.nitro >= 0.45 AND old.boost_t <= 0.0 AS fire_boost,
    |> EXTEND
        if(restart_game, 0.0, if(fire_boost, 1.8, greatest(old.boost_t - dt, 0.0))) AS next_boost,
        if(
            restart_game,
            0.5,
            if(
                fire_boost,
                greatest(old.nitro - 0.55, 0.0),
                least(old.nitro + near_miss_count * 0.26 + if(in_play, dt * 0.03, 0.0), 1.0),
            ),
        ) AS next_nitro,
    |> EXTEND
        CASE
            WHEN restart_game THEN 0.0
            WHEN NOT in_play THEN old.speed
            WHEN hit_car THEN greatest(old.speed * 0.34, 48.0)
            WHEN next_boost > 0.0 THEN old.speed + (boost_speed - old.speed) * least(dt * 4.5, 1.0)
            WHEN controls.brake_held THEN greatest(old.speed - 210.0 * dt, 55.0)
            WHEN offroad_now THEN greatest(old.speed - 145.0 * dt, 78.0)
            WHEN controls.gas_held THEN least(old.speed + 150.0 * dt, max_speed)
            ELSE old.speed + (base_cruise - old.speed) * least(dt * 2.2, 1.0)
        END AS next_speed,
        -- Gentle centrifugal pull outward when ripping around curves.
        if(in_play, -road.curve * (old.speed / max_speed) * 0.58, 0.0) AS curve_pull,
    |> EXTEND
        if(
            restart_game,
            0.0,
            if(
                in_play,
                least(greatest(old.x + (steer_in * 1.95 + curve_pull) * dt, -1.42), 1.42),
                old.x,
            ),
        ) AS next_x,
    |> SELECT AS STRUCT
        next_x AS x,
        steer_in AS vx,
        next_speed AS speed,
        next_boost AS boost_t,
        next_nitro AS nitro,
        if(restart_game, 0.0, if(hit_car, 1.1, greatest(old.safe_t - dt, 0.0))) AS safe_t,
        if(restart_game, 0.0, old.steer + (steer_in - old.steer) * least(dt * 12.0, 1.0)) AS steer,
        offroad_now AS offroad,
) OPTIONS (every = 'frame');

-- Step 5c: Stage checkpoint advancement & atomic game state reducer.
SET stage_up = in_play AND road.dist >= avenger.previous.game.next_goal OPTIONS (every = 'frame');

SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        if(
            restart_game,
            stage_time,
            if(
                in_play,
                greatest(old.time_left - dt + if(stage_up, 22.0, 0.0), 0.0),
                old.time_left,
            ),
        ) AS next_time,
    |> EXTEND
        CASE
            WHEN restart_game THEN 'playing'
            WHEN old.phase = 'playing' AND controls.pause_press THEN 'paused'
            WHEN old.phase = 'paused' AND controls.pause_press THEN 'playing'
            WHEN in_play AND next_time <= 0.0 THEN 'over'
            ELSE old.phase
        END AS next_phase,
        if(
            restart_game,
            0,
            old.bonus + near_miss_count * 150 + if(stage_up, 500, 0),
        ) AS next_bonus,
    |> EXTEND
        if(
            restart_game,
            0,
            CAST(floor(road.dist * 0.25) AS INT64) + next_bonus,
        ) AS next_score,
    |> SELECT AS STRUCT
        next_phase AS phase,
        next_score AS score,
        next_bonus AS bonus,
        greatest(old.best, next_score) AS best,
        if(restart_game, 1, old.stage + if(stage_up, 1, 0)) AS stage,
        next_time AS time_left,
        if(
            restart_game,
            stage_len,
            if(stage_up, old.next_goal + stage_len, old.next_goal),
        ) AS next_goal,
        if(restart_game, 0, old.passed + near_miss_count) AS passed,
        if(restart_game, 0.0, if(hit_car, 0.25, greatest(old.hit_flash - dt, 0.0))) AS hit_flash,
) OPTIONS (every = 'frame');

-- Step 5d: Sparks, exhaust flames, shoulder dust & floating callouts via COLUMN table functions.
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
    |> CALL integrate_pos(x, y, vx, vy, dt)
    |> CALL age_and_prune(age, max_age, dt)
    |> SELECT x, y, vx, vy, size, fill, age, max_age
    |> UNION ALL (
        FROM UNNEST([0, 1, 2, 3, 4]) AS i
        |> WHERE hit_car
        |> SELECT
            240.0 + player.x * 165.0 + (rand() - 0.5) * 32.0 AS x,
            player_y + (rand() - 0.5) * 14.0 AS y,
            (rand() - 0.5) * 190.0 AS vx,
            -90.0 - rand() * 140.0 AS vy,
            4.5 + rand() * 3.0 AS size,
            if(mod(i, 2) = 0, '#fef08a', '#fb923c') AS fill,
            0.0 AS age,
            0.35 + rand() * 0.20 AS max_age,
       )
    |> UNION ALL (
        FROM one_row
        |> WHERE in_play AND (player.offroad OR player.boost_t > 0.0)
        |> SELECT
            240.0 + player.x * 165.0 + (rand() - 0.5) * 26.0 AS x,
            player_y + 18.0 AS y,
            (rand() - 0.5) * 60.0 AS vx,
            45.0 + rand() * 40.0 AS vy,
            if(player.boost_t > 0.0, 5.5, 4.0) AS size,
            if(player.boost_t > 0.0, '#38bdf8', '#d6d3d1') AS fill,
            0.0 AS age,
            0.22 AS max_age,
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
        |> WHERE stage_up OR near_miss_count > 0 OR hit_car
        |> SELECT
            CASE
                WHEN stage_up THEN concat('STAGE ', CAST(game.stage AS STRING), '  +22s')
                WHEN hit_car THEN 'CRASH!'
                ELSE 'CLOSE!  +150'
            END AS label,
            CASE
                WHEN stage_up THEN '#38bdf8'
                WHEN hit_car THEN '#f87171'
                ELSE '#facc15'
            END AS fill,
            if(stage_up, 240.0, 240.0 + player.x * 155.0) AS x,
            if(stage_up, 168.0, player_y - 36.0) AS y,
            0.0 AS vx,
            -40.0 AS vy,
            0.0 AS age,
            0.85 AS max_age,
       )
);

-- ============================================================================
-- 6. Pure Focusable View (MVI)
-- ============================================================================

CREATE COMPONENT stage(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    horizon_y FLOAT64 NOT AGGREGATE,
    player_y FLOAT64 NOT AGGREGATE,
    clock FLOAT64 NOT AGGREGATE,
    player STRUCT<x FLOAT64, vx FLOAT64, speed FLOAT64, boost_t FLOAT64, nitro FLOAT64, safe_t FLOAT64, steer FLOAT64, offroad BOOL> NOT AGGREGATE,
    road STRUCT<dist FLOAT64, curve FLOAT64, target_curve FLOAT64, seg_t FLOAT64, mountain_x FLOAT64> NOT AGGREGATE,
    game STRUCT<phase STRING, score INT64, bonus INT64, best INT64, stage INT64, time_left FLOAT64, next_goal FLOAT64, passed INT64, hit_flash FLOAT64> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM static_bg AS bg
    |> CROSS JOIN (
        -- Dynamic sky gradient bands + sun.
        FROM stage_palettes AS pal
        |> WHERE pal.idx = mod(game.stage - 1, 4)
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => 0,
                y => 0,
                width => field_width,
                height => horizon_y + 4.0,
                fill => value(pal.sky_top),
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => 0,
                y => 102.0,
                width => field_width,
                height => horizon_y - 98.0,
                fill => value(pal.sky_mid),
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => 0,
                y => 152.0,
                width => field_width,
                height => horizon_y - 148.0,
                fill => value(pal.sky_bot),
                opacity => 0.72,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => 240.0 - 44.0 - road.curve * 18.0,
                y => 116.0,
                width => 88.0,
                height => 88.0,
                corner_radius => 44.0,
                fill => value(pal.sun),
                opacity => 0.90,
                interactive => FALSE,
            ),
           ) AS sky_marks
       )
    |> CROSS JOIN (
        -- Sharp jagged horizon mountain silhouette (prebuilt polygon shifted by road.mountain_x).
        FROM mountain_poly AS m
        |> CROSS JOIN stage_palettes AS pal
        |> WHERE pal.idx = mod(game.stage - 1, 4)
        |> EXTEND (road.mountain_x - floor(road.mountain_x / 160.0) * 160.0) - 80.0 AS mx
        |> AGGREGATE mark_canvas_shape(
            geometry => st_translate(m.geom, mx, 0.0),
            fill => value(pal.mtn),
            stroke => value(pal.mtn),
            stroke_width => 1.0,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS mtn_marks
       )
    |> CROSS JOIN (
        -- Smooth continuous perspective highway built from tapered PostGIS polygons (zero stair-stepping).
        FROM (
            FROM road_slices AS s
            |> CROSS JOIN stage_palettes AS pal
            |> WHERE pal.idx = mod(game.stage - 1, 4)
            |> EXTEND
                240.0 + road.curve * pow(1.0 - s.e0, 2.0) * 112.0 - player.x * s.e0 * 28.0 AS cx0,
                240.0 + road.curve * pow(1.0 - s.e1, 2.0) * 112.0 - player.x * s.e1 * 28.0 AS cx1,
                mod(CAST(floor(s.depth_d + road.dist / 26.0) AS INT64), 2) = 0 AS stripe_a,
            |> SELECT
                s.idx AS idx,
                s.y0 AS y0,
                s.y1 AS y1,
                cx0,
                cx1,
                s.hw0,
                s.hw1,
                s.curb0,
                s.curb1,
                s.lw0,
                s.lw1,
                stripe_a,
                pal.grass_a,
                pal.grass_b,
                pal.curb_a,
                pal.curb_b,
                pal.road_a,
                pal.road_b,
                pal.lane,
        ) AS r
        |> CROSS JOIN UNNEST([0, 1, 2, 3, 4, 5]) AS part
        |> WHERE part < 4 OR r.stripe_a
        |> EXTEND
            CASE part
                -- 0: Grass band
                WHEN 0 THEN st_geomfromtext(
                    concat(
                        'POLYGON((0 ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(field_width AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(field_width AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', 0 ',
                        CAST(r.y1 AS STRING),
                        ', 0 ',
                        CAST(r.y0 AS STRING),
                        '))',
                    ),
                )
                -- 1: Left rumble curb ribbon (separate from asphalt so zero bleed-through)
                WHEN 1 THEN st_geomfromtext(
                    concat(
                        'POLYGON((',
                        CAST(r.cx0 - r.hw0 - r.curb0 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx0 - r.hw0 + 0.8 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx1 - r.hw1 + 0.8 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx1 - r.hw1 - r.curb1 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx0 - r.hw0 - r.curb0 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        '))',
                    ),
                )
                -- 2: Right rumble curb ribbon (separate from asphalt so zero bleed-through)
                WHEN 2 THEN st_geomfromtext(
                    concat(
                        'POLYGON((',
                        CAST(r.cx0 + r.hw0 - 0.8 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx0 + r.hw0 + r.curb0 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx1 + r.hw1 + r.curb1 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx1 + r.hw1 - 0.8 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx0 + r.hw0 - 0.8 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        '))',
                    ),
                )
                -- 3: Tapered smooth asphalt highway deck
                WHEN 3 THEN st_geomfromtext(
                    concat(
                        'POLYGON((',
                        CAST(r.cx0 - r.hw0 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx0 + r.hw0 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx1 + r.hw1 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx1 - r.hw1 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx0 - r.hw0 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        '))',
                    ),
                )
                -- 4: Tapered left dashed lane marker
                WHEN 4 THEN st_geomfromtext(
                    concat(
                        'POLYGON((',
                        CAST(r.cx0 - r.hw0 * 0.34 - r.lw0 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx0 - r.hw0 * 0.34 + r.lw0 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx1 - r.hw1 * 0.34 + r.lw1 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx1 - r.hw1 * 0.34 - r.lw1 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx0 - r.hw0 * 0.34 - r.lw0 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        '))',
                    ),
                )
                -- 5: Tapered right dashed lane marker
                ELSE st_geomfromtext(
                    concat(
                        'POLYGON((',
                        CAST(r.cx0 + r.hw0 * 0.34 - r.lw0 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx0 + r.hw0 * 0.34 + r.lw0 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        ', ',
                        CAST(r.cx1 + r.hw1 * 0.34 + r.lw1 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx1 + r.hw1 * 0.34 - r.lw1 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y1 AS STRING),
                        ', ',
                        CAST(r.cx0 + r.hw0 * 0.34 - r.lw0 * 0.5 AS STRING),
                        ' ',
                        CAST(r.y0 AS STRING),
                        '))',
                    ),
                )
            END AS geom,
            CASE part
                WHEN 0 THEN r.grass_a
                WHEN 1 THEN if(r.stripe_a, r.curb_a, r.curb_b)
                WHEN 2 THEN if(r.stripe_a, r.curb_a, r.curb_b)
                WHEN 3 THEN r.road_a
                ELSE r.lane
            END AS fill,
        |> ORDER BY part, r.idx
        |> AGGREGATE mark_canvas_shape(
            geometry => geom,
            fill => value(fill),
            stroke_width => 0.0,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS road_marks
       )
    |> CROSS JOIN (
        -- Depth-sorted traffic cars + player sports car + particles + nitro bar fill.
        FROM (
            -- Traffic cars (far -> near)
            FROM traffic AS c
            |> WHERE c.z > 0.02 AND c.z <= 1.0
            |> EXTEND
                greatest(1.0 - c.z, 0.0) AS p,
            |> EXTEND
                pow(p, 1.45) AS e,
                if(c.kind = 'truck', 58.0, 44.0) AS bw,
                if(c.kind = 'truck', 44.0, 26.0) AS bh,
            |> EXTEND
                240.0 + road.curve * pow(1.0 - e, 2.0) * 112.0 - player.x * e * 28.0 AS road_cx,
                24.0 + e * 188.0 AS road_hw,
                horizon_y + e * (field_height - horizon_y) AS sy,
                0.18 + e * 0.92 AS sc,
            |> EXTEND
                road_cx + c.lane_x * road_hw * 0.72 AS sx,
                bw * sc AS w,
                bh * sc AS h,
                c.z AS z_ord,
            |> SELECT
                sx - w / 2.0 AS x,
                sy - h AS y,
                w AS w,
                h AS h,
                c.fill AS fill,
                c.hi AS hi,
                1.0 AS op,
                z_ord,
            |> UNION ALL (
                -- Smoothly scrolling roadside guideposts (left & right shoulders, depth-sorted).
                FROM UNNEST([0, 1, 2, 3, 4]) AS i
                |> CROSS JOIN UNNEST([-1.0, 1.0]) AS side
                |> EXTEND
                    (CAST(i AS FLOAT64) / 5.0 + road.dist / 260.0)
                        - floor(CAST(i AS FLOAT64) / 5.0 + road.dist / 260.0) AS e,
                |> EXTEND
                    240.0 + road.curve * pow(1.0 - e, 2.0) * 112.0 - player.x * e * 28.0 AS rcx,
                    24.0 + e * 188.0 AS rhw,
                    3.0 + e * 14.0 AS rcw,
                    horizon_y + e * (field_height - horizon_y) AS sy,
                    3.0 + e * 7.5 AS pw,
                    8.0 + e * 26.0 AS ph,
                |> SELECT
                    rcx + side * (rhw + rcw + 10.0 + e * 22.0) - pw / 2.0 AS x,
                    sy - ph AS y,
                    pw AS w,
                    ph AS h,
                    '#e2e8f0' AS fill,
                    '#fb923c' AS hi,
                    0.92 AS op,
                    1.0 - e AS z_ord,
               )
            |> UNION ALL (
                -- Player sports car (rear tires, wide body, tinted cabin, twin taillights)
                FROM one_row
                |> SELECT
                    240.0 + player.x * 165.0 - 27.0 AS x,
                    player_y - 12.0 AS y,
                    54.0 AS w,
                    20.0 AS h,
                    if(game.hit_flash > 0.0, '#fef08a', '#ef4444') AS fill,
                    '#fecaca' AS hi,
                    if(
                        player.safe_t > 0.0 AND mod(CAST(floor(clock * 14.0) AS INT64), 2) = 0,
                        0.52,
                        1.0,
                    ) AS op,
                    0.02 AS z_ord,
               )
            |> UNION ALL (
                -- Player car cabin / rear windshield
                FROM one_row
                |> SELECT
                    240.0 + player.x * 165.0 - 17.0 + player.steer * 3.0 AS x,
                    player_y - 21.0 AS y,
                    34.0 AS w,
                    12.0 AS h,
                    '#1e293b' AS fill,
                    '#94a3b8' AS hi,
                    1.0 AS op,
                    0.015 AS z_ord,
               )
            |> UNION ALL (
                -- Player car twin glowing taillights
                FROM UNNEST([-21.0, 9.0]) AS tx
                |> SELECT
                    240.0 + player.x * 165.0 + tx AS x,
                    player_y - 7.0 AS y,
                    12.0 AS w,
                    6.0 AS h,
                    '#fde047' AS fill,
                    '#fef9c3' AS hi,
                    1.0 AS op,
                    0.012 AS z_ord,
               )
            |> UNION ALL (
                -- Sparks, turbo flames & shoulder dust
                FROM particles AS pt
                |> SELECT
                    pt.x - pt.size / 2.0 AS x,
                    pt.y - pt.size / 2.0 AS y,
                    pt.size AS w,
                    pt.size AS h,
                    pt.fill AS fill,
                    '#ffffff' AS hi,
                    greatest(1.0 - pt.age / pt.max_age, 0.0) AS op,
                    0.01 AS z_ord,
               )
        ) AS m
        |> ORDER BY m.z_ord DESC
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => m.x,
                y => m.y,
                width => m.w,
                height => m.h,
                corner_radius => 4.0,
                fill => value(m.fill),
                stroke => '#020617',
                stroke_width => 1.2,
                opacity => value(m.op),
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => m.x + m.w * 0.14,
                y => m.y + m.h * 0.16,
                width => greatest(m.w * 0.72, 1.0),
                height => greatest(m.h * 0.28, 1.0),
                corner_radius => 2.0,
                fill => value(m.hi),
                opacity => value(m.op * 0.55),
                interactive => FALSE,
            ),
           ) AS entity_marks
       )
    |> CROSS JOIN (
        -- Nitro boost fill bar drawn cleanly ON TOP of the dark bezel in bg.hud_chrome.
        FROM one_row
        |> AGGREGATE mark_canvas_rect(
            x => 350.0,
            y => 488.0,
            width => greatest(player.nitro * 112.0, 1.0),
            height => 10.0,
            corner_radius => 3.0,
            fill => value(
                if(
                    player.boost_t > 0.0,
                    '#38bdf8',
                    if(player.nitro >= 0.45, '#4ade80', '#facc15'),
                ),
            ),
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS nitro_bar
       )
    |> CROSS JOIN (
        -- Frosted rounded overlay card for Ready / Paused / Game Over (0 rows while playing).
        FROM one_row
        |> WHERE game.phase != 'playing'
        |> AGGREGATE mark_canvas_rect(
            x => 112.0,
            y => 196.0,
            width => 256.0,
            height => 126.0,
            corner_radius => 10.0,
            fill => '#0f172a',
            stroke => '#475569',
            stroke_width => 1.5,
            opacity => 0.94,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS overlay_card
       )
    |> CROSS JOIN (
        -- Dynamic HUD telemetry, floating callouts, and overlay text.
        FROM (
            FROM stage_palettes AS pal
            |> WHERE pal.idx = mod(game.stage - 1, 4)
            |> CROSS JOIN UNNEST(
                [
                    STRUCT(
                        'left' AS align,
                        CAST(game.score AS STRING) AS label,
                        18.0 AS x,
                        37.0 AS y,
                        16.0 AS size,
                        '#f8fafc' AS fill,
                        1.0 AS op,
                    ),
                    STRUCT(
                        'left',
                        concat(CAST(game.stage AS STRING), ' · ', pal.name),
                        124.0,
                        36.0,
                        12.5,
                        '#38bdf8',
                        1.0,
                    ),
                    STRUCT(
                        'center',
                        CAST(CAST(ceil(game.time_left) AS INT64) AS STRING),
                        240.0,
                        39.0,
                        20.0,
                        if(game.time_left <= 6.0, '#f87171', '#facc15'),
                        1.0,
                    ),
                    STRUCT(
                        'right',
                        concat(CAST(CAST(round(player.speed) AS INT64) AS STRING), ' MPH'),
                        376.0,
                        36.0,
                        12.5,
                        if(player.boost_t > 0.0, '#38bdf8', '#e2e8f0'),
                        1.0,
                    ),
                    STRUCT('right', CAST(game.best AS STRING), 462.0, 37.0, 16.0, '#cbd5e1', 1.0),
                    STRUCT(
                        'center',
                        CASE game.phase
                            WHEN 'ready' THEN 'TURBO'
                            WHEN 'paused' THEN 'PAUSED'
                            WHEN 'over' THEN 'TIME UP'
                            ELSE ''
                        END,
                        240.0,
                        236.0,
                        24.0,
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
                            WHEN 'ready' THEN 'Press Space, Enter, or Click'
                            WHEN 'paused' THEN 'Press P to resume'
                            WHEN 'over' THEN concat(
                                'Score ',
                                CAST(game.score AS STRING),
                                '  ·  Stage ',
                                CAST(game.stage AS STRING),
                            )
                            ELSE ''
                        END,
                        240.0,
                        268.0,
                        11.5,
                        '#e2e8f0',
                        1.0,
                    ),
                    STRUCT(
                        'center',
                        CASE game.phase
                            WHEN 'ready' THEN '←/→ steer · ↑ gas · Space nitro'
                            WHEN 'paused' THEN 'Press Enter or R to restart'
                            WHEN 'over' THEN 'Press Space, Enter, or R to retry'
                            ELSE ''
                        END,
                        240.0,
                        294.0,
                        10.5,
                        '#94a3b8',
                        1.0,
                    ),
                ],
               ) AS d
            |> WHERE d.label != ''
            |> SELECT d.align, d.label, d.x, d.y, d.size, d.fill, d.op
            |> UNION ALL (
                FROM callouts AS c
                |> SELECT
                    'center' AS align,
                    c.label AS label,
                    c.x AS x,
                    c.y AS y,
                    13.5 AS size,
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
        sky_marks,
        mtn_marks,
        road_marks,
        entity_marks,
        bg.hud_chrome,
        nitro_bar,
        bg.hud_labels,
        overlay_card,
        hud_text,
        width => 624,
        height => 676,
       ) AS chart;
END;

FROM one_row
|> SELECT stage(field_width, field_height, horizon_y, player_y, clock, player, road, game) AS chart;
