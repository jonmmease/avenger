-- Slice: a Fruit Ninja-style polygon-slicing game.
-- Hold the mouse button and swipe across flying fruit to slice polygons in real time.
--
-- Architecture (MVI + Bevy-ECS + Streams):
--   1. Types, constants, and static world config (`outlines`, `shapes`)
--   2. Time & MVI intents (`tick`, `intents` -> frame-coalesced `STREAM_REDUCE` `pointer`)
--   3. Collisions & domain events (`trail`, `blades`, `sweeps`, `bombed`, `cuts`, `slice_bursts`)
--   4. Game state reducer (`game`, `restarted`)
--   5. Entity systems (`pieces`, `flashes`) using shared `physics.*` and `fx.*`
--   6. Pure view (board, fruit + bomb cores, rings, blade trail, HUD & overlay)

IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;
IMPORT MODULE fx;
IMPORT MODULE ui;

-- ============================================================================
-- 1. Types, Constants & Static World Config
-- ============================================================================

CREATE TYPE PhasePlaying AS STRUCT<kind 'playing'>;
CREATE TYPE PhaseOver AS STRUCT<kind 'over', reason 'bomb' | 'missed'>;
CREATE TYPE SlicePhase AS PhasePlaying | PhaseOver;

CREATE TYPE PieceKind AS 'orange' | 'melon' | 'lemon' | 'berry' | 'bomb';

CREATE TYPE PointerState AS STRUCT<pressed BOOL, released BOOL, stroke INT64, pos types.Vec2, moved BOOL,>;

CREATE TYPE GameState AS STRUCT<types.GameBase<SlicePhase>.*, lives INT64, combo_stroke INT64, combo_count INT64, combo_shown INT64, combo_age FLOAT64,>;

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE gravity FLOAT64 DEFAULT 245.0;

DECLARE base_toss_rate FLOAT64 DEFAULT 0.72;
DECLARE most_whole INT64 DEFAULT 5;
DECLARE part_speed FLOAT64 DEFAULT 48.0;
DECLARE least_area FLOAT64 DEFAULT 14.0;

DECLARE blade_life FLOAT64 DEFAULT 0.28;
DECLARE bomb_hit_radius FLOAT64 DEFAULT 15.0;
DECLARE flash_life FLOAT64 DEFAULT 0.32;
DECLARE combo_life FLOAT64 DEFAULT 1.1;
DECLARE starting_lives INT64 DEFAULT 3;

CREATE TABLE outlines (
    kind PieceKind,
    outline GEOMETRY,
    flesh STRING,
    skin STRING,
    is_bomb BOOL,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                'orange' AS kind,
                st_buffer(st_point(0.0, 0.0), 23.0, 6) AS drawn,
                '#f08a3c' AS flesh,
                '#ffd9a8' AS skin,
                FALSE AS is_bomb,
            ),
            STRUCT(
                'melon',
                st_scale(st_buffer(st_point(0.0, 0.0), 19.0, 6), 1.45, 0.8),
                '#7cc04b',
                '#dff5c6',
                FALSE,
            ),
            STRUCT(
                'lemon',
                st_difference(
                    st_buffer(st_point(0.0, 0.0), 28.0, 6),
                    st_buffer(st_point(15.0, 0.0), 24.0, 6),
                ),
                '#f2d544',
                '#fff6c4',
                FALSE,
            ),
            STRUCT(
                'berry',
                st_geomfromtext(
                    'POLYGON ((0 -25, 8 -8, 25 -6, 12 7, 15 24, 0 15, -15 24, -12 7, -25 -6, -8 -8, 0 -25))',
                ),
                '#d9486e',
                '#ffd0dc',
                FALSE,
            ),
            STRUCT(
                'bomb',
                st_geomfromtext(
                    'POLYGON ((0 -22, 5 -13, 15 -15, 13 -5, 22 0, 13 5, 15 15, 5 13, 0 22, -5 13, -15 15, -13 5, -22 0, -13 -5, -15 -15, -5 -13, 0 -22))',
                ),
                '#1e293b',
                '#ef4444',
                TRUE,
            ),
        ],
    ) AS item
    |> SELECT
        item.kind,
        st_translate(
            item.drawn,
            -st_x(st_centroid(item.drawn)),
            -st_y(st_centroid(item.drawn)),
        ) AS outline,
        item.flesh,
        item.skin,
        item.is_bomb,
);

CREATE TABLE shapes (unit_circle GEOMETRY, bomb_core GEOMETRY) AS (
    FROM one_row
    |> SELECT
        st_buffer(st_point(0.0, 0.0), 1.0, 5) AS unit_circle,
        st_buffer(st_point(0.0, 0.0), 6.5, 4) AS bomb_core,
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
        MEASURES classifier() AS action, match_number() AS stroke, last(x) AS to_x, last(y) AS to_y
        ALL ROWS PER MATCH
        PATTERN (press move* (release | cancel)?)
        DEFINE
            press AS type = 'mouse_down',
            move AS type = 'cursor_moved',
            release AS type = 'mouse_up',
            cancel AS type IN ('mouse_cancel', 'cursor_left'),
       )
    |> SELECT action, stroke, to_x AS x, to_y AS y
);

DECLARE pointer PointerState DEFAULT NEW PointerState {
    pressed: FALSE,
    released: FALSE,
    stroke: 0,
    pos: NEW types.Vec2 { x: NULL, y: NULL },
    moved: FALSE,
};
SET pointer = stream_reduce(
    intents,
    replace_fields(avenger.previous.pointer, FALSE AS released, FALSE AS moved),
    (s, e) ->
        replace_fields(
            s,
            e.action IN ('press', 'move') AS pressed,
            s.released OR e.action = 'release' AS released,
            ifnull(e.stroke, s.stroke) AS stroke,
            if(e.x IS NOT NULL, NEW types.Vec2 { x: e.x, y: e.y }, s.pos) AS pos,
            s.moved OR (e.action IN ('press', 'move') AND e.x IS NOT NULL) AS moved,
        ),
) OPTIONS (every = 'frame');

-- ============================================================================
-- 3. Collisions & Domain Events (Reactive DAG, No Timers)
-- ============================================================================

DECLARE restarted BOOL DEFAULT FALSE;
SET restarted = avenger.previous.game.phase IS PhaseOver AND pointer.released;

CREATE TABLE trail (stroke INT64, seq INT64, pos types.Vec2, seen TIMESTAMP) AS (
    FROM avenger.previous.trail AS old
    |> WHERE tick.now IS NOT NULL
        AND NOT restarted
        AND avenger.previous.game.phase IS PhasePlaying
        AND old.stroke = pointer.stroke
        AND timestamp_diff(tick.now, old.seen, MILLISECOND) < blade_life * 1000
    |> SELECT old.stroke, old.seq, old.pos, old.seen
    |> UNION ALL (
        FROM stream_new(intents)
        |> WHERE NOT restarted
            AND avenger.previous.game.phase IS PhasePlaying
            AND action IN ('press', 'move')
            AND x IS NOT NULL
            AND pointer.pressed
            AND stroke = pointer.stroke
        |> SELECT stroke, seq, NEW types.Vec2 { x: x, y: y } AS pos, tick.now AS seen
       )
    |> UNION ALL (
        FROM one_row
        |> WHERE NOT restarted
            AND avenger.previous.game.phase IS PhasePlaying
            AND pointer.pressed
            AND NOT pointer.moved
            AND pointer.pos.x IS NOT NULL
        |> SELECT
            pointer.stroke,
            9223372036854775807 AS seq,
            pointer.pos AS pos,
            tick.now AS seen,
       )
);

CREATE TABLE blades AS (
    FROM trail
    |> AGGREGATE
        count(*) AS points,
        st_makeline_agg(st_point(pos.x, pos.y) ORDER BY seen, seq) AS line,
       GROUP BY stroke
    |> WHERE points >= 2 AND line IS NOT NULL
    |> SELECT stroke, line
);

CREATE TABLE sweeps AS (
    FROM avenger.previous.pieces AS piece
    |> WHERE tick.now IS NOT NULL
    |> JOIN trail ON trail.seen > piece.born
    |> EXTEND timestamp_diff(tick.now, trail.seen, MICROSECOND) / 1e6 AS age
    |> AGGREGATE
        count(*) AS points,
        st_makeline_agg(
            st_point(
                trail.pos.x + piece.vel.x * age,
                trail.pos.y + piece.vel.y * age - gravity * age * age / 2.0,
            ),
            ORDER BY trail.seen, trail.seq
        ) AS raw_line,
       GROUP BY piece.id AS piece
    |> WHERE points >= 2 AND raw_line IS NOT NULL
    |> EXTEND st_simplify(raw_line, 0.5) AS simple_line
    |> SELECT piece, ifnull(simple_line, raw_line) AS line
);

DECLARE bombed BOOL DEFAULT FALSE;
SET bombed = tick.now IS NOT NULL
    AND avenger.previous.game.phase IS PhasePlaying
    AND NOT restarted
    AND 0
        < (
            FROM avenger.previous.pieces AS piece
            |> JOIN outlines ON outlines.kind = piece.kind
            |> WHERE outlines.is_bomb
            |> JOIN sweeps AS blade ON blade.piece = piece.id
            |> WHERE st_dwithin(st_point(piece.pos.x, piece.pos.y), blade.line, bomb_hit_radius)
            |> AGGREGATE count(*)
        );

CREATE TABLE cuts AS (
    FROM avenger.previous.pieces AS piece
    |> WHERE tick.now IS NOT NULL
        AND NOT bombed
        AND NOT restarted
        AND avenger.previous.game.phase IS PhasePlaying
    |> JOIN outlines ON outlines.kind = piece.kind
    |> WHERE NOT outlines.is_bomb
    |> JOIN sweeps AS blade ON blade.piece = piece.id
    |> EXTEND math.placed(piece.outline, piece.pos) AS shape
    |> WHERE st_intersects(shape, blade.line)
    |> EXTEND st_split(shape, blade.line) AS halves
    |> WHERE st_numgeometries(halves) > 1
    |> CROSS JOIN UNNEST(st_dump(halves)) AS part
    |> WHERE st_area(part.geom) >= least_area
    |> EXTEND st_centroid(part.geom) AS center
    |> EXTEND st_closestpoint(blade.line, center) AS near, st_x(center) AS cx, st_y(center) AS cy
    |> EXTEND cx - st_x(near) AS away_x, cy - st_y(near) AS away_y
    |> EXTEND greatest(sqrt(away_x * away_x + away_y * away_y), 1e-6) AS away
    |> SELECT
        piece.id AS parent,
        piece.whole AS was_whole,
        concat(piece.id, '.', CAST(part.path[offset(0)] AS STRING)) AS id,
        piece.kind,
        st_translate(part.geom, -cx, -cy) AS outline,
        NEW types.Pose { x: cx, y: cy, angle: 0.0 } AS pos,
        NEW types.Vec2 {
            x: piece.vel.x - piece.spin * (cy - piece.pos.y) + part_speed * away_x / away,
            y: piece.vel.y + piece.spin * (cx - piece.pos.x) + part_speed * away_y / away,
        } AS vel,
        piece.spin + rand() * 3.0 - 1.5 AS spin,
);

-- Domain event stream for slice splashes & bomb detonations (no CSS colors in stream).
CREATE STREAM slice_bursts (pos types.Body, kind PieceKind);

INSERT INTO slice_bursts
FROM cuts
|> WHERE was_whole
|> AGGREGATE avg(pos.x) AS x, avg(pos.y) AS y, any_value(kind) AS kind GROUP BY parent
|> SELECT
    NEW types.Body { x: x, y: y, radius: 22.0 } AS pos,
    kind,;

INSERT INTO slice_bursts
FROM avenger.previous.pieces AS piece
|> JOIN outlines ON outlines.kind = piece.kind
|> WHERE bombed AND outlines.is_bomb
|> JOIN sweeps AS blade ON blade.piece = piece.id
|> WHERE st_dwithin(st_point(piece.pos.x, piece.pos.y), blade.line, bomb_hit_radius)
|> SELECT NEW types.Body { x: piece.pos.x, y: piece.pos.y, radius: 48.0 } AS pos, 'bomb' AS kind;

-- ============================================================================
-- 4. Game State (AppState Reducer)
-- ============================================================================

DECLARE game GameState DEFAULT NEW GameState {
    phase: NEW PhasePlaying {},
    score: 0,
    best: 0,
    lives: 3,
    combo_stroke: -1,
    combo_count: 0,
    combo_shown: 0,
    combo_age: 2.0,
};
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        ifnull(
            (
                FROM cuts
                |> WHERE was_whole
                |> AGGREGATE count(DISTINCT parent)
            ),
            0,
        ) AS sliced_whole,
        if(
            old.phase IS PhasePlaying,
            ifnull(
                (
                    FROM avenger.previous.pieces AS p
                    |> JOIN outlines ON outlines.kind = p.kind
                    |> WHERE p.whole
                        AND NOT outlines.is_bomb
                        AND p.pos.y > field_height + 40
                        AND p.vel.y > 0
                    |> AGGREGATE count(*)
                ),
                0,
            ),
            0,
        ) AS missed_whole,
    |> EXTEND if(old.combo_stroke = pointer.stroke, old.combo_count, 0) AS prev_stroke_cuts
    |> EXTEND prev_stroke_cuts + sliced_whole AS next_stroke_cuts
    |> EXTEND
        if(
            next_stroke_cuts >= 3 AND sliced_whole > 0,
            next_stroke_cuts - if(prev_stroke_cuts >= 3, prev_stroke_cuts, 0),
            0,
        ) AS combo_bonus,
        greatest(old.lives - missed_whole, 0) AS next_lives,
    |> EXTEND if(restarted, 0, old.score + sliced_whole + combo_bonus) AS next_score
    |> SELECT replace_fields(
        old,
        CASE
            WHEN restarted THEN NEW PhasePlaying {}
            WHEN old.phase IS PhasePlaying AND bombed THEN NEW PhaseOver { reason: 'bomb' }
            WHEN old.phase IS PhasePlaying AND next_lives <= 0 THEN NEW PhaseOver {
                reason: 'missed',
            }
            ELSE old.phase
        END AS phase,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        if(restarted, starting_lives, next_lives) AS lives,
        CASE
            WHEN restarted THEN -1
            WHEN sliced_whole > 0 THEN pointer.stroke
            ELSE old.combo_stroke
        END AS combo_stroke,
        CASE
            WHEN restarted THEN 0
            WHEN sliced_whole > 0 THEN next_stroke_cuts
            ELSE old.combo_count
        END AS combo_count,
        CASE
            WHEN restarted THEN 0
            WHEN next_stroke_cuts >= 3 AND sliced_whole > 0 THEN next_stroke_cuts
            ELSE old.combo_shown
        END AS combo_shown,
        CASE
            WHEN restarted THEN combo_life + 1.0
            WHEN next_stroke_cuts >= 3 AND sliced_whole > 0 THEN 0.0
            ELSE old.combo_age + tick.dt
        END AS combo_age,
       )
);

-- ============================================================================
-- 5. Entity Systems (Unscheduled Archetype Tables)
-- ============================================================================

CREATE TABLE pieces (
    id STRING,
    kind PieceKind,
    outline GEOMETRY,
    pos types.Pose,
    vel types.Vec2,
    spin FLOAT64,
    born TIMESTAMP,
    whole BOOL,
) AS (
    FROM avenger.previous.pieces AS old
    |> WHERE NOT restarted
        AND NOT bombed
        AND NOT (old.pos.y > field_height + 40 AND old.vel.y > 0)
        AND NOT EXISTS (
            FROM cuts
            |> WHERE cuts.parent = old.id
        )
    |> CALL physics.apply_gravity(gravity, tick.dt)
    |> CALL physics.integrate_pos(tick.dt)
    |> CALL physics.integrate_angle(tick.dt)
    |> UNION ALL (
        FROM cuts
        |> SELECT id, kind, outline, pos, vel, spin, tick.now AS born, FALSE AS whole
       )
    |> UNION ALL (
        FROM one_row
        |> EXTEND
            (
                FROM avenger.previous.pieces
                |> WHERE whole
                |> AGGREGATE count(*)
            ) AS in_air,
        |> WHERE game.phase IS PhasePlaying
            AND in_air < most_whole
            AND rand() < least(base_toss_rate + game.score * 0.006, 1.3) * tick.dt
        |> EXTEND
            in_air <= 1
                AND game.score >= 5
                AND rand() < least(0.14 + game.score * 0.002, 0.22) AS has_bomb,
        |> EXTEND
            CASE
                WHEN has_bomb THEN if(rand() < 0.5, 1, 2)
                WHEN game.score >= 8 AND rand() < least(0.12 + game.score * 0.005, 0.35) THEN 3
                WHEN game.score >= 2 AND rand() < least(0.32 + game.score * 0.005, 0.55) THEN 2
                ELSE 1
            END AS volley_size,
            if(rand() < 0.5, 1, 2) AS bomb_slot,
        |> CROSS JOIN UNNEST(generate_array(1, 3)) AS slot
        |> WHERE slot <= volley_size
        |> EXTEND
            65.0
                + (slot - 1 + 0.15 + rand() * 0.7) * (field_width - 130.0) / volley_size AS start_x,
            140.0 + rand() * 80.0 AS rise,
            if(
                has_bomb AND (volley_size = 1 OR slot = bomb_slot),
                'bomb',
                ARRAY<PieceKind>['orange', 'melon', 'lemon', 'berry'][
                    offset(CAST(floor(rand() * 4) AS INT64))
                ],
            ) AS pick,
        |> JOIN outlines ON outlines.kind = pick
        |> SELECT
            concat(CAST(unix_micros(tick.now) AS STRING), '_', CAST(slot AS STRING)) AS id,
            outlines.kind,
            outlines.outline,
            NEW types.Pose {
                x: start_x,
                y: field_height + 30.0,
                angle: rand() * 2.0 * acos(-1),
            } AS pos,
            NEW types.Vec2 {
                x: (field_width / 2.0 - start_x) * (0.15 + rand() * 0.45),
                y: -sqrt(2.0 * gravity * (rise + 30.0)),
            } AS vel,
            rand() * 4.0 - 2.0 AS spin,
            tick.now AS born,
            TRUE AS whole,
       )
);

CREATE TABLE flashes (pos types.Body, age FLOAT64, kind PieceKind) AS (
    FROM avenger.previous.flashes
    |> WHERE NOT restarted
    |> CALL fx.age_and_prune(flash_life, tick.dt)
    |> UNION ALL (
        FROM stream_new(slice_bursts)
        |> SELECT pos, 0.0 AS age, kind
       )
);

-- ============================================================================
-- 6. Extract & Render (Pure View)
-- ============================================================================

FROM (
    FROM one_row
    |> AGGREGATE mark_canvas_rect(
        id => 'field',
        x => 0,
        y => 0,
        width => field_width,
        height => field_height,
        fill => '#1b1a2b',
        coord => canvas(view_box => [field_width, field_height]),
       ) AS board
) CROSS JOIN (
    FROM flashes
    |> EXTEND CASE kind
        WHEN 'bomb' THEN '#ef4444'
        WHEN 'orange' THEN '#f08a3c'
        WHEN 'melon' THEN '#7cc04b'
        WHEN 'lemon' THEN '#f2d544'
        ELSE '#d9486e'
       END AS color
    |> AGGREGATE fx.render_rings(pos, age, color, flash_life, field_width, field_height) AS splash
) CROSS JOIN (
    FROM pieces
    |> JOIN outlines ON outlines.kind = pieces.kind
    |> AGGREGATE mark_canvas_shape(
        geometry => math.placed(pieces.outline, pieces.pos),
        fill => value(outlines.flesh),
        stroke => value(outlines.skin),
        stroke_width => 1.6,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS fruit
) CROSS JOIN (
    FROM pieces
    |> JOIN outlines ON outlines.kind = pieces.kind
    |> WHERE outlines.is_bomb
    |> CROSS JOIN shapes
    |> AGGREGATE mark_canvas_shape(
        geometry => st_translate(shapes.bomb_core, pieces.pos.x, pieces.pos.y),
        fill => '#f97316',
        stroke => '#fef08a',
        stroke_width => 1.0,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS bomb_cores
) CROSS JOIN (
    FROM blades
    |> AGGREGATE mark_canvas_shape(
        geometry => line,
        stroke => '#ffffff',
        stroke_width => 2.5,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS edge
) CROSS JOIN (
    FROM one_row
    |> SELECT
        ui.hud_strip(
            concat(
                'Score ',
                CAST(game.score AS STRING),
                if(game.best > 0, concat('   ·   Best ', CAST(game.best AS STRING)), ''),
            ),
            NULL,
            concat('Lives ', CAST(game.lives AS STRING), ' / ', CAST(starting_lives AS STRING)),
            field_width,
            field_height,
            14.0,
            10.0,
            12.0,
            12.0,
            '#f4f1ff',
            '#f4f1ff',
        ) AS hud,
        ui.render_overlay(
            CASE
                WHEN game.phase IS PhaseOver THEN NEW ui.OverlayBanner {
                    title: 'Game Over',
                    subtitle: concat(
                        if(game.phase.reason = 'bomb', 'Sliced a bomb!', 'Missed 3 fruits'),
                        '  ·  Score ',
                        CAST(game.score AS STRING),
                        '  ·  Click to play again',
                    ),
                    backdrop: FALSE,
                }
                ELSE NEW ui.OverlayHidden {}
            END,
            field_width,
            field_height,
            title_size => 22.0,
            sub_size => 10.5,
            title_fill => '#ffffff',
            sub_fill => '#e2e8f0',
        ) AS overlay,
) CROSS JOIN (
    FROM one_row
    |> WHERE game.phase IS PhasePlaying AND game.combo_age < combo_life AND game.combo_shown >= 3
    |> AGGREGATE mark_canvas_text(
        x => field_width / 2.0,
        y => 34.0,
        text => concat(
            CAST(game.combo_shown AS STRING),
            '× COMBO!  +',
            CAST(game.combo_shown AS STRING),
        ),
        size => 15.0,
        fill => '#fde047',
        align => 'center',
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS combo_text
)
|> SELECT layer(
    board,
    splash,
    fruit,
    bomb_cores,
    edge,
    hud,
    combo_text,
    overlay,
    width => 960,
    height => 540,
   ) AS chart;
