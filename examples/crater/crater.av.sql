-- Crater: an Angry Birds-style destructible-terrain artillery game.
-- Press and drag back anywhere on the field to stretch the slingshot, then release to launch
-- the loaded rock. Rocks come in three sizes (Small, Medium, Heavy) with uniform 2D disk mass
-- (`mass ∝ r²`): for a given pullback energy, launch speed scales as `1 / r` while crater blast
-- radius scales up with rock size.
--
-- Blasts carve craters out of the hills (`ST_Difference`) and cut overhangs loose so detached
-- chunks fall under gravity (`ST_Dump` + `ST_Union_Agg`). Targets sit both on the hills
-- (crates, +100) and buried underground (glowing cores, +150) — aim successive shots to burrow
-- tunnels or collapse dirt above buried cores. Clear all targets before running out of rocks to
-- earn a spare-rock bonus (+100 each) and advance; run out with targets left and click to retry.
--
-- Architecture (MVI + ECS):
--   1. Declarations: constants, persistent model state, and ephemeral frame signals
--   2. Static world components (`rock_types`, `shapes`, `perch`) & helper functions
--   3. Intents (`drags` event stream via MATCH_RECOGNIZE)
--   4. Model reducer (clock, drag fold, launch trigger with `1/r` disk-mass speed)
--   5. ECS systems (`hits`, `carved`, `chunks`, `ground`, `targets`, `ammo`, `shells`, `flashes`)
--   6. Pure view (sky, hills, targets, perch, queued rocks, slingshot + arc, shells, HUD)

-- ============================================================================
-- 1. Declarations (Constants, Persistent Model State, Ephemeral Frame Signals)
-- ============================================================================

-- Field dimensions, gravity, and slingshot pivot.
DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE gravity FLOAT64 DEFAULT 360.0;
DECLARE pivot_x FLOAT64 DEFAULT 62.0;
DECLARE pivot_y FLOAT64 DEFAULT 134.0;

-- Slingshot launch tuning: reference speed per unit of pull for a Medium rock (`ref_radius`),
-- max/min pull, and max rocks in flight. For equal spring energy and uniform disk mass
-- (`m ∝ r²`), launch speed scales as `ref_radius / r`.
DECLARE ref_radius FLOAT64 DEFAULT 3.6;
DECLARE power FLOAT64 DEFAULT 9.8;
DECLARE most_pull FLOAT64 DEFAULT 50.0;
DECLARE least_pull FLOAT64 DEFAULT 6.0;
DECLARE most_shells INT64 DEFAULT 4;

-- Crater kinetic-energy scaling (`blast_radius = clamp(blast_scale * r * v_impact, 7, 38)` so
-- crater area `∝ R²` is proportional to impact kinetic energy `∝ r² v²`), debris cutoff, flash
-- duration, and pause before advancing after clearing a field.
DECLARE blast_scale FLOAT64 DEFAULT 0.0165;
DECLARE min_chunk_area FLOAT64 DEFAULT 8.0;
DECLARE flash_life FLOAT64 DEFAULT 0.35;
DECLARE rest_time FLOAT64 DEFAULT 1.6;

-- Persistent model state (carried across frames).
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE drag STRUCT<pressed BOOL, released BOOL, from_x FLOAT64, from_y FLOAT64, x FLOAT64, y FLOAT64> DEFAULT (
    FALSE,
    FALSE,
    0.0,
    0.0,
    0.0,
    0.0,
);
DECLARE game STRUCT<phase STRING, field INT64, score INT64, rest FLOAT64, bonus INT64> DEFAULT (
    'playing',
    0,
    0,
    0.0,
    0,
);

-- Ephemeral per-frame signals derived from previous state and new intents.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE restart BOOL DEFAULT FALSE;
DECLARE new_field BOOL DEFAULT FALSE;
DECLARE changed BOOL DEFAULT FALSE;
DECLARE launch STRUCT<fire BOOL, vx FLOAT64, vy FLOAT64, px FLOAT64, py FLOAT64, radius FLOAT64, color STRING> DEFAULT (
    FALSE,
    0.0,
    0.0,
    62.0,
    134.0,
    3.6,
    '#cbd5e1',
);

-- ============================================================================
-- 2. Static World Components (ECS) & Helper Functions
-- ============================================================================

-- Highest ground y at `x`, at or below `from_y` (NULL if no ground is below).
CREATE FUNCTION surface(ground GEOMETRY, x FLOAT64, from_y FLOAT64) RETURNS FLOAT64 AS (st_ymin(
    st_intersection(st_makeline(st_point(x, from_y), st_point(x, 1000.0)), ground),
));

-- Bounding box of a target whose bottom-center is at `(x, y)`.
CREATE FUNCTION target_box(x FLOAT64, y FLOAT64) RETURNS GEOMETRY AS (st_makeenvelope(
    x - 6.5,
    y - 12.0,
    x + 6.5,
    y,
));

-- Distance between two points.
CREATE FUNCTION pull_length(
    ax FLOAT64,
    ay FLOAT64,
    px FLOAT64,
    py FLOAT64,
) RETURNS FLOAT64 AS (sqrt(pow(ax - px, 2) + pow(ay - py, 2)));

-- Reusable ECS table-function systems (update selected component columns in place).
CREATE TABLE FUNCTION apply_gravity(
    src ANY TABLE,
    vy COLUMN<FLOAT64> OF src,
    g FLOAT64,
    step FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(vy) = vy + g * step
);

CREATE TABLE FUNCTION integrate_pos(
    src ANY TABLE,
    x COLUMN<FLOAT64> OF src,
    y COLUMN<FLOAT64> OF src,
    vx COLUMN<FLOAT64> OF src,
    vy COLUMN<FLOAT64> OF src,
    step FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(x) = x + vx * step, COLUMN(y) = y + vy * step
);

CREATE TABLE FUNCTION age_and_prune(
    src ANY TABLE,
    age COLUMN<FLOAT64> OF src,
    life FLOAT64,
    step FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(age) = age + step
    |> WHERE age < life
);

-- Three rock sizes (mass `1×`, `1.65×`, `2.7×` by disk area; equal-energy launch speed
-- `ref_radius / r`; crater area scales with impact kinetic energy `∝ (r * v_impact)²`).
CREATE TABLE rock_types (
    kind INT64,
    name STRING,
    radius FLOAT64,
    color STRING,
) AS (
    FROM UNNEST(
        [
            STRUCT(0 AS kind, 'Small' AS name, 2.8 AS radius, '#f1f5f9' AS color),
            STRUCT(1, 'Medium', 3.6, '#cbd5e1'),
            STRUCT(2, 'Heavy', 4.6, '#94a3b8'),
        ],
    ) AS rt
    |> SELECT rt.kind, rt.name, rt.radius, rt.color
);

-- Origin-centered reusable geometry templates scaled/translated via ST_Affine (zero per-frame
-- ST_Buffer calls during rendering).
CREATE TABLE shapes (unit_circle GEOMETRY, core_ring GEOMETRY, pip GEOMETRY) AS (
    FROM one_row
    |> SELECT
        st_buffer(st_point(0.0, 0.0), 1.0, 5) AS unit_circle,
        st_exteriorring(st_buffer(st_point(0.0, 0.0), 9.0, 6)) AS core_ring,
        st_geomfromtext('POLYGON ((0 -4, 3.5 2, -3.5 2, 0 -4))') AS pip,
);

-- Static slingshot perch (stone pillar + Y-shaped wooden fork anchored on the left).
CREATE TABLE perch (part STRING, shape GEOMETRY, color STRING, stroke_color STRING) AS (
    FROM UNNEST(
        [
            STRUCT(
                'pillar' AS part,
                st_makeenvelope(pivot_x - 10, pivot_y + 22, pivot_x + 10, 176.0) AS shape,
                '#5c677d' AS color,
                '#2b2d42' AS stroke_color,
            ),
            STRUCT(
                'stem',
                st_makeenvelope(pivot_x - 3, pivot_y + 7, pivot_x + 3, pivot_y + 24),
                '#8d5524',
                '#4a2c11',
            ),
            STRUCT(
                'back_prong',
                st_buffer(
                    st_makeline(
                        st_point(pivot_x - 1, pivot_y + 9),
                        st_point(pivot_x - 6, pivot_y - 2),
                    ),
                    2.2,
                    'endcap=round',
                ),
                '#70421b',
                '#3d230d',
            ),
            STRUCT(
                'front_prong',
                st_buffer(
                    st_makeline(
                        st_point(pivot_x + 1, pivot_y + 9),
                        st_point(pivot_x + 6, pivot_y - 2),
                    ),
                    2.2,
                    'endcap=round',
                ),
                '#a66a33',
                '#4a2c11',
            ),
        ],
    ) AS p
    |> SELECT p.part, p.shape, p.color, p.stroke_color
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Lift raw pointer events into self-contained slingshot drag intents (press + current ends
-- carried on every row via running MATCH_RECOGNIZE measures).
CREATE EVENT STREAM drags AS (
    FROM avenger.events
    |> WHERE type IN ('mouse_down', 'mouse_up', 'mouse_cancel', 'cursor_left', 'cursor_moved')
    |> EXTEND inverted.field.x AS x, inverted.field.y AS y
    |> WHERE type IN ('mouse_cancel', 'cursor_left') OR x IS NOT NULL
    |> MATCH_RECOGNIZE(
        MEASURES
            classifier() AS action,
            match_number() AS drag_id,
            first(x) AS from_x,
            first(y) AS from_y,
            last(x) AS to_x,
            last(y) AS to_y,
        ALL ROWS PER MATCH
        PATTERN (press move* (release | cancel)?)
        DEFINE
            press AS type = 'mouse_down',
            move AS type = 'cursor_moved',
            release AS type = 'mouse_up',
            cancel AS type IN ('mouse_cancel', 'cursor_left'),
       )
    |> SELECT action, drag_id, from_x, from_y, to_x, to_y
);

-- ============================================================================
-- 4. Model Reducer (Clock, Drag Fold, Launch Trigger & Field Transitions)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);

-- Fold the newest slingshot intent into current pull state.
SET drag = (
    FROM new_events(drags)
    |> AGGREGATE
        any_value(STRUCT(action, from_x, from_y, to_x, to_y) HAVING MAX seq) AS newest,
        countif(action = 'release') > 0 AS released,
    |> EXTEND avenger.previous.drag AS old
    |> SELECT AS STRUCT
        if(newest IS NULL, old.pressed, newest.action IN ('press', 'move')) AS pressed,
        released,
        ifnull(newest.from_x, old.from_x) AS from_x,
        ifnull(newest.from_y, old.from_y) AS from_y,
        ifnull(newest.to_x, old.x) AS x,
        ifnull(newest.to_y, old.y) AS y,
) OPTIONS (every = 'frame');

-- Restart on click release after game over (avoids accidentally firing on restart).
SET restart = avenger.previous.game.phase = 'lost' AND drag.released OPTIONS (every = 'frame');

-- Advance to a new field on frame 0, on restart, or after clearing a field.
SET new_field = restart
    OR 0
        = (
            FROM avenger.previous.ground
            |> AGGREGATE count(*)
        )
    OR (avenger.previous.game.phase = 'cleared'
        AND (avenger.previous.game.rest + dt >= rest_time OR drag.released)) OPTIONS (
    every = 'frame',
);

-- Compute launch velocity for the currently loaded rock (uniform disk mass `m ∝ r²` =>
-- `v = power * pull * (ref_radius / r)`).
SET launch = (
    FROM one_row
    |> LEFT JOIN (
        FROM avenger.previous.ammo AS a
        |> JOIN rock_types AS rt ON rt.kind = a.kind
        |> AGGREGATE min_by(STRUCT(rt.radius, rt.color), a.ord) AS loaded
       ) ON TRUE
    |> EXTEND pull_length(drag.from_x, drag.from_y, drag.x, drag.y) AS raw_pull
    |> EXTEND least(raw_pull, most_pull) AS pull
    |> EXTEND
        if(raw_pull > 1e-6, (drag.from_x - drag.x) / raw_pull, 1.0) AS ux,
        if(raw_pull > 1e-6, (drag.from_y - drag.y) / raw_pull, 0.0) AS uy,
        ifnull(loaded.radius, ref_radius) AS r,
        (
            FROM avenger.previous.shells
            |> AGGREGATE count(*)
        ) AS in_flight,
    |> EXTEND power * pull * (ref_radius / r) AS speed
    |> SELECT AS STRUCT
        drag.released
            AND NOT restart
            AND NOT new_field
            AND avenger.previous.game.phase = 'playing'
            AND loaded IS NOT NULL
            AND in_flight < most_shells
            AND raw_pull >= least_pull AS fire,
        speed * ux AS vx,
        speed * uy AS vy,
        pivot_x - pull * ux * 0.55 AS px,
        pivot_y - pull * uy * 0.55 AS py,
        r AS radius,
        ifnull(loaded.color, '#cbd5e1') AS color,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Hits, Carved Terrain, Chunks, Ground, Targets, Ammo, Shells, Flashes)
-- ============================================================================

-- System 1: Swept shell collisions against ground, falling chunks, and exposed targets.
CREATE TABLE hits (shell INT64, x FLOAT64, y FLOAT64, blast FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.shells AS shell
    |> WHERE NOT new_field AND abs(shell.x - shell.px) + abs(shell.y - shell.py) > 1e-6
    |> EXTEND
        st_makeline(st_point(shell.px, shell.py), st_point(shell.x, shell.y)) AS path,
        st_point(shell.px, shell.py) AS start,
    |> CROSS JOIN (
        FROM avenger.previous.ground
        |> SELECT shape AS solid
        |> UNION ALL (
            FROM avenger.previous.chunks
            |> WHERE NOT landed
            |> SELECT shape AS solid
           )
        |> UNION ALL (
            FROM avenger.previous.targets
            |> SELECT target_box(x, y) AS solid
           )
       ) AS solids
    |> WHERE st_intersects(path, solids.solid)
    |> EXTEND st_closestpoint(st_intersection(path, solids.solid), start) AS place
    |> WHERE st_x(place) IS NOT NULL
    |> EXTEND st_distance(place, start) AS run
    |> AGGREGATE
        any_value(STRUCT(st_x(place) AS x, st_y(place) AS y) HAVING MIN run) AS place,
        any_value(
            least(
                greatest(
                    blast_scale * shell.radius * sqrt(shell.vx * shell.vx + shell.vy * shell.vy),
                    7.0,
                ),
                38.0,
            ),
        ) AS blast,
       GROUP BY shell.id AS shell
    |> SELECT shell, place.x, place.y, blast
);

-- System 2: Carve craters (`ST_Difference`, scaled to each rock's blast radius) and dump
-- connected pieces ONCE, discarding tiny dust slivers `< min_chunk_area`.
CREATE TABLE carved (geom GEOMETRY, grounded BOOL)
OPTIONS (every = 'frame') AS (
    FROM hits
    |> AGGREGATE st_union_agg(st_buffer(st_point(x, y), blast, 5)) AS hole
    |> WHERE hole IS NOT NULL AND NOT new_field
    |> CROSS JOIN avenger.previous.ground AS old
    |> EXTEND st_difference(old.shape, hole) AS diff
    |> CROSS JOIN UNNEST(st_dump(diff)) AS part
    |> WHERE st_area(part.geom) >= min_chunk_area
    |> SELECT part.geom, st_ymax(part.geom) >= field_height - 0.5 AS grounded
);

-- System 3: Detached terrain chunks falling under gravity (clamped at `field_height`).
CREATE TABLE chunks (shape GEOMETRY, vy FLOAT64, landed BOOL)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.chunks AS old
    |> WHERE NOT old.landed AND NOT new_field
    |> EXTEND least(old.vy * dt, greatest(field_height - st_ymax(old.shape), 0.0)) AS step_y
    |> EXTEND st_translate(old.shape, 0.0, step_y) AS moved
    |> CROSS JOIN avenger.previous.ground AS ground
    |> SELECT
        moved AS shape,
        old.vy AS vy,
        st_ymax(moved) >= field_height - 0.5 OR st_intersects(moved, ground.shape) AS landed,
    |> CALL apply_gravity(vy, gravity, dt)
    |> UNION ALL (
        FROM carved
        |> WHERE NOT grounded
        |> SELECT geom AS shape, 20.0 AS vy, FALSE AS landed
       )
);

SET changed = 0
    < (
        FROM carved
        |> AGGREGATE count(*)
    )
        + (
            FROM chunks
            |> WHERE landed
            |> AGGREGATE count(*)
        ) OPTIONS (every = 'frame');

-- System 4: Ground polygon — merges grounded carved pieces and landed chunks, simplifies with
-- ST_IsValid guard, and builds fresh hills directly via ST_MakePolygon(ST_MakeLine_Agg(...)).
CREATE TABLE ground (shape GEOMETRY)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.ground AS old
    |> WHERE NOT new_field AND NOT changed
    |> SELECT old.shape
    |> UNION ALL (
        FROM (
            FROM carved
            |> WHERE grounded
            |> SELECT geom AS shape
            |> UNION ALL (
                FROM avenger.previous.ground AS old
                |> WHERE 0
                    = (
                        FROM carved
                        |> AGGREGATE count(*)
                    )
                |> SELECT old.shape
               )
            |> UNION ALL (
                FROM chunks
                |> WHERE landed
                |> SELECT shape
               )
        )
        |> WHERE changed AND NOT new_field
        |> AGGREGATE st_union_agg(shape) AS unioned
        |> WHERE unioned IS NOT NULL
        |> EXTEND st_simplify(unioned, 0.4) AS simple
        |> SELECT if(simple IS NOT NULL AND st_isvalid(simple), simple, unioned) AS shape
       )
    |> UNION ALL (
        -- Procedural hill polygon: flat shelf under and behind the slingshot, undulating hills
        -- across `x >= 115` with deep soil for buried targets.
        FROM one_row
        |> WHERE new_field
        |> EXTEND
            rand() * 6.28 AS wide,
            rand() * 6.28 AS middle,
            rand() * 6.28 AS fine,
            least(1.0 + if(restart, 0, avenger.previous.game.field) * 0.1, 1.5) AS steep,
        |> CROSS JOIN UNNEST(generate_array(-1, 82)) AS step
        |> EXTEND
            CASE
                WHEN step < 0 THEN 0.0
                WHEN step <= 80 THEN step * field_width / 80.0
                WHEN step = 81 THEN field_width
                ELSE 0.0
            END AS px,
        |> EXTEND
            CASE
                WHEN step < 0 OR step > 80 THEN field_height
                ELSE greatest(
                    104.0,
                    least(
                        218.0,
                        166.0
                            - (28.0 * sin(px / 68.0 + wide)
                                + 16.0 * sin(px / 30.0 + middle)
                                + 6.0 * sin(px / 13.0 + fine))
                                * steep
                                * least(greatest((px - 85.0) / 55.0, 0.0), 1.0),
                    ),
                )
            END AS py,
        |> AGGREGATE st_makeline_agg(st_point(px, py) ORDER BY step) AS ring
        |> WHERE ring IS NOT NULL
        |> SELECT st_makepolygon(ring) AS shape
       )
);

-- System 5: Targets (surface crates + buried subterranean cores).
CREATE TABLE targets (id INT64, x FLOAT64, y FLOAT64, vy FLOAT64, buried BOOL)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.targets AS old
    |> WHERE NOT new_field AND old.y < field_height + 20
    |> LEFT JOIN hits ON st_dwithin(
        target_box(old.x, old.y),
        st_point(hits.x, hits.y),
        hits.blast,
       )
    |> WHERE hits.shell IS NULL
    |> CROSS JOIN ground
    |> EXTEND old.vy != 0 OR changed AS check_ground
    |> EXTEND
        if(
            check_ground,
            old.buried AND st_intersects(ground.shape, st_point(old.x, old.y - 6.0)),
            TRUE,
        ) AS embedded,
        if(check_ground, surface(ground.shape, old.x, old.y - 4.0), old.y) AS floor,
        old.y + old.vy * dt AS fallen,
    |> SELECT
        old.id,
        old.x,
        CASE
            WHEN embedded THEN old.y
            WHEN floor IS NULL OR fallen < floor THEN fallen
            ELSE floor
        END AS y,
        CASE
            WHEN embedded THEN 0.0
            WHEN floor IS NULL OR fallen < floor THEN old.vy + gravity * dt
            ELSE 0.0
        END AS vy,
        old.buried,
    |> UNION ALL (
        -- Spawn surface crates and buried cores (Field 1: 3 surface / 0 buried; ramps up to 3+3).
        FROM one_row
        |> WHERE new_field
        |> EXTEND if(restart, 1, avenger.previous.game.field + 1) AS next_field
        |> EXTEND
            if(
                next_field = 1,
                3,
                least(2 + CAST(floor((next_field - 1) / 3) AS INT64), 3),
            ) AS n_surface,
            least(CAST(floor(next_field / 2) AS INT64), 3) AS n_buried,
        |> CROSS JOIN UNNEST(generate_array(1, 6)) AS id
        |> WHERE id <= n_surface + n_buried
        |> EXTEND id > n_surface AS buried
        |> EXTEND
            140.0
                + (id - 1 + 0.18 + rand() * 0.64)
                    * (field_width - 170.0)
                    / (n_surface + n_buried) AS x,
            least(28.0 + (next_field - 1) * 3.0 + rand() * 14.0, 48.0) AS depth,
        |> CROSS JOIN ground
        |> EXTEND ifnull(surface(ground.shape, x, 0.0), field_height - 20.0) AS top_y
        |> SELECT
            id,
            x,
            if(buried, least(top_y + depth, field_height - 14.0), top_y) AS y,
            0.0 AS vy,
            buried,
       )
);

-- System 6: Ammo queue — ordered rocks waiting for the slingshot (`min(ord)` is loaded).
-- Each field gets a mixed quiver of Medium, Heavy, and Small rocks.
CREATE TABLE ammo (ord INT64, kind INT64)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.ammo AS a
    |> WHERE NOT new_field
        AND (NOT launch.fire
            OR a.ord
                > (
                    FROM avenger.previous.ammo
                    |> AGGREGATE min(ord)
                ))
    |> SELECT a.ord, a.kind
    |> UNION ALL (
        FROM one_row
        |> WHERE new_field
        |> EXTEND if(restart, 1, avenger.previous.game.field + 1) AS next_field
        |> EXTEND
            if(next_field = 1, 3, least(2 + CAST(floor((next_field - 1) / 3) AS INT64), 3))
                + 2 * least(CAST(floor(next_field / 2) AS INT64), 3)
                + 2 AS budget,
        |> CROSS JOIN UNNEST(generate_array(1, 11)) AS ord
        |> WHERE ord <= budget
        |> SELECT
            ord,
            [1, 2, 0, 1, 2, 0, 2, 1, 0, 2, 1][offset(mod(ord - 1 + next_field - 1, 11))] AS kind,
       )
);

-- System 7: Rocks in flight (pure gravity, carrying each rock's size and color).
CREATE TABLE shells (
    id INT64,
    px FLOAT64,
    py FLOAT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    radius FLOAT64,
    color STRING,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.shells AS old
    |> WHERE NOT new_field AND old.x BETWEEN -20 AND field_width + 20 AND old.y < field_height + 20
    |> WHERE NOT EXISTS (
        FROM hits
        |> WHERE hits.shell = old.id
       )
    |> SET px = x, py = y
    |> CALL integrate_pos(x, y, vx, vy, dt)
    |> CALL apply_gravity(vy, gravity, dt)
    |> UNION ALL (
        FROM one_row
        |> WHERE launch.fire
        |> SELECT
            unix_micros(now) AS id,
            launch.px AS px,
            launch.py AS py,
            launch.px + launch.vx * dt AS x,
            launch.py + launch.vy * dt AS y,
            launch.vx AS vx,
            launch.vy AS vy,
            launch.radius,
            launch.color,
       )
);

-- System 8: Expanding blast flashes (scaled to each rock's blast radius).
CREATE TABLE flashes (x FLOAT64, y FLOAT64, blast FLOAT64, age FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.flashes
    |> WHERE NOT new_field
    |> CALL age_and_prune(age, flash_life, dt)
    |> UNION ALL (
        FROM hits
        |> WHERE NOT new_field
        |> SELECT x, y, blast, 0.0 AS age
       )
);

-- Update persistent game state (phase, field, score, rest, bonus) atomically.
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        if(restart, 1, old.field + if(new_field, 1, 0)) AS next_field,
        ifnull(
            (
                FROM avenger.previous.targets AS was
                |> LEFT JOIN targets AS here ON here.id = was.id
                |> WHERE here.id IS NULL AND NOT new_field
                |> AGGREGATE sum(if(was.buried, 150, 100))
            ),
            0,
        ) AS target_points,
        (
            FROM targets
            |> AGGREGATE count(*)
        ) AS remaining_targets,
        (
            FROM ammo
            |> AGGREGATE count(*)
        ) AS remaining_ammo,
        (
            FROM shells
            |> AGGREGATE count(*)
        ) AS flying_shells,
    |> EXTEND
        NOT new_field AND old.phase = 'playing' AND remaining_targets = 0 AS just_cleared,
        NOT new_field
            AND old.phase = 'playing'
            AND remaining_targets > 0
            AND remaining_ammo = 0
            AND flying_shells = 0 AS just_lost,
    |> SELECT AS STRUCT
        CASE
            WHEN new_field THEN 'playing'
            WHEN just_cleared THEN 'cleared'
            WHEN just_lost THEN 'lost'
            ELSE old.phase
        END AS phase,
        next_field AS field,
        CASE
            WHEN restart THEN 0
            WHEN just_cleared THEN old.score + target_points + remaining_ammo * 100
            ELSE old.score + target_points
        END AS score,
        CASE
            WHEN new_field THEN 0.0
            WHEN old.phase = 'cleared' OR just_cleared THEN old.rest + dt
            ELSE 0.0
        END AS rest,
        CASE
            WHEN new_field THEN 0
            WHEN just_cleared THEN remaining_ammo * 100
            ELSE old.bonus
        END AS bonus,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 6. Pure View (MVI)
-- ============================================================================

FROM (
    FROM one_row
    |> AGGREGATE mark_canvas_rect(
        id => 'field',
        x => 0,
        y => 0,
        width => field_width,
        height => field_height,
        fill => '#16233b',
        coord => canvas(view_box => [field_width, field_height]),
       ) AS sky
) CROSS JOIN (
    -- Destructible hills and falling chunks.
    FROM ground
    |> SELECT shape
    |> UNION ALL (
        FROM chunks
        |> WHERE NOT landed
        |> SELECT shape
       )
    |> AGGREGATE mark_canvas_shape(
        geometry => shape,
        fill => '#6b4f36',
        stroke => '#9ccc65',
        stroke_width => 1.5,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS hills
) CROSS JOIN (
    -- Targets: wooden surface crates and glowing buried cores (visible through soil).
    FROM targets
    |> CROSS JOIN shapes
    |> CROSS JOIN UNNEST(['body', 'aura']) AS part
    |> WHERE part = 'body' OR buried
    |> AGGREGATE mark_canvas_shape(
        geometry => if(
            part = 'body',
            target_box(x, y),
            st_translate(shapes.core_ring, x, y - 6.0),
        ),
        fill => value(
            CASE WHEN part = 'aura' THEN 'none' WHEN buried THEN '#38bdf8' ELSE '#e9c46a' END,
        ),
        stroke => value(
            CASE WHEN part = 'aura' THEN '#7dd3fc' WHEN buried THEN '#e0f2fe' ELSE '#7a5c12' END,
        ),
        stroke_width => 1.1,
        opacity => value(if(part = 'aura', 0.65, 1.0)),
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS crates
) CROSS JOIN (
    -- Static stone pillar + Y-shaped wooden slingshot fork.
    FROM perch
    |> AGGREGATE mark_canvas_shape(
        geometry => shape,
        fill => value(color),
        stroke => value(stroke_color),
        stroke_width => 1,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS sling_fork
) CROSS JOIN (
    -- Queued rocks lined up on the left shelf behind the slingshot (showing upcoming sizes).
    FROM ammo AS a
    |> JOIN rock_types AS rt ON rt.kind = a.kind
    |> CROSS JOIN shapes
    |> EXTEND row_number() OVER (ORDER BY a.ord) - 1 AS slot
    |> WHERE slot > 0 AND slot <= 4
    |> EXTEND 48.0 - slot * 11.0 AS qx, 166.0 - rt.radius AS qy
    |> AGGREGATE mark_canvas_shape(
        geometry => st_affine(shapes.unit_circle, rt.radius, 0.0, 0.0, rt.radius, qx, qy),
        fill => value(rt.color),
        stroke => '#334155',
        stroke_width => 0.8,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS queue
) CROSS JOIN (
    -- Dynamic slingshot bands, currently loaded rock (at its true visual radius), and ballistic
    -- preview arc matching its `ref_radius / r` disk-mass launch speed (`ST_MakeLine_Agg`).
    FROM ammo AS a
    |> JOIN rock_types AS rt ON rt.kind = a.kind
    |> WHERE game.phase = 'playing'
    |> AGGREGATE min_by(STRUCT(rt.radius, rt.color), a.ord) AS loaded
    |> WHERE loaded IS NOT NULL
    |> CROSS JOIN shapes
    |> EXTEND
        if(drag.pressed, pull_length(drag.from_x, drag.from_y, drag.x, drag.y), 0.0) AS raw_pull,
    |> EXTEND least(raw_pull, most_pull) AS pull
    |> EXTEND
        if(raw_pull > 1e-6, (drag.from_x - drag.x) / raw_pull, 1.0) AS ux,
        if(raw_pull > 1e-6, (drag.from_y - drag.y) / raw_pull, 0.0) AS uy,
        power * pull * (ref_radius / loaded.radius) AS speed,
    |> EXTEND
        pivot_x - pull * ux * 0.55 AS ball_x,
        pivot_y - pull * uy * 0.55 AS ball_y,
        speed * ux AS vx,
        speed * uy AS vy,
    |> CROSS JOIN UNNEST(
        generate_array(0, if(drag.pressed AND raw_pull >= least_pull, 14, 0)),
       ) AS step
    |> EXTEND step * 0.036 AS t
    |> AGGREGATE
        any_value(ball_x) AS ball_x,
        any_value(ball_y) AS ball_y,
        any_value(loaded.radius) AS r,
        any_value(loaded.color) AS rock_color,
        any_value(raw_pull >= least_pull) AS aiming,
        any_value(shapes.unit_circle) AS unit_circle,
        st_makeline_agg(
            if(
                raw_pull >= least_pull,
                st_point(ball_x + vx * t, ball_y + vy * t + gravity * t * t / 2.0),
                NULL,
            ),
            ORDER BY step
        ) AS arc,
    |> CROSS JOIN UNNEST(['back_band', 'boulder', 'front_band', 'arc']) AS part
    |> WHERE part != 'arc' OR aiming
    |> AGGREGATE layer(
        mark_canvas_shape(
            geometry => if(part = 'arc', arc, NULL),
            stroke => '#ffffff',
            stroke_width => 1.0,
            opacity => 0.45,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
        ),
        mark_canvas_shape(
            geometry => if(
                part = 'back_band',
                st_makeline(st_point(pivot_x - 6, pivot_y - 2), st_point(ball_x, ball_y)),
                NULL,
            ),
            stroke => '#d4a373',
            stroke_width => 2.0,
            interactive => FALSE,
        ),
        mark_canvas_shape(
            geometry => if(
                part = 'boulder',
                st_affine(unit_circle, r, 0.0, 0.0, r, ball_x, ball_y),
                NULL,
            ),
            fill => value(rock_color),
            stroke => '#334155',
            stroke_width => 0.9,
            interactive => FALSE,
        ),
        mark_canvas_shape(
            geometry => if(
                part = 'front_band',
                st_makeline(st_point(pivot_x + 6, pivot_y - 2), st_point(ball_x, ball_y)),
                NULL,
            ),
            stroke => '#d4a373',
            stroke_width => 2.0,
            interactive => FALSE,
        ),
       ) AS slingshot
) CROSS JOIN (
    -- Rocks in flight (scaled to each rock's visual radius via ST_Affine).
    FROM shells
    |> CROSS JOIN shapes
    |> AGGREGATE mark_canvas_shape(
        geometry => st_affine(shapes.unit_circle, radius, 0.0, 0.0, radius, x, y),
        fill => value(color),
        stroke => '#334155',
        stroke_width => 0.9,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS shot
) CROSS JOIN (
    -- Off-screen top sky tracker pip for high-arc rocks above `y = 0`.
    FROM shells
    |> WHERE y < 0 AND x BETWEEN 4 AND field_width - 4
    |> CROSS JOIN shapes
    |> EXTEND greatest(0.45, 1.0 + y / 450.0) AS s
    |> AGGREGATE mark_canvas_shape(
        geometry => st_affine(shapes.pip, s, 0.0, 0.0, s, x, 24.0),
        fill => value(color),
        stroke => '#ffffff',
        stroke_width => 0.7,
        opacity => 0.85,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS sky_tracker
) CROSS JOIN (
    -- Blast flashes scaled to each rock's blast radius via ST_Affine.
    FROM flashes
    |> CROSS JOIN shapes
    |> EXTEND age / flash_life AS share
    |> EXTEND blast * (0.35 + 0.75 * share) AS r
    |> AGGREGATE mark_canvas_shape(
        geometry => st_affine(shapes.unit_circle, r, 0.0, 0.0, r, x, y),
        fill => value(
            ['#fff3b0', '#ffb347', '#e76f51'][offset(CAST(floor(least(share, 0.99) * 3) AS INT64))],
        ),
        opacity => 0.8,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS blast
) CROSS JOIN (
    -- HUD & overlays (showing loaded rock size + remaining rock count).
    FROM one_row
    |> LEFT JOIN (
        FROM ammo AS a
        |> JOIN rock_types AS rt ON rt.kind = a.kind
        |> AGGREGATE count(*) AS rocks_left, min_by(rt.name, a.ord) AS rock_name
       ) ON TRUE
    |> CROSS JOIN UNNEST(
        [
            STRUCT(
                'left' AS align,
                concat(
                    'Score ',
                    CAST(game.score AS STRING),
                    '   ·   Rocks ',
                    CAST(ifnull(rocks_left, 0) AS STRING),
                ) AS label,
                10.0 AS x,
                14.0 AS y,
                11.0 AS size,
                if(
                    ifnull(rocks_left, 0) <= 1 AND game.phase = 'playing',
                    '#fca5a5',
                    '#f4f1ff',
                ) AS fill,
            ),
            STRUCT(
                'right',
                concat('Field ', CAST(game.field AS STRING)),
                field_width - 10,
                14.0,
                11.0,
                '#f4f1ff',
            ),
            STRUCT(
                'center',
                if(
                    game.phase = 'playing' AND rock_name IS NOT NULL,
                    concat('Loaded: ', rock_name, ' rock  ·  Drag back to sling'),
                    '',
                ),
                field_width / 2,
                14.0,
                10.0,
                '#cbd5e1',
            ),
            STRUCT(
                'center',
                CASE game.phase
                    WHEN 'cleared' THEN concat(
                        'Field ',
                        CAST(game.field AS STRING),
                        ' cleared!',
                    )
                    WHEN 'lost' THEN 'Out of rocks'
                    ELSE ''
                END,
                field_width / 2,
                110.0,
                20.0,
                '#ffffff',
            ),
            STRUCT(
                'center',
                CASE game.phase
                    WHEN 'cleared' THEN if(
                        game.bonus > 0,
                        concat('Spare rocks bonus +', CAST(game.bonus AS STRING)),
                        'Next field...',
                    )
                    WHEN 'lost' THEN concat(
                        'Score ',
                        CAST(game.score AS STRING),
                        ' across ',
                        CAST(game.field AS STRING),
                        if(game.field = 1, ' field', ' fields'),
                        '  ·  Click to play again',
                    )
                    ELSE ''
                END,
                field_width / 2,
                132.0,
                10.0,
                '#e2e8f0',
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
    hills,
    crates,
    sling_fork,
    queue,
    slingshot,
    shot,
    sky_tracker,
    blast,
    words,
    width => 960,
    height => 540,
   ) AS chart
