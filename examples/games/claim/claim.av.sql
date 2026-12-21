-- Claim (Qix Edition): carve territory out of a neon arena while dodging bouncing Qix prisms
-- and perimeter-patrolling Sparks.
--
-- Controls: Move the pointer around the glowing arena rim to glide safely along the border.
-- Dip the pointer into the dark unclaimed space to draw a cutting trail, then return to any
-- edge to claim the side without the Qix. Claim 75% of the arena to advance to the next level.
-- Click after Game Over to start a new run.
--
-- PostGIS showcase:
--   - `ST_LineLocatePoint` + `ST_LineInterpolatePoint` for rim gliding & patrolling Sparks
--   - `ST_Difference` + `ST_Buffer` + `ST_Dump` + `ST_Contains` for exact polygon slicing
--   - `ST_LineSubstring` for self-trail crossing detection
--   - `ST_ClosestPoint` + `ST_Boundary` for arbitrary-wall Qix reflections
--   - `ST_Simplify` + `ST_IsValid` + `ST_PointOnSurface` + `ST_Area` + `ST_Affine`
--
-- Architecture (MVI + ECS):
--   1. Declarations: constants, persistent model state, and ephemeral frame signals
--   2. Static world components, templates, & reusable ECS table functions (`#991`)
--   3. Intents (`pointer_events` stream)
--   4. Model reducer (clock, pointer fold, level transitions, & atomic `game` state)
--   5. ECS systems (`slice_step`, `unclaimed`, `player`, `qix`, `sparks`, `flashes`)
--   6. Pure view

-- ============================================================================
-- 1. Declarations (Constants, Persistent Model State, Ephemeral Frame Signals)
-- ============================================================================

-- Arena geometry (generous outer margins so the cursor glides comfortably outside the rim).
DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE arena_left FLOAT64 DEFAULT 48.0;
DECLARE arena_top FLOAT64 DEFAULT 46.0;
DECLARE arena_right FLOAT64 DEFAULT 432.0;
DECLARE arena_bottom FLOAT64 DEFAULT 224.0;
DECLARE arena_area FLOAT64 DEFAULT 68352.0;

-- Movement, cutting, enemy radii, and scoring rules.
DECLARE rim_speed FLOAT64 DEFAULT 165.0;
DECLARE cut_speed FLOAT64 DEFAULT 118.0;
DECLARE trail_step FLOAT64 DEFAULT 3.5;
DECLARE cut_half_width FLOAT64 DEFAULT 1.25;
DECLARE min_cut_len FLOAT64 DEFAULT 10.0;
DECLARE self_tail_margin FLOAT64 DEFAULT 14.0;
DECLARE min_piece_area FLOAT64 DEFAULT 30.0;
DECLARE qix_radius FLOAT64 DEFAULT 10.0;
DECLARE qix_base_speed FLOAT64 DEFAULT 68.0;
DECLARE spark_radius FLOAT64 DEFAULT 7.0;
DECLARE spark_base_speed FLOAT64 DEFAULT 58.0;
DECLARE win_share FLOAT64 DEFAULT 0.75;
DECLARE starting_lives INT64 DEFAULT 3;
DECLARE safe_time FLOAT64 DEFAULT 1.6;
DECLARE flash_life FLOAT64 DEFAULT 0.55;
DECLARE clear_pause FLOAT64 DEFAULT 1.6;

-- Persistent model state (carried across frames).
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE clock FLOAT64 DEFAULT 0.0;
DECLARE pointer STRUCT<x FLOAT64, y FLOAT64, clicked BOOL> DEFAULT (240.0, 224.0, FALSE);
DECLARE game STRUCT<phase STRING, level INT64, score INT64, best INT64, lives INT64, claimed_pct FLOAT64, rest FLOAT64, banner STRING, banner_age FLOAT64> DEFAULT (
    'playing',
    1,
    0,
    0,
    3,
    0.0,
    0.0,
    '',
    2.0,
);

-- Ephemeral per-frame signals.
DECLARE dt FLOAT64 DEFAULT 0.0;
DECLARE restart BOOL DEFAULT FALSE;
DECLARE load_level BOOL DEFAULT FALSE;
DECLARE next_level INT64 DEFAULT 1;
DECLARE player_hit BOOL DEFAULT FALSE;

-- ============================================================================
-- 2. Static World Components, Templates, & Reusable ECS Systems (PR #991)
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

CREATE TABLE FUNCTION advance_sparks(
    src ANY TABLE,
    frac COLUMN<FLOAT64> OF src,
    dir COLUMN<FLOAT64> OF src,
    speed COLUMN<FLOAT64> OF src,
    perimeter FLOAT64,
    step FLOAT64,
) AS (
    FROM src
    |> EXTEND frac + dir * (speed * step) / greatest(perimeter, 1.0) AS _raw
    |> SET COLUMN(frac) = least(greatest(_raw - floor(_raw), 0.0), 1.0)
    |> DROP _raw
);

-- Static arena box and origin-centered visual templates (zero per-frame ST_Buffer).
CREATE TABLE world (
    arena GEOMETRY,
    qix_outer GEOMETRY,
    qix_inner GEOMETRY,
    spark GEOMETRY,
    marker GEOMETRY,
) AS (
    FROM one_row
    |> SELECT
        st_makeenvelope(arena_left, arena_top, arena_right, arena_bottom) AS arena,
        st_geomfromtext(
            'POLYGON ((0 -11, 4 -4, 11 0, 4 4, 0 11, -4 4, -11 0, -4 -4, 0 -11))',
        ) AS qix_outer,
        st_geomfromtext('POLYGON ((0 -6, 6 0, 0 6, -6 0, 0 -6))') AS qix_inner,
        st_geomfromtext(
            'POLYGON ((0 -7, 2 -2, 7 0, 2 2, 0 7, -2 2, -7 0, -2 -2, 0 -7))',
        ) AS spark,
        st_geomfromtext('POLYGON ((0 -5.5, 5.5 0, 0 5.5, -5.5 0, 0 -5.5))') AS marker,
);

-- ============================================================================
-- 3. Intents (MVI)
-- ============================================================================

-- Lift raw pointer events into field-space coordinates + discrete click releases.
CREATE EVENT STREAM pointer_events AS (
    FROM avenger.events
    |> WHERE type IN ('cursor_moved', 'mouse_down', 'mouse_up')
    |> EXTEND inverted.field.x AS x, inverted.field.y AS y
    |> WHERE x IS NOT NULL
    |> SELECT type, x, y
);

-- ============================================================================
-- 4. Model Reducer (Clock, Pointer Fold, & Level Transitions)
-- ============================================================================

SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);
SET clock = avenger.previous.clock + dt OPTIONS (every = 'frame');

SET pointer = (
    FROM new_events(pointer_events)
    |> AGGREGATE
        any_value(STRUCT(x, y) HAVING MAX seq) AS newest,
        countif(type = 'mouse_up') > 0 AS clicked,
    |> EXTEND avenger.previous.pointer AS old
    |> SELECT AS STRUCT
        ifnull(newest.x, old.x) AS x,
        ifnull(newest.y, old.y) AS y,
        clicked,
) OPTIONS (every = 'frame');

-- Restart a new run on click after Game Over, or initialize on frame 0.
SET restart = 0
    = (
        FROM avenger.previous.unclaimed
        |> AGGREGATE count(*)
    )
    OR (avenger.previous.game.phase = 'over' AND pointer.clicked) OPTIONS (every = 'frame');

SET load_level = restart
    OR (avenger.previous.game.phase = 'cleared'
        AND (avenger.previous.game.rest + dt >= clear_pause OR pointer.clicked)) OPTIONS (
    every = 'frame',
);

SET next_level = CASE
    WHEN restart THEN 1
    WHEN avenger.previous.game.phase = 'cleared' AND load_level THEN avenger.previous.game.level + 1
    ELSE avenger.previous.game.level
END OPTIONS (every = 'frame');

-- ============================================================================
-- 5. ECS Systems (Player Move, Polygon Slice, Unclaimed Arena, Qix, Sparks, Flashes)
-- ============================================================================

-- System 1: Candidate player step (gliding along `ST_ExteriorRing(unclaimed)` when safe, or
-- cutting inside `unclaimed` while extending `trail`), plus self-trail & enemy hazard checks.
CREATE TABLE move_step (
    x FLOAT64,
    y FLOAT64,
    trail GEOMETRY,
    did_slice BOOL,
    hit BOOL,
)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.player AS old
    |> WHERE NOT load_level
    |> CROSS JOIN avenger.previous.unclaimed AS u
    |> EXTEND
        st_exteriorring(u.shape) AS ring,
        st_point(pointer.x, pointer.y) AS ptr_pt,
        st_point(old.x, old.y) AS old_pt,
    |> EXTEND
        st_length(ring) AS perimeter,
        st_contains(u.shape, ptr_pt) AND NOT st_dwithin(ring, ptr_pt, 5.0) AS ptr_inside,
        pointer.x - old.x AS dx,
        pointer.y - old.y AS dy,
    |> EXTEND greatest(sqrt(dx * dx + dy * dy), 1e-6) AS reach
    -- Option A: Rim glide using ST_LineLocatePoint + ST_LineInterpolatePoint (shortest arc).
    |> EXTEND
        st_linelocatepoint(ring, old_pt) AS my_frac,
        st_linelocatepoint(ring, ptr_pt) AS target_frac,
    |> EXTEND
        CASE
            WHEN target_frac - my_frac > 0.5 THEN target_frac - my_frac - 1.0
            WHEN target_frac - my_frac < -0.5 THEN target_frac - my_frac + 1.0
            ELSE target_frac - my_frac
        END AS arc_d,
        (rim_speed * dt) / greatest(perimeter, 1.0) AS max_frac_step,
    |> EXTEND my_frac + least(greatest(arc_d, -max_frac_step), max_frac_step) AS raw_frac
    |> EXTEND
        st_lineinterpolatepoint(
            ring,
            least(greatest(raw_frac - floor(raw_frac), 0.0), 1.0),
        ) AS rim_pt,
    -- Option B: Direct step toward pointer (when venturing into or cutting across `unclaimed`).
    |> EXTEND
        least(
            greatest(old.x + dx / reach * least(cut_speed * dt, reach), arena_left),
            arena_right,
        ) AS cut_x,
        least(
            greatest(old.y + dy / reach * least(cut_speed * dt, reach), arena_top),
            arena_bottom,
        ) AS cut_y,
    |> EXTEND st_point(cut_x, cut_y) AS cut_pt
    |> EXTEND
        avenger.previous.game.phase = 'playing'
            AND (old.trail IS NOT NULL
                OR (old.safe <= safe_time - 0.35
                    AND ptr_inside
                    AND st_contains(u.shape, cut_pt))) AS cutting,
    |> EXTEND
        if(
            avenger.previous.game.phase != 'playing',
            old.x,
            if(cutting, cut_x, st_x(rim_pt)),
        ) AS step_x,
        if(
            avenger.previous.game.phase != 'playing',
            old.y,
            if(cutting, cut_y, st_y(rim_pt)),
        ) AS step_y,
    |> EXTEND st_point(step_x, step_y) AS step_pt
    -- Detect slice completion: returning to the boundary after drawing at least `min_cut_len`.
    |> EXTEND
        old.trail IS NOT NULL
            AND st_length(old.trail) >= min_cut_len
            AND (NOT st_contains(u.shape, step_pt) OR st_dwithin(ring, step_pt, 1.8)) AS did_slice,
    |> EXTEND
        if(did_slice, st_closestpoint(ring, step_pt), step_pt) AS final_pt,
    |> EXTEND
        CASE
            WHEN NOT cutting THEN CAST(NULL AS GEOMETRY)
            WHEN old.trail IS NULL THEN st_makeline(old_pt, final_pt)
            WHEN did_slice THEN st_addpoint(old.trail, final_pt)
            WHEN st_distance(st_endpoint(old.trail), final_pt) >= trail_step THEN st_addpoint(
                old.trail,
                final_pt,
            )
            ELSE old.trail
        END AS next_trail,
    -- Check self-trail crossing against the prefix excluding `self_tail_margin` near the head.
    |> EXTEND
        old.trail IS NOT NULL
            AND NOT did_slice
            AND st_length(old.trail) > self_tail_margin + 4.0
            AND abs(step_x - old.x) + abs(step_y - old.y) > 1e-6
            AND st_intersects(
                st_makeline(old_pt, step_pt),
                st_linesubstring(
                    old.trail,
                    0.0,
                    least(
                        greatest(
                            (st_length(old.trail) - self_tail_margin) / st_length(old.trail),
                            0.0,
                        ),
                        1.0,
                    ),
                ),
            ) AS self_hit,
    -- Check enemy hits via LEFT JOINs (Qix touching active trail/player, or Sparks on rim).
    |> LEFT JOIN avenger.previous.qix AS q ON next_trail IS NOT NULL
        AND (st_dwithin(next_trail, st_point(q.x, q.y), qix_radius)
            OR st_dwithin(final_pt, st_point(q.x, q.y), qix_radius + 3.0))
    |> AGGREGATE
        count(q.id) > 0 AS qix_hit,
        any_value(ring) AS ring,
        any_value(final_pt) AS final_pt,
        any_value(next_trail) AS next_trail,
       GROUP BY old.safe, did_slice, self_hit
    |> LEFT JOIN avenger.previous.sparks AS s ON next_trail IS NULL
        AND st_dwithin(final_pt, st_lineinterpolatepoint(ring, s.frac), spark_radius + 3.5)
    |> AGGREGATE
        count(s.id) > 0 AS spark_hit,
        any_value(final_pt) AS final_pt,
        any_value(next_trail) AS next_trail,
       GROUP BY safe, did_slice, self_hit, qix_hit
    |> EXTEND
        avenger.previous.game.phase = 'playing'
            AND (self_hit OR qix_hit OR (safe <= 0 AND spark_hit)) AS hit,
    |> SELECT
        st_x(final_pt) AS x,
        st_y(final_pt) AS y,
        next_trail AS trail,
        did_slice AND NOT hit AS did_slice,
        hit,
);

SET player_hit = 0
    < (
        FROM move_step
        |> WHERE hit
        |> AGGREGATE count(*)
    ) OPTIONS (every = 'frame');

-- System 2: Exact polygon split on slice completion. Keeps the Qix-occupied region (largest
-- piece containing a Qix), and records the newly claimed polygon + bonus if a Qix was trapped!
CREATE TABLE slice_result (
    kept GEOMETRY,
    claimed GEOMETRY,
    gained_pct FLOAT64,
    trapped_qix INT64,
)
OPTIONS (every = 'frame') AS (
    FROM move_step AS ms
    |> WHERE ms.did_slice AND ms.trail IS NOT NULL
    |> CROSS JOIN avenger.previous.unclaimed AS u
    |> EXTEND st_difference(u.shape, st_buffer(ms.trail, cut_half_width, 2)) AS diff
    |> CROSS JOIN UNNEST(st_dump(diff)) AS part
    |> WHERE st_area(part.geom) >= min_piece_area
    |> LEFT JOIN avenger.previous.qix AS q ON st_contains(part.geom, st_point(q.x, q.y))
    |> AGGREGATE
        count(q.id) AS qix_inside,
        any_value(st_area(part.geom)) AS piece_area,
        any_value(u.shape) AS old_shape,
       GROUP BY part.geom
    -- Prefer pieces containing a Qix (by largest area); fall back to largest piece if none.
    |> AGGREGATE
        any_value(geom HAVING MAX if(qix_inside > 0, 1e12 + piece_area, piece_area)) AS raw_kept,
        any_value(old_shape) AS old_shape,
    |> WHERE raw_kept IS NOT NULL
    |> EXTEND st_simplify(raw_kept, 0.4) AS simple
    |> EXTEND if(simple IS NOT NULL AND st_isvalid(simple), simple, raw_kept) AS kept
    |> EXTEND st_difference(old_shape, kept) AS claimed
    |> LEFT JOIN avenger.previous.qix AS q ON TRUE
    |> AGGREGATE
        countif(q.id IS NOT NULL AND NOT st_contains(kept, st_point(q.x, q.y))) AS outside_qix,
        countif(q.id IS NOT NULL AND st_contains(kept, st_point(q.x, q.y))) AS inside_qix,
        any_value(old_shape) AS old_shape,
        any_value(kept) AS kept,
        any_value(claimed) AS claimed,
    |> WHERE kept IS NOT NULL
    |> SELECT
        kept,
        claimed,
        greatest(st_area(old_shape) - st_area(kept), 0.0) / arena_area AS gained_pct,
        if(inside_qix > 0, outside_qix, 0) AS trapped_qix,
);

-- System 3: Active unclaimed arena polygon (always a single valid `ST_Polygon`).
CREATE TABLE unclaimed (shape GEOMETRY)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM slice_result
    |> WHERE NOT load_level
    |> SELECT kept AS shape
    |> UNION ALL (
        FROM avenger.previous.unclaimed
        |> WHERE NOT load_level
            AND 0
                = (
                    FROM slice_result
                    |> AGGREGATE count(*)
                )
        |> SELECT shape
       )
    |> UNION ALL (
        FROM world
        |> WHERE load_level
        |> SELECT arena AS shape
       )
);

-- System 4: Player state (snaps cleanly to the new perimeter after a slice or hit).
CREATE TABLE player (x FLOAT64, y FLOAT64, trail GEOMETRY, safe FLOAT64)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM move_step AS ms
    |> WHERE NOT load_level
    |> JOIN avenger.previous.player AS old ON TRUE
    |> CROSS JOIN unclaimed AS u
    |> EXTEND st_closestpoint(st_exteriorring(u.shape), st_point(ms.x, ms.y)) AS rim_snap
    |> SELECT
        if(ms.hit OR ms.did_slice, st_x(rim_snap), ms.x) AS x,
        if(ms.hit OR ms.did_slice, st_y(rim_snap), ms.y) AS y,
        if(ms.hit OR ms.did_slice, CAST(NULL AS GEOMETRY), ms.trail) AS trail,
        if(ms.hit, safe_time, greatest(old.safe - dt, 0.0)) AS safe,
    |> UNION ALL (
        FROM one_row
        |> WHERE load_level
        |> SELECT
            (arena_left + arena_right) / 2.0 AS x,
            arena_bottom AS y,
            CAST(NULL AS GEOMETRY) AS trail,
            safe_time AS safe,
       )
);

-- System 5: Bouncing Qix geometric enemies (reflect off any arbitrary carved wall via
-- `ST_ClosestPoint(ST_Boundary(unclaimed), pt)` and rotate via `integrate_angle`).
CREATE TABLE qix (
    id INT64,
    x FLOAT64,
    y FLOAT64,
    vx FLOAT64,
    vy FLOAT64,
    angle FLOAT64,
    spin FLOAT64,
)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.qix AS q
    |> WHERE NOT load_level
    |> CROSS JOIN unclaimed AS u
    |> EXTEND
        st_point(q.x, q.y) AS cur_pt,
        st_contains(u.shape, st_point(q.x, q.y)) AS cur_inside,
    |> EXTEND countif(cur_inside) OVER () AS any_inside
    -- Remove any Qix trapped outside the kept room when another Qix survived inside.
    |> WHERE cur_inside OR any_inside = 0
    |> EXTEND
        st_boundary(u.shape) AS wall,
        if(cur_inside, cur_pt, st_pointonsurface(u.shape)) AS safe_pt,
    |> EXTEND
        if(cur_inside, q.x, st_x(safe_pt)) AS bx,
        if(cur_inside, q.y, st_y(safe_pt)) AS by_pos,
    -- Gentle organic steering wobble so Qix paths stay lively and non-periodic.
    |> EXTEND
        if(avenger.previous.game.phase = 'playing', (rand() - 0.5) * 1.1 * dt, 0.0) AS steer,
    |> EXTEND
        q.vx * cos(steer) - q.vy * sin(steer) AS wvx,
        q.vx * sin(steer) + q.vy * cos(steer) AS wvy,
    |> EXTEND
        if(avenger.previous.game.phase = 'playing', bx + wvx * dt, bx) AS aim_x,
        if(avenger.previous.game.phase = 'playing', by_pos + wvy * dt, by_pos) AS aim_y,
    |> EXTEND
        NOT st_contains(u.shape, st_point(aim_x, aim_y))
            OR st_dwithin(wall, st_point(aim_x, aim_y), qix_radius) AS hit_wall,
        st_closestpoint(wall, st_point(bx, by_pos)) AS near_wall,
    |> EXTEND bx - st_x(near_wall) AS raw_nx, by_pos - st_y(near_wall) AS raw_ny
    |> EXTEND greatest(sqrt(raw_nx * raw_nx + raw_ny * raw_ny), 1e-6) AS n_len
    |> EXTEND raw_nx / n_len AS nx, raw_ny / n_len AS ny
    |> EXTEND wvx * nx + wvy * ny AS dot
    |> SELECT
        q.id,
        if(hit_wall, bx, aim_x) AS x,
        if(hit_wall, by_pos, aim_y) AS y,
        if(hit_wall AND dot < 0, wvx - 2.0 * dot * nx, wvx) AS vx,
        if(hit_wall AND dot < 0, wvy - 2.0 * dot * ny, wvy) AS vy,
        q.angle,
        q.spin,
    |> CALL integrate_angle(angle, spin, dt)
    |> UNION ALL (
        -- Level 1–2: 1 Qix; Level 3+: 2 Qix with escalating speed.
        FROM UNNEST(generate_array(1, if(next_level >= 3, 2, 1))) AS id
        |> WHERE load_level
        |> EXTEND
            qix_base_speed + (next_level - 1) * 14.0 AS spd,
            0.6 + id * 1.9 + rand() * 0.8 AS heading,
        |> SELECT
            id,
            if(next_level >= 3, 180.0 + (id - 1) * 120.0, 240.0) AS x,
            135.0 AS y,
            spd * cos(heading) AS vx,
            spd * sin(heading) AS vy,
            0.0 AS angle,
            if(mod(id, 2) = 0, -2.6, 2.6) AS spin,
       )
);

-- System 6: Perimeter-patrolling Sparks (Level 2: 1 Spark, Level 3+: 2 counter-rotating Sparks)
-- riding `ST_ExteriorRing(unclaimed)` via `advance_sparks` (`SET COLUMN(frac)`).
CREATE TABLE sparks (id INT64, frac FLOAT64, dir FLOAT64, speed FLOAT64)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.sparks
    |> WHERE NOT load_level
    |> CALL advance_sparks(
        frac,
        dir,
        speed,
        (
            FROM unclaimed
            |> SELECT st_length(st_exteriorring(shape))
        ),
        if(avenger.previous.game.phase = 'playing', dt, 0.0),
       )
    |> UNION ALL (
        FROM UNNEST(generate_array(1, least(greatest(next_level - 1, 0), 2))) AS id
        |> WHERE load_level
        |> SELECT
            id,
            if(id = 1, 0.25, 0.75) AS frac,
            if(id = 1, 1.0, -1.0) AS dir,
            spark_base_speed + greatest(next_level - 2, 0) * 12.0 AS speed,
       )
);

-- System 7: Neon territory-capture flashes (aged and pruned via `age_and_prune`).
CREATE TABLE flashes (shape GEOMETRY, age FLOAT64, color STRING)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.flashes
    |> WHERE NOT load_level
    |> CALL age_and_prune(age, flash_life, dt)
    |> UNION ALL (
        FROM slice_result
        |> WHERE NOT load_level AND claimed IS NOT NULL
        |> SELECT
            claimed AS shape,
            0.0 AS age,
            if(gained_pct >= 0.15 OR trapped_qix > 0, '#fde047', '#7dd3fc') AS color,
       )
);

-- Update persistent game state atomically.
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        greatest(
            0.0,
            least(
                1.0,
                1.0
                    - ifnull(
                        (
                            FROM unclaimed
                            |> SELECT st_area(shape) / arena_area
                        ),
                        1.0,
                    ),
            ),
        ) AS next_pct,
        ifnull(
            (
                FROM slice_result
                |> SELECT CAST(round(gained_pct * 100.0) AS INT64) * if(gained_pct >= 0.15, 20, 10)
                    + trapped_qix * 500
            ),
            0,
        ) AS slice_points,
        ifnull(
            (
                FROM slice_result
                |> SELECT CASE
                    WHEN trapped_qix > 0 THEN 'QIX CAPTURED! +500'
                    WHEN gained_pct >= 0.15 THEN concat(
                        'BIG SLICE! +',
                        CAST(CAST(round(gained_pct * 100.0) AS INT64) AS STRING),
                        '%  (2x)',
                    )
                    ELSE ''
                   END
            ),
            '',
        ) AS slice_callout,
    |> EXTEND
        NOT load_level AND old.phase = 'playing' AND next_pct >= win_share AS just_cleared,
        if(restart, starting_lives, greatest(old.lives - if(player_hit, 1, 0), 0)) AS next_lives,
    |> EXTEND
        if(
            restart,
            0,
            old.score + slice_points + if(just_cleared, 250 * next_level, 0),
        ) AS next_score,
    |> SELECT AS STRUCT
        CASE
            WHEN load_level THEN 'playing'
            WHEN just_cleared THEN 'cleared'
            WHEN old.phase = 'playing' AND next_lives <= 0 THEN 'over'
            ELSE old.phase
        END AS phase,
        next_level AS level,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        next_lives AS lives,
        if(load_level, 0.0, next_pct) AS claimed_pct,
        CASE
            WHEN load_level THEN 0.0
            WHEN old.phase = 'cleared' OR just_cleared THEN old.rest + dt
            ELSE 0.0
        END AS rest,
        CASE
            WHEN load_level THEN ''
            WHEN player_hit THEN 'TRAIL CUT!'
            WHEN slice_callout != '' THEN slice_callout
            ELSE old.banner
        END AS banner,
        CASE
            WHEN load_level THEN 2.0
            WHEN player_hit OR slice_callout != '' THEN 0.0
            ELSE old.banner_age + dt
        END AS banner_age,
) OPTIONS (every = 'frame');

-- ============================================================================
-- 6. Pure View (MVI)
-- ============================================================================

FROM (
    -- Outer dark backdrop, claimed-territory arena plate, and top claimed-% progress bar.
    FROM one_row
    |> AGGREGATE layer(
        mark_canvas_rect(
            id => 'field',
            x => 0,
            y => 0,
            width => field_width,
            height => field_height,
            fill => '#0a0f1c',
            coord => canvas(view_box => [field_width, field_height]),
        ),
        mark_canvas_rect(
            x => arena_left,
            y => arena_top,
            width => arena_right - arena_left,
            height => arena_bottom - arena_top,
            fill => '#173e5c',
            stroke => '#38bdf8',
            stroke_width => 1.5,
            interactive => FALSE,
        ),
        mark_canvas_rect(
            x => 176,
            y => 9,
            width => 128,
            height => 8,
            fill => '#1e293b',
            stroke => '#475569',
            stroke_width => 0.8,
            interactive => FALSE,
        ),
        mark_canvas_rect(
            x => 177,
            y => 10,
            width => least(game.claimed_pct / win_share, 1.0) * 126.0,
            height => 6,
            fill => value(if(game.claimed_pct >= win_share, '#4ade80', '#38bdf8')),
            interactive => FALSE,
        ),
       ) AS board
) CROSS JOIN (
    -- Dark unclaimed cutout with crisp glowing cyan perimeter.
    FROM unclaimed
    |> AGGREGATE mark_canvas_shape(
        geometry => shape,
        fill => '#080c16',
        stroke => '#38bdf8',
        stroke_width => 2.0,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS void_zone
) CROSS JOIN (
    -- Fading neon pulse over each newly claimed polygon.
    FROM flashes
    |> AGGREGATE mark_canvas_shape(
        geometry => shape,
        fill => value(color),
        opacity => value(greatest(0.55 * (1.0 - age / flash_life), 0.0)),
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS pulse
) CROSS JOIN (
    -- Active glowing cutting trail while venturing inside `unclaimed`.
    FROM player
    |> WHERE trail IS NOT NULL
    |> AGGREGATE mark_canvas_shape(
        geometry => trail,
        stroke => '#facc15',
        stroke_width => 2.2,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS cut_line
) CROSS JOIN (
    -- All moving sprites (Qix prisms, patrolling Sparks, and player diamond) in one layer.
    FROM (
        FROM qix
        |> CROSS JOIN world
        |> CROSS JOIN UNNEST([1, 2]) AS ring_id
        |> SELECT
            if(
                ring_id = 1,
                placed(world.qix_outer, 1.0, qix.angle, qix.x, qix.y),
                placed(world.qix_inner, 1.0, -qix.angle * 1.5, qix.x, qix.y),
            ) AS geom,
            if(ring_id = 1, '#e11d48', '#fda4af') AS fill,
            if(ring_id = 1, '#fb7185', '#ffffff') AS stroke,
            1.0 AS opacity,
        |> UNION ALL (
            FROM sparks
            |> CROSS JOIN unclaimed
            |> CROSS JOIN world
            |> EXTEND st_lineinterpolatepoint(st_exteriorring(unclaimed.shape), sparks.frac) AS sp
            |> SELECT
                placed(world.spark, 1.0, clock * 7.0 * sparks.dir, st_x(sp), st_y(sp)) AS geom,
                '#fb923c' AS fill,
                '#fef08a' AS stroke,
                1.0 AS opacity,
           )
        |> UNION ALL (
            FROM player
            |> CROSS JOIN world
            |> SELECT
                placed(
                    world.marker,
                    1.0,
                    if(player.trail IS NOT NULL, clock * 4.0, 0.0),
                    player.x,
                    player.y,
                ) AS geom,
                if(player.trail IS NOT NULL, '#fde047', '#38bdf8') AS fill,
                '#ffffff' AS stroke,
                if(
                    player.safe > 0 AND mod(CAST(floor(clock * 14) AS INT64), 2) = 0,
                    0.4,
                    1.0,
                ) AS opacity,
           )
    )
    |> AGGREGATE mark_canvas_shape(
        geometry => geom,
        fill => value(fill),
        stroke => value(stroke),
        stroke_width => 1.2,
        opacity => value(opacity),
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS sprites
) CROSS JOIN (
    -- HUD readouts, callout banner, and level-clear / game-over overlays.
    FROM UNNEST(
        [
            STRUCT(
                'left' AS align,
                concat(
                    'Lvl ',
                    CAST(game.level AS STRING),
                    '   ',
                    CAST(CAST(round(game.claimed_pct * 100.0) AS INT64) AS STRING),
                    '% / ',
                    CAST(CAST(round(win_share * 100.0) AS INT64) AS STRING),
                    '%',
                ) AS label,
                18.0 AS x,
                16.0 AS y,
                11.0 AS size,
                '#e2e8f0' AS fill,
            ),
            STRUCT(
                'right',
                concat(
                    'Score ',
                    CAST(game.score AS STRING),
                    if(game.best > 0, concat('  ·  Best ', CAST(game.best AS STRING)), ''),
                    '   ',
                    repeat('● ', game.lives),
                ),
                field_width - 18.0,
                16.0,
                11.0,
                '#fde047',
            ),
            STRUCT(
                'center',
                if(
                    game.phase = 'playing' AND game.banner != '' AND game.banner_age < 1.1,
                    game.banner,
                    '',
                ),
                field_width / 2.0,
                68.0,
                13.0,
                if(game.banner = 'TRAIL CUT!', '#fb7185', '#fde047'),
            ),
            STRUCT(
                'center',
                CASE game.phase
                    WHEN 'cleared' THEN concat('Level ', CAST(game.level AS STRING), ' Cleared!')
                    WHEN 'over' THEN 'Game Over'
                    ELSE ''
                END,
                field_width / 2.0,
                128.0,
                22.0,
                '#ffffff',
            ),
            STRUCT(
                'center',
                CASE game.phase
                    WHEN 'cleared' THEN concat(
                        'Claimed ',
                        CAST(CAST(round(game.claimed_pct * 100.0) AS INT64) AS STRING),
                        '%  ·  +',
                        CAST(250 * game.level AS STRING),
                        ' bonus  ·  Next level...',
                    )
                    WHEN 'over' THEN concat(
                        'Score ',
                        CAST(game.score AS STRING),
                        '  ·  Best ',
                        CAST(game.best AS STRING),
                        '  ·  Click to play again',
                    )
                    ELSE ''
                END,
                field_width / 2.0,
                150.0,
                11.0,
                '#cbd5e1',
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
    void_zone,
    pulse,
    cut_line,
    sprites,
    words,
    width => 960,
    height => 540,
   ) AS chart;
