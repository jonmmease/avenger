-- Slice: a Fruit Ninja-style polygon-slicing game.
-- Hold the mouse button and swipe across flying fruit to slice polygons in real time (`ST_Split`
-- + `ST_Dump` + `ST_ClosestPoint`). Slice 3 or more whole fruits in one swipe for a Combo bonus!
--
-- Avoid the spiked iron bombs — slicing a bomb ends the game immediately. Letting a whole fruit
-- fall unsliced costs 1 of your 3 lives (bombs falling untouched are safe). Volleys and bomb
-- frequency ramp up as your score grows. Click after game over to play again.
--
-- Architecture (MVI + ECS):
--   1. Declarations: constants, persistent model state, and ephemeral frame signals
--   2. Static world components (`outlines`, `shapes`) & `ST_Affine` transform helper
--   3. Intents (`drags` event stream via MATCH_RECOGNIZE)
--   4. Model reducer (clock, pointer/drag fold, bomb/miss/combo/score/lives rules)
--   5. ECS systems (`trail`, `blades`, `sweeps`, `cuts`, `pieces`, `flashes`)
--   6. Pure view (board, fruit + bomb cores, flashes, blade trail, combo & HUD overlays)

-- ============================================================================
-- 1. Declarations (Constants, Persistent Model State, Ephemeral Frame Signals)
-- ============================================================================

-- Field dimensions and gravity.
DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE gravity FLOAT64 DEFAULT 245.0;

-- Fruit tossing, volley scaling, splitting speed, and minimum surviving slice area.
DECLARE base_toss_rate FLOAT64 DEFAULT 0.72;
DECLARE most_whole INT64 DEFAULT 5;
DECLARE part_speed FLOAT64 DEFAULT 48.0;
DECLARE least_area FLOAT64 DEFAULT 14.0;

-- Blade trail lifetime, bomb hitbox radius (generous vs visual 22), flash & combo popup life.
DECLARE blade_life FLOAT64 DEFAULT 0.28;
DECLARE bomb_hit_radius FLOAT64 DEFAULT 15.0;
DECLARE flash_life FLOAT64 DEFAULT 0.32;
DECLARE combo_life FLOAT64 DEFAULT 1.1;
DECLARE starting_lives INT64 DEFAULT 3;

-- Persistent model state (carried across frames).
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE pointer STRUCT<pressed BOOL, released BOOL, stroke INT64, x FLOAT64, y FLOAT64, moved BOOL> DEFAULT (
    FALSE,
    FALSE,
    0,
    NULL,
    NULL,
    FALSE,
);
DECLARE game STRUCT<phase STRING, score INT64, best INT64, lives INT64, reason STRING, combo_stroke INT64, combo_count INT64, combo_shown INT64, combo_age FLOAT64> DEFAULT (
    'playing',
    0,
    0,
    3,
    '',
    -1,
    0,
    0,
    2.0,
);

-- Ephemeral per-frame signals.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE restart BOOL DEFAULT FALSE;
DECLARE bombed BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Static World Components (ECS) & Transform Helper
-- ============================================================================

-- Single-pass rotate + translate via ST_Affine.
CREATE FUNCTION placed(
    outline GEOMETRY,
    angle FLOAT64,
    x FLOAT64,
    y FLOAT64,
) RETURNS GEOMETRY AS (st_affine(outline, cos(angle), -sin(angle), sin(angle), cos(angle), x, y));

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

-- Static fruit & bomb components: centered polygon outline, fill (`flesh`), stroke (`skin`),
-- and whether the piece is a bomb (`kind = 4`).
CREATE TABLE outlines (
    kind INT64,
    outline GEOMETRY,
    flesh STRING,
    skin STRING,
    is_bomb BOOL,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                0 AS kind,
                st_buffer(st_point(0.0, 0.0), 23.0, 6) AS drawn,
                '#f08a3c' AS flesh,
                '#ffd9a8' AS skin,
                FALSE AS is_bomb,
            ),
            STRUCT(
                1,
                st_scale(st_buffer(st_point(0.0, 0.0), 19.0, 6), 1.45, 0.8),
                '#7cc04b',
                '#dff5c6',
                FALSE,
            ),
            STRUCT(
                2,
                st_difference(
                    st_buffer(st_point(0.0, 0.0), 28.0, 6),
                    st_buffer(st_point(15.0, 0.0), 24.0, 6),
                ),
                '#f2d544',
                '#fff6c4',
                FALSE,
            ),
            STRUCT(
                3,
                st_geomfromtext(
                    'POLYGON ((0 -25, 8 -8, 25 -6, 12 7, 15 24, 0 15, -15 24, -12 7, -25 -6, -8 -8, 0 -25))',
                ),
                '#d9486e',
                '#ffd0dc',
                FALSE,
            ),
            STRUCT(
                4,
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

-- Reusable origin-centered circle template for bomb cores and slice/explosion flashes.
CREATE TABLE shapes (unit_circle GEOMETRY, bomb_core GEOMETRY) AS (
    FROM one_row
    |> SELECT
        st_buffer(st_point(0.0, 0.0), 1.0, 5) AS unit_circle,
        st_buffer(st_point(0.0, 0.0), 6.5, 4) AS bomb_core,
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Lift raw pointer events into swipe intents carrying `MATCH_NUMBER() AS stroke` and the
-- latest valid coordinates (`LAST(x/y)` preserves position across `cancel`/`cursor_left`).
CREATE EVENT STREAM drags AS (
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

-- ============================================================================
-- 4. Model Reducer (Clock, Drag Fold & Restart)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);

-- Fold the newest swipe intent into current pointer state (stroke ID comes from MATCH_NUMBER()).
SET pointer = (
    FROM new_events(drags)
    |> AGGREGATE
        any_value(STRUCT(action, stroke, x, y) HAVING MAX seq) AS newest,
        countif(action = 'release') > 0 AS released,
        countif(action IN ('press', 'move') AND x IS NOT NULL) > 0 AS moved,
    |> EXTEND avenger.previous.pointer AS old
    |> SELECT AS STRUCT
        if(newest IS NULL, old.pressed, newest.action IN ('press', 'move')) AS pressed,
        released,
        ifnull(newest.stroke, old.stroke) AS stroke,
        ifnull(newest.x, old.x) AS x,
        ifnull(newest.y, old.y) AS y,
        moved,
) OPTIONS (every = 'frame');

-- Restart cleanly on click release after game over (avoids slicing on the restart click).
SET restart = avenger.previous.game.phase = 'over' AND pointer.released OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Trail, Blades, Sweeps, Cuts, Bomb Check, Pieces, Flashes)
-- ============================================================================

-- System 1: Active swipe points over `blade_life`, including stationary holds so a held blade
-- still cuts fruit falling across it (and can also be hit by a falling bomb!).
CREATE TABLE trail (stroke INT64, seq INT64, x FLOAT64, y FLOAT64, seen TIMESTAMP)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.trail AS old
    |> WHERE NOT restart
        AND avenger.previous.game.phase = 'playing'
        AND old.stroke = pointer.stroke
        AND timestamp_diff(now, old.seen, MILLISECOND) < blade_life * 1000
    |> SELECT old.stroke, old.seq, old.x, old.y, old.seen
    |> UNION ALL (
        FROM new_events(drags)
        |> WHERE NOT restart
            AND avenger.previous.game.phase = 'playing'
            AND action IN ('press', 'move')
            AND x IS NOT NULL
            AND pointer.pressed
            AND stroke = pointer.stroke
        |> SELECT stroke, seq, x, y, now AS seen
       )
    |> UNION ALL (
        FROM one_row
        |> WHERE NOT restart
            AND avenger.previous.game.phase = 'playing'
            AND pointer.pressed
            AND NOT pointer.moved
            AND pointer.x IS NOT NULL
        |> SELECT
            pointer.stroke,
            9223372036854775807 AS seq,
            pointer.x AS x,
            pointer.y AS y,
            now AS seen,
       )
);

-- System 2: Drawn blade polyline built directly in WKB via ST_MakeLine_Agg (zero WKT strings).
CREATE TABLE blades (stroke INT64, line GEOMETRY)
OPTIONS (every = 'frame') AS (
    FROM trail
    |> AGGREGATE
        count(*) AS points,
        st_makeline_agg(st_point(x, y) ORDER BY seen, seq) AS line,
       GROUP BY stroke
    |> WHERE points >= 2 AND line IS NOT NULL
    |> SELECT stroke, line
);

-- System 3: Per-piece relative swept blade built via ST_MakeLine_Agg and simplified with
-- ST_Simplify(..., 0.5) so ST_Split intersects ~3–5 segments instead of ~30.
CREATE TABLE sweeps (piece STRING, line GEOMETRY)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.pieces AS piece
    |> JOIN trail ON trail.seen > piece.born
    |> EXTEND timestamp_diff(now, trail.seen, MICROSECOND) / 1e6 AS age
    |> AGGREGATE
        count(*) AS points,
        st_makeline_agg(
            st_point(
                trail.x + piece.vx * age,
                trail.y + piece.vy * age - gravity * age * age / 2.0,
            ),
            ORDER BY trail.seen, trail.seq
        ) AS raw_line,
       GROUP BY piece.id AS piece
    |> WHERE points >= 2 AND raw_line IS NOT NULL
    |> EXTEND st_simplify(raw_line, 0.5) AS simple_line
    |> SELECT piece, ifnull(simple_line, raw_line) AS line
);

-- Check whether any swept blade hit a bomb's inner hitbox (generous vs visual spikes).
SET bombed = avenger.previous.game.phase = 'playing'
    AND NOT restart
    AND 0
        < (
            FROM avenger.previous.pieces AS piece
            |> JOIN outlines ON outlines.kind = piece.kind
            |> WHERE outlines.is_bomb
            |> JOIN sweeps AS blade ON blade.piece = piece.id
            |> WHERE st_dwithin(st_point(piece.x, piece.y), blade.line, bomb_hit_radius)
            |> AGGREGATE count(*)
        ) OPTIONS (every = 'frame');

-- System 4: Polygon cuts on fruit (`ST_Split` + `ST_Dump` + `ST_ClosestPoint`).
CREATE TABLE cuts (
    parent STRING,
    was_whole BOOL,
    id STRING,
    kind INT64,
    outline GEOMETRY,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    spin FLOAT64,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.pieces AS piece
    |> WHERE NOT bombed AND NOT restart AND avenger.previous.game.phase = 'playing'
    |> JOIN outlines ON outlines.kind = piece.kind
    |> WHERE NOT outlines.is_bomb
    |> JOIN sweeps AS blade ON blade.piece = piece.id
    |> EXTEND placed(piece.outline, piece.angle, piece.x, piece.y) AS shape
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
        cx AS x,
        cy AS y,
        piece.vx - piece.spin * (cy - piece.y) + part_speed * away_x / away AS vx,
        piece.vy + piece.spin * (cx - piece.x) + part_speed * away_y / away AS vy,
        piece.spin + rand() * 3.0 - 1.5 AS spin,
);

-- Update persistent game state (score, best, lives, combos, game-over reason) atomically.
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
            old.phase = 'playing',
            ifnull(
                (
                    FROM avenger.previous.pieces AS p
                    |> JOIN outlines ON outlines.kind = p.kind
                    |> WHERE p.whole
                        AND NOT outlines.is_bomb
                        AND p.y > field_height + 40
                        AND p.vy > 0
                    |> AGGREGATE count(*)
                ),
                0,
            ),
            0,
        ) AS missed_whole,
    |> EXTEND
        if(old.combo_stroke = pointer.stroke, old.combo_count, 0) AS prev_stroke_cuts,
    |> EXTEND prev_stroke_cuts + sliced_whole AS next_stroke_cuts
    |> EXTEND
        if(
            next_stroke_cuts >= 3 AND sliced_whole > 0,
            next_stroke_cuts - if(prev_stroke_cuts >= 3, prev_stroke_cuts, 0),
            0,
        ) AS combo_bonus,
        greatest(old.lives - missed_whole, 0) AS next_lives,
    |> EXTEND if(restart, 0, old.score + sliced_whole + combo_bonus) AS next_score
    |> SELECT AS STRUCT
        CASE
            WHEN restart THEN 'playing'
            WHEN old.phase = 'playing' AND (bombed OR next_lives <= 0) THEN 'over'
            ELSE old.phase
        END AS phase,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        if(restart, starting_lives, next_lives) AS lives,
        CASE
            WHEN restart THEN ''
            WHEN old.phase = 'playing' AND bombed THEN 'Sliced a bomb!'
            WHEN old.phase = 'playing' AND next_lives <= 0 THEN 'Missed 3 fruits'
            ELSE old.reason
        END AS reason,
        CASE
            WHEN restart THEN -1
            WHEN sliced_whole > 0 THEN pointer.stroke
            ELSE old.combo_stroke
        END AS combo_stroke,
        CASE
            WHEN restart THEN 0
            WHEN sliced_whole > 0 THEN next_stroke_cuts
            ELSE old.combo_count
        END AS combo_count,
        CASE
            WHEN restart THEN 0
            WHEN next_stroke_cuts >= 3 AND sliced_whole > 0 THEN next_stroke_cuts
            ELSE old.combo_shown
        END AS combo_shown,
        CASE
            WHEN restart THEN combo_life + 1.0
            WHEN next_stroke_cuts >= 3 AND sliced_whole > 0 THEN 0.0
            ELSE old.combo_age + dt
        END AS combo_age,
) OPTIONS (every = 'frame');

-- System 5: Fruit and bomb pieces in flight, with escalating multi-fruit volleys and bombs.
CREATE TABLE pieces (
    id STRING,
    kind INT64,
    outline GEOMETRY,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    angle FLOAT64,
    spin FLOAT64,
    born TIMESTAMP,
    whole BOOL,
)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.pieces AS old
    |> WHERE NOT restart
        AND NOT bombed
        AND NOT (old.y > field_height + 40 AND old.vy > 0)
        AND NOT EXISTS (
            FROM cuts
            |> WHERE cuts.parent = old.id
        )
    |> CALL integrate_pos(x, y, vx, vy, dt)
    |> CALL apply_gravity(vy, gravity, dt)
    |> CALL integrate_angle(angle, spin, dt)
    |> UNION ALL (
        FROM cuts
        |> SELECT id, kind, outline, x, y, vx, vy, 0.0 AS angle, spin, now AS born, FALSE AS whole
       )
    |> UNION ALL (
        -- Toss 1–3 pieces per volley with a gentler difficulty ramp. Bombs never appear in
        -- 3-fruit volleys or when >= 2 whole pieces are already airborne, and spawn separated
        -- from any companion fruit.
        FROM one_row
        |> EXTEND
            (
                FROM avenger.previous.pieces
                |> WHERE whole
                |> AGGREGATE count(*)
            ) AS in_air,
        |> WHERE game.phase = 'playing'
            AND in_air < most_whole
            AND rand() < least(base_toss_rate + game.score * 0.006, 1.3) * dt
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
                4,
                CAST(floor(rand() * 4) AS INT64),
            ) AS pick,
        |> JOIN outlines ON outlines.kind = pick
        |> SELECT
            concat(CAST(unix_micros(now) AS STRING), '_', CAST(slot AS STRING)) AS id,
            outlines.kind,
            outlines.outline,
            start_x AS x,
            field_height + 30.0 AS y,
            (field_width / 2.0 - start_x) * (0.15 + rand() * 0.45) AS vx,
            -sqrt(2.0 * gravity * (rise + 30.0)) AS vy,
            rand() * 2.0 * acos(-1) AS angle,
            rand() * 4.0 - 2.0 AS spin,
            now AS born,
            TRUE AS whole,
       )
);

-- System 6: Juice splashes on whole-fruit slices and red explosion flash on bomb hits.
CREATE TABLE flashes (x FLOAT64, y FLOAT64, radius FLOAT64, age FLOAT64, color STRING)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.flashes
    |> WHERE NOT restart
    |> CALL age_and_prune(age, flash_life, dt)
    |> UNION ALL (
        FROM cuts
        |> WHERE was_whole
        |> JOIN outlines ON outlines.kind = cuts.kind
        |> AGGREGATE
            avg(cuts.x) AS x,
            avg(cuts.y) AS y,
            any_value(outlines.flesh) AS color,
           GROUP BY cuts.parent
        |> SELECT x, y, 22.0 AS radius, 0.0 AS age, color
       )
    |> UNION ALL (
        FROM avenger.previous.pieces AS piece
        |> JOIN outlines ON outlines.kind = piece.kind
        |> WHERE bombed AND outlines.is_bomb
        |> JOIN sweeps AS blade ON blade.piece = piece.id
        |> WHERE st_dwithin(st_point(piece.x, piece.y), blade.line, bomb_hit_radius)
        |> SELECT piece.x, piece.y, 48.0 AS radius, 0.0 AS age, '#ef4444' AS color
       )
);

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
        fill => '#1b1a2b',
        coord => canvas(view_box => [field_width, field_height]),
       ) AS board
) CROSS JOIN (
    -- Expanding slice splashes and bomb explosion flashes (scaled via ST_Affine).
    FROM flashes
    |> CROSS JOIN shapes
    |> EXTEND age / flash_life AS progress
    |> EXTEND radius * (0.45 + 0.9 * progress) AS r
    |> AGGREGATE mark_canvas_shape(
        geometry => st_affine(shapes.unit_circle, r, 0.0, 0.0, r, x, y),
        fill => value(color),
        opacity => value(greatest(0.55 * (1.0 - progress), 0.0)),
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS splash
) CROSS JOIN (
    -- Fruit and bomb bodies joined with static `outlines` visual components.
    FROM pieces
    |> JOIN outlines ON outlines.kind = pieces.kind
    |> AGGREGATE mark_canvas_shape(
        geometry => placed(pieces.outline, pieces.angle, pieces.x, pieces.y),
        fill => value(outlines.flesh),
        stroke => value(outlines.skin),
        stroke_width => 1.6,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS fruit
) CROSS JOIN (
    -- Glowing orange warning core inside bombs so players spot them instantly.
    FROM pieces
    |> JOIN outlines ON outlines.kind = pieces.kind
    |> WHERE outlines.is_bomb
    |> CROSS JOIN shapes
    |> AGGREGATE mark_canvas_shape(
        geometry => st_translate(shapes.bomb_core, pieces.x, pieces.y),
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
    |> CROSS JOIN UNNEST(
        [
            STRUCT(
                'left' AS align,
                concat(
                    'Score ',
                    CAST(game.score AS STRING),
                    if(game.best > 0, concat('   ·   Best ', CAST(game.best AS STRING)), ''),
                ) AS label,
                10.0 AS x,
                14.0 AS y,
                12.0 AS size,
                '#f4f1ff' AS fill,
            ),
            STRUCT(
                'right',
                concat('Lives ', CAST(game.lives AS STRING), ' / ', CAST(starting_lives AS STRING)),
                field_width - 10.0,
                14.0,
                12.0,
                if(game.lives <= 1 AND game.phase = 'playing', '#fca5a5', '#f4f1ff'),
            ),
            STRUCT(
                'center',
                if(
                    game.phase = 'playing'
                        AND game.combo_age < combo_life
                        AND game.combo_shown >= 3,
                    concat(
                        CAST(game.combo_shown AS STRING),
                        '× COMBO!  +',
                        CAST(game.combo_shown AS STRING),
                    ),
                    '',
                ),
                field_width / 2.0,
                34.0,
                15.0,
                '#fde047',
            ),
            STRUCT(
                'center',
                if(game.phase = 'over', 'Game Over', ''),
                field_width / 2.0,
                114.0,
                22.0,
                '#ffffff',
            ),
            STRUCT(
                'center',
                if(
                    game.phase = 'over',
                    concat(
                        game.reason,
                        '  ·  Score ',
                        CAST(game.score AS STRING),
                        '  ·  Click to play again',
                    ),
                    '',
                ),
                field_width / 2.0,
                138.0,
                10.5,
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
    board,
    splash,
    fruit,
    bomb_cores,
    edge,
    words,
    width => 960,
    height => 540,
   ) AS chart
