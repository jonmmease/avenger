-- Drift: fly a ship around a field that wraps at its edges.
-- Turn with Left/Right (or A/D), thrust with Up (or W), fire with Space, and restart with Enter.
--
-- Architecture (MVI + Bevy-ECS + Streams):
--   1. Types, constants, and static world config (`torus`, `shapes`, `outlines`)
--   2. Time & MVI intents (`tick`, `intents` -> frame-coalesced `STREAM_REDUCE` `controls`)
--   3. Collisions & past-tense domain events (`hits`, `bounces`, `rock_destroyed`, `ship_crashed`)
--   4. Game state reducer & transitions (`game`, `restarted`)
--   5. Entity systems (`steer_and_thrust`, `ship`, `bullets`, `rocks`, `bursts`)
--   6. Pure focusable view component (`field`) using shared `fx` and `ui` plot helpers

IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;
IMPORT MODULE fx;
IMPORT MODULE ui;

-- ============================================================================
-- 1. Types, Constants & Static World Components
-- ============================================================================

CREATE TYPE DriftPhase AS 'playing' | 'over';
CREATE TYPE BurstKind AS 'hit' | 'crash';

CREATE TYPE Controls AS STRUCT<turn_left BOOL, turn_right BOOL, thrust BOOL, restart BOOL, shots INT64,>;

CREATE TYPE GameState AS STRUCT<types.GameBase<DriftPhase>.* EXCEPT (best), lives INT64, wave INT64>;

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
DECLARE rock_radius types.Body.radius DEFAULT 26.0;
DECLARE clear_distance FLOAT64 DEFAULT 90.0;
DECLARE split_share FLOAT64 DEFAULT 0.58;
DECLARE least_radius types.Body.radius DEFAULT 7.0;
DECLARE fling_speed FLOAT64 DEFAULT 35.0;
DECLARE ships INT64 DEFAULT 3;
DECLARE max_ships INT64 DEFAULT 5;
DECLARE safe_time FLOAT64 DEFAULT 2.5;
DECLARE burst_life FLOAT64 DEFAULT 0.35;

-- Nine wrap-around torus offsets shared by collision checks and edge-straddling rendering.
CREATE TABLE torus AS (
    FROM UNNEST([-1, 0, 1]) AS sx
    |> CROSS JOIN UNNEST([-1, 0, 1]) AS sy
    |> SELECT NEW types.Vec2 { x: sx * field_width, y: sy * field_height } AS offset
);

-- Static unit/origin-centered outlines for the ship and thruster flame.
CREATE TABLE shapes AS (
    FROM one_row
    |> SELECT
        st_geomfromtext('POLYGON ((11 0, -8 7, -4 0, -8 -7, 11 0))') AS ship,
        st_geomfromtext('POLYGON ((-5 3, -14 0, -5 -3, -5 3))') AS flame,
);

-- Rock outlines centered at their center of mass, with precomputed unit moment of inertia
-- (`inertia * radius^4`), unit area (`unit_area * radius^2`), and exact bounding radius
-- (`bound * radius`) for broad-phase prefilters.
CREATE TABLE outlines AS (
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
-- 2. Time & MVI Intents
-- ============================================================================

-- Single frame clock struct: `now` advances strictly every tick so every downstream node reading
-- `tick.dt` or `tick.now` wakes on every frame, even at constant-interval virtual FPS.
DECLARE tick types.FrameTick DEFAULT NEW types.FrameTick { now: current_timestamp(), dt: 0.0 };
SET tick = (
    FROM one_row
    |> EXTEND current_timestamp() AS now
    |> SELECT NEW types.FrameTick {
        now: now,
        dt: least(timestamp_diff(now, avenger.previous.tick.now, MICROSECOND) / 1e6, 0.05),
       }
) OPTIONS (every = 'frame');

-- Lift raw keyboard events (Arrows + WASD + Space + Enter) into per-action intents;
-- PARTITION BY action suppresses OS key-repeats and stray unmatched releases.
CREATE STREAM intents AS (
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

-- Fold new keyboard intents in sequence order; scheduled every frame so one-shot edges reset cleanly.
DECLARE controls Controls DEFAULT NEW Controls {
    turn_left: FALSE,
    turn_right: FALSE,
    thrust: FALSE,
    restart: FALSE,
    shots: 0,
};
SET controls = stream_reduce(
    intents,
    replace_fields(avenger.previous.controls, FALSE AS restart, 0 AS shots),
    (s, e) ->
        CASE e.action
            WHEN 'left' THEN replace_fields(s, e.down AS turn_left)
            WHEN 'right' THEN replace_fields(s, e.down AS turn_right)
            WHEN 'thrust' THEN replace_fields(s, e.down AS thrust)
            WHEN 'fire' THEN replace_fields(s, s.shots + 1 AS shots)
            WHEN 'restart' THEN replace_fields(s, TRUE AS restart)
            ELSE s
        END,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 3. Collisions & Domain Events (Reactive DAG, No Timers)
-- ============================================================================

DECLARE restarted BOOL DEFAULT FALSE;
SET restarted = avenger.previous.game.phase = 'over' AND controls.restart;

-- Ship-rock collision detection with bounding-circle prefilter before polygon transform.
DECLARE crashed BOOL DEFAULT FALSE;
SET crashed = tick.now IS NOT NULL
    AND avenger.previous.game.phase = 'playing'
    AND NOT restarted
    AND 0
        < (
            FROM avenger.previous.rocks AS rock
            |> JOIN outlines ON outlines.kind = rock.kind
            |> CROSS JOIN torus
            |> EXTEND math.shift_pos(rock.pos, torus.offset) AS copy
            |> JOIN avenger.previous.ship AS flyer ON flyer.safe <= 0
                AND math.dist_sq(copy, flyer.pos) <= pow(rock.radius * outlines.bound + 12.0, 2)
            |> CROSS JOIN shapes
            |> WHERE st_intersects(
                math.placed_scaled(outlines.outline, copy, rock.radius),
                math.placed(shapes.ship, flyer.pos),
               )
            |> AGGREGATE count(*)
        );

-- Bullet-rock collision detection (unscheduled, schema-inferred, per-tick DAG-memoized).
CREATE TABLE hits AS (
    FROM avenger.previous.rocks AS rock
    |> WHERE tick.now IS NOT NULL AND NOT restarted
    |> JOIN outlines ON outlines.kind = rock.kind
    |> CROSS JOIN torus
    |> EXTEND
        math.shift_pos(rock.pos, torus.offset) AS copy,
        rock.radius * outlines.bound AS reach,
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
        math.placed_scaled(outlines.outline, copy, rock.radius),
        st_makeline(
            st_point(bullet.prev_pos.x, bullet.prev_pos.y),
            st_point(bullet.pos.x, bullet.pos.y),
        ),
       )
    |> AGGREGATE min(rock.id) AS rock_id GROUP BY bullet.id AS bullet_id
);

-- Rigid-body rock-rock collisions with exact off-center angular impulses (unscheduled DAG table).
CREATE TABLE bounces AS (
    FROM avenger.previous.rocks AS a
    |> WHERE tick.now IS NOT NULL AND NOT restarted
    |> JOIN outlines AS oa ON oa.kind = a.kind
    |> JOIN avenger.previous.rocks AS b ON a.id < b.id
    |> JOIN outlines AS ob ON ob.kind = b.kind
    |> CROSS JOIN torus
    |> EXTEND math.shift_pos(b.pos, torus.offset) AS b_copy
    |> WHERE math.dist_sq(a.pos, b_copy) <= pow(a.radius * oa.bound + b.radius * ob.bound, 2)
    |> EXTEND
        math.placed_scaled(oa.outline, a.pos, a.radius) AS a_shape,
        math.placed_scaled(ob.outline, b_copy, b.radius) AS b_shape,
    |> WHERE st_intersects(a_shape, b_shape)
    |> EXTEND
        st_intersection(a_shape, b_shape) AS overlap_geom,
        st_intersection(st_boundary(a_shape), st_boundary(b_shape)) AS crossings,
        b_copy.x - a.pos.x AS across_x,
        b_copy.y - a.pos.y AS across_y,
        oa.unit_area * a.radius * a.radius AS a_mass,
        ob.unit_area * b.radius * b.radius AS b_mass,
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
        NEW types.Vec2 { x: sum(dx), y: sum(dy) } AS dpos,
        NEW types.Vec2 { x: sum(dvx), y: sum(dvy) } AS dvel,
        sum(dspin) AS dspin,
       GROUP BY rock_id
);

-- Past-tense domain event streams (multi-consumer fan-out to scoring and FX rings).
CREATE STREAM rock_destroyed (pos types.Body, points INT64);
CREATE STREAM ship_crashed (pos types.Body);

INSERT INTO rock_destroyed
FROM avenger.previous.rocks AS r
|> WHERE NOT restarted
    AND EXISTS (
        FROM hits
        |> WHERE hits.rock_id = r.id
    )
|> SELECT
    NEW types.Body { x: r.pos.x, y: r.pos.y, radius: r.radius } AS pos,
    CASE WHEN r.radius > 20 THEN 20 WHEN r.radius > 10 THEN 50 ELSE 100 END AS points,;

INSERT INTO ship_crashed
FROM avenger.previous.ship AS s
|> WHERE crashed AND NOT restarted
|> SELECT NEW types.Body { x: s.pos.x, y: s.pos.y, radius: 14.0 } AS pos;

-- ============================================================================
-- 4. Game State (AppState Reducer & Transitions)
-- ============================================================================

DECLARE game GameState DEFAULT NEW GameState { phase: 'playing', score: 0, lives: 3, wave: 1 };
SET game = (
    FROM one_row
    |> EXTEND
        avenger.previous.game AS old,
        ifnull(
            (
                FROM stream_new(rock_destroyed)
                |> AGGREGATE sum(points)
            ),
            0,
        ) AS gained,
        tick.now IS NOT NULL
            AND NOT restarted
            AND avenger.previous.game.phase = 'playing'
            AND NOT EXISTS (FROM avenger.previous.rocks)
            AND EXISTS (FROM avenger.previous.ship) AS wave_cleared,
    |> EXTEND
        if(
            restarted,
            ships,
            least(old.lives - if(crashed, 1, 0) + if(wave_cleared, 1, 0), max_ships),
        ) AS next_lives,
    |> SELECT replace_fields(
        old,
        CASE
            WHEN restarted THEN 'playing'
            WHEN next_lives <= 0 THEN 'over'
            ELSE old.phase
        END AS phase,
        if(restarted, 0, old.score + gained) AS score,
        next_lives AS lives,
        CASE WHEN restarted THEN 1 WHEN wave_cleared THEN old.wave + 1 ELSE old.wave END AS wave,
       )
);

-- ============================================================================
-- 5. Entity Systems (Local + Shared Table Functions & Archetype Tables)
-- ============================================================================

-- Game-local ECS system: turn, thrust, apply drag & speed cap, and tick invulnerability timer.
CREATE TABLE FUNCTION steer_and_thrust(
    src ANY TABLE,
    ctrl Controls,
    step FLOAT64,
    pos COLUMN<STRUCT<types.Pose.*, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<types.Vec2.*, ...>> OF src DEFAULT vel,
    thrusting COLUMN<BOOL> OF src DEFAULT thrusting,
    safe COLUMN<FLOAT64> OF src DEFAULT safe,
) AS (
    FROM src
    |> EXTEND
        pos.angle
            + turn_rate * step * (if(ctrl.turn_right, 1, 0) - if(ctrl.turn_left, 1, 0)) AS _turned,
        pow(0.5, step / drag_half_life) AS _drag,
    |> EXTEND
        (vel.x + if(ctrl.thrust, thrust * step * cos(_turned), 0)) * _drag AS _px,
        (vel.y + if(ctrl.thrust, thrust * step * sin(_turned), 0)) * _drag AS _py,
    |> EXTEND least(1, top_speed / greatest(sqrt(_px * _px + _py * _py), 1e-9)) AS _cap
    |> SET
        COLUMN(pos).angle = _turned,
        COLUMN(vel).x = _px * _cap,
        COLUMN(vel).y = _py * _cap,
        COLUMN(thrusting) = ctrl.thrust,
        COLUMN(safe) = greatest(safe - step, 0.0),
    |> DROP _turned, _drag, _px, _py, _cap
);

-- System 1: Ship — steer/thrust, torus wrap, and respawn on crash/restart.
CREATE TABLE ship (pos types.Pose, vel types.Vec2, thrusting BOOL, safe FLOAT64) AS (
    FROM avenger.previous.ship
    |> WHERE NOT crashed AND NOT restarted
    |> CALL steer_and_thrust(controls, tick.dt)
    |> CALL physics.integrate_torus(tick.dt, field_width, field_height)
    |> UNION ALL (
        FROM one_row
        |> WHERE crashed OR restarted OR NOT EXISTS (FROM avenger.previous.ship)
        |> SELECT
            NEW types.Pose { x: field_width / 2, y: field_height / 2, angle: -acos(-1) / 2 } AS pos,
            NEW types.Vec2 { x: 0.0, y: 0.0 } AS vel,
            FALSE AS thrusting,
            if(crashed OR restarted, safe_time, 0.0) AS safe,
       )
);

-- System 2: Bullets — age/prune, filter hits, torus wrap, record swept segment, and spawn shots.
CREATE TABLE bullets (
    id INT64,
    pos types.Vec2,
    prev_pos types.Vec2,
    vel types.Vec2,
    age FLOAT64,
) AS (
    FROM avenger.previous.bullets
    |> WHERE NOT restarted
    |> CALL fx.age_and_prune(bullet_life, tick.dt)
    |> WHERE NOT EXISTS (
        FROM hits
        |> WHERE hits.bullet_id = id
       )
    |> CALL physics.integrate_torus(tick.dt, field_width, field_height)
    |> SET prev_pos.x = pos.x - vel.x * tick.dt, prev_pos.y = pos.y - vel.y * tick.dt
    |> UNION ALL (
        FROM UNNEST(generate_array(1, controls.shots)) AS nth
        |> WHERE game.phase = 'playing' AND NOT restarted
        |> WHERE nth
            <= max_bullets
                - (
                    FROM avenger.previous.bullets AS b
                    |> WHERE b.age + tick.dt < bullet_life
                        AND NOT EXISTS (
                            FROM hits
                            |> WHERE hits.bullet_id = b.id
                        )
                    |> AGGREGATE count(*)
                )
        |> CROSS JOIN ship
        |> EXTEND NEW types.Vec2 {
            x: 11.0 * cos(ship.pos.angle),
            y: 11.0 * sin(ship.pos.angle),
           } AS nose
        |> EXTEND math.wrap_pos(
            NEW types.Vec2 { x: ship.pos.x + nose.x, y: ship.pos.y + nose.y },
            field_width,
            field_height,
           ) AS wrapped
        |> SELECT
            unix_micros(tick.now) * 10 + nth AS id,
            wrapped AS pos,
            NEW types.Vec2 { x: wrapped.x - nose.x, y: wrapped.y - nose.y } AS prev_pos,
            NEW types.Vec2 {
                x: ship.vel.x + muzzle_speed * cos(ship.pos.angle),
                y: ship.vel.y + muzzle_speed * sin(ship.pos.angle),
            } AS vel,
            0.0 AS age,
       )
);

-- System 3: Rocks — apply bounce impulses via dotted SET, torus wrap, spin, split hits, and spawn waves.
CREATE TABLE rocks (
    id INT64,
    kind INT64,
    pos types.Pose,
    radius FLOAT64,
    vel types.Vec2,
    spin FLOAT64,
    inertia FLOAT64,
) AS (
    FROM avenger.previous.rocks AS r
    |> WHERE NOT restarted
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
    |> CALL physics.integrate_torus(tick.dt, field_width, field_height)
    |> CALL physics.integrate_angle(tick.dt)
    |> UNION ALL (
        -- Split each hit rock into two children flung in opposite directions.
        FROM avenger.previous.rocks AS parent
        |> WHERE NOT restarted
            AND parent.radius * split_share >= least_radius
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
            math.wrap_pos(
                NEW types.Pose {
                    x: parent.pos.x + parent.radius * 0.65 * half.dir * cos(heading),
                    y: parent.pos.y + parent.radius * 0.65 * half.dir * sin(heading),
                    angle: rand() * 2 * acos(-1),
                },
                field_width,
                field_height,
            ) AS pos,
            parent.radius * split_share AS radius,
            NEW types.Vec2 {
                x: parent.vel.x + fling_speed * half.dir * cos(heading),
                y: parent.vel.y + fling_speed * half.dir * sin(heading),
            } AS vel,
            rand() * 4 - 2 AS spin,
            outlines.inertia * pow(parent.radius * split_share, 4) AS inertia,
       )
    |> UNION ALL (
        -- Spawn a new wave with evenly spaced bearings around the ship so rocks never overlap.
        FROM UNNEST(generate_array(1, least(wave_rocks + game.wave - 1, max_wave_rocks))) AS id
        |> WHERE restarted OR NOT EXISTS (FROM avenger.previous.rocks)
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
            math.wrap_pos(
                NEW types.Pose {
                    x: ship.pos.x + distance * cos(bearing),
                    y: ship.pos.y + distance * sin(bearing),
                    angle: rand() * 2 * acos(-1),
                },
                field_width,
                field_height,
            ) AS pos,
            rock_radius AS radius,
            NEW types.Vec2 { x: speed * cos(heading), y: speed * sin(heading) } AS vel,
            rand() * 2 - 1 AS spin,
            outlines.inertia * pow(rock_radius, 4) AS inertia,
       )
);

-- System 4: Expanding impact rings subscribed to both domain event streams (no CSS in streams).
CREATE TABLE bursts (pos types.Body, age FLOAT64, kind BurstKind) AS (
    FROM avenger.previous.bursts
    |> WHERE NOT restarted
    |> CALL fx.age_and_prune(burst_life, tick.dt)
    |> UNION ALL (
        FROM stream_new(
            stream_merge(
                (
                    FROM rock_destroyed
                    |> SELECT pos, 'hit' AS kind
                ),
                (
                    FROM ship_crashed
                    |> SELECT pos, 'crash' AS kind
                ),
            ),
        )
        |> SELECT pos, 0.0 AS age, kind
       )
);

-- ============================================================================
-- 6. Extract & Render (Pure View)
-- ============================================================================

CREATE COMPONENT field(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    burst_life FLOAT64 NOT AGGREGATE,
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
        |> EXTEND math.shift_pos(pos, torus.offset) AS copy
        |> WHERE copy.x BETWEEN -15 AND field_width + 15
            AND copy.y BETWEEN -15 AND field_height + 15
        |> AGGREGATE layer(
            mark_canvas_shape(
                geometry => if(thrusting, math.placed(shapes.flame, copy), NULL),
                fill => '#ffb347',
                stroke => '#ffb347',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_shape(
                geometry => math.placed(shapes.ship, copy),
                fill => '#7fd6c2',
                stroke => '#d9fff6',
                interactive => FALSE,
            ),
           ) AS flyer
    ) CROSS JOIN (
        FROM rocks
        |> JOIN outlines ON outlines.kind = rocks.kind
        |> CROSS JOIN torus
        |> EXTEND
            math.shift_pos(rocks.pos, torus.offset) AS copy,
            rocks.radius * outlines.bound AS reach,
        |> WHERE copy.x BETWEEN -reach AND field_width + reach
            AND copy.y BETWEEN -reach AND field_height + reach
        |> AGGREGATE mark_canvas_shape(
            geometry => math.placed_scaled(outlines.outline, copy, rocks.radius),
            fill => '#2a3350',
            stroke => '#aab6d6',
            stroke_width => 1.5,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS stones
    ) CROSS JOIN (
        FROM bullets
        |> CROSS JOIN torus
        |> EXTEND
            math.shift_pos(prev_pos, torus.offset) AS p0,
            math.shift_pos(pos, torus.offset) AS p1,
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
        FROM bursts
        |> AGGREGATE fx.render_rings(
            pos,
            age,
            if(kind = 'crash', '#ffb347', '#aab6d6'),
            burst_life,
            field_width,
            field_height,
           ) AS flashes
    ) CROSS JOIN (
        FROM one_row
        |> SELECT
            ui.hud_strip(
                CAST(game.score AS STRING),
                if(game.phase = 'playing', concat('Wave ', CAST(game.wave AS STRING)), NULL),
                if(game.phase = 'playing', concat('Ships ', CAST(game.lives AS STRING)), NULL),
                field_width,
                field_height,
            ) AS hud,
            ui.render_overlay(
                if(
                    game.phase = 'over',
                    {
                        kind: 'banner',
                        title: 'Game over',
                        subtitle: 'Press Enter to play again',
                        backdrop: FALSE,
                    },
                    { kind: 'hidden' },
                ),
                field_width,
                field_height,
            ) AS overlay,
    )
    |> SELECT layer(
        space,
        stones,
        flashes,
        flyer,
        shots,
        hud,
        overlay,
        width => 960,
        height => 540,
       ) AS chart;
END;

FROM one_row
|> SELECT field(field_width, field_height, burst_life, game, id => 'field') AS chart
