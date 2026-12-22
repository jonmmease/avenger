-- Hop: a 3-level precision platformer with slopes, one-way planks, moving lifts, spring pads,
-- and patrolling spinning saws.
--
-- Controls: Left/Right (or A/D) to run, Space/Up (or W) to jump (tap for a short hop, hold for
-- a full jump, with coyote time and jump buffering), R to restart the current level, and Enter
-- for a new run after finishing all 3 levels. Click the canvas to give it keyboard focus.
--
-- Collect every gold coin on a level to unlock the orange flag. Touching thorns, a saw, or
-- falling off the bottom respawns you at the start of the current level.
--
-- Architecture (MVI + ECS):
--   1. Declarations: constants, persistent model state, and ephemeral frame signals
--   2. Static world components (`levels`, `level_pieces`, `level_surfaces`, `level_coins`,
--      `level_lifts`, `level_saws`, `shapes`) & collision helpers
--   3. Intents (`inputs` keyboard event stream)
--   4. Model reducer (clock, controls fold, level transitions, timer & game state)
--   5. ECS systems (`lifts`, `saws`, `runner`, `coins`)
--   6. Pure focusable view component (`stage`)

-- ============================================================================
-- 1. Declarations (Constants, Persistent Model State, Ephemeral Frame Signals)
-- ============================================================================

-- Field dimensions and runner hitbox.
DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE half_width FLOAT64 DEFAULT 5.0;
DECLARE tall FLOAT64 DEFAULT 14.0;

-- Movement, Celeste-style jump forgiveness, and bounce physics.
DECLARE run_speed FLOAT64 DEFAULT 118.0;
DECLARE ground_push FLOAT64 DEFAULT 950.0;
DECLARE air_push FLOAT64 DEFAULT 520.0;
DECLARE gravity FLOAT64 DEFAULT 700.0;
DECLARE cut_gravity FLOAT64 DEFAULT 1550.0;
DECLARE jump_speed FLOAT64 DEFAULT 300.0;
DECLARE spring_speed FLOAT64 DEFAULT 400.0;
DECLARE fall_speed FLOAT64 DEFAULT 420.0;
DECLARE step_up FLOAT64 DEFAULT 4.0;
DECLARE coyote_time FLOAT64 DEFAULT 0.10;
DECLARE buffer_time FLOAT64 DEFAULT 0.12;
DECLARE total_levels INT64 DEFAULT 3;
DECLARE clear_pause FLOAT64 DEFAULT 1.2;

-- Persistent model state (carried across frames).
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE clock FLOAT64 DEFAULT 0.0;
DECLARE controls STRUCT<run_left BOOL, run_right BOOL, jump_held BOOL, jump_pressed BOOL, reset_level BOOL, restart BOOL> DEFAULT (
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    FALSE,
);
DECLARE game STRUCT<phase STRING, level INT64, falls INT64, timer FLOAT64, best_time FLOAT64, rest FLOAT64> DEFAULT (
    'playing',
    1,
    0,
    0.0,
    NULL,
    0.0,
);

-- Ephemeral per-frame signals.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE restart_run BOOL DEFAULT FALSE;
DECLARE load_level BOOL DEFAULT FALSE;
DECLARE next_level INT64 DEFAULT 1;

-- ============================================================================
-- 2. Static World Components (ECS) & Collision Helpers
-- ============================================================================

-- Runner hitbox with bottom-center at `(x, y)`.
CREATE FUNCTION body(
    x FLOAT64,
    y FLOAT64,
    half_width FLOAT64,
    tall FLOAT64,
) RETURNS GEOMETRY AS (st_makeenvelope(x - half_width, y - tall, x + half_width, y));

-- Highest surface y inside column `[west, east]` from `top` downward.
CREATE FUNCTION floor_under(
    ground GEOMETRY,
    west FLOAT64,
    east FLOAT64,
    top FLOAT64,
) RETURNS FLOAT64 AS (st_ymin(st_intersection(st_makeenvelope(west, top, east, 1000.0), ground)));

-- Reusable ECS table-function system: evaluate sinusoidal patrol motion & frame displacement
-- for any entity table with `(x0, y0, dx, dy, rate, phase)` components (shared by lifts & saws).
CREATE TABLE FUNCTION step_patrol(
    src ANY TABLE,
    x0 COLUMN<FLOAT64> OF src,
    y0 COLUMN<FLOAT64> OF src,
    dx COLUMN<FLOAT64> OF src,
    dy COLUMN<FLOAT64> OF src,
    rate COLUMN<FLOAT64> OF src,
    phase COLUMN<FLOAT64> OF src,
    t FLOAT64,
    step FLOAT64,
) AS (
    FROM src
    |> EXTEND sin(t * rate + phase) AS _cur, sin((t - step) * rate + phase) AS _prev
    |> EXTEND
        x0 + dx * _cur AS x,
        y0 + dy * _cur AS y,
        dx * (_cur - _prev) AS move_x,
        dy * (_cur - _prev) AS move_y,
    |> DROP _cur, _prev, COLUMN(x0), COLUMN(y0), COLUMN(dx), COLUMN(dy), COLUMN(rate), COLUMN(phase)
);

-- Reusable origin-centered coin, sawblade, and flag templates (zero per-frame ST_Buffer).
CREATE TABLE shapes (coin GEOMETRY, saw GEOMETRY, saw_hub GEOMETRY, flag GEOMETRY) AS (
    FROM one_row
    |> SELECT
        st_buffer(st_point(0.0, 0.0), 4.2, 4) AS coin,
        st_geomfromtext(
            'POLYGON ((0 -8, 2 -3.5, 5.7 -5.7, 3.5 -2, 8 0, 3.5 2, 5.7 5.7, 2 3.5, 0 8, -2 3.5, -5.7 5.7, -3.5 2, -8 0, -3.5 -2, -5.7 -5.7, -2 -3.5, 0 -8))',
        ) AS saw,
        st_buffer(st_point(0.0, 0.0), 2.4, 4) AS saw_hub,
        st_geomfromtext('POLYGON ((1 -22, 14 -17, 1 -12, 1 -22))') AS flag,
);

-- Level metadata: name, spawn point, and flag base position.
CREATE TABLE levels (
    level INT64,
    name STRING,
    start_x FLOAT64,
    start_y FLOAT64,
    flag_x FLOAT64,
    flag_y FLOAT64,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                1 AS level,
                'Foothills' AS name,
                30.0 AS start_x,
                240.0 AS start_y,
                462.0 AS flag_x,
                114.0 AS flag_y,
            ),
            STRUCT(2, 'The Ascent', 28.0, 240.0, 30.0, 82.0),
            STRUCT(3, 'Saw Canyon', 26.0, 240.0, 456.0, 78.0),
        ],
    ) AS l
    |> SELECT l.level, l.name, l.start_x, l.start_y, l.flag_x, l.flag_y
);

-- Static terrain pieces per level: 'rock' (solid), 'plank' (one-way), 'spring' (bounce pad),
-- and 'thorn' (hazard).
CREATE TABLE level_pieces (level INT64, kind STRING, shape GEOMETRY) AS (
    FROM UNNEST(
        [
            -- Level 1: Foothills
            STRUCT(
                1 AS level,
                'rock' AS kind,
                'POLYGON ((0 240, 148 240, 148 270, 0 270, 0 240))' AS wkt,
            ),
            STRUCT(1, 'rock', 'POLYGON ((190 240, 480 240, 480 270, 190 270, 190 240))'),
            STRUCT(1, 'rock', 'POLYGON ((224 240, 280 212, 320 212, 320 240, 224 240))'),
            STRUCT(1, 'rock', 'POLYGON ((384 212, 408 212, 408 240, 384 240, 384 212))'),
            STRUCT(1, 'rock', 'POLYGON ((424 192, 480 192, 480 200, 424 200, 424 192))'),
            STRUCT(1, 'rock', 'POLYGON ((392 114, 480 114, 480 122, 392 122, 392 114))'),
            STRUCT(1, 'plank', 'POLYGON ((44 196, 108 196, 108 200, 44 200, 44 196))'),
            STRUCT(1, 'plank', 'POLYGON ((118 152, 180 152, 180 156, 118 156, 118 152))'),
            STRUCT(
                1,
                'thorn',
                'POLYGON ((336 240, 341 230, 346 240, 351 230, 356 240, 361 230, 366 240, 336 240))',
            ),
            -- Level 2: The Ascent (springs + vertical & horizontal lifts)
            STRUCT(2, 'rock', 'POLYGON ((0 240, 170 240, 170 270, 0 270, 0 240))'),
            STRUCT(2, 'rock', 'POLYGON ((224 240, 480 240, 480 270, 224 270, 224 240))'),
            STRUCT(2, 'rock', 'POLYGON ((220 178, 310 178, 310 186, 220 186, 220 178))'),
            STRUCT(2, 'plank', 'POLYGON ((376 148, 480 148, 480 152, 376 152, 376 148))'),
            STRUCT(2, 'rock', 'POLYGON ((0 82, 84 82, 84 90, 0 90, 0 82))'),
            STRUCT(2, 'plank', 'POLYGON ((104 178, 172 178, 172 182, 104 182, 104 178))'),
            STRUCT(2, 'plank', 'POLYGON ((216 116, 304 116, 304 120, 216 120, 216 116))'),
            STRUCT(2, 'spring', 'POLYGON ((424 235, 454 235, 454 240, 424 240, 424 235))'),
            STRUCT(2, 'spring', 'POLYGON ((124 173, 154 173, 154 178, 124 178, 124 173))'),
            STRUCT(
                2,
                'thorn',
                'POLYGON ((258 240, 263 230, 268 240, 273 230, 278 240, 283 230, 288 240, 293 230, 298 240, 258 240))',
            ),
            -- Level 3: Saw Canyon (slopes, twin springs, synced lifts, 3 saws)
            STRUCT(3, 'rock', 'POLYGON ((0 240, 86 240, 86 270, 0 270, 0 240))'),
            STRUCT(
                3,
                'rock',
                'POLYGON ((128 240, 190 210, 255 210, 315 240, 315 270, 128 270, 128 240))',
            ),
            STRUCT(3, 'rock', 'POLYGON ((376 236, 480 236, 480 270, 376 270, 376 236))'),
            STRUCT(3, 'rock', 'POLYGON ((344 146, 420 146, 420 154, 344 154, 344 146))'),
            STRUCT(3, 'rock', 'POLYGON ((408 78, 480 78, 480 86, 408 86, 408 78))'),
            STRUCT(3, 'plank', 'POLYGON ((44 146, 116 146, 116 150, 44 150, 44 146))'),
            STRUCT(3, 'plank', 'POLYGON ((104 84, 196 84, 196 88, 104 88, 104 84))'),
            STRUCT(3, 'plank', 'POLYGON ((256 88, 326 88, 326 92, 256 92, 256 88))'),
            STRUCT(3, 'spring', 'POLYGON ((424 231, 454 231, 454 236, 424 236, 424 231))'),
            STRUCT(3, 'spring', 'POLYGON ((64 141, 94 141, 94 146, 64 146, 64 141))'),
            STRUCT(
                3,
                'thorn',
                'POLYGON ((208 210, 213 200, 218 210, 223 200, 228 210, 233 200, 238 210, 208 210))',
            ),
        ],
    ) AS p
    |> SELECT p.level, p.kind, st_geomfromtext(p.wkt) AS shape
);

-- Pre-unioned collision geometries per level (computed once at startup).
CREATE TABLE level_surfaces (
    level INT64,
    rock GEOMETRY,
    planks GEOMETRY,
    springs GEOMETRY,
    thorns GEOMETRY,
) AS (
    FROM level_pieces
    |> AGGREGATE
        st_union_agg(if(kind = 'rock', shape, NULL)) AS rock,
        st_union_agg(if(kind = 'plank', shape, NULL)) AS planks,
        st_union_agg(if(kind = 'spring', shape, NULL)) AS springs,
        st_union_agg(if(kind = 'thorn', shape, NULL)) AS thorns,
       GROUP BY level
);

-- Static coin placements per level (all coins must be collected to unlock the flag).
CREATE TABLE level_coins (level INT64, id INT64, x FLOAT64, y FLOAT64) AS (
    FROM UNNEST(
        [
            -- Level 1 (6 coins across upper + lower paths)
            STRUCT(1 AS level, 1 AS id, 76.0 AS x, 184.0 AS y),
            STRUCT(1, 2, 148.0, 140.0),
            STRUCT(1, 3, 298.0, 198.0),
            STRUCT(1, 4, 396.0, 198.0),
            STRUCT(1, 5, 452.0, 178.0),
            STRUCT(1, 6, 264.0, 102.0),
            -- Level 2 (6 coins)
            STRUCT(2, 1, 198.0, 200.0),
            STRUCT(2, 2, 265.0, 164.0),
            STRUCT(2, 3, 440.0, 134.0),
            STRUCT(2, 4, 260.0, 102.0),
            STRUCT(2, 5, 139.0, 142.0),
            STRUCT(2, 6, 150.0, 84.0),
            -- Level 3 (6 coins)
            STRUCT(3, 1, 162.0, 206.0),
            STRUCT(3, 2, 286.0, 206.0),
            STRUCT(3, 3, 439.0, 184.0),
            STRUCT(3, 4, 230.0, 134.0),
            STRUCT(3, 5, 150.0, 70.0),
            STRUCT(3, 6, 291.0, 72.0),
        ],
    ) AS c
    |> SELECT c.level, c.id, c.x, c.y
);

-- Moving lifts per level (horizontal and vertical sinusoidal paths).
CREATE TABLE level_lifts (
    level INT64,
    id INT64,
    x0 FLOAT64,
    y0 FLOAT64,
    width FLOAT64,
    dx FLOAT64,
    dy FLOAT64,
    rate FLOAT64,
    phase FLOAT64,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                1 AS level,
                1 AS id,
                264.0 AS x0,
                118.0 AS y0,
                48.0 AS width,
                68.0 AS dx,
                0.0 AS dy,
                0.9 AS rate,
                0.0 AS phase,
            ),
            STRUCT(2, 1, 330.0, 186.0, 38.0, 0.0, 42.0, 1.2, 0.0),
            STRUCT(2, 2, 145.0, 100.0, 42.0, 42.0, 0.0, 1.1, 1.0),
            STRUCT(3, 1, 208.0, 152.0, 44.0, 84.0, 0.0, 1.0, 0.0),
            STRUCT(3, 2, 349.0, 84.0, 36.0, 17.0, 0.0, 1.3, 1.5),
        ],
    ) AS lf
    |> SELECT lf.level, lf.id, lf.x0, lf.y0, lf.width, lf.dx, lf.dy, lf.rate, lf.phase
);

-- Patrolling spinning saw enemies per level (drawn with a faint guide track).
CREATE TABLE level_saws (
    level INT64,
    id INT64,
    x0 FLOAT64,
    y0 FLOAT64,
    dx FLOAT64,
    dy FLOAT64,
    rate FLOAT64,
    phase FLOAT64,
    radius FLOAT64,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                1 AS level,
                1 AS id,
                330.0 AS x0,
                162.0 AS y0,
                62.0 AS dx,
                0.0 AS dy,
                1.5 AS rate,
                0.0 AS phase,
                7.0 AS radius,
            ),
            STRUCT(2, 1, 265.0, 150.0, 44.0, 0.0, 1.6, 0.0, 7.0),
            STRUCT(2, 2, 334.0, 102.0, 0.0, 26.0, 1.9, 1.2, 7.0),
            STRUCT(3, 1, 223.0, 176.0, 0.0, 18.0, 2.0, 0.0, 7.0),
            STRUCT(3, 2, 226.0, 62.0, 34.0, 0.0, 1.8, 0.8, 7.0),
            STRUCT(3, 3, 382.0, 120.0, 32.0, 0.0, 1.6, 2.0, 7.0),
        ],
    ) AS sw
    |> SELECT sw.level, sw.id, sw.x0, sw.y0, sw.dx, sw.dy, sw.rate, sw.phase, sw.radius
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Lift raw keyboard events (Arrows + WASD + Space + R + Enter) into per-action intents;
-- PARTITION BY action suppresses OS key-repeats (preventing mid-air jump re-triggers) and stray releases.
CREATE EVENT STREAM inputs AS (
    FROM avenger.events
    |> WHERE type IN ('key_press', 'key_release')
    |> EXTEND
        CASE
            WHEN key IN ('ArrowLeft', 'a', 'A') THEN 'left'
            WHEN key IN ('ArrowRight', 'd', 'D') THEN 'right'
            WHEN key IN ('Space', 'ArrowUp', 'w', 'W') THEN 'jump'
            WHEN key IN ('r', 'R') THEN 'reset'
            WHEN key = 'Enter' THEN 'restart'
        END AS action
    |> WHERE action IS NOT NULL
    |> MATCH_RECOGNIZE(
        PARTITION BY action
        MEASURES classifier() AS phase
        ALL ROWS PER MATCH
        PATTERN (press hold* release?)
        DEFINE
            press AS type = 'key_press',
            hold AS type = 'key_press',
            release AS type = 'key_release'
    )
    |> WHERE phase = 'press'
        OR (phase = 'release' AND action IN ('left', 'right', 'jump'))
    |> SELECT action, phase = 'press' AS down
);

-- ============================================================================
-- 4. Model Reducer (Clock, Controls Fold & Level Transitions)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);
SET clock = avenger.previous.clock + dt OPTIONS (every = 'frame');

-- Fold new keyboard intents into held movement/jump state + discrete presses.
SET controls = (
    FROM new_events(inputs)
    |> AGGREGATE
        any_value(down HAVING MAX if(action = 'left', seq, -1)) AS next_left,
        any_value(down HAVING MAX if(action = 'right', seq, -1)) AS next_right,
        any_value(down HAVING MAX if(action = 'jump', seq, -1)) AS next_jump,
        countif(action = 'left') > 0 AS has_left,
        countif(action = 'right') > 0 AS has_right,
        countif(action = 'jump') > 0 AS has_jump,
        countif(action = 'jump' AND down) > 0 AS jump_pressed,
        countif(action = 'reset') > 0 AS reset_level,
        countif(action = 'restart') > 0 AS restart,
    |> EXTEND avenger.previous.controls AS old
    |> SELECT AS STRUCT
        if(has_left, next_left, old.run_left) AS run_left,
        if(has_right, next_right, old.run_right) AS run_right,
        -- Keep jump_held true on a press frame so synthetic same-frame press+release
        -- events (e.g. Space from egui Text input) still execute a full jump, while a
        -- real release on a later frame (ArrowUp, or Space in winit/web) cuts jump height.
        if(jump_pressed, TRUE, if(has_jump, next_jump, old.jump_held)) AS jump_held,
        jump_pressed,
        reset_level,
        restart,
) OPTIONS (every = 'frame');

-- Start a fresh 3-level run on frame 0 or on Enter after beating all levels.
SET restart_run = 0
    = (
        FROM avenger.previous.runner
        |> AGGREGATE count(*)
    )
    OR (avenger.previous.game.phase = 'won' AND controls.restart) OPTIONS (every = 'frame');

-- Advance to the next level after the brief clear pause, or reset the current level on R.
SET load_level = restart_run
    OR (avenger.previous.game.phase = 'playing' AND controls.reset_level)
    OR (avenger.previous.game.phase = 'cleared'
        AND (avenger.previous.game.rest + dt >= clear_pause
            OR controls.jump_pressed
            OR controls.restart)) OPTIONS (every = 'frame');

SET next_level = CASE
    WHEN restart_run THEN 1
    WHEN avenger.previous.game.phase = 'cleared' AND load_level THEN avenger.previous.game.level + 1
    ELSE avenger.previous.game.level
END OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Lifts, Patrolling Saws, Runner Physics, Coins & Game Rules)
-- ============================================================================

-- System 1: Active moving lifts with frame displacement `(move_x, move_y)`.
CREATE TABLE lifts (
    id INT64,
    x FLOAT64,
    y FLOAT64,
    width FLOAT64,
    move_x FLOAT64,
    move_y FLOAT64,
    shape GEOMETRY,
)
OPTIONS (every = 'frame') AS (
    FROM level_lifts
    |> WHERE level = next_level
    |> CALL step_patrol(x0, y0, dx, dy, rate, phase, clock, dt)
    |> SELECT
        id,
        x,
        y,
        width,
        move_x,
        move_y,
        st_makeenvelope(x, y, x + width, y + 4.0) AS shape,
);

-- System 2: Active patrolling saw enemies for the current level.
CREATE TABLE saws (id INT64, x FLOAT64, y FLOAT64, radius FLOAT64, angle FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM level_saws
    |> WHERE level = next_level
    |> CALL step_patrol(x0, y0, dx, dy, rate, phase, clock, dt)
    |> SELECT
        id,
        x,
        y,
        radius,
        clock * 6.5 * if(mod(id, 2) = 0, -1.0, 1.0) AS angle,
);

-- System 3: Runner kinematics — coyote time, jump buffering, variable jump height, slope
-- stepping, one-way planks, horizontal/vertical lifts, spring pads, and instant level respawn.
CREATE TABLE runner (
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    standing BOOL,
    lift_id INT64,
    coyote FLOAT64,
    jump_buf FLOAT64,
    facing FLOAT64,
    sprung BOOL,
    hurt BOOL,
)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.runner AS old
    |> WHERE NOT load_level
    |> JOIN levels AS lv ON lv.level = next_level
    |> JOIN level_surfaces AS surf ON surf.level = next_level
    |> LEFT JOIN lifts AS riding ON riding.id = old.lift_id
    |> EXTEND
        if(
            avenger.previous.game.phase = 'playing',
            run_speed * (if(controls.run_right, 1.0, 0.0) - if(controls.run_left, 1.0, 0.0)),
            0.0,
        ) AS wanted,
        if(old.standing, ground_push, air_push) * dt AS push,
        if(old.standing, coyote_time, greatest(old.coyote - dt, 0.0)) AS next_coyote,
        if(controls.jump_pressed, buffer_time, greatest(old.jump_buf - dt, 0.0)) AS next_buf,
    |> EXTEND old.vx + least(greatest(wanted - old.vx, -push), push) AS run
    |> EXTEND
        old.y + ifnull(riding.move_y, 0.0) AS carried_y,
        least(
            greatest(old.x + run * dt + ifnull(riding.move_x, 0.0), half_width),
            field_width - half_width,
        ) AS aim_x,
    |> EXTEND if(aim_x >= old.x, 1.0, -1.0) AS side
    |> EXTEND st_intersection(
        st_makeenvelope(
            least(old.x, aim_x) + side * half_width,
            carried_y - tall + 1.0,
            greatest(old.x, aim_x) + side * half_width,
            carried_y - step_up,
        ),
        surf.rock,
       ) AS wall
    |> EXTEND if(side > 0, st_xmin(wall), st_xmax(wall)) AS wall_x
    |> EXTEND
        if(aim_x = old.x OR wall_x IS NULL, aim_x, wall_x - side * half_width) AS next_x,
        if(aim_x = old.x OR wall_x IS NULL, run, 0.0) AS next_vx,
    -- Jump execution (with coyote time + jump buffer) and variable jump-height gravity.
    |> EXTEND
        next_buf > 0 AND next_coyote > 0 AND avenger.previous.game.phase = 'playing' AS did_jump,
    |> EXTEND
        CASE
            WHEN did_jump THEN -jump_speed
            WHEN old.vy < -60.0 AND NOT controls.jump_held AND NOT old.sprung THEN least(
                old.vy + cut_gravity * dt,
                fall_speed,
            )
            ELSE least(old.vy + gravity * dt, fall_speed)
        END AS drop,
    |> EXTEND
        carried_y + drop * dt AS aim_y,
        next_x - half_width + 0.5 AS foot_left,
        next_x + half_width - 0.5 AS foot_right,
    -- Check floor heights across solid rock, one-way planks, springs, and moving lifts.
    |> EXTEND
        floor_under(surf.rock, foot_left, foot_right, carried_y - step_up) AS rock_top,
        floor_under(surf.planks, foot_left, foot_right, carried_y - 0.01) AS plank_top,
        floor_under(surf.springs, foot_left, foot_right, carried_y - 6.0) AS spring_top,
    |> LEFT JOIN lifts AS lf ON foot_right >= lf.x
        AND foot_left <= lf.x + lf.width
        AND lf.y >= carried_y - 4.0
    |> AGGREGATE
        any_value(STRUCT(lf.id, lf.y AS top) HAVING MIN lf.y) AS lift_hit,
        any_value(surf.rock) AS rock_geom,
        any_value(surf.thorns) AS thorns_geom,
       GROUP BY
        lv.start_x,
        lv.start_y,
        old.standing,
        old.facing,
        old.sprung,
        wanted,
        carried_y,
        next_x,
        next_vx,
        did_jump,
        drop,
        aim_y,
        foot_left,
        foot_right,
        next_coyote,
        next_buf,
        rock_top,
        plank_top,
        spring_top,
    |> EXTEND
        if(rock_top > carried_y - step_up, rock_top, NULL) AS rock_floor,
        if(plank_top > carried_y - 0.01, plank_top, NULL) AS plank_floor,
        if(spring_top > carried_y - 6.0, spring_top, NULL) AS spring_floor,
        lift_hit.top AS lift_floor,
    |> EXTEND least(
        ifnull(rock_floor, 1e9),
        ifnull(plank_floor, 1e9),
        ifnull(spring_floor, 1e9),
        ifnull(lift_floor, 1e9),
       ) AS ground_y
    |> EXTEND drop >= 0
        AND (aim_y >= ground_y OR (standing AND ground_y - carried_y <= step_up + 2.0)) AS lands
    |> EXTEND lands AND ifnull(spring_floor = ground_y, FALSE) AS hit_spring
    |> EXTEND st_ymax(
        st_intersection(
            st_makeenvelope(foot_left, aim_y - tall, foot_right, carried_y - tall),
            rock_geom,
        ),
       ) AS roof
    |> EXTEND
        CASE
            WHEN hit_spring THEN ground_y - 1.0
            WHEN lands THEN ground_y
            WHEN drop < 0 AND roof IS NOT NULL THEN roof + tall
            ELSE aim_y
        END AS next_y,
        CASE
            WHEN hit_spring THEN -spring_speed
            WHEN lands THEN 0.0
            WHEN drop < 0 AND roof IS NOT NULL THEN 0.0
            ELSE drop
        END AS next_vy,
    -- Check hazards: pit fall, thorns, or patrolling saws (via ST_DWithin).
    |> EXTEND body(next_x, next_y, half_width, tall) AS runner_box
    |> EXTEND
        next_y > field_height + 36.0 OR st_intersects(runner_box, thorns_geom) AS static_hurt,
    |> LEFT JOIN saws AS sw ON st_dwithin(runner_box, st_point(sw.x, sw.y), sw.radius - 1.0)
    |> AGGREGATE
        count(sw.id) > 0 AS saw_hurt,
        any_value(lift_hit.id) AS hit_lift_id,
       GROUP BY
        start_x,
        start_y,
        facing,
        sprung,
        wanted,
        next_x,
        next_vx,
        next_y,
        next_vy,
        lands,
        hit_spring,
        did_jump,
        next_coyote,
        next_buf,
        lift_floor,
        ground_y,
        static_hurt,
    |> EXTEND avenger.previous.game.phase = 'playing' AND (static_hurt OR saw_hurt) AS did_hurt
    |> SELECT
        if(did_hurt, start_x, next_x) AS x,
        if(did_hurt, start_y, next_y) AS y,
        if(did_hurt, 0.0, next_vx) AS vx,
        if(did_hurt, 0.0, next_vy) AS vy,
        did_hurt OR (lands AND NOT hit_spring) AS standing,
        if(
            NOT did_hurt AND lands AND NOT hit_spring AND ifnull(lift_floor = ground_y, FALSE),
            hit_lift_id,
            NULL,
        ) AS lift_id,
        CASE
            WHEN did_hurt OR (lands AND NOT hit_spring) THEN coyote_time
            WHEN did_jump OR hit_spring THEN 0.0
            ELSE next_coyote
        END AS coyote,
        if(did_hurt OR did_jump OR hit_spring, 0.0, next_buf) AS jump_buf,
        CASE
            WHEN did_hurt THEN 1.0
            WHEN wanted > 0 THEN 1.0
            WHEN wanted < 0 THEN -1.0
            ELSE facing
        END AS facing,
        CASE
            WHEN did_hurt OR (lands AND NOT hit_spring) OR did_jump THEN FALSE
            WHEN hit_spring THEN TRUE
            ELSE sprung
        END AS sprung,
        did_hurt AS hurt,
    |> UNION ALL (
        FROM levels AS lv
        |> WHERE load_level AND lv.level = next_level
        |> SELECT
            lv.start_x AS x,
            lv.start_y AS y,
            0.0 AS vx,
            0.0 AS vy,
            TRUE AS standing,
            CAST(NULL AS INT64) AS lift_id,
            coyote_time AS coyote,
            0.0 AS jump_buf,
            1.0 AS facing,
            FALSE AS sprung,
            FALSE AS hurt,
       )
);

-- System 4: Coins for the current level (tested with ST_DWithin — zero per-frame ST_Buffer).
-- Coins stay collected if you respawn on the same level, and reset on R or new level/run.
CREATE TABLE coins (id INT64, x FLOAT64, y FLOAT64, taken BOOL)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.coins AS old
    |> WHERE NOT load_level
    |> CROSS JOIN runner
    |> SELECT
        old.id,
        old.x,
        old.y,
        old.taken
            OR st_dwithin(
                body(runner.x, runner.y, half_width, tall),
                st_point(old.x, old.y),
                4.2,
            ) AS taken,
    |> UNION ALL (
        FROM level_coins AS lc
        |> WHERE load_level AND lc.level = next_level
        |> SELECT lc.id, lc.x, lc.y, FALSE AS taken
       )
);

-- Update persistent game state (phase, level, falls, speedrun timer, best_time, clear rest).
-- Touching the flag clears the level ONLY once all coins on that level have been collected.
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        (
            FROM coins
            |> WHERE NOT taken
            |> AGGREGATE count(*)
        ) AS coins_left,
        (
            FROM runner
            |> JOIN levels AS lv ON lv.level = next_level
            |> WHERE st_intersects(
                body(runner.x, runner.y, half_width, tall),
                st_makeline(st_point(lv.flag_x, lv.flag_y), st_point(lv.flag_x, lv.flag_y - 22.0)),
               )
            |> AGGREGATE count(*)
        )
            > 0 AS at_flag,
        ifnull(
            (
                FROM runner
                |> SELECT hurt
            ),
            FALSE,
        ) AS fell,
    |> EXTEND
        NOT load_level AND old.phase = 'playing' AND coins_left = 0 AND at_flag AS just_cleared,
        if(restart_run, 0.0, old.timer + if(old.phase = 'playing', dt, 0.0)) AS next_timer,
    |> SELECT AS STRUCT
        CASE
            WHEN load_level THEN 'playing'
            WHEN just_cleared AND next_level >= total_levels THEN 'won'
            WHEN just_cleared THEN 'cleared'
            ELSE old.phase
        END AS phase,
        next_level AS level,
        if(restart_run, 0, old.falls + if(fell, 1, 0)) AS falls,
        next_timer AS timer,
        if(
            just_cleared AND next_level >= total_levels,
            if(old.best_time IS NULL, next_timer, least(old.best_time, next_timer)),
            old.best_time,
        ) AS best_time,
        CASE
            WHEN load_level THEN 0.0
            WHEN old.phase = 'cleared' OR just_cleared THEN old.rest + dt
            ELSE 0.0
        END AS rest,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 6. Pure View (MVI)
-- ============================================================================

CREATE COMPONENT stage(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    half_width FLOAT64 NOT AGGREGATE,
    tall FLOAT64 NOT AGGREGATE,
    total_levels INT64 NOT AGGREGATE,
    game STRUCT<phase STRING, level INT64, falls INT64, timer FLOAT64, best_time FLOAT64, rest FLOAT64> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM (
        FROM one_row
        |> AGGREGATE mark_canvas_rect(
            x => 0,
            y => 0,
            width => field_width,
            height => field_height,
            fill => '#14213d',
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS sky
    ) CROSS JOIN (
        -- Faint patrol guide rails behind moving saws so their paths are always readable.
        FROM level_saws AS sw
        |> WHERE sw.level = game.level
        |> AGGREGATE mark_canvas_shape(
            geometry => st_makeline(
                st_point(sw.x0 - sw.dx, sw.y0 - sw.dy),
                st_point(sw.x0 + sw.dx, sw.y0 + sw.dy),
            ),
            stroke => '#475569',
            stroke_width => 1.0,
            opacity => 0.45,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS saw_tracks
    ) CROSS JOIN (
        -- Static terrain pieces + dynamic moving lifts + flag pole.
        FROM level_pieces AS p
        |> WHERE p.level = game.level
        |> SELECT p.kind, p.shape
        |> UNION ALL (
            FROM lifts
            |> SELECT 'lift' AS kind, shape
           )
        |> UNION ALL (
            FROM levels AS lv
            |> WHERE lv.level = game.level
            |> SELECT
                'pole' AS kind,
                st_makeenvelope(
                    lv.flag_x - 1.0,
                    lv.flag_y - 22.0,
                    lv.flag_x + 1.0,
                    lv.flag_y,
                ) AS shape,
           )
        |> EXTEND CASE kind
            WHEN 'rock' THEN '#3d5a80'
            WHEN 'plank' THEN '#c9a227'
            WHEN 'spring' THEN '#e879f9'
            WHEN 'lift' THEN '#2ec4b6'
            WHEN 'thorn' THEN '#e63946'
            ELSE '#e0e1dd'
           END AS color
        |> AGGREGATE mark_canvas_shape(
            geometry => shape,
            fill => value(color),
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS ground
    ) CROSS JOIN (
        -- Flag banner: dim/locked while coins remain, bright orange once all coins are collected.
        FROM levels AS lv
        |> WHERE lv.level = game.level
        |> CROSS JOIN shapes
        |> CROSS JOIN (
            FROM coins
            |> AGGREGATE countif(NOT taken) = 0 AS unlocked
           )
        |> AGGREGATE mark_canvas_shape(
            geometry => st_translate(shapes.flag, lv.flag_x, lv.flag_y),
            fill => value(if(unlocked, '#f77f00', '#64748b')),
            stroke => value(if(unlocked, '#fef08a', '#94a3b8')),
            stroke_width => 1.0,
            opacity => value(if(unlocked, 1.0, 0.4)),
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS banner
    ) CROSS JOIN (
        -- Remaining coins (translated precomputed template — zero per-frame ST_Buffer).
        FROM coins
        |> WHERE NOT taken
        |> CROSS JOIN shapes
        |> AGGREGATE mark_canvas_shape(
            geometry => st_translate(shapes.coin, x, y),
            fill => '#ffd60a',
            stroke => '#fff3b0',
            stroke_width => 1.0,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS gold
    ) CROSS JOIN (
        -- Spinning red saw enemies (single-pass ST_Affine).
        FROM saws
        |> CROSS JOIN shapes
        |> CROSS JOIN UNNEST(['blade', 'hub']) AS part
        |> AGGREGATE mark_canvas_shape(
            geometry => if(
                part = 'blade',
                st_affine(
                    shapes.saw,
                    cos(angle),
                    -sin(angle),
                    sin(angle),
                    cos(angle),
                    x,
                    y,
                ),
                st_translate(shapes.saw_hub, x, y),
            ),
            fill => value(if(part = 'blade', '#ef4444', '#1e293b')),
            stroke => value(if(part = 'blade', '#fecaca', '#f8fafc')),
            stroke_width => 0.8,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS enemies
    ) CROSS JOIN (
        -- Runner character.
        FROM runner
        |> CROSS JOIN UNNEST(['body', 'eye']) AS part
        |> AGGREGATE mark_canvas_shape(
            geometry => if(
                part = 'body',
                body(x, y, half_width, tall),
                st_makeenvelope(
                    x + facing * 2.0 - 1.2,
                    y - tall + 3.0,
                    x + facing * 2.0 + 1.2,
                    y - tall + 6.0,
                ),
            ),
            fill => value(if(part = 'body', '#f1faee', '#14213d')),
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS hero
    ) CROSS JOIN (
        -- HUD & level/victory overlays.
        FROM coins
        |> AGGREGATE count(*) AS all_coins, countif(taken) AS have
        |> JOIN levels AS lv ON lv.level = game.level
        |> CROSS JOIN UNNEST(
            [
                STRUCT(
                    'left' AS align,
                    concat(
                        'Level ',
                        CAST(game.level AS STRING),
                        '/',
                        CAST(total_levels AS STRING),
                        ' · ',
                        lv.name,
                        '   ·   Coins ',
                        CAST(have AS STRING),
                        '/',
                        CAST(all_coins AS STRING),
                    ) AS label,
                    10.0 AS x,
                    14.0 AS y,
                    11.0 AS size,
                    if(have = all_coins, '#fde047', '#f4f1ff') AS fill,
                ),
                STRUCT(
                    'right',
                    concat(
                        CAST(round(game.timer, 1) AS STRING),
                        's   ·   Falls ',
                        CAST(game.falls AS STRING),
                    ),
                    field_width - 10.0,
                    14.0,
                    11.0,
                    '#f4f1ff',
                ),
                STRUCT(
                    'center',
                    CASE
                        WHEN game.phase != 'playing' THEN ''
                        WHEN have = all_coins THEN 'Flag unlocked!'
                        ELSE 'Collect all coins to unlock the flag'
                    END,
                    field_width / 2.0,
                    28.0,
                    9.5,
                    if(have = all_coins, '#fb923c', '#94a3b8'),
                ),
                STRUCT(
                    'center',
                    CASE game.phase
                        WHEN 'cleared' THEN concat(
                            'Level ',
                            CAST(game.level AS STRING),
                            ' cleared!',
                        )
                        WHEN 'won' THEN 'Course complete!'
                        ELSE ''
                    END,
                    field_width / 2.0,
                    108.0,
                    22.0,
                    '#ffffff',
                ),
                STRUCT(
                    'center',
                    CASE game.phase
                        WHEN 'cleared' THEN 'Next level...'
                        WHEN 'won' THEN concat(
                            'Time ',
                            CAST(round(game.timer, 1) AS STRING),
                            's  ·  Falls ',
                            CAST(game.falls AS STRING),
                            if(
                                game.best_time IS NOT NULL,
                                concat('  ·  Best ', CAST(round(game.best_time, 1) AS STRING), 's'),
                                '',
                            ),
                            '  ·  Press Enter to play again',
                        )
                        ELSE ''
                    END,
                    field_width / 2.0,
                    132.0,
                    10.0,
                    '#e0e1dd',
                ),
            ],
           ) AS line
        |> AGGREGATE layer(
            mark_canvas_text(
                x => line.x,
                y => line.y,
                text => if(line.align = 'left', line.label, NULL),
                size => value(line.size),
                fill => value(line.fill),
                align => 'left',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_text(
                x => line.x,
                y => line.y,
                text => if(line.align = 'center', line.label, NULL),
                size => value(line.size),
                fill => value(line.fill),
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => line.x,
                y => line.y,
                text => if(line.align = 'right', line.label, NULL),
                size => value(line.size),
                fill => value(line.fill),
                align => 'right',
                interactive => FALSE,
            ),
           ) AS words
    )
    |> SELECT layer(
        sky,
        saw_tracks,
        ground,
        banner,
        gold,
        enemies,
        hero,
        words,
        width => 960,
        height => 540,
       ) AS chart;
END;

FROM one_row
|> SELECT stage(
    field_width,
    field_height,
    half_width,
    tall,
    total_levels,
    game,
    id => 'field',
   ) AS chart
