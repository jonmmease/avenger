-- Pool: nine-ball for one player. Press the mouse button and drag to pull the cue back:
-- the shot goes the opposite way from the drag, and a longer drag is a harder shot. Release
-- to shoot. Balls bounce off each other and off the cushions, and leave through the pockets.
--
-- Architecture (MVI + Bevy-ECS + Streams):
--   1. Types, constants, and static world config (`rails`, `bumpers`, `pockets`, `shapes`, `rack`)
--   2. Time & MVI intents (`tick`, `intents` -> frame-coalesced `STREAM_REDUCE` `drag`)
--   3. Collisions & derived frame signals (`still`, `ended`, `foul`, `fresh`, `shot`, `pairs`, `rolled`)
--   4. Game state reducer (`game`, `turn`, `respot`)
--   5. Entity systems (`balls`, `pocketed`, `lowest_ball`, `aim`)
--   6. Pure view (canvas layers + hoisted cut-guide checkbox)

IMPORT MODULE avenger.controls.checkbox;
IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;

-- ============================================================================
-- 1. Types, Constants & Static World Config
-- ============================================================================

CREATE TYPE PoolPhase AS 'playing' | 'won' | 'lost';
CREATE TYPE GameState AS STRUCT<phase PoolPhase, shots INT64, fouls INT64, note STRING>;

CREATE TYPE TurnIdle AS STRUCT<kind 'idle'>;
CREATE TYPE TurnActive AS STRUCT<
    kind 'active',
    target INT64,
    first INT64,
    scratch BOOL,
    nine BOOL,
    made INT64,
>;
CREATE TYPE TurnState AS TurnIdle | TurnActive;

CREATE TYPE NoShot AS STRUCT<kind 'none'>;
CREATE TYPE FireShot AS STRUCT<kind 'fire', vel types.Vec2>;
CREATE TYPE ShotCmd AS NoShot | FireShot;

CREATE TYPE NoFoul AS STRUCT<kind 'none'>;
CREATE TYPE FoulScratch AS STRUCT<kind 'scratch'>;
CREATE TYPE FoulNoContact AS STRUCT<kind 'no_contact'>;
CREATE TYPE FoulWrongBall AS STRUCT<kind 'wrong_ball', first INT64, target INT64>;
CREATE TYPE Foul AS NoFoul | FoulScratch | FoulNoContact | FoulWrongBall;

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE radius FLOAT64 DEFAULT 5.0;
DECLARE pocket_radius FLOAT64 DEFAULT 9.0;
DECLARE head_x FLOAT64 DEFAULT 135.0;
DECLARE foot_x FLOAT64 DEFAULT 330.0;
DECLARE middle_y FLOAT64 DEFAULT 135.0;
DECLARE foot_spot_x FLOAT64 DEFAULT 330.0 + 2 * (2 * 5.0 + 0.1) * 0.8660254;
DECLARE power FLOAT64 DEFAULT 16.5;
DECLARE most_pull FLOAT64 DEFAULT 40.0;
DECLARE least_pull FLOAT64 DEFAULT 3.0;
DECLARE cut_guide_length FLOAT64 DEFAULT 45.0;
DECLARE slowing FLOAT64 DEFAULT 60.0;
DECLARE stop_speed FLOAT64 DEFAULT 3.0;
DECLARE ball_bounce FLOAT64 DEFAULT 0.95;
DECLARE rail_bounce FLOAT64 DEFAULT 0.75;

-- Hoisted user preference (Compose-style State Hoisting via WITH STREAM).
DECLARE show_cut_guide BOOL DEFAULT FALSE WITH STREAM;

-- The six cushions, pre-expanded by one ball radius (`grown`) for swept cushion collisions.
CREATE TABLE rails (id INT64, shape GEOMETRY, grown GEOMETRY) AS (
    FROM UNNEST(
        [
            'POLYGON ((43 35, 230 35, 233 25, 33 25, 43 35))',
            'POLYGON ((250 35, 437 35, 447 25, 247 25, 250 35))',
            'POLYGON ((43 235, 33 245, 233 245, 230 235, 43 235))',
            'POLYGON ((250 235, 247 245, 447 245, 437 235, 250 235))',
            'POLYGON ((30 48, 30 222, 20 232, 20 38, 30 48))',
            'POLYGON ((450 48, 460 38, 460 232, 450 222, 450 48))',
        ],
    ) AS wkt WITH OFFSET AS id
    |> EXTEND st_geomfromtext(wkt) AS shape
    |> SELECT id, shape, st_buffer(shape, radius, 4) AS grown
);

CREATE TABLE bumpers (grown GEOMETRY) AS (
    FROM rails
    |> AGGREGATE st_union_agg(grown) AS grown
);

CREATE TABLE pockets (id INT64, pos types.Vec2, shape GEOMETRY) AS (
    FROM UNNEST(
        [
            STRUCT(27.0 AS x, 32.0 AS y),
            STRUCT(453.0, 32.0),
            STRUCT(27.0, 238.0),
            STRUCT(453.0, 238.0),
            STRUCT(240.0, 28.0),
            STRUCT(240.0, 242.0),
        ],
    ) AS place WITH OFFSET AS id
    |> SELECT
        id,
        NEW types.Vec2 { x: place.x, y: place.y } AS pos,
        st_buffer(st_point(place.x, place.y), pocket_radius, 6) AS shape,
);

CREATE TABLE shapes (
    ball GEOMETRY,
    band GEOMETRY,
    spot GEOMETRY,
    ring GEOMETRY,
    ghost GEOMETRY,
    grown_ball GEOMETRY,
) AS (
    FROM one_row
    |> EXTEND st_buffer(st_point(0.0, 0.0), radius, 6) AS ball
    |> SELECT
        ball,
        st_intersection(ball, st_makeenvelope(-radius, -2.6, radius, 2.6)) AS band,
        st_buffer(st_point(0.0, 0.0), 2.5, 4) AS spot,
        st_exteriorring(st_buffer(st_point(0.0, 0.0), radius + 2.5, 6)) AS ring,
        st_exteriorring(ball) AS ghost,
        st_buffer(st_point(0.0, 0.0), 2 * radius, 6) AS grown_ball,
);

CREATE TABLE rack (id INT64, pos types.Vec2, color STRING, striped BOOL) AS (
    FROM UNNEST(
        [
            STRUCT(1 AS id, 0 AS line, 0.0 AS place, '#f4c20d' AS color, FALSE AS striped),
            STRUCT(2, 1, -0.5, '#1d4ed8', FALSE),
            STRUCT(3, 1, 0.5, '#dc2626', FALSE),
            STRUCT(4, 2, -1.0, '#7c3aed', FALSE),
            STRUCT(9, 2, 0.0, '#f8f9fa', TRUE),
            STRUCT(5, 2, 1.0, '#f97316', FALSE),
            STRUCT(6, 3, -0.5, '#15803d', FALSE),
            STRUCT(7, 3, 0.5, '#7f1d1d', FALSE),
            STRUCT(8, 4, 0.0, '#111827', FALSE),
        ],
    ) AS spot
    |> SELECT
        spot.id,
        NEW types.Vec2 {
            x: foot_x + spot.line * (2 * radius + 0.1) * 0.8660254,
            y: middle_y + spot.place * (2 * radius + 0.1),
        } AS pos,
        spot.color,
        spot.striped,
    |> UNION ALL (
        FROM one_row
        |> SELECT
            0 AS id,
            NEW types.Vec2 { x: head_x, y: middle_y } AS pos,
            '#f8f9fa' AS color,
            FALSE AS striped,
       )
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
        dt: least(timestamp_diff(now, avenger.previous.tick.now, MICROSECOND) / 1e6, 1.0 / 60),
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
-- 3. Collisions & Frame Signals (Reactive DAG, No Timers)
-- ============================================================================

DECLARE still BOOL DEFAULT TRUE;
SET still = tick.now IS NOT NULL
    AND 0
        = (
            FROM avenger.previous.balls
            |> WHERE vel.x != 0 OR vel.y != 0
            |> AGGREGATE count(*)
        );

DECLARE cue_present BOOL DEFAULT FALSE;
SET cue_present = tick.now IS NOT NULL
    AND 0
        < (
            FROM avenger.previous.balls
            |> WHERE id = 0
            |> AGGREGATE count(*)
        );

DECLARE ended BOOL DEFAULT FALSE;
SET ended = tick.now IS NOT NULL AND avenger.previous.turn IS TurnActive AND still;

DECLARE foul Foul DEFAULT NEW NoFoul {};
SET foul = CASE
    WHEN NOT ended THEN NEW NoFoul {}
    WHEN avenger.previous.turn IS TurnActive THEN CASE
        WHEN avenger.previous.turn.scratch THEN NEW FoulScratch {}
        WHEN avenger.previous.turn.first = 0 THEN NEW FoulNoContact {}
        WHEN avenger.previous.turn.first != avenger.previous.turn.target THEN NEW FoulWrongBall {
            first: avenger.previous.turn.first,
            target: avenger.previous.turn.target,
        }
        ELSE NEW NoFoul {}
    END
    ELSE NEW NoFoul {}
END;

DECLARE fresh BOOL DEFAULT FALSE;
SET fresh = (tick.now IS NOT NULL
    AND 0
        = (
            FROM avenger.previous.balls
            |> AGGREGATE count(*)
        ))
    OR (avenger.previous.game.phase != 'playing' AND drag IS types.DragReleased);

DECLARE shot ShotCmd DEFAULT NEW NoShot {};
SET shot = CASE
    WHEN drag IS types.DragReleased
        AND still
        AND NOT ended
        AND cue_present
        AND avenger.previous.game.phase = 'playing'
        AND NOT fresh THEN WITH(
            raw_pull AS sqrt(math.dist_sq(drag.origin, drag.pos)),
            pull AS math.pull_length(drag.origin, drag.pos, most_pull),
            if(
                raw_pull >= least_pull,
                NEW FireShot {
                    vel: NEW types.Vec2 {
                        x: power * pull * (drag.origin.x - drag.pos.x) / raw_pull,
                        y: power * pull * (drag.origin.y - drag.pos.y) / raw_pull,
                    },
                },
                NEW NoShot {},
            )
        )
    ELSE NEW NoShot {}
END;

-- Unscheduled continuous ball-ball collision detection.
CREATE TABLE pairs AS (
    FROM avenger.previous.balls AS a
    |> WHERE tick.now IS NOT NULL AND NOT still AND NOT fresh
    |> JOIN avenger.previous.balls AS b ON b.id != a.id
        AND (a.vel.x != 0 OR a.vel.y != 0 OR b.vel.x != 0 OR b.vel.y != 0)
        AND st_dwithin(
            st_point(a.pos.x, a.pos.y),
            st_point(b.pos.x, b.pos.y),
            2 * radius
                + (sqrt(a.vel.x * a.vel.x + a.vel.y * a.vel.y)
                    + sqrt(b.vel.x * b.vel.x + b.vel.y * b.vel.y))
                    * tick.dt,
        )
    |> EXTEND
        a.pos.x - b.pos.x AS dx,
        a.pos.y - b.pos.y AS dy,
        a.vel.x - b.vel.x AS wx,
        a.vel.y - b.vel.y AS wy,
    |> EXTEND
        wx * wx + wy * wy AS qa,
        2 * (dx * wx + dy * wy) AS qb,
        dx * dx + dy * dy - 4 * radius * radius AS qc,
    |> EXTEND CASE
        WHEN qc <= 0 THEN 0.0
        WHEN qa > 0 AND qb < 0 AND qb * qb - 4 * qa * qc >= 0 THEN (-qb
            - sqrt(qb * qb - 4 * qa * qc))
            / (2 * qa)
       END AS meet_time
    |> WHERE meet_time <= tick.dt
    |> EXTEND dx + wx * meet_time AS tx, dy + wy * meet_time AS ty, sqrt(dx * dx + dy * dy) AS gap
    |> EXTEND sqrt(tx * tx + ty * ty) AS apart
    |> EXTEND if(apart > 0, tx / apart, 1.0) AS ux, if(apart > 0, ty / apart, 0.0) AS uy
    |> SELECT
        a.id AS ball,
        b.id AS other,
        ux AS nx,
        uy AS ny,
        least(wx * ux + wy * uy, 0.0) AS closing,
        if(qc < 0, 2 * radius - gap, 0.0) AS overlap,
        meet_time AS touch_time,
);

-- Unscheduled ball-ball impulses, rolling friction, split-step integration, and pocket despawn.
CREATE TABLE rolled AS (
    FROM avenger.previous.balls AS a
    |> WHERE tick.now IS NOT NULL AND NOT fresh
    |> LEFT JOIN pairs ON pairs.ball = a.id
    |> AGGREGATE
        ifnull(sum(-(1 + ball_bounce) / 2 * closing * nx), 0.0) AS kick_x,
        ifnull(sum(-(1 + ball_bounce) / 2 * closing * ny), 0.0) AS kick_y,
        ifnull(sum(overlap / 2 * nx), 0.0) AS apart_x,
        ifnull(sum(overlap / 2 * ny), 0.0) AS apart_y,
        ifnull(min(touch_time), 0.0) AS t_hit,
       GROUP BY a.id AS ball, a.pos AS old_pos, a.vel AS old_vel
    |> EXTEND kick_x != 0 OR kick_y != 0 AS met
    |> EXTEND
        sum(if(met, old_vel.x * old_vel.x + old_vel.y * old_vel.y, 0.0)) OVER () AS energy_in,
        sum(if(met, pow(old_vel.x + kick_x, 2) + pow(old_vel.y + kick_y, 2), 0.0)) OVER (
        ) AS energy_out,
    |> EXTEND if(met AND energy_out > energy_in, sqrt(energy_in / energy_out), 1.0) AS calm
    |> EXTEND
        if(
            ball = 0 AND shot IS FireShot,
            shot.vel,
            NEW types.Vec2 { x: (old_vel.x + kick_x) * calm, y: (old_vel.y + kick_y) * calm },
        ) AS vel,
    |> CALL physics.apply_friction(slowing, tick.dt)
    |> EXTEND sqrt(vel.x * vel.x + vel.y * vel.y) < stop_speed AS stopped
    |> SET
        vel.x = if(stopped, 0.0, vel.x),
        vel.y = if(stopped, 0.0, vel.y),
    |> EXTEND
        if(met, t_hit, 0.0) AS split_t,
        vel.x != 0 OR vel.y != 0 OR apart_x != 0 OR apart_y != 0 AS moved,
    |> EXTEND
        old_pos.x + apart_x + old_vel.x * split_t + vel.x * (tick.dt - split_t) AS roll_x,
        old_pos.y + apart_y + old_vel.y * split_t + vel.y * (tick.dt - split_t) AS roll_y,
    |> EXTEND st_point(roll_x, roll_y) AS pt
    |> WHERE roll_x BETWEEN 16 AND 464 AND roll_y BETWEEN 21 AND 249
    |> LEFT JOIN pockets AS hole ON moved
        AND st_dwithin(st_point(hole.pos.x, hole.pos.y), pt, pocket_radius)
    |> WHERE hole.id IS NULL
    |> SELECT
        ball AS id,
        old_pos,
        NEW types.Vec2 { x: roll_x, y: roll_y } AS pos,
        vel,
        moved,
);

-- ============================================================================
-- 4. Game State (AppState Reducer & Rules)
-- ============================================================================

DECLARE game GameState DEFAULT NEW GameState {
    phase: 'playing',
    shots: 0,
    fouls: 0,
    note: '',
};
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        CASE
            WHEN fresh THEN 0
            WHEN ended AND NOT (foul IS NoFoul) THEN old.fouls + 1
            WHEN ended AND avenger.previous.turn IS TurnActive THEN greatest(
                old.fouls - avenger.previous.turn.made,
                0,
            )
            ELSE old.fouls
        END AS next_fouls,
    |> SELECT replace_fields(
        old,
        CASE
            WHEN fresh THEN 'playing'
            WHEN ended
                AND foul IS NoFoul
                AND avenger.previous.turn IS TurnActive
                AND avenger.previous.turn.nine THEN 'won'
            WHEN ended AND next_fouls >= 3 THEN 'lost'
            ELSE old.phase
        END AS phase,
        CASE WHEN fresh THEN 0 WHEN shot IS FireShot THEN old.shots + 1 ELSE old.shots END AS shots,
        next_fouls AS fouls,
        CASE
            WHEN fresh THEN ''
            WHEN foul IS FoulScratch THEN 'Foul: the cue ball went in a pocket'
            WHEN foul IS FoulNoContact THEN 'Foul: the cue ball touched no ball'
            WHEN foul IS FoulWrongBall THEN concat(
                'Foul: the cue ball touched the ',
                CAST(foul.first AS STRING),
                ' before the ',
                CAST(foul.target AS STRING),
            )
            WHEN ended THEN ''
            ELSE old.note
        END AS note,
       )
);

DECLARE respot BOOL DEFAULT FALSE;
SET respot = ended
    AND NOT (foul IS NoFoul)
    AND avenger.previous.turn IS TurnActive
    AND avenger.previous.turn.nine
    AND game.phase = 'playing';

-- ============================================================================
-- 5. Entity Systems (Swept Cushion Bounce, Respotting, Lifecycle, Aim)
-- ============================================================================

CREATE TABLE balls (id INT64, pos types.Vec2, vel types.Vec2) AS (
    FROM rolled AS r
    |> EXTEND
        if(r.moved, st_point(r.old_pos.x, r.old_pos.y), NULL) AS old_pt,
        CASE
            WHEN NOT r.moved THEN NULL
            WHEN r.old_pos.x = r.pos.x AND r.old_pos.y = r.pos.y THEN st_point(
                r.old_pos.x,
                r.old_pos.y,
            )
            ELSE st_makeline(st_point(r.old_pos.x, r.old_pos.y), st_point(r.pos.x, r.pos.y))
        END AS segment,
    |> LEFT JOIN rails ON r.moved AND st_intersects(rails.grown, segment)
    |> EXTEND st_closestpoint(st_intersection(segment, rails.grown), old_pt) AS hit
    |> EXTEND
        st_closestpoint(st_exteriorring(rails.shape), hit) AS edge,
        if(st_intersects(rails.shape, hit), -1.0, 1.0) AS side,
    |> EXTEND sqrt(pow(st_x(hit) - st_x(edge), 2) + pow(st_y(hit) - st_y(edge), 2)) AS reach
    |> EXTEND
        if(reach > 0, side * (st_x(hit) - st_x(edge)) / reach, 0.0) AS rx,
        if(reach > 0, side * (st_y(hit) - st_y(edge)) / reach, 0.0) AS ry,
    |> EXTEND
        greatest(radius - side * reach, 0.0) AS push,
        (r.pos.x - st_x(hit)) * rx + (r.pos.y - st_y(hit)) * ry AS rem_dot,
        least(r.vel.x * rx + r.vel.y * ry, 0.0) AS inward,
    |> EXTEND greatest(push - rem_dot, 0.0) - rail_bounce * least(rem_dot, 0.0) AS shift
    |> AGGREGATE
        ifnull(sum(shift * rx), 0.0) AS out_x,
        ifnull(sum(shift * ry), 0.0) AS out_y,
        ifnull(sum(-(1 + rail_bounce) * inward * rx), 0.0) AS back_x,
        ifnull(sum(-(1 + rail_bounce) * inward * ry), 0.0) AS back_y,
       GROUP BY r.id, r.pos, r.vel
    |> SELECT
        id,
        NEW types.Vec2 { x: pos.x + out_x, y: pos.y + out_y } AS pos,
        NEW types.Vec2 { x: vel.x + back_x, y: vel.y + back_y } AS vel,
    |> UNION ALL (
        FROM UNNEST(
            [0.0, -11.0, 11.0, -22.0, 22.0, -33.0, 33.0, -44.0, 44.0, -55.0, 55.0, -66.0, 66.0],
        ) AS dx
        |> CROSS JOIN UNNEST([0.0, -11.0, 11.0, -22.0, 22.0, -33.0, 33.0]) AS dy
        |> WHERE still AND NOT fresh AND NOT cue_present
        |> EXTEND head_x + dx AS cx, middle_y + dy AS cy
        |> WHERE cx BETWEEN 40 AND 210 AND cy BETWEEN 45 AND 225
        |> LEFT JOIN avenger.previous.balls AS b ON st_dwithin(
            st_point(cx, cy),
            st_point(b.pos.x, b.pos.y),
            2 * radius + 0.5,
           )
        |> WHERE b.id IS NULL
        |> AGGREGATE any_value(
            NEW types.Vec2 { x: cx, y: cy },
            HAVING MIN (dx * dx + dy * dy)
           ) AS spot
        |> WHERE spot IS NOT NULL
        |> SELECT 0 AS id, spot AS pos, NEW types.Vec2 { x: 0.0, y: 0.0 } AS vel
       )
    |> UNION ALL (
        FROM UNNEST(
            [
                0.0,
                11.0,
                22.0,
                33.0,
                44.0,
                55.0,
                66.0,
                77.0,
                88.0,
                -11.0,
                -22.0,
                -33.0,
                -44.0,
                -55.0,
                -66.0,
            ],
        ) AS dx
        |> CROSS JOIN UNNEST([0.0, -11.0, 11.0, -22.0, 22.0, -33.0, 33.0]) AS dy
        |> WHERE respot
        |> EXTEND foot_spot_x + dx AS cx, middle_y + dy AS cy
        |> WHERE cx BETWEEN 240 AND 440 AND cy BETWEEN 45 AND 225
        |> LEFT JOIN avenger.previous.balls AS b ON st_dwithin(
            st_point(cx, cy),
            st_point(b.pos.x, b.pos.y),
            2 * radius + 0.5,
           )
        |> WHERE b.id IS NULL
        |> EXTEND CASE
            WHEN dy = 0 AND dx >= 0 THEN dx
            WHEN dy = 0 THEN 1000.0 - dx
            ELSE 2000.0 + dx * dx + dy * dy
           END AS rank
        |> AGGREGATE any_value(NEW types.Vec2 { x: cx, y: cy } HAVING MIN rank) AS spot
        |> WHERE spot IS NOT NULL
        |> SELECT 9 AS id, spot AS pos, NEW types.Vec2 { x: 0.0, y: 0.0 } AS vel
       )
    |> UNION ALL (
        FROM rack
        |> WHERE fresh
        |> SELECT id, pos, NEW types.Vec2 { x: 0.0, y: 0.0 } AS vel
       )
);

CREATE TABLE pocketed AS (
    FROM avenger.previous.balls AS was
    |> LEFT JOIN balls AS here ON here.id = was.id
    |> WHERE here.id IS NULL
    |> SELECT was.id
);

CREATE TABLE lowest_ball AS (
    FROM balls
    |> WHERE id > 0
    |> AGGREGATE min_by(STRUCT(id, pos), id) AS low
    |> WHERE low IS NOT NULL
    |> SELECT low.id, low.pos
);

DECLARE turn TurnState DEFAULT NEW TurnIdle {};
SET turn = (
    FROM pocketed
    |> AGGREGATE
        countif(id = 0) > 0 AS cue_gone,
        countif(id = 9) > 0 AS nine_gone,
        countif(id > 0) AS sunk,
    |> EXTEND avenger.previous.turn AS old
    |> SELECT CASE
        WHEN fresh OR ended THEN NEW TurnIdle {}
        WHEN shot IS FireShot THEN NEW TurnActive {
            target: ifnull(
                (
                    FROM lowest_ball
                    |> SELECT id
                ),
                9,
            ),
            first: 0,
            scratch: FALSE,
            nine: FALSE,
            made: 0,
        }
        WHEN old IS TurnActive THEN replace_fields(
            old,
            if(
                old.first = 0,
                ifnull(
                    (
                        FROM pairs
                        |> WHERE ball = 0 AND closing < 0
                        |> AGGREGATE any_value(other HAVING MIN touch_time)
                    ),
                    0,
                ),
                old.first,
            ) AS first,
            old.scratch OR cue_gone AS scratch,
            old.nine OR nine_gone AS nine,
            old.made + sunk AS made,
        )
        ELSE old
    END
);

CREATE TABLE aim AS (
    FROM balls AS cue
    |> WHERE cue.id = 0 AND still AND NOT ended AND game.phase = 'playing'
    |> CASE
        WHEN drag IS types.DragPulling THEN (
            |> EXTEND drag.origin AS drag_origin, drag.pos AS drag_pos
        )
        ELSE (
            |> WHERE FALSE
            |> EXTEND
                NEW types.Vec2 { x: 0.0, y: 0.0 } AS drag_origin,
                NEW types.Vec2 { x: 0.0, y: 0.0 } AS drag_pos,
        )
    END
    |> AS cue
    |> EXTEND
        sqrt(math.dist_sq(drag_origin, drag_pos)) AS reach,
        math.pull_length(drag_origin, drag_pos, most_pull) AS pull,
    |> WHERE reach >= least_pull
    |> EXTEND
        (drag_origin.x - drag_pos.x) / reach AS ux,
        (drag_origin.y - drag_pos.y) / reach AS uy,
    |> EXTEND
        st_point(cue.pos.x, cue.pos.y) AS start,
        st_makeline(
            st_point(cue.pos.x, cue.pos.y),
            st_point(cue.pos.x + ux * 700, cue.pos.y + uy * 700),
        ) AS ray,
    |> CROSS JOIN shapes
    |> LEFT JOIN balls AS target ON target.id != 0
        AND st_dwithin(ray, st_point(target.pos.x, target.pos.y), 2 * radius)
    |> EXTEND
        st_closestpoint(
            st_intersection(ray, st_translate(shapes.grown_ball, target.pos.x, target.pos.y)),
            start,
        ) AS ball_hit,
    |> EXTEND st_distance(ball_hit, start) AS ball_dist
    |> AGGREGATE
        any_value(
            STRUCT(ball_hit AS pt, target.pos.x AS tx, target.pos.y AS ty),
            HAVING MIN ball_dist
        ) AS best_ball,
        any_value(start) AS start,
        any_value(ray) AS ray,
       GROUP BY cue.pos, ux, uy, pull
    |> CROSS JOIN bumpers
    |> EXTEND st_closestpoint(st_intersection(ray, bumpers.grown), start) AS at_rail
    |> EXTEND
        best_ball.pt IS NOT NULL
            AND (at_rail IS NULL
                OR st_distance(best_ball.pt, start) <= st_distance(at_rail, start)) AS hits_ball,
    |> SELECT
        pos.x AS x,
        pos.y AS y,
        ux,
        uy,
        pull,
        if(hits_ball, best_ball.pt, at_rail) AS touch,
        if(hits_ball, best_ball.tx, NULL) AS hit_x,
        if(hits_ball, best_ball.ty, NULL) AS hit_y,
);

-- ============================================================================
-- 6. Extract & Render (Pure View + Hoisted Cut-Guide Control)
-- ============================================================================

FROM (
    FROM UNNEST(
        [
            STRUCT(
                'room' AS part,
                0.0 AS x1,
                0.0 AS y1,
                480.0 AS x2,
                270.0 AS y2,
                '#111827' AS color,
            ),
            STRUCT('wood', 10.0, 15.0, 470.0, 255.0, '#5b3a1e'),
            STRUCT('cloth', 20.0, 25.0, 460.0, 245.0, '#1f7a4d'),
        ],
    )
    |> AGGREGATE mark_canvas_shape(
        id => 'field',
        geometry => st_makeenvelope(x1, y1, x2, y2),
        fill => value(color),
        coord => canvas(view_box => [field_width, field_height]),
       ) AS bed
) CROSS JOIN (
    FROM rails
    |> AGGREGATE mark_canvas_shape(
        geometry => shape,
        fill => '#17603c',
        stroke => '#0f4028',
        stroke_width => 1,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS cushions
) CROSS JOIN (
    FROM pockets
    |> AGGREGATE mark_canvas_shape(
        geometry => shape,
        fill => '#0b0b0b',
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS holes
) CROSS JOIN (
    FROM aim
    |> WHERE touch IS NOT NULL
    |> CROSS JOIN shapes
    |> EXTEND
        st_x(touch) AS tx,
        st_y(touch) AS ty,
        sqrt(pow(hit_x - st_x(touch), 2) + pow(hit_y - st_y(touch), 2)) AS cut_len,
    |> CROSS JOIN UNNEST(['line', 'ghost', 'cut']) AS part
    |> WHERE part != 'cut' OR (show_cut_guide AND hit_x IS NOT NULL AND cut_len > 0)
    |> AGGREGATE mark_canvas_shape(
        geometry => CASE part
            WHEN 'line' THEN st_makeline(st_point(x, y), touch)
            WHEN 'ghost' THEN st_translate(shapes.ghost, tx, ty)
            ELSE st_makeline(
                st_point(hit_x, hit_y),
                st_point(
                    hit_x + if(cut_len > 0, (hit_x - tx) / cut_len, 0.0) * cut_guide_length,
                    hit_y + if(cut_len > 0, (hit_y - ty) / cut_len, 0.0) * cut_guide_length,
                ),
            )
        END,
        stroke => value(if(part = 'cut', '#fde047', '#ffffff')),
        stroke_width => 1,
        opacity => value(if(part = 'cut', 0.75, 0.55)),
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS guide
) CROSS JOIN (
    FROM balls
    |> JOIN rack ON rack.id = balls.id
    |> CROSS JOIN shapes
    |> CROSS JOIN UNNEST(['ball', 'band', 'spot']) AS part
    |> WHERE part = 'ball' OR (part = 'band' AND rack.striped) OR (part = 'spot' AND balls.id > 0)
    |> EXTEND
        CASE part
            WHEN 'ball' THEN st_translate(shapes.ball, balls.pos.x, balls.pos.y)
            WHEN 'band' THEN st_translate(shapes.band, balls.pos.x, balls.pos.y)
            ELSE st_translate(shapes.spot, balls.pos.x, balls.pos.y)
        END AS drawn,
        CASE part
            WHEN 'spot' THEN '#ffffff'
            WHEN 'band' THEN '#f4c20d'
            ELSE rack.color
        END AS fill_color,
    |> AGGREGATE layer(
        mark_canvas_shape(
            geometry => drawn,
            fill => value(fill_color),
            stroke => '#0b0b0b',
            stroke_width => value(if(part = 'ball', 0.6, 0.0)),
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
        ),
        mark_canvas_text(
            x => balls.pos.x,
            y => balls.pos.y,
            text => if(part = 'spot', CAST(balls.id AS STRING), NULL),
            size => 4.4,
            fill => '#0b0b0b',
            font_weight => 'bold',
            interactive => FALSE,
        ),
       ) AS spheres
) CROSS JOIN (
    FROM lowest_ball
    |> WHERE still AND game.phase = 'playing'
    |> CROSS JOIN shapes
    |> AGGREGATE mark_canvas_shape(
        geometry => st_translate(shapes.ring, lowest_ball.pos.x, lowest_ball.pos.y),
        stroke => '#ffffff',
        stroke_width => 0.8,
        opacity => 0.8,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS ring
) CROSS JOIN (
    FROM aim
    |> EXTEND radius + 2 + pull * 0.4 AS back
    |> AGGREGATE mark_canvas_shape(
        geometry => st_makeline(
            st_point(x - ux * back, y - uy * back),
            st_point(x - ux * (back + 120), y - uy * (back + 120)),
        ),
        stroke => '#e0b070',
        stroke_width => 2.5,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS stick
) CROSS JOIN (
    FROM one_row
    |> LEFT JOIN lowest_ball ON TRUE
    |> CROSS JOIN UNNEST(
        [
            STRUCT(
                if(
                    lowest_ball.id IS NULL OR game.phase != 'playing',
                    '',
                    concat('Touch the ', CAST(lowest_ball.id AS STRING), ' first'),
                ) AS label,
                12.0 AS x,
                8.0 AS y,
                8.0 AS size,
                '#f4f1ff' AS fill,
                'left' AS align,
            ),
            STRUCT(
                concat(
                    'Shots: ',
                    CAST(game.shots AS STRING),
                    '  ·  Fouls: ',
                    CAST(game.fouls AS STRING),
                    ' of 3',
                ),
                field_width - 12,
                8.0,
                8.0,
                '#f4f1ff',
                'right',
            ),
            STRUCT(
                CASE
                    WHEN game.note != '' THEN game.note
                    WHEN game.phase = 'playing' THEN 'Drag back and release to shoot'
                    ELSE ''
                END,
                field_width / 2,
                8.0,
                8.0,
                if(game.note = '', '#d6d3d1', '#fca5a5'),
                'center',
            ),
            STRUCT(
                CASE game.phase
                    WHEN 'won' THEN concat(
                        'You pocketed the 9 in ',
                        CAST(game.shots AS STRING),
                        if(game.shots = 1, ' shot', ' shots'),
                    )
                    WHEN 'lost' THEN 'Three fouls'
                    ELSE ''
                END,
                field_width / 2,
                120.0,
                20.0,
                '#ffffff',
                'center',
            ),
            STRUCT(
                if(game.phase = 'playing', '', 'Click for a new rack'),
                field_width / 2,
                142.0,
                9.0,
                '#e0e1dd',
                'center',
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
    bed,
    cushions,
    holes,
    guide,
    ring,
    spheres,
    stick,
    words,
    width => 1440,
    height => 810,
    controls => [checkbox(show_cut_guide, &show_cut_guide, label => 'Cut guide')],
   ) AS chart;
