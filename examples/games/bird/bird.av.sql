-- Bird: a 120 fps Flappy Bird rewrite following Avenger SQL's MVI + ECS conventions.
--
-- Controls: Click the sky or press Space / Up / W to flap (also starts the round and retries
-- after Game Over). Click the canvas once to give it keyboard focus.
--
-- Architecture (MVI + ECS):
--   1. Declarations: constants, persistent model state, and ephemeral frame signals
--   2. Static world templates & reusable ECS table functions (`#991` `SET COLUMN`)
--   3. Intents (`actions` event stream unifying pointer press and keyboard flap)
--   4. Model reducer (clock, flap signal, collision check, & atomic `game` state)
--   5. ECS systems (`bird`, `pipes`, `clouds`)
--   6. Pure focusable view component (`stage`)

-- ============================================================================
-- 1. Declarations (Constants, Persistent Model State, Ephemeral Frame Signals)
-- ============================================================================

-- Arena dimensions and ground level.
DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE ground_y FLOAT64 DEFAULT 236.0;

-- Bird kinematics, pipe layout, and difficulty curve.
DECLARE bird_x FLOAT64 DEFAULT 126.0;
DECLARE bird_radius FLOAT64 DEFAULT 8.5;
DECLARE gravity FLOAT64 DEFAULT 780.0;
DECLARE flap_speed FLOAT64 DEFAULT 250.0;
DECLARE max_fall FLOAT64 DEFAULT 360.0;
DECLARE base_scroll FLOAT64 DEFAULT 105.0;
DECLARE max_scroll FLOAT64 DEFAULT 148.0;
DECLARE pipe_width FLOAT64 DEFAULT 34.0;
DECLARE pipe_spacing FLOAT64 DEFAULT 148.0;
DECLARE base_gap FLOAT64 DEFAULT 72.0;
DECLARE min_gap FLOAT64 DEFAULT 56.0;
DECLARE crash_lockout FLOAT64 DEFAULT 0.35;

-- Persistent model state (carried across frames).
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE clock FLOAT64 DEFAULT 0.0;
DECLARE game STRUCT<phase STRING, score INT64, best INT64, spawn_dist FLOAT64, crash_age FLOAT64, scroll_offset FLOAT64> DEFAULT (
    'ready',
    0,
    0,
    0.0,
    0.0,
    0.0,
);

-- Ephemeral per-frame signals derived from previous state and new intents.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE flapped BOOL DEFAULT FALSE;
DECLARE start_round BOOL DEFAULT FALSE;
DECLARE scroll_speed FLOAT64 DEFAULT 105.0;
DECLARE crashed BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Static World Templates & Reusable ECS Table Functions (PR #991)
-- ============================================================================

-- Single-pass affine transform (scale + rotate + translate).
CREATE FUNCTION placed(
    shape GEOMETRY,
    scale FLOAT64,
    angle FLOAT64,
    x FLOAT64,
    y FLOAT64,
) RETURNS GEOMETRY AS (st_affine(
    shape,
    scale * cos(angle),
    -scale * sin(angle),
    scale * sin(angle),
    scale * cos(angle),
    x,
    y,
));

-- Reusable ECS table-function systems (update selected component columns in place).
CREATE TABLE FUNCTION apply_gravity(
    src ANY TABLE,
    vy COLUMN<FLOAT64> OF src,
    g FLOAT64,
    cap FLOAT64,
    step FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(vy) = least(vy + g * step, cap)
);

CREATE TABLE FUNCTION integrate_y(
    src ANY TABLE,
    y COLUMN<FLOAT64> OF src,
    vy COLUMN<FLOAT64> OF src,
    step FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(y) = y + vy * step
);

CREATE TABLE FUNCTION scroll_left(
    src ANY TABLE,
    x COLUMN<FLOAT64> OF src,
    speed FLOAT64,
    min_x FLOAT64,
    step FLOAT64,
) AS (
    FROM src
    |> SET COLUMN(x) = x - speed * step
    |> WHERE x > min_x
);

-- Origin-centered vector templates for bird parts and parallax clouds (zero per-frame ST_Buffer).
-- `wing_state`: 0 = always drawn, 1 = wing up, 2 = wing down (on flap).
CREATE TABLE bird_parts (
    ord INT64,
    wing_state INT64,
    geom GEOMETRY,
    fill STRING,
    stroke STRING,
) AS (
    FROM one_row
    |> SELECT
        1 AS ord,
        0 AS wing_state,
        st_scale(st_buffer(st_point(0.0, 0.0), 1.0, 6), 10.5, 8.2) AS geom,
        '#facc15' AS fill,
        '#854d0e' AS stroke,
    |> UNION ALL (
        FROM one_row
        |> SELECT
            2,
            0,
            st_translate(st_scale(st_buffer(st_point(0.0, 0.0), 1.0, 5), 6.8, 3.8), 0.5, 3.2),
            '#fef08a',
            '#facc15',
       )
    |> UNION ALL (
        FROM one_row
        |> SELECT 3, 0, st_geomfromtext('POLYGON ((8 -2, 15 1, 8 4, 8 -2))'), '#f97316', '#9a3412'
       )
    |> UNION ALL (
        FROM one_row
        |> SELECT
            4,
            1,
            st_translate(st_scale(st_buffer(st_point(0.0, 0.0), 1.0, 5), 5.2, 2.8), -2.8, -1.0),
            '#fef9c3',
            '#854d0e',
       )
    |> UNION ALL (
        FROM one_row
        |> SELECT
            4,
            2,
            st_translate(st_scale(st_buffer(st_point(0.0, 0.0), 1.0, 5), 5.2, 3.0), -2.8, 2.2),
            '#fef9c3',
            '#854d0e',
       )
    |> UNION ALL (
        FROM one_row
        |> SELECT 5, 0, st_buffer(st_point(4.8, -2.6), 2.8, 5), '#ffffff', '#1e293b'
       )
    |> UNION ALL (
        FROM one_row
        |> SELECT 6, 0, st_buffer(st_point(5.8, -2.6), 1.2, 4), '#0f172a', '#0f172a'
       )
);

-- Precomputed vector scenery: cloud template and distant rolling hills silhouette.
CREATE TABLE scenery (cloud GEOMETRY, hills GEOMETRY) AS (
    FROM one_row
    |> SELECT
        st_union(
            st_union(
                st_scale(st_buffer(st_point(0.0, 0.0), 1.0, 5), 18.0, 7.5),
                st_buffer(st_point(-9.0, -4.0), 7.5, 5),
            ),
            st_buffer(st_point(7.0, -5.0), 9.0, 5),
        ) AS cloud,
        st_geomfromtext(
            'POLYGON ((0 236, 0 212, 30 216, 60 218, 95 234, 130 217, 165 215, 195 210, 230 232, 265 224, 295 222, 325 208, 360 227, 395 225, 425 229, 455 210, 480 216, 480 236, 0 236))',
        ) AS hills,
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Unify stage clicks and Space / Up / W into a single 'flap' intent; PARTITION BY source
-- suppresses OS key-repeat while keeping clicks and distinct keys independent.
CREATE EVENT STREAM actions AS (
    FROM avenger.events
    |> WHERE (type = 'mouse_down' AND px IS NOT NULL)
        OR (type IN ('key_press', 'key_release') AND key IN ('Space', 'ArrowUp', 'w', 'W'))
    |> EXTEND if(type = 'mouse_down', 'mouse', key) AS source
    |> MATCH_RECOGNIZE(
        PARTITION BY source
        MEASURES classifier() AS phase
        ALL ROWS PER MATCH
        PATTERN ((press hold* release?) | tap)
        DEFINE
            press AS type = 'key_press',
            hold AS type = 'key_press',
            release AS type = 'key_release',
            tap AS type = 'mouse_down'
    )
    |> WHERE phase IN ('press', 'tap')
    |> SELECT 'flap' AS action
);

-- ============================================================================
-- 4. Model Reducer (Clock, Signals, Collision Detection, & Game Transitions)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);
SET clock = avenger.previous.clock + dt OPTIONS (every = 'frame');

SET flapped = 0
    < (
        FROM new_events(actions)
        |> AGGREGATE count(*)
    ) OPTIONS (every = 'frame');

-- Start a fresh round from 'ready' on first flap, or from 'over' once `crash_lockout` passes.
SET start_round = flapped
    AND (avenger.previous.game.phase = 'ready'
        OR (avenger.previous.game.phase = 'over'
            AND avenger.previous.game.crash_age >= crash_lockout)) OPTIONS (every = 'frame');

SET scroll_speed = least(
    base_scroll + if(start_round, 0, avenger.previous.game.score) * 2.2,
    max_scroll,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Bird, Pipes, Clouds, & Atomic Game State)
-- ============================================================================

-- System 1: Bird kinematics — sinusoidal bob when ready, gravity + flap during play, tumble
-- to ground after crash.
CREATE TABLE bird (y FLOAT64, vy FLOAT64, flap_age FLOAT64)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.bird
    |> WHERE NOT start_round AND avenger.previous.game.phase = 'playing'
    |> SET vy = if(flapped, -flap_speed, vy), flap_age = if(flapped, 0.0, flap_age + dt)
    |> CALL apply_gravity(vy, gravity, max_fall, dt)
    |> CALL integrate_y(y, vy, dt)
    |> SET y = greatest(y, bird_radius), vy = if(y < bird_radius, 0.0, vy)
    |> UNION ALL (
        FROM avenger.previous.bird
        |> WHERE NOT start_round AND avenger.previous.game.phase = 'over'
        |> CALL apply_gravity(vy, gravity, max_fall, dt)
        |> CALL integrate_y(y, vy, dt)
        |> SET
            y = least(y, ground_y - bird_radius),
            vy = if(y >= ground_y - bird_radius, 0.0, vy),
            flap_age = flap_age + dt,
       )
    |> UNION ALL (
        FROM one_row
        |> WHERE start_round
            OR avenger.previous.game.phase = 'ready'
            OR 0
                = (
                    FROM avenger.previous.bird
                    |> AGGREGATE count(*)
                )
        |> SELECT
            if(start_round, 128.0, 166.0 + 6.0 * sin(clock * 4.5)) AS y,
            if(start_round, -flap_speed, 0.0) AS vy,
            if(start_round, 0.0, 1.0) AS flap_age,
       )
);

-- System 2: Scrolling pipe pairs via `scroll_left`, with distance-based spawning and clean
-- one-shot scoring per pipe.
CREATE TABLE pipes (id INT64, x FLOAT64, gap_y FLOAT64, gap_h FLOAT64, scored BOOL)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.pipes
    |> WHERE NOT start_round
    |> CALL scroll_left(
        x,
        if(avenger.previous.game.phase = 'playing', scroll_speed, 0.0),
        -pipe_width - 8.0,
        dt,
       )
    |> SET scored = scored OR x + pipe_width < bird_x
    |> UNION ALL (
        FROM one_row
        |> WHERE NOT start_round
            AND avenger.previous.game.phase = 'playing'
            AND avenger.previous.game.spawn_dist + scroll_speed * dt >= pipe_spacing
        |> EXTEND greatest(base_gap - avenger.previous.game.score * 0.7, min_gap) AS gh
        |> SELECT
            unix_micros(now) AS id,
            field_width + 12.0 AS x,
            26.0 + gh / 2.0 + rand() * (ground_y - 52.0 - gh) AS gap_y,
            gh AS gap_h,
            FALSE AS scored,
       )
);

-- Check exact circle-to-box collision against ground and pipe walls (1 px hitbox forgiveness).
SET crashed = NOT start_round
    AND avenger.previous.game.phase = 'playing'
    AND 0
        < (
            FROM bird AS b
            |> LEFT JOIN pipes AS p ON p.x < bird_x + bird_radius
                AND p.x + pipe_width > bird_x - bird_radius
            |> EXTEND
                least(greatest(bird_x, p.x), p.x + pipe_width) AS cx,
                p.gap_y - p.gap_h / 2.0 AS top_edge,
                p.gap_y + p.gap_h / 2.0 AS bot_edge,
            |> EXTEND b.y + bird_radius >= ground_y
                OR (p.id IS NOT NULL
                    AND (pow(bird_x - cx, 2) + pow(b.y - least(b.y, top_edge), 2)
                        < pow(bird_radius - 1.0, 2)
                        OR pow(bird_x - cx, 2) + pow(b.y - greatest(b.y, bot_edge), 2)
                            < pow(bird_radius - 1.0, 2))) AS hit
            |> WHERE hit
            |> AGGREGATE count(*)
        ) OPTIONS (every = 'frame');

-- System 3: Slow parallax clouds wrapping smoothly across the sky via `scroll_left`.
CREATE TABLE clouds (id INT64, x FLOAT64, y FLOAT64, scale FLOAT64)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.clouds
    |> CALL scroll_left(
        x,
        if(avenger.previous.game.phase = 'over', 6.0, 18.0),
        -40.0,
        dt,
       )
    |> UNION ALL (
        FROM avenger.previous.clouds
        |> WHERE x - if(avenger.previous.game.phase = 'over', 6.0, 18.0) * dt <= -40.0
        |> SELECT id, field_width + 38.0 AS x, 38.0 + rand() * 72.0 AS y, scale
       )
    |> UNION ALL (
        FROM UNNEST(
            [
                STRUCT(1 AS id, 85.0 AS x, 54.0 AS y, 1.05 AS scale),
                STRUCT(2, 240.0, 82.0, 0.85),
                STRUCT(3, 395.0, 46.0, 1.15),
            ],
        ) AS c
        |> WHERE 0
            = (
                FROM avenger.previous.clouds
                |> AGGREGATE count(*)
            )
        |> SELECT c.id, c.x, c.y, c.scale
       )
);

-- Update persistent game state atomically.
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        ifnull(
            (
                FROM pipes AS cur
                |> JOIN avenger.previous.pipes AS prev ON prev.id = cur.id
                |> WHERE cur.scored AND NOT prev.scored
                |> AGGREGATE count(*)
            ),
            0,
        ) AS gained,
        old.spawn_dist + if(old.phase = 'playing', scroll_speed * dt, 0.0) AS next_dist,
    |> EXTEND if(start_round, 0, old.score + gained) AS next_score
    |> SELECT AS STRUCT
        CASE WHEN start_round THEN 'playing' WHEN crashed THEN 'over' ELSE old.phase END AS phase,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        CASE
            WHEN start_round THEN pipe_spacing * 0.45
            WHEN next_dist >= pipe_spacing THEN next_dist - pipe_spacing
            ELSE next_dist
        END AS spawn_dist,
        CASE
            WHEN start_round THEN 0.0
            WHEN old.phase = 'over' OR crashed THEN old.crash_age + dt
            ELSE 0.0
        END AS crash_age,
        if(
            old.phase = 'over',
            old.scroll_offset,
            old.scroll_offset
                + scroll_speed * dt
                - 24.0 * floor((old.scroll_offset + scroll_speed * dt) / 24.0),
        ) AS scroll_offset,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 6. Pure Focusable View (MVI)
-- ============================================================================

CREATE COMPONENT stage(
    field_width FLOAT64 NOT AGGREGATE,
    field_height FLOAT64 NOT AGGREGATE,
    ground_y FLOAT64 NOT AGGREGATE,
    bird_x FLOAT64 NOT AGGREGATE,
    pipe_width FLOAT64 NOT AGGREGATE,
    game STRUCT<phase STRING, score INT64, best INT64, spawn_dist FLOAT64, crash_age FLOAT64, scroll_offset FLOAT64> NOT AGGREGATE,
) OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM (
        -- Soft stepped sky gradient (no hard mid-sky horizon seam).
        FROM one_row
        |> AGGREGATE layer(
            mark_canvas_rect(
                id => 'sky',
                x => 0,
                y => 0,
                width => field_width,
                height => field_height,
                fill => '#7dd3fc',
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => 0,
                y => 110,
                width => field_width,
                height => ground_y - 110,
                fill => '#bae6fd',
                opacity => 0.28,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => 0,
                y => 155,
                width => field_width,
                height => ground_y - 155,
                fill => '#e0f2fe',
                opacity => 0.35,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => 0,
                y => 195,
                width => field_width,
                height => ground_y - 195,
                fill => '#f0f9ff',
                opacity => 0.40,
                interactive => FALSE,
            ),
           ) AS backdrop
    ) CROSS JOIN (
        -- Distant rolling hills silhouette (static 1-row geometry).
        FROM scenery
        |> AGGREGATE mark_canvas_shape(
            geometry => hills,
            fill => '#86efac',
            opacity => 0.45,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS hill_marks
    ) CROSS JOIN (
        -- Parallax clouds.
        FROM clouds
        |> CROSS JOIN scenery
        |> AGGREGATE mark_canvas_shape(
            geometry => placed(scenery.cloud, clouds.scale, 0.0, clouds.x, clouds.y),
            fill => '#f8fafc',
            opacity => 0.88,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS cloud_marks
    ) CROSS JOIN (
        -- Capped green pipes (top & bottom shafts + overhanging lip caps).
        FROM pipes
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => x,
                y => -2,
                width => pipe_width,
                height => greatest(gap_y - gap_h / 2.0 - 8.0, 0.0),
                fill => '#22c55e',
                stroke => '#14532d',
                stroke_width => 1.4,
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => x - 3.0,
                y => gap_y - gap_h / 2.0 - 10.0,
                width => pipe_width + 6.0,
                height => 10.0,
                corner_radius => 2,
                fill => '#4ade80',
                stroke => '#14532d',
                stroke_width => 1.4,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => x,
                y => gap_y + gap_h / 2.0 + 10.0,
                width => pipe_width,
                height => greatest(ground_y - (gap_y + gap_h / 2.0 + 10.0), 0.0),
                fill => '#22c55e',
                stroke => '#14532d',
                stroke_width => 1.4,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => x - 3.0,
                y => gap_y + gap_h / 2.0,
                width => pipe_width + 6.0,
                height => 10.0,
                corner_radius => 2,
                fill => '#4ade80',
                stroke => '#14532d',
                stroke_width => 1.4,
                interactive => FALSE,
            ),
           ) AS pipe_marks
    ) CROSS JOIN (
        -- Scrolling ground strip with grass trim and moving chevron ticks.
        FROM UNNEST(generate_array(0, 21)) AS stripe
        |> EXTEND stripe * 24.0 - game.scroll_offset AS sx
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => 0,
                y => ground_y,
                width => field_width,
                height => field_height - ground_y,
                fill => '#d9b97b',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_rect(
                x => 0,
                y => ground_y,
                width => field_width,
                height => 7.0,
                fill => '#65a30d',
                stroke => '#365314',
                stroke_width => 1.0,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => sx,
                y => ground_y + 1.0,
                width => 10.0,
                height => 5.0,
                fill => '#84cc16',
                interactive => FALSE,
            ),
           ) AS floor_marks
    ) CROSS JOIN (
        -- Pitch-tilting bird with animated wing snap on flap (zero per-frame ST_Buffer).
        FROM bird AS b
        |> CROSS JOIN bird_parts AS p
        |> WHERE p.wing_state = 0 OR p.wing_state = if(b.flap_age < 0.14, 2, 1)
        |> EXTEND least(greatest(atan2(b.vy, 175.0), -0.55), 1.25) AS pitch
        |> ORDER BY p.ord
        |> AGGREGATE mark_canvas_shape(
            geometry => placed(p.geom, 1.0, pitch, bird_x, b.y),
            fill => value(p.fill),
            stroke => value(p.stroke),
            stroke_width => 1.0,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS bird_marks
    ) CROSS JOIN (
        -- Translucent rounded card behind Ready / Game Over overlays (0 rows while playing!).
        FROM one_row
        |> WHERE game.phase != 'playing'
        |> AGGREGATE mark_canvas_rect(
            x => 118.0,
            y => 72.0,
            width => 244.0,
            height => 70.0,
            corner_radius => 10,
            fill => '#f8fafc',
            stroke => '#94a3b8',
            stroke_width => 1.2,
            opacity => 0.92,
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
           ) AS card_mark
    ) CROSS JOIN (
        -- Score with drop shadow, best readout, and Ready / Game Over text.
        FROM UNNEST(
            [
                STRUCT(
                    'center' AS align,
                    if(game.phase != 'ready', CAST(game.score AS STRING), '') AS label,
                    field_width / 2.0 + 1.4 AS x,
                    37.6 AS y,
                    24.0 AS size,
                    '#0f172a' AS fill,
                    0.45 AS opacity,
                ),
                STRUCT(
                    'center',
                    if(game.phase != 'ready', CAST(game.score AS STRING), ''),
                    field_width / 2.0,
                    36.0,
                    24.0,
                    '#ffffff',
                    1.0,
                ),
                STRUCT(
                    'right',
                    if(game.best > 0, concat('Best ', CAST(game.best AS STRING)), ''),
                    field_width - 14.0,
                    20.0,
                    11.0,
                    '#0f172a',
                    0.85,
                ),
                STRUCT(
                    'center',
                    CASE game.phase
                        WHEN 'ready' THEN 'Bird'
                        WHEN 'over' THEN 'Game Over'
                        ELSE ''
                    END,
                    field_width / 2.0,
                    102.0,
                    24.0,
                    '#0f172a',
                    1.0,
                ),
                STRUCT(
                    'center',
                    CASE game.phase
                        WHEN 'ready' THEN 'Click or press Space to fly'
                        WHEN 'over' THEN concat(
                            'Score ',
                            CAST(game.score AS STRING),
                            '  ·  Best ',
                            CAST(game.best AS STRING),
                            '  ·  Click or Space to retry',
                        )
                        ELSE ''
                    END,
                    field_width / 2.0,
                    126.0,
                    11.5,
                    '#334155',
                    1.0,
                ),
            ],
        ) AS line
        |> AGGREGATE layer(
            mark_canvas_text(
                x => line.x,
                y => line.y,
                text => if(line.align = 'center', line.label, NULL),
                size => value(line.size),
                fill => value(line.fill),
                opacity => value(line.opacity),
                align => 'center',
                interactive => FALSE,
                coord => canvas(view_box => [field_width, field_height]),
            ),
            mark_canvas_text(
                x => line.x,
                y => line.y,
                text => if(line.align = 'right', line.label, NULL),
                size => value(line.size),
                fill => value(line.fill),
                opacity => value(line.opacity),
                align => 'right',
                interactive => FALSE,
            ),
           ) AS words
    )
    |> SELECT layer(
        backdrop,
        hill_marks,
        cloud_marks,
        pipe_marks,
        floor_marks,
        bird_marks,
        card_mark,
        words,
        width => 960,
        height => 540,
       ) AS chart;
END;

FROM one_row
|> SELECT stage(field_width, field_height, ground_y, bird_x, pipe_width, game) AS chart;
