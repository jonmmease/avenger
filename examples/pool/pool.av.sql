-- Pool: nine-ball for one player. Press the mouse button and drag to pull the cue back:
-- the shot goes the opposite way from the drag, and a longer drag is a harder shot. Release
-- to shoot. Balls bounce off each other and off the cushions, and leave through the pockets.
--
-- The cue ball must first touch the ball with the lowest number on the table. A shot that
-- does this and pockets the 9 wins, at any time. A shot is a foul when the cue ball first
-- touches another ball, touches no ball, or goes in a pocket. Three fouls lose, and each ball
-- that a shot without a foul pockets takes one foul away. A 9 that a foul pockets comes back
-- to its place. The score is the number of shots that the game took, and fewer is better.
--
-- Architecture (MVI + ECS):
--   1. Declarations: constants, persistent model state/preferences, and frame signals
--   2. Static world components (`rails`, `bumpers`, `pockets`, `shapes`, `rack`)
--   3. Intents (`drags` event stream via MATCH_RECOGNIZE)
--   4. Model reducer (clock, gesture fold, frame signals, shot trigger & rules)
--   5. ECS systems (`pairs`, `rolled`, `balls`, `pocketed`, `lowest_ball`, `aim`)
--   6. Pure view (canvas layers + cut-guide checkbox)

IMPORT MODULE avenger.controls.checkbox;

-- ============================================================================
-- 1. Declarations (Constants, Persistent Model State, Ephemeral Frame Signals)
-- ============================================================================

-- Constants: field dimensions, ball/pocket radii, table spots, shot & roll tuning.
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

-- Persistent model state & user preferences (carried across frames).
DECLARE show_cut_guide BOOL DEFAULT FALSE;
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE drag STRUCT<pressed BOOL, released BOOL, from_x FLOAT64, from_y FLOAT64, x FLOAT64, y FLOAT64> DEFAULT (
    FALSE,
    FALSE,
    0.0,
    0.0,
    0.0,
    0.0,
);
DECLARE game STRUCT<phase STRING, shots INT64, fouls INT64, note STRING> DEFAULT (
    'playing',
    0,
    0,
    '',
);
DECLARE turn STRUCT<active BOOL, target INT64, first INT64, scratch BOOL, nine BOOL, made INT64> DEFAULT (
    FALSE,
    1,
    0,
    FALSE,
    FALSE,
    0,
);

-- Ephemeral per-frame signals derived from previous state and new intents.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE still BOOL DEFAULT TRUE;
DECLARE cue_present BOOL DEFAULT FALSE;
DECLARE ended BOOL DEFAULT FALSE;
DECLARE foul STRING DEFAULT '';
DECLARE fresh BOOL DEFAULT FALSE;
DECLARE respot BOOL DEFAULT FALSE;
DECLARE shot STRUCT<fire BOOL, vx FLOAT64, vy FLOAT64> DEFAULT (FALSE, 0.0, 0.0);

-- ============================================================================
-- 2. Static World Components (ECS)
-- ============================================================================

-- The length of a drag vector, from the press point to the current pointer.
CREATE FUNCTION pull_length(
    ax FLOAT64,
    ay FLOAT64,
    px FLOAT64,
    py FLOAT64,
) RETURNS FLOAT64 AS (sqrt(pow(ax - px, 2) + pow(ay - py, 2)));

-- ECS system: apply constant cloth rolling friction and snap sub-threshold velocities to zero.
CREATE TABLE FUNCTION apply_friction(
    src ANY TABLE,
    vx COLUMN<FLOAT64> OF src,
    vy COLUMN<FLOAT64> OF src,
    decel FLOAT64,
    min_speed FLOAT64,
    step FLOAT64,
) AS (
    FROM src
    |> EXTEND sqrt(vx * vx + vy * vy) AS _speed
    |> EXTEND if(_speed - decel * step < min_speed, 0.0, (_speed - decel * step) / _speed) AS _keep
    |> SET COLUMN(vx) = vx * _keep, COLUMN(vy) = vy * _keep
    |> DROP _speed, _keep
);

-- The six cushions, with each polygon pre-expanded by one ball radius (`grown`) for swept
-- cushion collisions and aim raycasts. Each cushion is narrower at its face than at its back
-- so the gaps open toward the pockets.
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

-- All cushions grown by one ball radius as one geometry: the aim line stops at it.
CREATE TABLE bumpers (grown GEOMETRY) AS (
    FROM rails
    |> AGGREGATE st_union_agg(grown) AS grown
);

-- The six pockets with precomputed circle geometry.
CREATE TABLE pockets (id INT64, x FLOAT64, y FLOAT64, shape GEOMETRY) AS (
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
    |> SELECT id, place.x, place.y, st_buffer(st_point(place.x, place.y), pocket_radius, 6) AS shape
);

-- Origin-centered reusable geometry templates, translated per entity instead of calling
-- ST_Buffer or ST_Intersection every frame.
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

-- Starting positions and static appearance components for all ten balls (0 is the cue ball;
-- 1..9 form a diamond rack with the 1 at the front and the striped 9 in the center).
CREATE TABLE rack (id INT64, x FLOAT64, y FLOAT64, color STRING, striped BOOL) AS (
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
        foot_x + spot.line * (2 * radius + 0.1) * 0.8660254 AS x,
        middle_y + spot.place * (2 * radius + 0.1) AS y,
        spot.color,
        spot.striped,
    |> UNION ALL (
        FROM one_row
        |> SELECT 0 AS id, head_x AS x, middle_y AS y, '#f8f9fa' AS color, FALSE AS striped
       )
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Lift raw pointer events into self-contained drag intents: each row carries the press anchor
-- (`from_x`, `from_y`), the latest in-bounds pointer (`to_x`, `to_y`), and `drag_id`.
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
-- 4. Model Reducer (Frame Signals, Shot Trigger & Rules)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 1.0 / 60) OPTIONS (
    every = 'frame',
);

-- Fold the newest drag intent into current gesture state (no press-anchor bookkeeping needed).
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

SET still = 0
    = (
        FROM avenger.previous.balls
        |> WHERE vx != 0 OR vy != 0
        |> AGGREGATE count(*)
    ) OPTIONS (every = 'frame');

SET cue_present = 0
    < (
        FROM avenger.previous.balls
        |> WHERE id = 0
        |> AGGREGATE count(*)
    ) OPTIONS (every = 'frame');

-- A shot ends when all balls stop moving.
SET ended = avenger.previous.turn.active AND still OPTIONS (every = 'frame');

SET foul = CASE
    WHEN NOT ended THEN ''
    WHEN avenger.previous.turn.scratch THEN 'scratch'
    WHEN avenger.previous.turn.first = 0 THEN 'none'
    WHEN avenger.previous.turn.first != avenger.previous.turn.target THEN 'wrong'
    ELSE ''
END OPTIONS (every = 'frame');

-- Start a new rack on frame 0, or on click release after a game is won or lost (triggering on
-- release avoids firing an accidental shot from the restart click).
SET fresh = 0
    = (
        FROM avenger.previous.balls
        |> AGGREGATE count(*)
    )
    OR (avenger.previous.game.phase != 'playing' AND drag.released) OPTIONS (every = 'frame');

-- Fire a shot on release when the table has settled (NOT ended ensures respots completed first)
-- and the drag exceeds the minimum pull threshold.
SET shot = (
    FROM one_row
    |> EXTEND pull_length(drag.from_x, drag.from_y, drag.x, drag.y) AS pull
    |> SELECT AS STRUCT
        drag.released
            AND still
            AND NOT ended
            AND cue_present
            AND avenger.previous.game.phase = 'playing'
            AND NOT fresh
            AND pull >= least_pull AS fire,
        if(
            pull >= least_pull,
            power * least(pull, most_pull) * (drag.from_x - drag.x) / pull,
            0.0,
        ) AS vx,
        if(
            pull >= least_pull,
            power * least(pull, most_pull) * (drag.from_y - drag.y) / pull,
            0.0,
        ) AS vy,
) OPTIONS (every = 'frame');

-- Update persistent game status atomically.
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        CASE
            WHEN fresh THEN 0
            WHEN ended AND foul != '' THEN old.fouls + 1
            WHEN ended THEN greatest(old.fouls - avenger.previous.turn.made, 0)
            ELSE old.fouls
        END AS next_fouls,
    |> SELECT AS STRUCT
        CASE
            WHEN fresh THEN 'playing'
            WHEN ended AND foul = '' AND avenger.previous.turn.nine THEN 'won'
            WHEN ended AND next_fouls >= 3 THEN 'lost'
            ELSE old.phase
        END AS phase,
        CASE WHEN fresh THEN 0 WHEN shot.fire THEN old.shots + 1 ELSE old.shots END AS shots,
        next_fouls AS fouls,
        CASE
            WHEN fresh THEN ''
            WHEN foul = 'scratch' THEN 'Foul: the cue ball went in a pocket'
            WHEN foul = 'none' THEN 'Foul: the cue ball touched no ball'
            WHEN foul = 'wrong' THEN concat(
                'Foul: the cue ball touched the ',
                CAST(avenger.previous.turn.first AS STRING),
                ' before the ',
                CAST(avenger.previous.turn.target AS STRING),
            )
            WHEN ended THEN ''
            ELSE old.note
        END AS note,
) OPTIONS (every = 'frame');

SET respot = ended
    AND foul != ''
    AND avenger.previous.turn.nine
    AND game.phase = 'playing' OPTIONS (
    every = 'frame',
);

-- ============================================================================
-- 5. ECS Systems (Collision, Integration, Cushion Bounce, Lifecycle, Targeting)
-- ============================================================================

-- System 1: Continuous ball-ball collision detection. Skipped completely when all balls are
-- still, and ignores pairs where neither ball is moving.
CREATE TABLE pairs (
    ball INT64,
    other INT64,
    nx FLOAT64,
    ny FLOAT64,
    closing FLOAT64,
    overlap FLOAT64,
    touch_time FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.balls AS a
    |> WHERE NOT still AND NOT fresh
    |> JOIN avenger.previous.balls AS b ON b.id != a.id
        AND (a.vx != 0 OR a.vy != 0 OR b.vx != 0 OR b.vy != 0)
        AND st_dwithin(
            st_point(a.x, a.y),
            st_point(b.x, b.y),
            2 * radius + (sqrt(a.vx * a.vx + a.vy * a.vy) + sqrt(b.vx * b.vx + b.vy * b.vy)) * dt,
        )
    |> EXTEND a.x - b.x AS dx, a.y - b.y AS dy, a.vx - b.vx AS wx, a.vy - b.vy AS wy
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
    |> WHERE meet_time <= dt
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

-- System 2: Ball-ball impulses, energy clamping (`calm`), split-step integration around
-- `touch_time`, rolling friction, and pocket despawn.
CREATE TABLE rolled (
    id INT64,
    old_x FLOAT64,
    old_y FLOAT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    moved BOOL,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.balls AS a
    |> WHERE NOT fresh
    |> LEFT JOIN pairs ON pairs.ball = a.id
    |> AGGREGATE
        ifnull(sum(-(1 + ball_bounce) / 2 * closing * nx), 0.0) AS kick_x,
        ifnull(sum(-(1 + ball_bounce) / 2 * closing * ny), 0.0) AS kick_y,
        ifnull(sum(overlap / 2 * nx), 0.0) AS apart_x,
        ifnull(sum(overlap / 2 * ny), 0.0) AS apart_y,
        ifnull(min(touch_time), 0.0) AS t_hit,
       GROUP BY a.id AS ball, a.x AS old_x, a.y AS old_y, a.vx AS old_vx, a.vy AS old_vy
    |> EXTEND kick_x != 0 OR kick_y != 0 AS met
    |> EXTEND
        sum(if(met, old_vx * old_vx + old_vy * old_vy, 0.0)) OVER () AS energy_in,
        sum(if(met, pow(old_vx + kick_x, 2) + pow(old_vy + kick_y, 2), 0.0)) OVER () AS energy_out,
    |> EXTEND if(met AND energy_out > energy_in, sqrt(energy_in / energy_out), 1.0) AS calm
    |> EXTEND
        if(ball = 0 AND shot.fire, shot.vx, (old_vx + kick_x) * calm) AS vx,
        if(ball = 0 AND shot.fire, shot.vy, (old_vy + kick_y) * calm) AS vy,
    |> CALL apply_friction(vx, vy, slowing, stop_speed, dt)
    |> EXTEND
        if(met, t_hit, 0.0) AS split_t,
        vx != 0 OR vy != 0 OR apart_x != 0 OR apart_y != 0 AS moved,
    |> EXTEND
        old_x + apart_x + old_vx * split_t + vx * (dt - split_t) AS roll_x,
        old_y + apart_y + old_vy * split_t + vy * (dt - split_t) AS roll_y,
    |> EXTEND st_point(roll_x, roll_y) AS pos
    |> WHERE roll_x BETWEEN 16 AND 464 AND roll_y BETWEEN 21 AND 249
    |> LEFT JOIN pockets AS hole ON moved
        AND st_dwithin(st_point(hole.x, hole.y), pos, pocket_radius)
    |> WHERE hole.id IS NULL
    |> SELECT
        ball AS id,
        old_x,
        old_y,
        roll_x AS x,
        roll_y AS y,
        vx,
        vy,
        moved,
);

-- System 3: Swept cushion collision response, clear-spot respotting, and rack reset.
-- Testing the motion segment against `rails.grown` finds the true cloth-side impact point
-- (`hit`) so full-power shots cannot tunnel through corners or eject out the back of a rail.
CREATE TABLE balls (id INT64, x FLOAT64, y FLOAT64, vx FLOAT64, vy FLOAT64)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM rolled AS r
    |> EXTEND
        if(r.moved, st_point(r.old_x, r.old_y), NULL) AS old_pos,
        CASE
            WHEN NOT r.moved THEN NULL
            WHEN r.old_x = r.x AND r.old_y = r.y THEN st_point(r.old_x, r.old_y)
            ELSE st_makeline(st_point(r.old_x, r.old_y), st_point(r.x, r.y))
        END AS segment,
    |> LEFT JOIN rails ON r.moved AND st_intersects(rails.grown, segment)
    |> EXTEND
        st_closestpoint(st_intersection(segment, rails.grown), old_pos) AS hit,
    |> EXTEND
        st_closestpoint(st_exteriorring(rails.shape), hit) AS edge,
        if(st_intersects(rails.shape, hit), -1.0, 1.0) AS side,
    |> EXTEND
        sqrt(pow(st_x(hit) - st_x(edge), 2) + pow(st_y(hit) - st_y(edge), 2)) AS reach,
    |> EXTEND
        if(reach > 0, side * (st_x(hit) - st_x(edge)) / reach, 0.0) AS rx,
        if(reach > 0, side * (st_y(hit) - st_y(edge)) / reach, 0.0) AS ry,
    |> EXTEND
        greatest(radius - side * reach, 0.0) AS push,
        (r.x - st_x(hit)) * rx + (r.y - st_y(hit)) * ry AS rem_dot,
        least(r.vx * rx + r.vy * ry, 0.0) AS inward,
    |> EXTEND
        greatest(push - rem_dot, 0.0) - rail_bounce * least(rem_dot, 0.0) AS shift,
    |> AGGREGATE
        ifnull(sum(shift * rx), 0.0) AS out_x,
        ifnull(sum(shift * ry), 0.0) AS out_y,
        ifnull(sum(-(1 + rail_bounce) * inward * rx), 0.0) AS back_x,
        ifnull(sum(-(1 + rail_bounce) * inward * ry), 0.0) AS back_y,
       GROUP BY r.id, r.x, r.y, r.vx, r.vy
    |> SELECT
        id,
        x + out_x AS x,
        y + out_y AS y,
        vx + back_x AS vx,
        vy + back_y AS vy,
    -- Respot the cue ball at the nearest clear spot around the head spot once balls stop.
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
            st_point(b.x, b.y),
            2 * radius + 0.5,
           )
        |> WHERE b.id IS NULL
        |> AGGREGATE any_value(STRUCT(cx AS x, cy AS y) HAVING MIN (dx * dx + dy * dy)) AS spot
        |> WHERE spot IS NOT NULL
        |> SELECT 0 AS id, spot.x, spot.y, 0.0 AS vx, 0.0 AS vy
       )
    -- Respot the 9-ball after a foul: prefer the foot spot, then straight back toward the foot
    -- rail along the long string (standard nine-ball rule), falling back if blocked.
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
            st_point(b.x, b.y),
            2 * radius + 0.5,
           )
        |> WHERE b.id IS NULL
        |> EXTEND CASE
            WHEN dy = 0 AND dx >= 0 THEN dx
            WHEN dy = 0 THEN 1000.0 - dx
            ELSE 2000.0 + dx * dx + dy * dy
           END AS rank
        |> AGGREGATE any_value(STRUCT(cx AS x, cy AS y) HAVING MIN rank) AS spot
        |> WHERE spot IS NOT NULL
        |> SELECT 9 AS id, spot.x, spot.y, 0.0 AS vx, 0.0 AS vy
       )
    -- Fresh rack from the static `rack` component table.
    |> UNION ALL (
        FROM rack
        |> WHERE fresh
        |> SELECT id, x, y, 0.0 AS vx, 0.0 AS vy
       )
);

-- System 4: Lifecycle — detect balls that left the table this frame.
CREATE TABLE pocketed (id INT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.balls AS was
    |> LEFT JOIN balls AS here ON here.id = was.id
    |> WHERE here.id IS NULL
    |> SELECT was.id
);

-- System 5: Lowest remaining numbered ball (shared by rules, target ring, and HUD).
CREATE TABLE lowest_ball (id INT64, x FLOAT64, y FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM balls
    |> WHERE id > 0
    |> AGGREGATE min_by(STRUCT(id, x, y), id) AS low
    |> WHERE low IS NOT NULL
    |> SELECT low.id, low.x, low.y
);

-- Update active shot tracking from `pocketed`, `pairs`, and `lowest_ball`.
SET turn = (
    FROM pocketed
    |> AGGREGATE
        countif(id = 0) > 0 AS cue_gone,
        countif(id = 9) > 0 AS nine_gone,
        countif(id > 0) AS sunk,
    |> EXTEND avenger.previous.turn AS old, shot.fire OR fresh AS reset
    |> SELECT AS STRUCT
        CASE WHEN fresh OR ended THEN FALSE WHEN shot.fire THEN TRUE ELSE old.active END AS active,
        if(
            shot.fire,
            ifnull(
                (
                    FROM lowest_ball
                    |> SELECT id
                ),
                9,
            ),
            old.target,
        ) AS target,
        CASE
            WHEN reset THEN 0
            WHEN old.active AND old.first = 0 THEN ifnull(
                (
                    FROM pairs
                    |> WHERE ball = 0 AND closing < 0
                    |> AGGREGATE any_value(other HAVING MIN touch_time)
                ),
                0,
            )
            ELSE old.first
        END AS first,
        NOT reset AND (old.scratch OR (old.active AND cue_gone)) AS scratch,
        NOT reset AND (old.nine OR (old.active AND nine_gone)) AS nine,
        if(reset, 0, old.made + if(old.active, sunk, 0)) AS made,
) OPTIONS (every = 'frame');

-- System 6: Aim raycast while dragging. Prefilters candidate object balls with ST_DWithin and
-- translates the precomputed `grown_ball` template rather than unioning all balls every frame.
CREATE TABLE aim (
    x FLOAT64,
    y FLOAT64,
    ux FLOAT64,
    uy FLOAT64,
    pull FLOAT64,
    touch GEOMETRY,
    hit_x FLOAT64,
    hit_y FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM balls AS cue
    |> WHERE cue.id = 0 AND drag.pressed AND still AND NOT ended AND game.phase = 'playing'
    |> EXTEND pull_length(drag.from_x, drag.from_y, drag.x, drag.y) AS reach
    |> WHERE reach >= least_pull
    |> EXTEND (drag.from_x - drag.x) / reach AS ux, (drag.from_y - drag.y) / reach AS uy
    |> EXTEND
        st_point(cue.x, cue.y) AS start,
        st_makeline(st_point(cue.x, cue.y), st_point(cue.x + ux * 700, cue.y + uy * 700)) AS ray,
    |> CROSS JOIN shapes
    |> LEFT JOIN balls AS target ON target.id != 0
        AND st_dwithin(ray, st_point(target.x, target.y), 2 * radius)
    |> EXTEND
        st_closestpoint(
            st_intersection(ray, st_translate(shapes.grown_ball, target.x, target.y)),
            start,
        ) AS ball_hit,
    |> EXTEND st_distance(ball_hit, start) AS ball_dist
    |> AGGREGATE
        any_value(
            STRUCT(ball_hit AS pt, target.x AS tx, target.y AS ty),
            HAVING MIN ball_dist
        ) AS best_ball,
        any_value(start) AS start,
        any_value(ray) AS ray,
       GROUP BY cue.x, cue.y, ux, uy, reach
    |> CROSS JOIN bumpers
    |> EXTEND st_closestpoint(st_intersection(ray, bumpers.grown), start) AS at_rail
    |> EXTEND
        best_ball.pt IS NOT NULL
            AND (at_rail IS NULL
                OR st_distance(best_ball.pt, start) <= st_distance(at_rail, start)) AS hits_ball,
    |> SELECT
        x,
        y,
        ux,
        uy,
        least(reach, most_pull) AS pull,
        if(hits_ball, best_ball.pt, at_rail) AS touch,
        if(hits_ball, best_ball.tx, NULL) AS hit_x,
        if(hits_ball, best_ball.ty, NULL) AS hit_y,
);

-- ============================================================================
-- 6. Pure View (MVI)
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
    -- Aim path to first contact, ghost cue ball, and optional object-ball cut-line preview.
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
    -- Balls joined with static `rack` visual components and precomputed `shapes` templates.
    FROM balls
    |> JOIN rack ON rack.id = balls.id
    |> CROSS JOIN shapes
    |> CROSS JOIN UNNEST(['ball', 'band', 'spot']) AS part
    |> WHERE part = 'ball' OR (part = 'band' AND rack.striped) OR (part = 'spot' AND balls.id > 0)
    |> EXTEND
        CASE part
            WHEN 'ball' THEN st_translate(shapes.ball, balls.x, balls.y)
            WHEN 'band' THEN st_translate(shapes.band, balls.x, balls.y)
            ELSE st_translate(shapes.spot, balls.x, balls.y)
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
            x => balls.x,
            y => balls.y,
            text => if(part = 'spot', CAST(balls.id AS STRING), NULL),
            size => 4.4,
            fill => '#0b0b0b',
            font_weight => 'bold',
            interactive => FALSE,
        ),
       ) AS spheres
) CROSS JOIN (
    -- Target ring around the lowest-numbered ball on the table.
    FROM lowest_ball
    |> WHERE still AND game.phase = 'playing'
    |> CROSS JOIN shapes
    |> AGGREGATE mark_canvas_shape(
        geometry => st_translate(shapes.ring, lowest_ball.x, lowest_ball.y),
        stroke => '#ffffff',
        stroke_width => 0.8,
        opacity => 0.8,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS ring
) CROSS JOIN (
    -- Cue stick pulled back behind the cue ball proportionally to the drag.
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
) CROSS JOIN (
    FROM one_row
    |> AGGREGATE checkbox(&show_cut_guide, title => 'Cut guide') AS cut_toggle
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
    controls => [cut_toggle],
   ) AS chart
