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
DECLARE stage_len FLOAT64 DEFAULT 2200.0;
DECLARE stage_time FLOAT64 DEFAULT 24.0;
DECLARE total_stages INT64 DEFAULT 4;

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

DECLARE game STRUCT<phase STRING, score INT64, bonus INT64, best INT64, stage INT64, time_left FLOAT64, next_goal FLOAT64, passed INT64, streak INT64, stage_clean BOOL, hit_flash FLOAT64> DEFAULT STRUCT(
    'ready',
    0,
    0,
    0,
    1,
    24.0,
    2200.0,
    0,
    0,
    TRUE,
    0.0,
);

DECLARE restart_game BOOL DEFAULT FALSE;
DECLARE in_play BOOL DEFAULT FALSE;
DECLARE stage_up BOOL DEFAULT FALSE;
DECLARE won_rally BOOL DEFAULT FALSE;
DECLARE hit_car BOOL DEFAULT FALSE;
DECLARE near_miss_count INT64 DEFAULT 0;
DECLARE spawn_ok BOOL DEFAULT FALSE;
DECLARE sun_x FLOAT64 DEFAULT 196.0;
DECLARE pal STRUCT<name STRING, sky_top STRING, sky_mid STRING, sky_bot STRING, sun STRING, mtn STRING, grass STRING, road STRING, edge STRING, lane STRING, prop_fill STRING, prop_hi STRING> DEFAULT STRUCT(
    'DAYLIGHT',
    '#1d4ed8',
    '#38bdf8',
    '#bae6fd',
    '#fef08a',
    '#334155',
    '#15803d',
    '#334155',
    '#e2e8f0',
    '#f8fafc',
    '#14532d',
    '#22c55e',
);

-- ============================================================================
-- 2. Static Tables (Perspective Slices, Stage Palettes, Chrome) & ECS Functions
-- ============================================================================

CREATE TABLE one_row (id INT64) AS (
    FROM UNNEST([1]) AS id
    |> SELECT id
);

-- Prebuilt 21-vertex closed ribbon template for seamless curved highway polygons (0..9 down, 10..19 up, 20 close).
CREATE TABLE road_ring_steps (
    step INT64,
    side INT64,
    e FLOAT64,
    y FLOAT64,
    hw FLOAT64,
    ew FLOAT64,
) AS (
    FROM UNNEST(
        [
            STRUCT(0 AS idx, 0.0 AS e),
            STRUCT(1, 0.03),
            STRUCT(2, 0.08),
            STRUCT(3, 0.16),
            STRUCT(4, 0.26),
            STRUCT(5, 0.38),
            STRUCT(6, 0.52),
            STRUCT(7, 0.68),
            STRUCT(8, 0.84),
            STRUCT(9, 1.00),
        ],
    ) AS p
    |> CROSS JOIN UNNEST([0, 1]) AS half
    |> SELECT
        if(half = 0, p.idx, 19 - p.idx) AS step,
        if(half = 0, -1, 1) AS side,
        p.e AS e,
        horizon_y + p.e * (field_height - horizon_y) AS y,
        22.0 + p.e * 190.0 AS hw,
        1.2 + p.e * 4.8 AS ew,
    |> UNION ALL (
        FROM one_row
        |> SELECT 20 AS step, -1 AS side, 0.0 AS e, horizon_y AS y, 22.0 AS hw, 1.2 AS ew
       )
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
    grass STRING,
    road STRING,
    edge STRING,
    lane STRING,
    prop_fill STRING,
    prop_hi STRING,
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
                '#15803d' AS grass,
                '#334155' AS road,
                '#e2e8f0' AS edge,
                '#f8fafc' AS lane,
                '#14532d' AS prop_fill,
                '#22c55e' AS prop_hi,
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
                '#292524',
                '#fed7aa',
                '#fde68a',
                '#451a03',
                '#d97706',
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
                '#0f172a',
                '#22d3ee',
                '#38bdf8',
                '#1e1b4b',
                '#e879f9',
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
                '#27303f',
                '#e2e8f0',
                '#f1f5f9',
                '#064e3b',
                '#34d399',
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
        p.grass,
        p.road,
        p.edge,
        p.lane,
        p.prop_fill,
        p.prop_hi,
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
        |> AGGREGATE mark_canvas_rect(
            id => 'backdrop',
            x => 0,
            y => 0,
            width => field_width,
            height => 50.0,
            fill => '#020617',
            opacity => 0.86,
            coord => canvas(view_box => [field_width, field_height]),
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

-- Lift keyboard and stage-click events into per-action intents; PARTITION BY action
-- suppresses OS key-repeats on discrete actions (boost/pause/start) and stray releases.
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
            WHEN key = 'Space' THEN 'boost'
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
            tap AS type IN ('mouse_down', 'pointer_press')
    )
    |> WHERE phase IN ('press', 'tap')
        OR (phase = 'release' AND action IN ('left', 'right', 'gas', 'brake'))
    |> SELECT action, phase = 'press' AS down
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
    OR (avenger.previous.game.phase IN ('playing', 'over', 'won', 'paused')
        AND controls.start_press)
    OR (avenger.previous.game.phase IN ('over', 'won') AND controls.boost_press)) OPTIONS (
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
            c.z - greatest(avenger.previous.player.speed - c.speed, -20.0) * dt / 205.0,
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
        -- Single car or 2-lane pack (Stages 2-4); always leaves at least 1 open lane.
        FROM one_row
        |> WHERE spawn_ok
        |> EXTEND
            CAST(floor(rand() * 3) AS INT64) AS open_lane,
            rand()
                < if(
                    avenger.previous.game.stage = 1,
                    0.0,
                    0.25 + avenger.previous.game.stage * 0.08,
                ) AS two_pack,
            CAST(floor(rand() * 2) AS INT64) AS single_pick,
        |> CROSS JOIN UNNEST([0, 1, 2]) AS lane_idx
        |> WHERE lane_idx != open_lane
            AND (two_pack OR lane_idx = mod(open_lane + 1 + single_pick, 3))
        |> EXTEND rand() AS k_roll
        |> EXTEND
            if(lane_idx = 0, -0.58, if(lane_idx = 1, 0.0, 0.58)) AS lx,
            if(k_roll < 0.24, 'truck', if(k_roll < 0.62, 'coupe', 'sedan')) AS k,
        |> SELECT
            CAST(floor(clock * 1000.0) AS INT64) * 10 + lane_idx AS id,
            lx AS lane_x,
            1.02 + if(two_pack, lane_idx * 0.03, 0.0) AS z,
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

-- Step 5c: 4-Stage Rally checkpoints, finish victory & atomic game state reducer.
SET stage_up = in_play
    AND road.dist >= avenger.previous.game.next_goal
    AND avenger.previous.game.stage < total_stages OPTIONS (every = 'frame');

SET won_rally = in_play
    AND road.dist >= avenger.previous.game.next_goal
    AND avenger.previous.game.stage >= total_stages OPTIONS (every = 'frame');

SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        CASE old.stage WHEN 1 THEN 18.0 WHEN 2 THEN 16.0 ELSE 15.0 END AS cp_time,
        CASE old.stage WHEN 1 THEN 500 WHEN 2 THEN 750 ELSE 1000 END AS cp_pts,
    |> EXTEND
        if(
            restart_game,
            stage_time,
            if(
                in_play AND NOT won_rally,
                greatest(old.time_left - dt + if(stage_up, cp_time, 0.0), 0.0),
                old.time_left,
            ),
        ) AS next_time,
        if(
            restart_game OR hit_car,
            0,
            least(old.streak + near_miss_count, 4),
        ) AS next_streak,
    |> EXTEND
        CASE
            WHEN restart_game THEN 'playing'
            WHEN old.phase = 'playing' AND controls.pause_press THEN 'paused'
            WHEN old.phase = 'paused' AND controls.pause_press THEN 'playing'
            WHEN won_rally THEN 'won'
            WHEN in_play AND next_time <= 0.0 THEN 'over'
            ELSE old.phase
        END AS next_phase,
        if(
            restart_game,
            0,
            old.bonus
                + near_miss_count * 150 * greatest(next_streak, 1)
                + if(stage_up, cp_pts + if(old.stage_clean, 250, 0), 0)
                + if(
                    won_rally,
                    CAST(ceil(old.time_left) AS INT64) * 100 + if(old.stage_clean, 500, 0),
                    0,
                ),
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
        next_streak AS streak,
        if(restart_game OR stage_up, TRUE, old.stage_clean AND NOT hit_car) AS stage_clean,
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
        |> WHERE stage_up OR won_rally OR near_miss_count > 0 OR hit_car
        |> SELECT
            CASE
                WHEN won_rally THEN 'FINISH!'
                WHEN stage_up THEN concat(
                    'CHECKPOINT!  +',
                    CASE avenger.previous.game.stage
                        WHEN 1 THEN '18s'
                        WHEN 2 THEN '16s'
                        ELSE '15s'
                    END,
                )
                WHEN hit_car THEN 'CRASH!'
                WHEN game.streak > 1 THEN concat('CLOSE!  ×', CAST(game.streak AS STRING))
                ELSE 'CLOSE!  +150'
            END AS label,
            CASE
                WHEN won_rally THEN '#facc15'
                WHEN stage_up THEN '#38bdf8'
                WHEN hit_car THEN '#f87171'
                ELSE '#facc15'
            END AS fill,
            if(stage_up OR won_rally, 240.0, 240.0 + player.x * 155.0) AS x,
            if(stage_up OR won_rally, 168.0, player_y - 36.0) AS y,
            0.0 AS vx,
            -40.0 AS vy,
            0.0 AS age,
            0.85 AS max_age,
       )
);

-- Resolve active stage palette once per frame (eliminates 5 redundant joins inside stage).
SET sun_x = 240.0 - 44.0 - road.curve * 18.0 OPTIONS (every = 'frame');
SET pal = (
    FROM stage_palettes
    |> WHERE idx = mod(game.stage - 1, 4)
    |> SELECT AS STRUCT
        name,
        sky_top,
        sky_mid,
        sky_bot,
        sun,
        mtn,
        grass,
        road,
        edge,
        lane,
        prop_fill,
        prop_hi,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 5e. ECS Render-Prep Tables (Precompiled Plans — Keeps Pure View Flat & 120 fps)
-- ============================================================================

-- Horizon mountain ridge + seamless curved asphalt + shoulder edge lines + true 1/z gliding lane dashes.
CREATE TABLE road_polys (poly_id INT64, geom GEOMETRY, fill STRING, op FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM (
        FROM mountain_poly AS m
        |> EXTEND (road.mountain_x - floor(road.mountain_x / 160.0) * 160.0) - 80.0 AS mx
        |> SELECT
            -1 AS poly_id,
            st_translate(m.geom, mx, 0.0) AS geom,
            pal.mtn AS fill,
            1.0 AS op,
        |> UNION ALL (
            FROM road_ring_steps AS s
            |> CROSS JOIN UNNEST([0, 1, 2]) AS poly_id
            |> EXTEND
                240.0 + road.curve * pow(1.0 - s.e, 2.0) * 112.0 - player.x * s.e * 28.0 AS cx,
                s.hw * (1.0 + greatest((player.speed - 130.0) / 220.0, 0.0) * 0.08) AS hw_fov,
            |> EXTEND
                CASE poly_id
                    WHEN 0 THEN cx + s.side * hw_fov
                    WHEN 1 THEN cx - hw_fov + if(s.side = -1, -s.ew, 0.4)
                    ELSE cx + hw_fov + if(s.side = -1, -0.4, s.ew)
                END AS px,
                if(poly_id = 0, pal.road, pal.edge) AS fill,
                if(poly_id = 0, 1.0, 0.85) AS op,
            |> AGGREGATE st_makeline_agg(st_point(px, s.y) ORDER BY s.step) AS ring
               GROUP BY poly_id, fill, op
            |> SELECT poly_id, st_makepolygon(ring) AS geom, fill, op
           )
        |> UNION ALL (
            FROM UNNEST([0, 1, 2, 3, 4, 5, 6]) AS i
            |> CROSS JOIN UNNEST([-0.34, 0.34]) AS lane_off
            |> EXTEND
                (CAST(i AS FLOAT64) / 7.0) - (road.dist / 130.0 - floor(road.dist / 130.0)) AS u,
            |> EXTEND u - floor(u) AS z_front
            |> EXTEND least(z_front + 0.056, 1.0) AS z_back
            |> EXTEND
                (1.0 - z_back) / (1.0 + z_back * 5.5) AS e0,
                (1.0 - z_front) / (1.0 + z_front * 5.5) AS e1,
                1.0 + greatest((player.speed - 130.0) / 220.0, 0.0) * 0.08 AS fov,
            |> WHERE e1 > 0.015
            |> EXTEND
                horizon_y + e0 * (field_height - horizon_y) AS y0,
                horizon_y + e1 * (field_height - horizon_y) AS y1,
                240.0 + road.curve * pow(1.0 - e0, 2.0) * 112.0 - player.x * e0 * 28.0 AS cx0,
                240.0 + road.curve * pow(1.0 - e1, 2.0) * 112.0 - player.x * e1 * 28.0 AS cx1,
                (22.0 + e0 * 190.0) * fov AS hw0,
                (22.0 + e1 * 190.0) * fov AS hw1,
                0.9 + e0 * 3.8 AS lw0,
                0.9 + e1 * 3.8 AS lw1,
            |> CROSS JOIN UNNEST([0, 1, 2, 3, 4]) AS step
            |> EXTEND
                CASE step
                    WHEN 0 THEN cx0 + lane_off * hw0 - lw0 * 0.5
                    WHEN 1 THEN cx0 + lane_off * hw0 + lw0 * 0.5
                    WHEN 2 THEN cx1 + lane_off * hw1 + lw1 * 0.5
                    WHEN 3 THEN cx1 + lane_off * hw1 - lw1 * 0.5
                    ELSE cx0 + lane_off * hw0 - lw0 * 0.5
                END AS px,
                if(step IN (2, 3), y1, y0) AS py,
                10 + i * 2 + if(lane_off > 0.0, 1, 0) AS poly_id,
                pal.lane AS fill,
                least(e1 * 5.5, 0.80) AS op,
            |> AGGREGATE st_makeline_agg(st_point(px, py) ORDER BY step) AS ring
               GROUP BY poly_id, fill, op
            |> SELECT poly_id, st_makepolygon(ring) AS geom, fill, op
           )
    ) AS rp
    |> ORDER BY rp.poly_id
    |> SELECT rp.poly_id, rp.geom, rp.fill, rp.op
);

-- Subtle stage-matched roadside silhouettes + peripheral ground tufts in true 1/z perspective.
CREATE TABLE scene_props (
    x FLOAT64,
    y FLOAT64,
    w FLOAT64,
    h FLOAT64,
    fill STRING,
    op FLOAT64,
    z_ord FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM (
        FROM UNNEST([0, 1, 2, 3, 4, 5]) AS i
        |> CROSS JOIN UNNEST([-1.0, 1.0]) AS side
        |> EXTEND
            (CAST(i AS FLOAT64) / 6.0) - (road.dist / 155.0 - floor(road.dist / 155.0)) AS u,
        |> EXTEND u - floor(u) AS z
        |> EXTEND (1.0 - z) / (1.0 + z * 5.5) AS e
        |> WHERE e > 0.015
        |> EXTEND
            240.0 + road.curve * pow(1.0 - e, 2.0) * 112.0 - player.x * e * 28.0 AS rcx,
            22.0 + e * 190.0 AS rhw,
            horizon_y + e * (field_height - horizon_y) AS sy,
            4.0 + e * 18.0 AS pw,
            10.0 + e * 44.0 AS ph,
        |> SELECT
            rcx + side * (rhw + 18.0 + e * 56.0) - pw / 2.0 AS x,
            sy - ph AS y,
            pw AS w,
            ph AS h,
            pal.prop_fill AS fill,
            least(e * 4.5, 0.78) AS op,
            z AS z_ord,
        |> UNION ALL (
            FROM UNNEST([0, 1, 2, 3, 4, 5]) AS i
            |> CROSS JOIN UNNEST([-1.0, 1.0]) AS side
            |> EXTEND
                (CAST(i AS FLOAT64) / 6.0 + 0.08)
                    - (road.dist / 115.0 - floor(road.dist / 115.0)) AS u,
            |> EXTEND u - floor(u) AS z
            |> EXTEND (1.0 - z) / (1.0 + z * 5.5) AS e
            |> WHERE e > 0.02
            |> EXTEND
                240.0 + road.curve * pow(1.0 - e, 2.0) * 112.0 - player.x * e * 28.0 AS rcx,
                22.0 + e * 190.0 AS rhw,
                horizon_y + e * (field_height - horizon_y) AS sy,
                3.0 + e * 12.0 AS tw,
                1.5 + e * 5.0 AS th,
            |> SELECT
                rcx + side * (rhw + 36.0 + e * 115.0) - tw / 2.0 AS x,
                sy - th AS y,
                tw AS w,
                th AS h,
                pal.prop_hi AS fill,
                least(e * 3.5, 0.38) AS op,
                z AS z_ord,
           )
    ) AS pr
    |> ORDER BY pr.z_ord DESC
    |> SELECT pr.x, pr.y, pr.w, pr.h, pr.fill, pr.op, pr.z_ord
);

-- Depth-sorted traffic cars + player sports car + particles + nitro bar + overlay card.
CREATE TABLE scene_entities (
    x FLOAT64,
    y FLOAT64,
    w FLOAT64,
    h FLOAT64,
    fill STRING,
    hi STRING,
    op FLOAT64,
    hi_op FLOAT64,
    z_ord FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM (
        FROM traffic AS c
        |> WHERE c.z > 0.02 AND c.z <= 1.0
        |> EXTEND
            (1.0 - c.z) / (1.0 + c.z * 5.5) AS e,
            if(c.kind = 'truck', 58.0, 44.0) AS bw,
            if(c.kind = 'truck', 44.0, 26.0) AS bh,
        |> EXTEND
            240.0 + road.curve * pow(1.0 - e, 2.0) * 112.0 - player.x * e * 28.0 AS road_cx,
            22.0 + e * 190.0 AS road_hw,
            horizon_y + e * (field_height - horizon_y) AS sy,
            0.18 + e * 0.92 AS sc,
        |> EXTEND
            road_cx + c.lane_x * road_hw * 0.72 AS sx,
            bw * sc AS w,
            bh * sc AS h,
            least(e * 6.0, 1.0) AS op,
        |> SELECT
            sx - w / 2.0 AS x,
            sy - h AS y,
            w AS w,
            h AS h,
            c.fill AS fill,
            c.hi AS hi,
            op AS op,
            op * 0.55 AS hi_op,
            c.z AS z_ord,
        |> UNION ALL (
            FROM one_row
            |> EXTEND
                sin(clock * 48.0) * 0.65 * (player.speed / max_speed) AS vib,
                if(
                    player.safe_t > 0.0 AND mod(CAST(floor(clock * 14.0) AS INT64), 2) = 0,
                    0.52,
                    1.0,
                ) AS op,
            |> SELECT
                240.0 + player.x * 165.0 - 27.0 AS x,
                player_y - 12.0 + vib AS y,
                54.0 AS w,
                20.0 AS h,
                if(game.hit_flash > 0.0, '#fef08a', '#ef4444') AS fill,
                '#fecaca' AS hi,
                op AS op,
                op * 0.55 AS hi_op,
                0.02 AS z_ord,
           )
        |> UNION ALL (
            FROM one_row
            |> EXTEND sin(clock * 48.0) * 0.65 * (player.speed / max_speed) AS vib
            |> SELECT
                240.0 + player.x * 165.0 - 17.0 + player.steer * 3.0 AS x,
                player_y - 21.0 + vib AS y,
                34.0 AS w,
                12.0 AS h,
                '#1e293b' AS fill,
                '#94a3b8' AS hi,
                1.0 AS op,
                0.55 AS hi_op,
                0.015 AS z_ord,
           )
        |> UNION ALL (
            FROM UNNEST([-21.0, 9.0]) AS tx
            |> EXTEND sin(clock * 48.0) * 0.65 * (player.speed / max_speed) AS vib
            |> SELECT
                240.0 + player.x * 165.0 + tx AS x,
                player_y - 7.0 + vib AS y,
                12.0 AS w,
                6.0 AS h,
                '#fde047' AS fill,
                '#fef9c3' AS hi,
                1.0 AS op,
                0.55 AS hi_op,
                0.012 AS z_ord,
           )
        |> UNION ALL (
            FROM particles AS pt
            |> EXTEND greatest(1.0 - pt.age / pt.max_age, 0.0) AS op
            |> SELECT
                pt.x - pt.size / 2.0 AS x,
                pt.y - pt.size / 2.0 AS y,
                pt.size AS w,
                pt.size AS h,
                pt.fill AS fill,
                '#ffffff' AS hi,
                op AS op,
                op * 0.55 AS hi_op,
                0.01 AS z_ord,
           )
        |> UNION ALL (
            -- Visible approaching Checkpoint / Checkered Finish Arch straddling the road in 1/z perspective
            FROM one_row
            |> EXTEND (game.next_goal - road.dist) / 520.0 AS z_arch
            |> WHERE game.phase = 'playing' AND z_arch > 0.015 AND z_arch <= 1.0
            |> EXTEND (1.0 - z_arch) / (1.0 + z_arch * 5.5) AS e
            |> EXTEND
                240.0 + road.curve * pow(1.0 - e, 2.0) * 112.0 - player.x * e * 28.0 AS rcx,
                (22.0 + e * 190.0)
                    * (1.0 + greatest((player.speed - 130.0) / 220.0, 0.0) * 0.08) AS rhw,
                horizon_y + e * (field_height - horizon_y) AS sy,
                (16.0 + e * 76.0) AS arch_h,
                (3.0 + e * 9.0) AS post_w,
                (6.0 + e * 20.0) AS bar_h,
            |> CROSS JOIN UNNEST([0, 1, 2]) AS piece
            |> SELECT
                CASE piece
                    WHEN 0 THEN rcx - rhw - post_w
                    WHEN 1 THEN rcx + rhw
                    ELSE rcx - rhw - post_w
                END AS x,
                if(piece < 2, sy - arch_h, sy - arch_h - bar_h + 2.0) AS y,
                if(piece < 2, post_w, (rhw + post_w) * 2.0) AS w,
                if(piece < 2, arch_h, bar_h) AS h,
                if(
                    piece < 2,
                    '#cbd5e1',
                    if(game.stage >= total_stages, '#facc15', '#0ea5e9'),
                ) AS fill,
                if(game.stage >= total_stages, '#fef9c3', '#bae6fd') AS hi,
                least(e * 5.0, 0.96) AS op,
                if(piece < 2, 0.0, least(e * 5.0, 0.96) * 0.65) AS hi_op,
                z_arch AS z_ord,
           )
        |> UNION ALL (
            -- Top 4-Stage Rally progress bar (sits cleanly below the top telemetry strip)
            FROM one_row
            |> SELECT
                0.0 AS x,
                50.0 AS y,
                480.0 AS w,
                4.0 AS h,
                '#0f172a' AS fill,
                '#334155' AS hi,
                0.92 AS op,
                0.0 AS hi_op,
                0.004 AS z_ord,
           )
        |> UNION ALL (
            FROM one_row
            |> SELECT
                0.0 AS x,
                50.0 AS y,
                greatest(
                    least(road.dist / (stage_len * CAST(total_stages AS FLOAT64)), 1.0) * 480.0,
                    2.0,
                ) AS w,
                4.0 AS h,
                if(game.stage >= total_stages, '#facc15', '#38bdf8') AS fill,
                '#ffffff' AS hi,
                1.0 AS op,
                0.0 AS hi_op,
                0.002 AS z_ord,
           )
        |> UNION ALL (
            FROM one_row
            |> SELECT
                348.0 AS x,
                486.0 AS y,
                116.0 AS w,
                14.0 AS h,
                '#0f172a' AS fill,
                '#334155' AS hi,
                0.95 AS op,
                0.0 AS hi_op,
                0.005 AS z_ord,
           )
        |> UNION ALL (
            FROM one_row
            |> SELECT
                350.0 AS x,
                488.0 AS y,
                greatest(player.nitro * 112.0, 1.0) AS w,
                10.0 AS h,
                if(
                    player.boost_t > 0.0,
                    '#38bdf8',
                    if(player.nitro >= 0.45, '#4ade80', '#facc15'),
                ) AS fill,
                '#ffffff' AS hi,
                1.0 AS op,
                0.0 AS hi_op,
                0.001 AS z_ord,
           )
        |> UNION ALL (
            FROM one_row
            |> WHERE game.phase != 'playing'
            |> SELECT
                112.0 AS x,
                196.0 AS y,
                256.0 AS w,
                126.0 AS h,
                '#0f172a' AS fill,
                '#1e293b' AS hi,
                0.94 AS op,
                0.0 AS hi_op,
                -1.0 AS z_ord,
           )
    ) AS m
    |> ORDER BY m.z_ord DESC
    |> SELECT m.x, m.y, m.w, m.h, m.fill, m.hi, m.op, m.hi_op, m.z_ord
);

-- Dynamic HUD telemetry, floating callouts, and overlay text.
CREATE TABLE hud_rows (
    align STRING,
    label STRING,
    x FLOAT64,
    y FLOAT64,
    size FLOAT64,
    fill STRING,
    op FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM UNNEST(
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
                concat(CAST(game.stage AS STRING), '/4 · ', pal.name),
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
                'left',
                if(
                    game.phase = 'playing' AND game.streak >= 2,
                    concat('STREAK ×', CAST(game.streak AS STRING)),
                    '',
                ),
                18.0,
                497.0,
                11.0,
                '#facc15',
                1.0,
            ),
            STRUCT(
                'center',
                CASE game.phase
                    WHEN 'ready' THEN 'TURBO'
                    WHEN 'paused' THEN 'PAUSED'
                    WHEN 'won' THEN 'FINISH!'
                    WHEN 'over' THEN 'TIME UP'
                    ELSE ''
                END,
                240.0,
                236.0,
                24.0,
                CASE game.phase
                    WHEN 'won' THEN '#4ade80'
                    WHEN 'over' THEN '#f87171'
                    WHEN 'paused' THEN '#facc15'
                    ELSE '#38bdf8'
                END,
                1.0,
            ),
            STRUCT(
                'center',
                CASE game.phase
                    WHEN 'ready' THEN '4-Stage Rally · Beat the Clock'
                    WHEN 'paused' THEN 'Press P to resume'
                    WHEN 'won' THEN concat(
                        'Score ',
                        CAST(game.score AS STRING),
                        '  ·  +',
                        CAST(CAST(ceil(game.time_left) AS INT64) AS STRING),
                        's left',
                    )
                    WHEN 'over' THEN concat(
                        'Score ',
                        CAST(game.score AS STRING),
                        '  ·  Stage ',
                        CAST(game.stage AS STRING),
                        '/4',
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
                    WHEN 'won' THEN 'Press Space, Enter, or R to race again'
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
);

-- ============================================================================
-- 6. Pure Focusable View (MVI — Flat Table Bindings for Locked 120 fps)
-- ============================================================================

CREATE COMPONENT stage(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    horizon_y FLOAT64 NOT AGGREGATE,
    sun_x FLOAT64 NOT AGGREGATE,
    pal STRUCT<name STRING, sky_top STRING, sky_mid STRING, sky_bot STRING, sun STRING, mtn STRING, grass STRING, road STRING, edge STRING, lane STRING, prop_fill STRING, prop_hi STRING> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM static_bg AS bg
    |> CROSS JOIN (
        FROM one_row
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
                x => sun_x,
                y => 116.0,
                width => 88.0,
                height => 88.0,
                corner_radius => 44.0,
                fill => value(pal.sun),
                opacity => 0.90,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => 0,
                y => horizon_y,
                width => field_width,
                height => field_height - horizon_y,
                fill => value(pal.grass),
                interactive => FALSE,
            ),
           ) AS sky_marks
       )
    |> CROSS JOIN (
        FROM road_polys AS rp
        |> AGGREGATE mark_canvas_shape(
            geometry => rp.geom,
            fill => value(rp.fill),
            opacity => value(rp.op),
            stroke_width => 0.0,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS road_marks
       )
    |> CROSS JOIN (
        FROM scene_props AS pr
        |> AGGREGATE mark_canvas_rect(
            x => pr.x,
            y => pr.y,
            width => pr.w,
            height => pr.h,
            corner_radius => 4.0,
            fill => value(pr.fill),
            opacity => value(pr.op),
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS prop_marks
       )
    |> CROSS JOIN (
        FROM scene_entities AS m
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
                opacity => value(m.hi_op),
                interactive => FALSE,
            ),
           ) AS entity_marks
       )
    |> CROSS JOIN (
        FROM hud_rows AS t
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
        road_marks,
        prop_marks,
        entity_marks,
        bg.hud_chrome,
        bg.hud_labels,
        hud_text,
        width => 624,
        height => 676,
       ) AS chart;
END;

FROM one_row
|> SELECT stage(field_width, field_height, horizon_y, sun_x, pal) AS chart;
