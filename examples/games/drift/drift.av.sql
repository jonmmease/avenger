-- Drift: fly a ship around a field that wraps at its edges.
-- Turn with Left/Right (or A/D), thrust with Up (or W), fire with Space, and restart with Enter.
--
-- Architecture (MVI + ECS):
--   1. Declarations: constants, persistent model state, and ephemeral frame signals
--   2. Static world components (`torus`, `shapes`, `outlines`) & affine transform helpers
--   3. Intents (`inputs` keyboard event stream)
--   4. Model reducer (clock, controls fold, collision/hit signals, atomic `game` state)
--   5. ECS systems (`ship`, `bullets`, `bounces`, `rocks`, `bursts`)
--   6. Pure focusable view component (`field`)

-- ============================================================================
-- 1. Declarations (Constants, Persistent Model State, Ephemeral Frame Signals)
-- ============================================================================

-- Constants: field dimensions, ship feel, bullets, waves, splits, and burst timing.
DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE turn_rate FLOAT64 DEFAULT 3.5;
DECLARE thrust FLOAT64 DEFAULT 150.0;
DECLARE drag_half_life FLOAT64 DEFAULT 2.0;
DECLARE top_speed FLOAT64 DEFAULT 220.0;
DECLARE muzzle_speed FLOAT64 DEFAULT 380.0;
DECLARE bullet_life FLOAT64 DEFAULT 1.2;
DECLARE max_bullets INT64 DEFAULT 4;
DECLARE wave_rocks INT64 DEFAULT 2;
DECLARE max_wave_rocks INT64 DEFAULT 10;
DECLARE rock_radius FLOAT64 DEFAULT 26.0;
DECLARE clear_distance FLOAT64 DEFAULT 90.0;
DECLARE split_share FLOAT64 DEFAULT 0.58;
DECLARE least_radius FLOAT64 DEFAULT 7.0;
DECLARE fling_speed FLOAT64 DEFAULT 35.0;
DECLARE ships INT64 DEFAULT 3;
DECLARE max_ships INT64 DEFAULT 5;
DECLARE safe_time FLOAT64 DEFAULT 2.5;
DECLARE burst_life FLOAT64 DEFAULT 0.35;

-- Persistent model state (carried across frames).
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE controls STRUCT<turn_left BOOL, turn_right BOOL, thrust BOOL, restart BOOL, shots INT64> DEFAULT (
    FALSE,
    FALSE,
    FALSE,
    FALSE,
    0,
);
DECLARE game STRUCT<phase STRING, score INT64, lives INT64, wave INT64> DEFAULT (
    'playing',
    0,
    3,
    1,
);

-- Ephemeral per-frame signals derived from previous state and new intents.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE restart BOOL DEFAULT FALSE;
DECLARE crashed BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Static World Components (ECS) & Transform Helpers
-- ============================================================================

-- Single-pass affine transforms (rotate + translate, or scale + rotate + translate).
CREATE FUNCTION placed(
    outline GEOMETRY,
    angle FLOAT64,
    x FLOAT64,
    y FLOAT64,
) RETURNS GEOMETRY AS (st_affine(outline, cos(angle), -sin(angle), sin(angle), cos(angle), x, y));

CREATE FUNCTION placed_rock(
    outline GEOMETRY,
    radius FLOAT64,
    angle FLOAT64,
    x FLOAT64,
    y FLOAT64,
) RETURNS GEOMETRY AS (st_affine(
    outline,
    radius * cos(angle),
    -radius * sin(angle),
    radius * sin(angle),
    radius * cos(angle),
    x,
    y,
));

-- Reusable ECS table-function systems (update selected component columns in place).
CREATE TABLE FUNCTION integrate_torus(
    src ANY TABLE,
    x COLUMN<FLOAT64> OF src,
    y COLUMN<FLOAT64> OF src,
    vx COLUMN<FLOAT64> OF src,
    vy COLUMN<FLOAT64> OF src,
    step FLOAT64,
    width FLOAT64,
    height FLOAT64,
) AS (
    FROM src
    |> SET
        COLUMN(x) = (x + vx * step) - width * floor((x + vx * step) / width),
        COLUMN(y) = (y + vy * step) - height * floor((y + vy * step) / height),
);

CREATE TABLE FUNCTION integrate_angle(
    src ANY TABLE,
    angle COLUMN<FLOAT64> OF src,
    spin COLUMN<FLOAT64> OF src,
    step FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(angle) = angle + spin * step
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

-- Nine wrap-around torus offsets shared by collision checks and edge-straddling rendering.
CREATE TABLE torus (dx FLOAT64, dy FLOAT64) AS (
    FROM UNNEST([-1, 0, 1]) AS sx
    |> CROSS JOIN UNNEST([-1, 0, 1]) AS sy
    |> SELECT sx * field_width AS dx, sy * field_height AS dy
);

-- Static unit/origin-centered outlines for the ship, thruster flame, and hit/crash burst ring.
CREATE TABLE shapes (ship GEOMETRY, flame GEOMETRY, burst_ring GEOMETRY) AS (
    FROM one_row
    |> SELECT
        st_geomfromtext('POLYGON ((11 0, -8 7, -4 0, -8 -7, 11 0))') AS ship,
        st_geomfromtext('POLYGON ((-5 3, -14 0, -5 -3, -5 3))') AS flame,
        st_exteriorring(st_buffer(st_point(0.0, 0.0), 1.0, 6)) AS burst_ring,
);

-- Rock outlines centered at their center of mass, with precomputed unit moment of inertia
-- (`inertia * radius^4`), unit area (`unit_area * radius^2`), and exact bounding radius
-- (`bound * radius`) for broad-phase prefilters.
CREATE TABLE outlines (
    kind INT64,
    outline GEOMETRY,
    inertia FLOAT64,
    unit_area FLOAT64,
    bound FLOAT64,
) AS (
    FROM UNNEST(
        [
            'POLYGON ((1 0.1, 0.7 0.6, 0.2 0.95, -0.35 0.8, -0.9 0.45, -0.75 -0.1, -1 -0.5, -0.4 -0.9, 0.25 -0.75, 0.8 -0.6, 1 0.1))',
            'POLYGON ((0.95 -0.2, 0.85 0.45, 0.3 0.6, 0.05 1, -0.6 0.75, -1 0.15, -0.7 -0.55, -0.15 -0.6, 0.2 -1, 0.7 -0.7, 0.95 -0.2))',
            'POLYGON ((0.9 0.35, 0.4 0.9, -0.2 0.7, -0.75 0.85, -1 0.2, -0.55 -0.15, -0.85 -0.7, -0.1 -1, 0.5 -0.8, 1 -0.3, 0.9 0.35))',
        ],
    ) AS text WITH OFFSET AS kind
    |> EXTEND st_geomfromtext(text) AS drawn
    |> EXTEND st_translate(drawn, -st_x(st_centroid(drawn)), -st_y(st_centroid(drawn))) AS outline
    |> CROSS JOIN UNNEST(generate_array(1, 64)) AS edge
    |> WHERE edge < st_npoints(outline)
    |> EXTEND
        st_pointn(st_exteriorring(outline), edge) AS point,
        st_pointn(st_exteriorring(outline), edge + 1) AS next,
    |> EXTEND st_x(point) AS x1, st_y(point) AS y1, st_x(next) AS x2, st_y(next) AS y2
    |> AGGREGATE
        abs(
            sum(
                (x1 * y2 - x2 * y1) * (x1 * x1 + x1 * x2 + x2 * x2 + y1 * y1 + y1 * y2 + y2 * y2),
            ),
        )
            / 12 AS inertia,
        max(sqrt(x1 * x1 + y1 * y1)) AS bound,
        any_value(outline) AS outline,
       GROUP BY kind
    |> SELECT kind, outline, inertia, st_area(outline) AS unit_area, bound
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Lift raw keyboard events (Arrows + WASD + Space + Enter) into per-action intents;
-- PARTITION BY action suppresses OS key-repeats and stray unmatched releases.
CREATE EVENT STREAM inputs AS (
    FROM avenger.events
    |> WHERE type IN ('key_press', 'key_release')
    |> EXTEND
        CASE
            WHEN key IN ('ArrowLeft', 'a', 'A') THEN 'left'
            WHEN key IN ('ArrowRight', 'd', 'D') THEN 'right'
            WHEN key IN ('ArrowUp', 'w', 'W') THEN 'thrust'
            WHEN key = 'Space' THEN 'fire'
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
        OR (phase = 'release' AND action IN ('left', 'right', 'thrust'))
    |> SELECT action, phase = 'press' AS down
);

-- ============================================================================
-- 4. Model Reducer (Clock, Controls Fold, Collision/Hit Signals & Game State)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);

-- Fold new keyboard intents into held movement state plus discrete fire/restart counts.
SET controls = (
    FROM new_events(inputs)
    |> AGGREGATE
        any_value(down HAVING MAX if(action = 'left', seq, -1)) AS next_left,
        any_value(down HAVING MAX if(action = 'right', seq, -1)) AS next_right,
        any_value(down HAVING MAX if(action = 'thrust', seq, -1)) AS next_thrust,
        countif(action = 'left') > 0 AS has_left,
        countif(action = 'right') > 0 AS has_right,
        countif(action = 'thrust') > 0 AS has_thrust,
        countif(action = 'fire') AS shots,
        countif(action = 'restart') > 0 AS restart,
    |> EXTEND avenger.previous.controls AS old
    |> SELECT AS STRUCT
        if(has_left, next_left, old.turn_left) AS turn_left,
        if(has_right, next_right, old.turn_right) AS turn_right,
        if(has_thrust, next_thrust, old.thrust) AS thrust,
        restart,
        shots,
) OPTIONS (every = 'frame');

-- A fresh Enter press starts a new game when the previous game ended.
SET restart = avenger.previous.game.phase = 'over' AND controls.restart OPTIONS (every = 'frame');

-- Ship-rock collision detection with bounding-circle prefilter before polygon transform.
SET crashed = avenger.previous.game.phase = 'playing'
    AND NOT restart
    AND 0
        < (
            FROM avenger.previous.rocks AS rock
            |> JOIN outlines ON outlines.kind = rock.kind
            |> CROSS JOIN torus
            |> EXTEND rock.x + torus.dx AS copy_x, rock.y + torus.dy AS copy_y
            |> JOIN avenger.previous.ship AS flyer ON flyer.safe <= 0
                AND pow(copy_x - flyer.x, 2) + pow(copy_y - flyer.y, 2)
                    <= pow(rock.radius * outlines.bound + 12.0, 2)
            |> CROSS JOIN shapes
            |> WHERE st_intersects(
                placed_rock(outlines.outline, rock.radius, rock.angle, copy_x, copy_y),
                placed(shapes.ship, flyer.angle, flyer.x, flyer.y),
               )
            |> AGGREGATE count(*)
        ) OPTIONS (every = 'frame');

-- Bullet-rock collision detection with bounding-box prefilter before polygon transform.
CREATE TABLE hits (bullet_id INT64, rock_id INT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.rocks AS rock
    |> WHERE NOT restart
    |> JOIN outlines ON outlines.kind = rock.kind
    |> CROSS JOIN torus
    |> EXTEND
        rock.x + torus.dx AS copy_x,
        rock.y + torus.dy AS copy_y,
        rock.radius * outlines.bound AS reach,
    |> JOIN avenger.previous.bullets AS bullet ON copy_x BETWEEN least(bullet.from_x, bullet.x)
        - reach AND greatest(bullet.from_x, bullet.x) + reach
        AND copy_y BETWEEN least(bullet.from_y, bullet.y) - reach AND greatest(
            bullet.from_y,
            bullet.y,
        )
            + reach
    |> WHERE st_intersects(
        placed_rock(outlines.outline, rock.radius, rock.angle, copy_x, copy_y),
        st_makeline(st_point(bullet.from_x, bullet.from_y), st_point(bullet.x, bullet.y)),
       )
    |> AGGREGATE min(rock.id) AS rock_id GROUP BY bullet.id AS bullet_id
);

-- Update persistent game state (phase, score, lives, wave) atomically.
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        ifnull(
            (
                FROM avenger.previous.rocks AS rock
                |> WHERE EXISTS (
                    FROM hits
                    |> WHERE hits.rock_id = rock.id
                   )
                |> AGGREGATE sum(
                    CASE WHEN radius > 20 THEN 20 WHEN radius > 10 THEN 50 ELSE 100 END,
                   )
            ),
            0,
        ) AS gained,
        NOT restart
            AND old.phase = 'playing'
            AND NOT EXISTS (FROM avenger.previous.rocks)
            AND EXISTS (FROM avenger.previous.ship) AS wave_cleared,
    |> EXTEND
        if(
            restart,
            ships,
            least(old.lives - if(crashed, 1, 0) + if(wave_cleared, 1, 0), max_ships),
        ) AS next_lives,
    |> SELECT AS STRUCT
        CASE
            WHEN restart THEN 'playing'
            WHEN next_lives <= 0 THEN 'over'
            ELSE old.phase
        END AS phase,
        if(restart, 0, old.score + gained) AS score,
        next_lives AS lives,
        CASE WHEN restart THEN 1 WHEN wave_cleared THEN old.wave + 1 ELSE old.wave END AS wave,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Ship, Bullets, Rigid-Body Bounces, Rocks, Bursts)
-- ============================================================================

-- System 1: Ship kinematics, drag, speed cap, torus wrap, and respawn.
CREATE TABLE ship (
    x FLOAT64,
    y FLOAT64,
    angle FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    thrusting BOOL,
    safe FLOAT64,
)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.ship
    |> WHERE NOT crashed AND NOT restart
    |> EXTEND
        angle
            + turn_rate
                * dt
                * (if(controls.turn_right, 1, 0) - if(controls.turn_left, 1, 0)) AS turned,
        pow(0.5, dt / drag_half_life) AS drag,
    |> EXTEND
        (vx + if(controls.thrust, thrust * dt * cos(turned), 0)) * drag AS pushed_x,
        (vy + if(controls.thrust, thrust * dt * sin(turned), 0)) * drag AS pushed_y,
    |> EXTEND least(
        1,
        top_speed / greatest(sqrt(pushed_x * pushed_x + pushed_y * pushed_y), 1e-9),
       ) AS capped
    |> SELECT
        x,
        y,
        turned AS angle,
        pushed_x * capped AS vx,
        pushed_y * capped AS vy,
        controls.thrust AS thrusting,
        greatest(safe - dt, 0) AS safe,
    |> CALL integrate_torus(x, y, vx, vy, dt, field_width, field_height)
    |> UNION ALL (
        FROM one_row
        |> WHERE crashed OR restart OR NOT EXISTS (FROM avenger.previous.ship)
        |> SELECT
            field_width / 2 AS x,
            field_height / 2 AS y,
            -acos(-1) / 2 AS angle,
            0.0 AS vx,
            0.0 AS vy,
            FALSE AS thrusting,
            if(crashed OR restart, safe_time, 0.0) AS safe,
       )
);

-- System 2: Bullets — advance surviving shots, wrap edges, and spawn new shots up to the cap
-- (excluding bullets just removed by `hits` this frame).
CREATE TABLE bullets (
    id INT64,
    x FLOAT64,
    y FLOAT64,
    from_x FLOAT64,
    from_y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    age FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.bullets
    |> WHERE NOT restart
    |> CALL age_and_prune(age, bullet_life, dt)
    |> WHERE NOT EXISTS (
        FROM hits
        |> WHERE hits.bullet_id = id
       )
    |> CALL integrate_torus(x, y, vx, vy, dt, field_width, field_height)
    |> SET from_x = x - vx * dt, from_y = y - vy * dt
    |> UNION ALL (
        FROM UNNEST(generate_array(1, controls.shots)) AS nth
        |> WHERE game.phase = 'playing' AND NOT restart
        |> WHERE nth
            <= max_bullets
                - (
                    FROM avenger.previous.bullets AS b
                    |> WHERE b.age + dt < bullet_life
                        AND NOT EXISTS (
                            FROM hits
                            |> WHERE hits.bullet_id = b.id
                        )
                    |> AGGREGATE count(*)
                )
        |> CROSS JOIN ship
        |> EXTEND
            11.0 * cos(ship.angle) AS nose_x,
            11.0 * sin(ship.angle) AS nose_y,
        |> EXTEND ship.x + nose_x AS raw_x, ship.y + nose_y AS raw_y
        |> EXTEND
            raw_x - field_width * floor(raw_x / field_width) AS wrapped_x,
            raw_y - field_height * floor(raw_y / field_height) AS wrapped_y,
        |> SELECT
            unix_micros(now) * 10 + nth AS id,
            wrapped_x AS x,
            wrapped_y AS y,
            wrapped_x - nose_x AS from_x,
            wrapped_y - nose_y AS from_y,
            ship.vx + muzzle_speed * cos(ship.angle) AS vx,
            ship.vy + muzzle_speed * sin(ship.angle) AS vy,
            0.0 AS age,
       )
);

-- System 3: Rigid-body rock-rock collisions with bounding-circle broad phase, exact off-center
-- angular impulses (conserving momentum & kinetic energy), and inverse-mass depenetration.
CREATE TABLE bounces (
    rock_id INT64,
    dx FLOAT64,
    dy FLOAT64,
    dvx FLOAT64,
    dvy FLOAT64,
    dspin FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.rocks AS a
    |> WHERE NOT restart
    |> JOIN outlines AS oa ON oa.kind = a.kind
    |> JOIN avenger.previous.rocks AS b ON a.id < b.id
    |> JOIN outlines AS ob ON ob.kind = b.kind
    |> CROSS JOIN torus
    |> EXTEND b.x + torus.dx AS copy_x, b.y + torus.dy AS copy_y
    |> WHERE pow(a.x - copy_x, 2) + pow(a.y - copy_y, 2)
        <= pow(a.radius * oa.bound + b.radius * ob.bound, 2)
    |> EXTEND
        placed_rock(oa.outline, a.radius, a.angle, a.x, a.y) AS a_shape,
        placed_rock(ob.outline, b.radius, b.angle, copy_x, copy_y) AS b_shape,
    |> WHERE st_intersects(a_shape, b_shape)
    |> EXTEND
        st_intersection(a_shape, b_shape) AS overlap_geom,
        st_intersection(st_boundary(a_shape), st_boundary(b_shape)) AS crossings,
        copy_x - a.x AS across_x,
        copy_y - a.y AS across_y,
        oa.unit_area * a.radius * a.radius AS a_mass,
        ob.unit_area * b.radius * b.radius AS b_mass,
    |> EXTEND
        st_centroid(overlap_geom) AS contact,
        st_area(overlap_geom) AS overlap_area,
        st_numgeometries(crossings) = 2 AS chord,
    |> EXTEND
        ifnull(st_x(contact), (a.x + copy_x) / 2) AS contact_x,
        ifnull(st_y(contact), (a.y + copy_y) / 2) AS contact_y,
        if(
            chord,
            st_y(st_geometryn(crossings, 2)) - st_y(st_geometryn(crossings, 1)),
            across_x,
        ) AS line_x,
        if(
            chord,
            st_x(st_geometryn(crossings, 1)) - st_x(st_geometryn(crossings, 2)),
            across_y,
        ) AS line_y,
    |> EXTEND sqrt(line_x * line_x + line_y * line_y) AS length
    |> EXTEND if(
        length > 0.001,
        if(line_x * across_x + line_y * across_y < 0, -1, 1) / length,
        0,
       ) AS unit
    |> EXTEND
        line_x * unit AS normal_x,
        line_y * unit AS normal_y,
        least(overlap_area / greatest(length, 1.0), 4.0) AS sep,
    |> EXTEND
        contact_x - a.x AS a_arm_x,
        contact_y - a.y AS a_arm_y,
        contact_x - copy_x AS b_arm_x,
        contact_y - copy_y AS b_arm_y,
    |> EXTEND
        a_arm_x * normal_y - a_arm_y * normal_x AS a_turn,
        b_arm_x * normal_y - b_arm_y * normal_x AS b_turn,
    |> EXTEND ((b.vx - b.spin * b_arm_y) - (a.vx - a.spin * a_arm_y)) * normal_x
        + ((b.vy + b.spin * b_arm_x) - (a.vy + a.spin * a_arm_x)) * normal_y AS parting
    |> EXTEND -2
        * least(parting, 0)
        / (1 / a_mass
            + 1 / b_mass
            + a_turn * a_turn / a.inertia
            + b_turn * b_turn / b.inertia) AS impulse
    |> CROSS JOIN UNNEST([1, 2]) AS side
    |> SELECT
        if(side = 1, a.id, b.id) AS rock_id,
        if(side = 1, -sep * b_mass, sep * a_mass) / (a_mass + b_mass) * normal_x AS dx,
        if(side = 1, -sep * b_mass, sep * a_mass) / (a_mass + b_mass) * normal_y AS dy,
        if(side = 1, -impulse / a_mass, impulse / b_mass) * normal_x AS dvx,
        if(side = 1, -impulse / a_mass, impulse / b_mass) * normal_y AS dvy,
        if(side = 1, -impulse * a_turn / a.inertia, impulse * b_turn / b.inertia) AS dspin,
    |> AGGREGATE
        sum(dx) AS dx,
        sum(dy) AS dy,
        sum(dvx) AS dvx,
        sum(dvy) AS dvy,
        sum(dspin) AS dspin,
       GROUP BY rock_id
);

-- System 4: Rocks — apply bounce impulses & separation via one LEFT JOIN, split hit rocks on
-- opposite headings (no overlap, momentum-conserving), and spawn evenly-spaced new waves.
CREATE TABLE rocks (
    id INT64,
    kind INT64,
    radius FLOAT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    angle FLOAT64,
    spin FLOAT64,
    inertia FLOAT64,
)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.rocks AS r
    |> WHERE NOT restart
    |> WHERE NOT EXISTS (
        FROM hits
        |> WHERE hits.rock_id = r.id
       )
    |> LEFT JOIN bounces ON bounces.rock_id = r.id
    |> SELECT
        r.id,
        r.kind,
        r.radius,
        r.x + ifnull(bounces.dx, 0.0) AS x,
        r.y + ifnull(bounces.dy, 0.0) AS y,
        r.vx + ifnull(bounces.dvx, 0.0) AS vx,
        r.vy + ifnull(bounces.dvy, 0.0) AS vy,
        r.angle,
        r.spin + ifnull(bounces.dspin, 0.0) AS spin,
        r.inertia,
    |> CALL integrate_torus(x, y, vx, vy, dt, field_width, field_height)
    |> CALL integrate_angle(angle, spin, dt)
    |> UNION ALL (
        -- Split each hit rock into two children flung in opposite directions.
        FROM avenger.previous.rocks AS parent
        |> WHERE NOT restart
            AND parent.radius * split_share >= least_radius
            AND EXISTS (
                FROM hits
                |> WHERE hits.rock_id = parent.id
            )
        |> EXTEND rand() * 2 * acos(-1) AS heading
        |> CROSS JOIN UNNEST([STRUCT(1 AS part, 1.0 AS dir), STRUCT(2, -1.0)]) AS half
        |> JOIN outlines ON outlines.kind = mod(parent.id + half.part, 3)
        |> EXTEND
            parent.x + parent.radius * 0.65 * half.dir * cos(heading) AS raw_x,
            parent.y + parent.radius * 0.65 * half.dir * sin(heading) AS raw_y,
        |> SELECT
            parent.id * 10 + half.part AS id,
            outlines.kind,
            parent.radius * split_share AS radius,
            raw_x - field_width * floor(raw_x / field_width) AS x,
            raw_y - field_height * floor(raw_y / field_height) AS y,
            parent.vx + fling_speed * half.dir * cos(heading) AS vx,
            parent.vy + fling_speed * half.dir * sin(heading) AS vy,
            rand() * 2 * acos(-1) AS angle,
            rand() * 4 - 2 AS spin,
            outlines.inertia * pow(parent.radius * split_share, 4) AS inertia,
       )
    |> UNION ALL (
        -- Spawn a new wave (on frame 0, on restart, or when all rocks are cleared) with evenly
        -- spaced bearings around the ship so rocks never spawn overlapping.
        FROM UNNEST(generate_array(1, least(wave_rocks + game.wave - 1, max_wave_rocks))) AS id
        |> WHERE restart OR NOT EXISTS (FROM avenger.previous.rocks)
        |> CROSS JOIN ship
        |> EXTEND least(wave_rocks + game.wave - 1, max_wave_rocks) AS wave_count
        |> EXTEND
            ((id - 1) + 0.25 + rand() * 0.5) * 2 * acos(-1) / wave_count AS bearing,
            clear_distance + rand() * 40 AS distance,
            rand() * 2 * acos(-1) AS heading,
            20 + rand() * 35 AS speed,
        |> EXTEND
            ship.x + distance * cos(bearing) AS start_x,
            ship.y + distance * sin(bearing) AS start_y,
        |> JOIN outlines ON outlines.kind = mod(id, 3)
        |> SELECT
            id,
            outlines.kind,
            rock_radius AS radius,
            start_x - field_width * floor(start_x / field_width) AS x,
            start_y - field_height * floor(start_y / field_height) AS y,
            speed * cos(heading) AS vx,
            speed * sin(heading) AS vy,
            rand() * 2 * acos(-1) AS angle,
            rand() * 2 - 1 AS spin,
            outlines.inertia * pow(rock_radius, 4) AS inertia,
       )
);

-- System 5: Brief expanding burst rings on rock hits and ship crashes.
CREATE TABLE bursts (x FLOAT64, y FLOAT64, radius FLOAT64, age FLOAT64, color STRING)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.bursts
    |> WHERE NOT restart
    |> CALL age_and_prune(age, burst_life, dt)
    |> UNION ALL (
        FROM avenger.previous.rocks AS r
        |> WHERE NOT restart
            AND EXISTS (
                FROM hits
                |> WHERE hits.rock_id = r.id
            )
        |> SELECT r.x, r.y, r.radius, 0.0 AS age, '#aab6d6' AS color
       )
    |> UNION ALL (
        FROM avenger.previous.ship AS s
        |> WHERE crashed AND NOT restart
        |> SELECT s.x, s.y, 14.0 AS radius, 0.0 AS age, '#ffb347' AS color
       )
);

-- ============================================================================
-- 6. Pure View (MVI)
-- ============================================================================

-- Focusable keyboard view component: renders wrapped ship, rocks, bullets, bursts, and HUD.
CREATE COMPONENT field(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    game STRUCT<phase STRING, score INT64, lives INT64, wave INT64> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM (
        FROM one_row
        |> AGGREGATE mark_canvas_rect(
            x => 0,
            y => 0,
            width => field_width,
            height => field_height,
            fill => '#0d1220',
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS space
    ) CROSS JOIN (
        -- A safe ship blinks; no ship shows once the game is over.
        FROM ship
        |> WHERE game.phase = 'playing'
            AND (safe <= 0 OR mod(CAST(floor(safe * 8) AS INT64), 2) = 0)
        |> CROSS JOIN torus
        |> CROSS JOIN shapes
        |> EXTEND x + torus.dx AS copy_x, y + torus.dy AS copy_y
        |> WHERE copy_x BETWEEN -15 AND field_width + 15
            AND copy_y BETWEEN -15 AND field_height + 15
        |> AGGREGATE layer(
            mark_canvas_shape(
                geometry => if(thrusting, placed(shapes.flame, angle, copy_x, copy_y), NULL),
                fill => '#ffb347',
                stroke => '#ffb347',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_shape(
                geometry => placed(shapes.ship, angle, copy_x, copy_y),
                fill => '#7fd6c2',
                stroke => '#d9fff6',
                interactive => FALSE,
            ),
           ) AS flyer
    ) CROSS JOIN (
        -- Rocks joined with static `outlines` component and wrapped via `torus`.
        FROM rocks
        |> JOIN outlines ON outlines.kind = rocks.kind
        |> CROSS JOIN torus
        |> EXTEND
            rocks.x + torus.dx AS copy_x,
            rocks.y + torus.dy AS copy_y,
            rocks.radius * outlines.bound AS reach,
        |> WHERE copy_x BETWEEN -reach AND field_width + reach
            AND copy_y BETWEEN -reach AND field_height + reach
        |> AGGREGATE mark_canvas_shape(
            geometry => placed_rock(outlines.outline, rocks.radius, rocks.angle, copy_x, copy_y),
            fill => '#2a3350',
            stroke => '#aab6d6',
            stroke_width => 1.5,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS stones
    ) CROSS JOIN (
        -- Wrapped bullets so shots crossing an edge show seamlessly on both sides.
        FROM bullets
        |> CROSS JOIN torus
        |> EXTEND
            from_x + torus.dx AS fx,
            from_y + torus.dy AS fy,
            x + torus.dx AS tx,
            y + torus.dy AS ty,
        |> WHERE greatest(fx, tx) >= 0
            AND least(fx, tx) <= field_width
            AND greatest(fy, ty) >= 0
            AND least(fy, ty) <= field_height
        |> AGGREGATE mark_canvas_shape(
            geometry => st_makeline(st_point(fx, fy), st_point(tx, ty)),
            stroke => '#fff4c2',
            stroke_width => 2,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS shots
    ) CROSS JOIN (
        -- Expanding fading rings on rock splits and ship crashes (translated & scaled via ST_Affine).
        FROM bursts
        |> CROSS JOIN shapes
        |> EXTEND age / 0.35 AS progress
        |> EXTEND radius * (0.6 + 1.3 * progress) AS ring_r
        |> AGGREGATE mark_canvas_shape(
            geometry => placed_rock(shapes.burst_ring, ring_r, 0.0, x, y),
            stroke => value(color),
            stroke_width => 1.2,
            opacity => value(greatest(0.85 * (1.0 - progress), 0.0)),
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS flashes
    ) CROSS JOIN (
        FROM UNNEST(
            [
                STRUCT('score' AS kind, CAST(game.score AS STRING) AS label, TRUE AS shown),
                STRUCT(
                    'wave',
                    concat('Wave ', CAST(game.wave AS STRING)),
                    game.phase = 'playing',
                ),
                STRUCT(
                    'ships',
                    concat('Ships ', CAST(game.lives AS STRING)),
                    game.phase = 'playing',
                ),
                STRUCT('over', 'Game over', game.phase = 'over'),
                STRUCT('again', 'Press Enter to play again', game.phase = 'over'),
            ],
        )
        |> WHERE shown
        |> AGGREGATE layer(
            mark_canvas_text(
                x => 10,
                y => 14,
                text => if(kind = 'score', label, NULL),
                size => 12,
                fill => '#d9fff6',
                align => 'left',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_text(
                x => field_width / 2,
                y => 14,
                text => if(kind = 'wave', label, NULL),
                size => 11,
                fill => '#aab6d6',
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => field_width - 10,
                y => 14,
                text => if(kind = 'ships', label, NULL),
                size => 12,
                fill => '#d9fff6',
                align => 'right',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => field_width / 2,
                y => field_height / 2 - 10,
                text => if(kind = 'over', label, NULL),
                size => 22,
                fill => '#d9fff6',
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => field_width / 2,
                y => field_height / 2 + 14,
                text => if(kind = 'again', label, NULL),
                size => 11,
                fill => '#d9fff6',
                align => 'center',
                interactive => FALSE,
            ),
           ) AS words
    )
    |> SELECT layer(
        space,
        stones,
        flashes,
        flyer,
        shots,
        words,
        width => 960,
        height => 540,
       ) AS chart;
END;

FROM one_row
|> SELECT field(field_width, field_height, game, id => 'field') AS chart
