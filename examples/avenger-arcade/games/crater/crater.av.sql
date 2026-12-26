-- Crater: an Angry Birds-style destructible-terrain artillery game.
-- Press and drag back anywhere on the field to stretch the slingshot, then release to launch.
--
-- Architecture (MVI + Bevy-ECS + Streams):
--   1. Types, constants, and static world config (`rock_types`, `shapes`, `perch`)
--   2. Time & MVI intents (`tick`, `intents` -> frame-coalesced `STREAM_REDUCE` `drag`)
--   3. Collisions & domain events (`hits`, `carved`, `shell_exploded`, `launch`, `restarted`, `new_field`)
--   4. Game state reducer (`game`)
--   5. Entity systems (`chunks`, `ground`, `targets`, `ammo`, `shells`, `flashes`)
--   6. Pure view (sky, hills, targets, perch, queued rocks, slingshot + arc, shells, rings, HUD)

IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;
IMPORT MODULE fx;
IMPORT MODULE ui;

-- ============================================================================
-- 1. Types, Constants & Static World Config
-- ============================================================================

CREATE TYPE PhasePlaying AS STRUCT<kind 'playing'>;
CREATE TYPE PhaseCleared AS STRUCT<kind 'cleared', rest FLOAT64, bonus INT64>;
CREATE TYPE PhaseLost AS STRUCT<kind 'lost'>;
CREATE TYPE CraterPhase AS PhasePlaying | PhaseCleared | PhaseLost;

CREATE TYPE RockKind AS 'small' | 'medium' | 'heavy';

CREATE TYPE GameState AS STRUCT<phase CraterPhase, field INT64, score INT64>;

CREATE TYPE NoLaunch AS STRUCT<kind 'none'>;
CREATE TYPE FireLaunch AS STRUCT<kind 'fire', pos types.Vec2, vel types.Vec2, radius FLOAT64, color STRING,>;
CREATE TYPE LaunchCmd AS NoLaunch | FireLaunch;

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE gravity FLOAT64 DEFAULT 360.0;
DECLARE pivot_x FLOAT64 DEFAULT 62.0;
DECLARE pivot_y FLOAT64 DEFAULT 134.0;

DECLARE ref_radius FLOAT64 DEFAULT 3.6;
DECLARE power FLOAT64 DEFAULT 9.8;
DECLARE most_pull FLOAT64 DEFAULT 50.0;
DECLARE least_pull FLOAT64 DEFAULT 6.0;
DECLARE most_shells INT64 DEFAULT 4;

DECLARE blast_scale FLOAT64 DEFAULT 0.0165;
DECLARE min_chunk_area FLOAT64 DEFAULT 8.0;
DECLARE flash_life FLOAT64 DEFAULT 0.35;
DECLARE rest_time FLOAT64 DEFAULT 1.6;

CREATE FUNCTION surface(ground GEOMETRY, x FLOAT64, from_y FLOAT64) RETURNS FLOAT64 AS (st_ymin(
    st_intersection(st_makeline(st_point(x, from_y), st_point(x, 1000.0)), ground),
));

CREATE FUNCTION target_box(x FLOAT64, y FLOAT64) RETURNS GEOMETRY AS (st_makeenvelope(
    x - 6.5,
    y - 12.0,
    x + 6.5,
    y,
));

CREATE TABLE rock_types (
    kind RockKind,
    name STRING,
    radius FLOAT64,
    color STRING,
) AS (
    FROM UNNEST(
        [
            STRUCT('small' AS kind, 'Small' AS name, 2.8 AS radius, '#f1f5f9' AS color),
            STRUCT('medium', 'Medium', 3.6, '#cbd5e1'),
            STRUCT('heavy', 'Heavy', 4.6, '#94a3b8'),
        ],
    ) AS rt
    |> SELECT rt.kind, rt.name, rt.radius, rt.color
);

CREATE TABLE shapes (unit_circle GEOMETRY, core_ring GEOMETRY, pip GEOMETRY) AS (
    FROM one_row
    |> SELECT
        st_buffer(st_point(0.0, 0.0), 1.0, 5) AS unit_circle,
        st_exteriorring(st_buffer(st_point(0.0, 0.0), 9.0, 6)) AS core_ring,
        st_geomfromtext('POLYGON ((0 -4, 3.5 2, -3.5 2, 0 -4))') AS pip,
);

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

CREATE STREAM intents AS (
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

DECLARE drag types.DragState DEFAULT NEW types.DragIdle {};
SET drag = stream_reduce(
    intents,
    CASE
        WHEN avenger.previous.drag IS types.DragPulling THEN avenger.previous.drag
        ELSE NEW types.DragIdle {}
    END,
    (s, e) ->
        CASE
            WHEN s IS types.DragReleased THEN s
            WHEN e.action IN ('press', 'move') THEN NEW types.DragPulling {
                origin: if(
                    e.from_x IS NOT NULL,
                    NEW types.Vec2 { x: e.from_x, y: e.from_y },
                    CASE
                        WHEN s IS types.DragIdle THEN NEW types.Vec2 { x: 0.0, y: 0.0 }
                        ELSE s.origin
                    END,
                ),
                pos: if(
                    e.to_x IS NOT NULL,
                    NEW types.Vec2 { x: e.to_x, y: e.to_y },
                    CASE
                        WHEN s IS types.DragIdle THEN NEW types.Vec2 { x: 0.0, y: 0.0 }
                        ELSE s.pos
                    END,
                ),
            }
            WHEN e.action = 'release' THEN NEW types.DragReleased {
                origin: if(
                    e.from_x IS NOT NULL,
                    NEW types.Vec2 { x: e.from_x, y: e.from_y },
                    CASE
                        WHEN s IS types.DragIdle THEN NEW types.Vec2 { x: 0.0, y: 0.0 }
                        ELSE s.origin
                    END,
                ),
                pos: if(
                    e.to_x IS NOT NULL,
                    NEW types.Vec2 { x: e.to_x, y: e.to_y },
                    CASE
                        WHEN s IS types.DragIdle THEN NEW types.Vec2 { x: 0.0, y: 0.0 }
                        ELSE s.pos
                    END,
                ),
            }
            ELSE NEW types.DragIdle {}
        END,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 3. Collisions & Domain Events (Reactive DAG, No Timers)
-- ============================================================================

DECLARE restarted BOOL DEFAULT FALSE;
SET restarted = avenger.previous.game.phase IS PhaseLost AND drag IS types.DragReleased;

DECLARE new_field BOOL DEFAULT FALSE;
SET new_field = restarted
    OR (tick.now IS NOT NULL
        AND 0
            = (
                FROM avenger.previous.ground
                |> AGGREGATE count(*)
            ))
    OR (avenger.previous.game.phase IS PhaseCleared
        AND (avenger.previous.game.phase.rest + tick.dt >= rest_time
            OR drag IS types.DragReleased));

DECLARE launch LaunchCmd DEFAULT NEW NoLaunch {};
SET launch = CASE
    WHEN drag IS types.DragReleased
        AND NOT restarted
        AND NOT new_field
        AND avenger.previous.game.phase IS PhasePlaying THEN WITH(
            loaded AS (
                FROM avenger.previous.ammo AS a
                |> JOIN rock_types AS rt ON rt.kind = a.kind
                |> AGGREGATE min_by(STRUCT(rt.radius, rt.color), a.ord)
            ),
            in_flight AS (
                FROM avenger.previous.shells
                |> AGGREGATE count(*)
            ),
            raw_pull AS sqrt(math.dist_sq(drag.origin, drag.pos)),
            pull AS math.pull_length(drag.origin, drag.pos, most_pull),
            ux AS if(raw_pull > 1e-6, (drag.origin.x - drag.pos.x) / raw_pull, 1.0),
            uy AS if(raw_pull > 1e-6, (drag.origin.y - drag.pos.y) / raw_pull, 0.0),
            r AS ifnull(loaded.radius, ref_radius),
            speed AS power * pull * (ref_radius / r),
            if(
                loaded IS NOT NULL AND in_flight < most_shells AND raw_pull >= least_pull,
                NEW FireLaunch {
                    pos: NEW types.Vec2 {
                        x: pivot_x - pull * ux * 0.55,
                        y: pivot_y - pull * uy * 0.55,
                    },
                    vel: NEW types.Vec2 { x: speed * ux, y: speed * uy },
                    radius: r,
                    color: ifnull(loaded.color, '#cbd5e1'),
                },
                NEW NoLaunch {},
            )
        )
    ELSE NEW NoLaunch {}
END;

-- Unscheduled swept shell collisions.
CREATE TABLE hits AS (
    FROM avenger.previous.shells AS shell
    |> WHERE tick.now IS NOT NULL
        AND NOT new_field
        AND abs(shell.pos.x - shell.prev_pos.x) + abs(shell.pos.y - shell.prev_pos.y) > 1e-6
    |> EXTEND
        st_makeline(
            st_point(shell.prev_pos.x, shell.prev_pos.y),
            st_point(shell.pos.x, shell.pos.y),
        ) AS path,
        st_point(shell.prev_pos.x, shell.prev_pos.y) AS start,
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
            |> SELECT target_box(pos.x, pos.y) AS solid
           )
       ) AS solids
    |> WHERE st_intersects(path, solids.solid)
    |> EXTEND st_closestpoint(st_intersection(path, solids.solid), start) AS place
    |> WHERE st_x(place) IS NOT NULL
    |> EXTEND st_distance(place, start) AS run
    |> AGGREGATE
        any_value(STRUCT(st_x(place) AS x, st_y(place) AS y) HAVING MIN run) AS place,
        any_value(
            math.clamp(
                blast_scale
                    * shell.radius
                    * sqrt(shell.vel.x * shell.vel.x + shell.vel.y * shell.vel.y),
                7.0,
                38.0,
            ),
        ) AS blast,
       GROUP BY shell.id AS shell
    |> SELECT shell, place.x, place.y, blast
);

-- Unscheduled crater carving.
CREATE TABLE carved AS (
    FROM hits
    |> AGGREGATE st_union_agg(st_buffer(st_point(x, y), blast, 5)) AS hole
    |> WHERE tick.now IS NOT NULL AND hole IS NOT NULL AND NOT new_field
    |> CROSS JOIN avenger.previous.ground AS old
    |> EXTEND st_difference(old.shape, hole) AS diff
    |> CROSS JOIN UNNEST(st_dump(diff)) AS part
    |> WHERE st_area(part.geom) >= min_chunk_area
    |> SELECT part.geom, st_ymax(part.geom) >= field_height - 0.5 AS grounded
);

-- Past-tense domain event stream emitted on shell detonations.
CREATE STREAM shell_exploded (pos types.Body);

INSERT INTO shell_exploded
FROM hits
|> WHERE NOT new_field
|> SELECT NEW types.Body { x: hits.x, y: hits.y, radius: hits.blast } AS pos;

-- ============================================================================
-- 4. Entity Systems (Unscheduled Archetype Tables)
-- ============================================================================

CREATE TABLE chunks (shape GEOMETRY, vy FLOAT64, landed BOOL) AS (
    FROM avenger.previous.chunks AS old
    |> WHERE NOT old.landed AND NOT new_field
    |> EXTEND least(old.vy * tick.dt, greatest(field_height - st_ymax(old.shape), 0.0)) AS step_y
    |> EXTEND st_translate(old.shape, 0.0, step_y) AS moved
    |> CROSS JOIN avenger.previous.ground AS ground
    |> SELECT
        moved AS shape,
        old.vy + gravity * tick.dt AS vy,
        st_ymax(moved) >= field_height - 0.5 OR st_intersects(moved, ground.shape) AS landed,
    |> UNION ALL (
        FROM carved
        |> WHERE NOT grounded
        |> SELECT geom AS shape, 20.0 AS vy, FALSE AS landed
       )
);

DECLARE changed BOOL DEFAULT FALSE;
SET changed = 0
    < (
        FROM carved
        |> AGGREGATE count(*)
    )
        + (
            FROM chunks
            |> WHERE landed
            |> AGGREGATE count(*)
        );

CREATE TABLE ground (shape GEOMETRY) AS (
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
        FROM one_row
        |> WHERE new_field
        |> EXTEND
            rand() * 6.28 AS wide,
            rand() * 6.28 AS middle,
            rand() * 6.28 AS fine,
            least(1.0 + if(restarted, 0, avenger.previous.game.field) * 0.1, 1.5) AS steep,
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
                ELSE math.clamp(
                    166.0
                        - (28.0 * sin(px / 68.0 + wide)
                            + 16.0 * sin(px / 30.0 + middle)
                            + 6.0 * sin(px / 13.0 + fine))
                            * steep
                            * math.clamp((px - 85.0) / 55.0, 0.0, 1.0),
                    104.0,
                    218.0,
                )
            END AS py,
        |> AGGREGATE st_makeline_agg(st_point(px, py) ORDER BY step) AS ring
        |> WHERE ring IS NOT NULL
        |> SELECT st_makepolygon(ring) AS shape
       )
);

CREATE TABLE targets (id INT64, pos types.Vec2, vel types.Vec2, buried BOOL) AS (
    FROM avenger.previous.targets AS old
    |> WHERE NOT new_field AND old.pos.y < field_height + 20
    |> LEFT JOIN hits ON st_dwithin(
        target_box(old.pos.x, old.pos.y),
        st_point(hits.x, hits.y),
        hits.blast,
       )
    |> WHERE hits.shell IS NULL
    |> CROSS JOIN ground
    |> EXTEND old.vel.y != 0 OR changed AS check_ground
    |> EXTEND
        if(
            check_ground,
            old.buried AND st_intersects(ground.shape, st_point(old.pos.x, old.pos.y - 6.0)),
            TRUE,
        ) AS embedded,
        if(check_ground, surface(ground.shape, old.pos.x, old.pos.y - 4.0), old.pos.y) AS floor,
        old.pos.y + old.vel.y * tick.dt AS fallen,
    |> SELECT
        old.id,
        NEW types.Vec2 {
            x: old.pos.x,
            y: CASE
                WHEN embedded THEN old.pos.y
                WHEN floor IS NULL OR fallen < floor THEN fallen
                ELSE floor
            END,
        } AS pos,
        NEW types.Vec2 {
            x: 0.0,
            y: CASE
                WHEN embedded THEN 0.0
                WHEN floor IS NULL OR fallen < floor THEN old.vel.y + gravity * tick.dt
                ELSE 0.0
            END,
        } AS vel,
        old.buried,
    |> UNION ALL (
        FROM one_row
        |> WHERE new_field
        |> EXTEND if(restarted, 1, avenger.previous.game.field + 1) AS next_field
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
            NEW types.Vec2 {
                x: x,
                y: if(buried, least(top_y + depth, field_height - 14.0), top_y),
            } AS pos,
            NEW types.Vec2 { x: 0.0, y: 0.0 } AS vel,
            buried,
       )
);

CREATE TABLE ammo (ord INT64, kind RockKind) AS (
    FROM avenger.previous.ammo AS a
    |> WHERE NOT new_field
        AND (NOT (launch IS FireLaunch)
            OR a.ord
                > (
                    FROM avenger.previous.ammo
                    |> AGGREGATE min(ord)
                ))
    |> SELECT a.ord, a.kind
    |> UNION ALL (
        FROM one_row
        |> WHERE new_field
        |> EXTEND if(restarted, 1, avenger.previous.game.field + 1) AS next_field
        |> EXTEND
            if(next_field = 1, 3, least(2 + CAST(floor((next_field - 1) / 3) AS INT64), 3))
                + 2 * least(CAST(floor(next_field / 2) AS INT64), 3)
                + 2 AS budget,
        |> CROSS JOIN UNNEST(generate_array(1, 11)) AS ord
        |> WHERE ord <= budget
        |> SELECT
            ord,
            ARRAY<RockKind>[
                'medium',
                'heavy',
                'small',
                'medium',
                'heavy',
                'small',
                'heavy',
                'medium',
                'small',
                'heavy',
                'medium',
            ][offset(mod(ord - 1 + next_field - 1, 11))] AS kind,
       )
);

CREATE TABLE shells (
    id INT64,
    prev_pos types.Vec2,
    pos types.Vec2,
    vel types.Vec2,
    radius FLOAT64,
    color STRING,
) AS (
    FROM avenger.previous.shells AS old
    |> WHERE NOT new_field
        AND old.pos.x BETWEEN -20 AND field_width + 20
        AND old.pos.y < field_height + 20
    |> WHERE NOT EXISTS (
        FROM hits
        |> WHERE hits.shell = old.id
       )
    |> SET prev_pos = pos
    |> CALL physics.integrate_pos(tick.dt)
    |> CALL physics.apply_gravity(gravity, tick.dt)
    |> UNION ALL (
        FROM one_row
        |> CASE
            WHEN launch IS FireLaunch THEN (
                |> SELECT
                    unix_micros(tick.now) AS id,
                    launch.pos AS prev_pos,
                    NEW types.Vec2 {
                        x: launch.pos.x + launch.vel.x * tick.dt,
                        y: launch.pos.y + launch.vel.y * tick.dt,
                    } AS pos,
                    launch.vel AS vel,
                    launch.radius,
                    launch.color,
            )
            ELSE (
                |> WHERE FALSE
                |> SELECT
                    CAST(NULL AS INT64) AS id,
                    NEW types.Vec2 { x: 0.0, y: 0.0 } AS prev_pos,
                    NEW types.Vec2 { x: 0.0, y: 0.0 } AS pos,
                    NEW types.Vec2 { x: 0.0, y: 0.0 } AS vel,
                    0.0 AS radius,
                    '' AS color,
            )
        END
       )
);

CREATE TABLE flashes (pos types.Body, age FLOAT64) AS (
    FROM avenger.previous.flashes
    |> WHERE NOT new_field
    |> CALL fx.age_and_prune(flash_life, tick.dt)
    |> UNION ALL (
        FROM stream_new(shell_exploded)
        |> WHERE NOT new_field
        |> SELECT pos, 0.0 AS age
       )
);

-- ============================================================================
-- 5. Game State (AppState Reducer)
-- ============================================================================

DECLARE game GameState DEFAULT NEW GameState {
    phase: NEW PhasePlaying {},
    field: 0,
    score: 0,
};
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        if(restarted, 1, old.field + if(new_field, 1, 0)) AS next_field,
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
        NOT new_field AND old.phase IS PhasePlaying AND remaining_targets = 0 AS just_cleared,
        NOT new_field
            AND old.phase IS PhasePlaying
            AND remaining_targets > 0
            AND remaining_ammo = 0
            AND flying_shells = 0 AS just_lost,
    |> SELECT replace_fields(
        old,
        CASE
            WHEN new_field THEN NEW PhasePlaying {}
            WHEN just_cleared THEN NEW PhaseCleared {
                rest: tick.dt,
                bonus: remaining_ammo * 100,
            }
            WHEN just_lost THEN NEW PhaseLost {}
            WHEN old.phase IS PhaseCleared THEN replace_fields(
                old.phase,
                old.phase.rest + tick.dt AS rest,
            )
            ELSE old.phase
        END AS phase,
        next_field AS field,
        CASE
            WHEN restarted THEN 0
            WHEN just_cleared THEN old.score + target_points + remaining_ammo * 100
            ELSE old.score + target_points
        END AS score,
       )
);

-- ============================================================================
-- 6. Extract & Render (Pure View)
-- ============================================================================

DECLARE ammo_hud STRUCT<rocks_left INT64, rock_name STRING> DEFAULT STRUCT(0, CAST(NULL AS STRING));
SET ammo_hud = (
    FROM ammo AS a
    |> JOIN rock_types AS rt ON rt.kind = a.kind
    |> AGGREGATE count(*) AS rocks_left, min_by(rt.name, a.ord) AS rock_name
    |> SELECT AS STRUCT rocks_left, rock_name
);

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
    FROM targets
    |> CROSS JOIN shapes
    |> CROSS JOIN UNNEST(['body', 'aura']) AS part
    |> WHERE part = 'body' OR buried
    |> AGGREGATE mark_canvas_shape(
        geometry => if(
            part = 'body',
            target_box(pos.x, pos.y),
            st_translate(shapes.core_ring, pos.x, pos.y - 6.0),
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
    FROM ammo AS a
    |> JOIN rock_types AS rt ON rt.kind = a.kind
    |> WHERE game.phase IS PhasePlaying
    |> AGGREGATE min_by(STRUCT(rt.radius, rt.color), a.ord) AS loaded
    |> WHERE loaded IS NOT NULL
    |> CROSS JOIN shapes
    |> EXTEND
        if(drag IS types.DragPulling, sqrt(math.dist_sq(drag.origin, drag.pos)), 0.0) AS raw_pull,
        if(drag IS types.DragPulling, math.pull_length(drag.origin, drag.pos, most_pull), 0.0) AS pull,
    |> EXTEND
        if(
            drag IS types.DragPulling AND raw_pull > 1e-6,
            (drag.origin.x - drag.pos.x) / raw_pull,
            1.0,
        ) AS ux,
        if(
            drag IS types.DragPulling AND raw_pull > 1e-6,
            (drag.origin.y - drag.pos.y) / raw_pull,
            0.0,
        ) AS uy,
        power * pull * (ref_radius / loaded.radius) AS speed,
    |> EXTEND
        pivot_x - pull * ux * 0.55 AS ball_x,
        pivot_y - pull * uy * 0.55 AS ball_y,
        speed * ux AS vx,
        speed * uy AS vy,
    |> CROSS JOIN UNNEST(
        generate_array(0, if(drag IS types.DragPulling AND raw_pull >= least_pull, 14, 0)),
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
    FROM shells
    |> CROSS JOIN shapes
    |> AGGREGATE mark_canvas_shape(
        geometry => st_affine(shapes.unit_circle, radius, 0.0, 0.0, radius, pos.x, pos.y),
        fill => value(color),
        stroke => '#334155',
        stroke_width => 0.9,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS shot
) CROSS JOIN (
    FROM shells
    |> WHERE pos.y < 0 AND pos.x BETWEEN 4 AND field_width - 4
    |> CROSS JOIN shapes
    |> EXTEND greatest(0.45, 1.0 + pos.y / 450.0) AS s
    |> AGGREGATE mark_canvas_shape(
        geometry => st_affine(shapes.pip, s, 0.0, 0.0, s, pos.x, 24.0),
        fill => value(color),
        stroke => '#ffffff',
        stroke_width => 0.7,
        opacity => 0.85,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS sky_tracker
) CROSS JOIN (
    FROM flashes
    |> AGGREGATE fx.render_rings(
        pos,
        age,
        '#ffb347',
        flash_life,
        field_width,
        field_height,
       ) AS blast
) CROSS JOIN (
    FROM one_row
    |> SELECT
        ui.hud_strip(
            concat(
                'Score ',
                CAST(game.score AS STRING),
                '   ·   Rocks ',
                CAST(ifnull(ammo_hud.rocks_left, 0) AS STRING),
            ),
            if(
                game.phase IS PhasePlaying AND ammo_hud.rock_name IS NOT NULL,
                concat('Loaded: ', ammo_hud.rock_name, ' rock  ·  Drag back to sling'),
                NULL,
            ),
            concat('Field ', CAST(game.field AS STRING)),
            field_width,
            field_height,
            14.0,
            10.0,
            11.0,
            10.0,
            if(
                ifnull(ammo_hud.rocks_left, 0) <= 1 AND game.phase IS PhasePlaying,
                '#fca5a5',
                '#f4f1ff',
            ),
            '#cbd5e1',
        ) AS hud,
        ui.render_overlay(
            CASE
                WHEN game.phase IS PhaseCleared THEN NEW ui.OverlayBanner {
                    title: concat('Field ', CAST(game.field AS STRING), ' cleared!'),
                    subtitle: if(
                        game.phase.bonus > 0,
                        concat('Spare rocks bonus +', CAST(game.phase.bonus AS STRING)),
                        'Next field...',
                    ),
                    backdrop: FALSE,
                }
                WHEN game.phase IS PhaseLost THEN NEW ui.OverlayBanner {
                    title: 'Out of rocks',
                    subtitle: concat(
                        'Score ',
                        CAST(game.score AS STRING),
                        ' across ',
                        CAST(game.field AS STRING),
                        if(game.field = 1, ' field', ' fields'),
                        '  ·  Click to play again',
                    ),
                    backdrop: FALSE,
                }
                ELSE NEW ui.OverlayHidden {}
            END,
            field_width,
            field_height,
            title_size => 20.0,
            sub_size => 10.0,
            title_fill => '#ffffff',
            sub_fill => '#e2e8f0',
        ) AS overlay,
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
    hud,
    overlay,
    width => 960,
    height => 540,
   ) AS chart;
