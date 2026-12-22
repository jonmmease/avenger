-- Drift: fly a ship around a field that wraps at its edges.
-- Turn with Left/Right (or A/D), thrust with Up (or W), fire with Space, and restart with Enter.
--
-- Architecture (MVI + ECS):
--   1. Types & declarations: shared `ecs` module, game types, constants, and state
--   2. Static world components (`torus`, `shapes`, `outlines`)
--   3. Intents (`inputs` keyboard event stream)
--   4. Model reducer (clock, controls fold, collision/hit signals, atomic `game` state)
--   5. ECS systems (`ship`, `bullets`, `bounces`, `rocks`, `bursts`)
--   6. Pure focusable view component (`field`)

IMPORT MODULE ecs;

-- ============================================================================
-- 1. Types & Declarations (Constants, Persistent Model State, Ephemeral Signals)
-- ============================================================================

CREATE TYPE Controls AS STRUCT<turn_left BOOL, turn_right BOOL, thrust BOOL, restart BOOL, shots INT64,>;

CREATE TYPE GameState AS STRUCT<phase STRING, score INT64, lives INT64, wave INT64>;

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
DECLARE rock_radius ecs.Body.radius DEFAULT 26.0;
DECLARE clear_distance FLOAT64 DEFAULT 90.0;
DECLARE split_share FLOAT64 DEFAULT 0.58;
DECLARE least_radius ecs.Body.radius DEFAULT 7.0;
DECLARE fling_speed FLOAT64 DEFAULT 35.0;
DECLARE ships INT64 DEFAULT 3;
DECLARE max_ships INT64 DEFAULT 5;
DECLARE safe_time FLOAT64 DEFAULT 2.5;
DECLARE burst_life FLOAT64 DEFAULT 0.35;

-- Persistent model state (carried across frames).
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE controls Controls DEFAULT NEW Controls {
    turn_left: FALSE,
    turn_right: FALSE,
    thrust: FALSE,
    restart: FALSE,
    shots: 0,
};
DECLARE game GameState DEFAULT NEW GameState { phase: 'playing', score: 0, lives: 3, wave: 1 };

-- Ephemeral per-frame signals derived from previous state and new intents.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE restart BOOL DEFAULT FALSE;
DECLARE crashed BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Static World Components (ECS)
-- ============================================================================

-- Nine wrap-around torus offsets shared by collision checks and edge-straddling rendering.
CREATE TABLE torus (offset ecs.Vec2) AS (
    FROM UNNEST([-1, 0, 1]) AS sx
    |> CROSS JOIN UNNEST([-1, 0, 1]) AS sy
    |> SELECT NEW ecs.Vec2 { x: sx * field_width, y: sy * field_height } AS offset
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
    |> EXTEND CASE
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
            release AS type = 'key_release',
       )
    |> WHERE phase = 'press' OR (phase = 'release' AND action IN ('left', 'right', 'thrust'))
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
            |> EXTEND ecs.shift_pos(rock.pos, torus.offset) AS copy
            |> JOIN avenger.previous.ship AS flyer ON flyer.safe <= 0
                AND ecs.dist_sq(copy, flyer.pos) <= pow(copy.radius * outlines.bound + 12.0, 2)
            |> CROSS JOIN shapes
            |> WHERE st_intersects(
                ecs.placed_rock(outlines.outline, copy),
                ecs.placed(shapes.ship, flyer.pos),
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
        ecs.shift_pos(rock.pos, torus.offset) AS copy,
        rock.pos.radius * outlines.bound AS reach,
    |> JOIN avenger.previous.bullets AS bullet ON copy.x BETWEEN least(
        bullet.prev_pos.x,
        bullet.pos.x,
       )
        - reach AND greatest(bullet.prev_pos.x, bullet.pos.x) + reach
        AND copy.y BETWEEN least(bullet.prev_pos.y, bullet.pos.y) - reach AND greatest(
            bullet.prev_pos.y,
            bullet.pos.y,
        )
            + reach
    |> WHERE st_intersects(
        ecs.placed_rock(outlines.outline, copy),
        st_makeline(
            st_point(bullet.prev_pos.x, bullet.prev_pos.y),
            st_point(bullet.pos.x, bullet.pos.y),
        ),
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
                    CASE WHEN pos.radius > 20 THEN 20 WHEN pos.radius > 10 THEN 50 ELSE 100 END,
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
CREATE TABLE ship (pos ecs.Pose, vel ecs.Vec2, thrusting BOOL, safe FLOAT64)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.ship
    |> WHERE NOT crashed AND NOT restart
    |> EXTEND
        pos.angle
            + turn_rate
                * dt
                * (if(controls.turn_right, 1, 0) - if(controls.turn_left, 1, 0)) AS turned,
        pow(0.5, dt / drag_half_life) AS drag,
    |> EXTEND
        (vel.x + if(controls.thrust, thrust * dt * cos(turned), 0)) * drag AS pushed_x,
        (vel.y + if(controls.thrust, thrust * dt * sin(turned), 0)) * drag AS pushed_y,
    |> EXTEND least(
        1,
        top_speed / greatest(sqrt(pushed_x * pushed_x + pushed_y * pushed_y), 1e-9),
       ) AS capped
    |> SET
        pos.angle = turned,
        vel.x = pushed_x * capped,
        vel.y = pushed_y * capped,
        thrusting = controls.thrust,
        safe = greatest(safe - dt, 0),
    |> DROP turned, drag, pushed_x, pushed_y, capped
    |> CALL ecs.integrate_torus(dt, field_width, field_height)
    |> UNION ALL (
        FROM one_row
        |> WHERE crashed OR restart OR NOT EXISTS (FROM avenger.previous.ship)
        |> SELECT
            NEW ecs.Pose { x: field_width / 2, y: field_height / 2, angle: -acos(-1) / 2 } AS pos,
            NEW ecs.Vec2 { x: 0.0, y: 0.0 } AS vel,
            FALSE AS thrusting,
            if(crashed OR restart, safe_time, 0.0) AS safe,
       )
);

-- System 2: Bullets — advance surviving shots, wrap edges, and spawn new shots up to the cap
-- (excluding bullets just removed by `hits` this frame).
CREATE TABLE bullets (id INT64, pos ecs.Vec2, prev_pos ecs.Vec2, vel ecs.Vec2, age FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.bullets
    |> WHERE NOT restart
    |> CALL ecs.age_and_prune(bullet_life, dt)
    |> WHERE NOT EXISTS (
        FROM hits
        |> WHERE hits.bullet_id = id
       )
    |> CALL ecs.integrate_torus(dt, field_width, field_height)
    |> SET prev_pos.x = pos.x - vel.x * dt, prev_pos.y = pos.y - vel.y * dt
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
        |> EXTEND NEW ecs.Vec2 {
            x: 11.0 * cos(ship.pos.angle),
            y: 11.0 * sin(ship.pos.angle),
           } AS nose
        |> EXTEND ecs.wrap_pos(
            NEW ecs.Vec2 { x: ship.pos.x + nose.x, y: ship.pos.y + nose.y },
            field_width,
            field_height,
           ) AS wrapped
        |> SELECT
            unix_micros(now) * 10 + nth AS id,
            wrapped AS pos,
            NEW ecs.Vec2 { x: wrapped.x - nose.x, y: wrapped.y - nose.y } AS prev_pos,
            NEW ecs.Vec2 {
                x: ship.vel.x + muzzle_speed * cos(ship.pos.angle),
                y: ship.vel.y + muzzle_speed * sin(ship.pos.angle),
            } AS vel,
            0.0 AS age,
       )
);

-- System 3: Rigid-body rock-rock collisions with bounding-circle broad phase, exact off-center
-- angular impulses (conserving momentum & kinetic energy), and inverse-mass depenetration.
CREATE TABLE bounces (rock_id INT64, dpos ecs.Vec2, dvel ecs.Vec2, dspin FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.rocks AS a
    |> WHERE NOT restart
    |> JOIN outlines AS oa ON oa.kind = a.kind
    |> JOIN avenger.previous.rocks AS b ON a.id < b.id
    |> JOIN outlines AS ob ON ob.kind = b.kind
    |> CROSS JOIN torus
    |> EXTEND ecs.shift_pos(b.pos, torus.offset) AS b_copy
    |> WHERE ecs.dist_sq(a.pos, b_copy)
        <= pow(a.pos.radius * oa.bound + b_copy.radius * ob.bound, 2)
    |> EXTEND
        ecs.placed_rock(oa.outline, a.pos) AS a_shape,
        ecs.placed_rock(ob.outline, b_copy) AS b_shape,
    |> WHERE st_intersects(a_shape, b_shape)
    |> EXTEND
        st_intersection(a_shape, b_shape) AS overlap_geom,
        st_intersection(st_boundary(a_shape), st_boundary(b_shape)) AS crossings,
        b_copy.x - a.pos.x AS across_x,
        b_copy.y - a.pos.y AS across_y,
        oa.unit_area * a.pos.radius * a.pos.radius AS a_mass,
        ob.unit_area * b_copy.radius * b_copy.radius AS b_mass,
    |> EXTEND
        st_centroid(overlap_geom) AS contact,
        st_area(overlap_geom) AS overlap_area,
        st_numgeometries(crossings) = 2 AS chord,
    |> EXTEND
        ifnull(st_x(contact), (a.pos.x + b_copy.x) / 2) AS contact_x,
        ifnull(st_y(contact), (a.pos.y + b_copy.y) / 2) AS contact_y,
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
        contact_x - a.pos.x AS a_arm_x,
        contact_y - a.pos.y AS a_arm_y,
        contact_x - b_copy.x AS b_arm_x,
        contact_y - b_copy.y AS b_arm_y,
    |> EXTEND
        a_arm_x * normal_y - a_arm_y * normal_x AS a_turn,
        b_arm_x * normal_y - b_arm_y * normal_x AS b_turn,
    |> EXTEND ((b.vel.x - b.spin * b_arm_y) - (a.vel.x - a.spin * a_arm_y)) * normal_x
        + ((b.vel.y + b.spin * b_arm_x) - (a.vel.y + a.spin * a_arm_x)) * normal_y AS parting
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
        NEW ecs.Vec2 { x: sum(dx), y: sum(dy) } AS dpos,
        NEW ecs.Vec2 { x: sum(dvx), y: sum(dvy) } AS dvel,
        sum(dspin) AS dspin,
       GROUP BY rock_id
);

-- System 4: Rocks — apply bounce impulses & separation via one LEFT JOIN, split hit rocks on
-- opposite headings (no overlap, momentum-conserving), and spawn evenly-spaced new waves.
CREATE TABLE rocks (
    id INT64,
    kind INT64,
    pos ecs.RockBody,
    vel ecs.Vec2,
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
    |> SET
        pos.x = pos.x + ifnull(bounces.dpos.x, 0.0),
        pos.y = pos.y + ifnull(bounces.dpos.y, 0.0),
        vel.x = vel.x + ifnull(bounces.dvel.x, 0.0),
        vel.y = vel.y + ifnull(bounces.dvel.y, 0.0),
        spin = spin + ifnull(bounces.dspin, 0.0),
    |> DROP rock_id, dpos, dvel, dspin
    |> CALL ecs.integrate_torus(dt, field_width, field_height)
    |> CALL ecs.integrate_angle(dt)
    |> UNION ALL (
        -- Split each hit rock into two children flung in opposite directions.
        FROM avenger.previous.rocks AS parent
        |> WHERE NOT restart
            AND parent.pos.radius * split_share >= least_radius
            AND EXISTS (
                FROM hits
                |> WHERE hits.rock_id = parent.id
            )
        |> EXTEND rand() * 2 * acos(-1) AS heading
        |> CROSS JOIN UNNEST([STRUCT(1 AS part, 1.0 AS dir), STRUCT(2, -1.0)]) AS half
        |> JOIN outlines ON outlines.kind = mod(parent.id + half.part, 3)
        |> SELECT
            parent.id * 10 + half.part AS id,
            outlines.kind,
            ecs.wrap_pos(
                NEW ecs.RockBody {
                    x: parent.pos.x + parent.pos.radius * 0.65 * half.dir * cos(heading),
                    y: parent.pos.y + parent.pos.radius * 0.65 * half.dir * sin(heading),
                    angle: rand() * 2 * acos(-1),
                    radius: parent.pos.radius * split_share,
                },
                field_width,
                field_height,
            ) AS pos,
            NEW ecs.Vec2 {
                x: parent.vel.x + fling_speed * half.dir * cos(heading),
                y: parent.vel.y + fling_speed * half.dir * sin(heading),
            } AS vel,
            rand() * 4 - 2 AS spin,
            outlines.inertia * pow(parent.pos.radius * split_share, 4) AS inertia,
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
        |> JOIN outlines ON outlines.kind = mod(id, 3)
        |> SELECT
            id,
            outlines.kind,
            ecs.wrap_pos(
                NEW ecs.RockBody {
                    x: ship.pos.x + distance * cos(bearing),
                    y: ship.pos.y + distance * sin(bearing),
                    angle: rand() * 2 * acos(-1),
                    radius: rock_radius,
                },
                field_width,
                field_height,
            ) AS pos,
            NEW ecs.Vec2 { x: speed * cos(heading), y: speed * sin(heading) } AS vel,
            rand() * 2 - 1 AS spin,
            outlines.inertia * pow(rock_radius, 4) AS inertia,
       )
);

-- System 5: Brief expanding burst rings on rock hits and ship crashes.
CREATE TABLE bursts (pos ecs.Body, age FLOAT64, color STRING)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.bursts
    |> WHERE NOT restart
    |> CALL ecs.age_and_prune(burst_life, dt)
    |> UNION ALL (
        FROM avenger.previous.rocks AS r
        |> WHERE NOT restart
            AND EXISTS (
                FROM hits
                |> WHERE hits.rock_id = r.id
            )
        |> SELECT
            NEW ecs.Body { x: r.pos.x, y: r.pos.y, radius: r.pos.radius } AS pos,
            0.0 AS age,
            '#aab6d6' AS color,
       )
    |> UNION ALL (
        FROM avenger.previous.ship AS s
        |> WHERE crashed AND NOT restart
        |> SELECT
            NEW ecs.Body { x: s.pos.x, y: s.pos.y, radius: 14.0 } AS pos,
            0.0 AS age,
            '#ffb347' AS color,
       )
);

-- ============================================================================
-- 6. Pure View (MVI)
-- ============================================================================

-- Focusable keyboard view component: renders wrapped ship, rocks, bullets, bursts, and HUD.
CREATE COMPONENT field(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    game STRUCT<GameState.*, ...> NOT AGGREGATE,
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
        |> EXTEND ecs.shift_pos(pos, torus.offset) AS copy
        |> WHERE copy.x BETWEEN -15 AND field_width + 15
            AND copy.y BETWEEN -15 AND field_height + 15
        |> AGGREGATE layer(
            mark_canvas_shape(
                geometry => if(thrusting, ecs.placed(shapes.flame, copy), NULL),
                fill => '#ffb347',
                stroke => '#ffb347',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_shape(
                geometry => ecs.placed(shapes.ship, copy),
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
            ecs.shift_pos(rocks.pos, torus.offset) AS copy,
            rocks.pos.radius * outlines.bound AS reach,
        |> WHERE copy.x BETWEEN -reach AND field_width + reach
            AND copy.y BETWEEN -reach AND field_height + reach
        |> AGGREGATE mark_canvas_shape(
            geometry => ecs.placed_rock(outlines.outline, copy),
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
            ecs.shift_pos(prev_pos, torus.offset) AS p0,
            ecs.shift_pos(pos, torus.offset) AS p1,
        |> WHERE greatest(p0.x, p1.x) >= 0
            AND least(p0.x, p1.x) <= field_width
            AND greatest(p0.y, p1.y) >= 0
            AND least(p0.y, p1.y) <= field_height
        |> AGGREGATE mark_canvas_shape(
            geometry => st_makeline(st_point(p0.x, p0.y), st_point(p1.x, p1.y)),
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
        |> SET pos.radius = pos.radius * (0.6 + 1.3 * progress)
        |> AGGREGATE mark_canvas_shape(
            geometry => ecs.placed_ring(shapes.burst_ring, pos),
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
