-- Claim (Qix Edition): carve territory out of a neon arena while dodging bouncing Qix prisms
-- and perimeter-patrolling Sparks.
--
-- Architecture (MVI + Bevy-ECS + Streams):
--   1. Types, constants, and static world config (`world`) + local `advance_sparks` system
--   2. Time & MVI intents (`tick`, `intents` -> frame-coalesced `STREAM_REDUCE` `pointer`)
--   3. Collisions & domain events (`move_step`, `slice_result`, `claim_flashes`)
--   4. Game state reducer (`game`, `restarted`, `load_level`, `next_level`)
--   5. Entity systems (`unclaimed`, `player`, `qix`, `sparks`, `flashes`)
--   6. Pure view

IMPORT MODULE types;
IMPORT MODULE math;
IMPORT MODULE physics;
IMPORT MODULE fx;
IMPORT MODULE ui;

-- ============================================================================
-- 1. Types, Constants & Static World Config
-- ============================================================================

CREATE TYPE PhasePlaying AS STRUCT<kind 'playing'>;
CREATE TYPE PhaseCleared AS STRUCT<kind 'cleared', rest FLOAT64>;
CREATE TYPE PhaseOver AS STRUCT<kind 'over'>;
CREATE TYPE ClaimPhase AS PhasePlaying | PhaseCleared | PhaseOver;

CREATE TYPE FlashKind AS 'normal' | 'big';

CREATE TYPE PointerState AS STRUCT<pos types.Vec2, clicked BOOL>;
CREATE TYPE GameState AS STRUCT<types.GameBase<ClaimPhase>.*, level INT64, lives INT64, claimed_pct FLOAT64, banner STRING, banner_age FLOAT64,>;

DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;
DECLARE arena_left FLOAT64 DEFAULT 48.0;
DECLARE arena_top FLOAT64 DEFAULT 46.0;
DECLARE arena_right FLOAT64 DEFAULT 432.0;
DECLARE arena_bottom FLOAT64 DEFAULT 224.0;
DECLARE arena_area FLOAT64 DEFAULT 68352.0;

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

-- Local ECS system: advance perimeter-patrolling sparks along `[0, 1)`.
CREATE TABLE FUNCTION advance_sparks(
    src ANY TABLE,
    perimeter FLOAT64,
    step FLOAT64,
    frac COLUMN<FLOAT64> OF src DEFAULT frac,
    dir COLUMN<FLOAT64> OF src DEFAULT dir,
    speed COLUMN<FLOAT64> OF src DEFAULT speed,
) AS (
    FROM src
    |> EXTEND frac + dir * (speed * step) / greatest(perimeter, 1.0) AS _raw
    |> SET COLUMN(frac) = math.clamp(_raw - floor(_raw), 0.0, 1.0)
    |> DROP _raw
);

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

DECLARE clock FLOAT64 DEFAULT 0.0;
SET clock = avenger.previous.clock + tick.dt;

CREATE STREAM intents AS (
    FROM avenger.events
    |> WHERE type IN ('cursor_moved', 'mouse_down', 'mouse_up')
    |> EXTEND inverted.field.x AS x, inverted.field.y AS y
    |> WHERE x IS NOT NULL
    |> SELECT type, x, y
);

DECLARE pointer PointerState DEFAULT NEW PointerState {
    pos: NEW types.Vec2 { x: 240.0, y: 224.0 },
    clicked: FALSE,
};
SET pointer = stream_reduce(
    intents,
    replace_fields(avenger.previous.pointer, FALSE AS clicked),
    (s, e) ->
        replace_fields(
            s,
            NEW types.Vec2 { x: e.x, y: e.y } AS pos,
            s.clicked OR e.type = 'mouse_up' AS clicked,
        ),
) OPTIONS (every = 'frame');

-- ============================================================================
-- 3. Collisions & Domain Events (Reactive DAG, No Timers)
-- ============================================================================

DECLARE restarted BOOL DEFAULT FALSE;
SET restarted = (tick.now IS NOT NULL
    AND 0
        = (
            FROM avenger.previous.unclaimed
            |> AGGREGATE count(*)
        ))
    OR (avenger.previous.game.phase IS PhaseOver AND pointer.clicked);

DECLARE load_level BOOL DEFAULT FALSE;
SET load_level = restarted
    OR (avenger.previous.game.phase IS PhaseCleared
        AND (avenger.previous.game.phase.rest + tick.dt >= clear_pause OR pointer.clicked));

DECLARE next_level INT64 DEFAULT 1;
SET next_level = CASE
    WHEN restarted THEN 1
    WHEN avenger.previous.game.phase IS PhaseCleared AND load_level THEN avenger.previous.game.level + 1
    ELSE avenger.previous.game.level
END;

CREATE TABLE move_step AS (
    FROM avenger.previous.player AS old
    |> WHERE tick.now IS NOT NULL AND NOT load_level
    |> CROSS JOIN avenger.previous.unclaimed AS u
    |> EXTEND
        st_exteriorring(u.shape) AS ring,
        st_point(pointer.pos.x, pointer.pos.y) AS ptr_pt,
        st_point(old.pos.x, old.pos.y) AS old_pt,
    |> EXTEND
        st_length(ring) AS perimeter,
        st_contains(u.shape, ptr_pt) AND NOT st_dwithin(ring, ptr_pt, 5.0) AS ptr_inside,
        pointer.pos.x - old.pos.x AS dx,
        pointer.pos.y - old.pos.y AS dy,
    |> EXTEND greatest(sqrt(dx * dx + dy * dy), 1e-6) AS reach
    |> EXTEND
        st_linelocatepoint(ring, old_pt) AS my_frac,
        st_linelocatepoint(ring, ptr_pt) AS target_frac,
    |> EXTEND
        CASE
            WHEN target_frac - my_frac > 0.5 THEN target_frac - my_frac - 1.0
            WHEN target_frac - my_frac < -0.5 THEN target_frac - my_frac + 1.0
            ELSE target_frac - my_frac
        END AS arc_d,
        (rim_speed * tick.dt) / greatest(perimeter, 1.0) AS max_frac_step,
    |> EXTEND my_frac + math.clamp(arc_d, -max_frac_step, max_frac_step) AS raw_frac
    |> EXTEND
        st_lineinterpolatepoint(
            ring,
            math.clamp(raw_frac - floor(raw_frac), 0.0, 1.0),
        ) AS rim_pt,
    |> EXTEND
        math.clamp(
            old.pos.x + dx / reach * least(cut_speed * tick.dt, reach),
            arena_left,
            arena_right,
        ) AS cut_x,
        math.clamp(
            old.pos.y + dy / reach * least(cut_speed * tick.dt, reach),
            arena_top,
            arena_bottom,
        ) AS cut_y,
    |> EXTEND st_point(cut_x, cut_y) AS cut_pt
    |> EXTEND
        avenger.previous.game.phase IS PhasePlaying
            AND (old.trail IS NOT NULL
                OR (old.safe <= safe_time - 0.35
                    AND ptr_inside
                    AND st_contains(u.shape, cut_pt))) AS cutting,
    |> EXTEND
        if(
            NOT (avenger.previous.game.phase IS PhasePlaying),
            old.pos.x,
            if(cutting, cut_x, st_x(rim_pt)),
        ) AS step_x,
        if(
            NOT (avenger.previous.game.phase IS PhasePlaying),
            old.pos.y,
            if(cutting, cut_y, st_y(rim_pt)),
        ) AS step_y,
    |> EXTEND st_point(step_x, step_y) AS step_pt
    |> EXTEND
        old.trail IS NOT NULL
            AND st_length(old.trail) >= min_cut_len
            AND (NOT st_contains(u.shape, step_pt) OR st_dwithin(ring, step_pt, 1.8)) AS did_slice,
    |> EXTEND if(did_slice, st_closestpoint(ring, step_pt), step_pt) AS final_pt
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
    |> EXTEND
        old.trail IS NOT NULL
            AND NOT did_slice
            AND st_length(old.trail) > self_tail_margin + 4.0
            AND abs(step_x - old.pos.x) + abs(step_y - old.pos.y) > 1e-6
            AND st_intersects(
                st_makeline(old_pt, step_pt),
                st_linesubstring(
                    old.trail,
                    0.0,
                    math.clamp(
                        (st_length(old.trail) - self_tail_margin) / st_length(old.trail),
                        0.0,
                        1.0,
                    ),
                ),
            ) AS self_hit,
    |> LEFT JOIN avenger.previous.qix AS q ON next_trail IS NOT NULL
        AND (st_dwithin(next_trail, st_point(q.pos.x, q.pos.y), qix_radius)
            OR st_dwithin(final_pt, st_point(q.pos.x, q.pos.y), qix_radius + 3.0))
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
        avenger.previous.game.phase IS PhasePlaying
            AND (self_hit OR qix_hit OR (safe <= 0 AND spark_hit)) AS hit,
    |> SELECT
        NEW types.Vec2 { x: st_x(final_pt), y: st_y(final_pt) } AS pos,
        next_trail AS trail,
        did_slice AND NOT hit AS did_slice,
        hit,
);

DECLARE player_hit BOOL DEFAULT FALSE;
SET player_hit = 0
    < (
        FROM move_step
        |> WHERE hit
        |> AGGREGATE count(*)
    );

CREATE TABLE slice_result AS (
    FROM move_step AS ms
    |> WHERE ms.did_slice AND ms.trail IS NOT NULL
    |> CROSS JOIN avenger.previous.unclaimed AS u
    |> EXTEND st_difference(u.shape, st_buffer(ms.trail, cut_half_width, 2)) AS diff
    |> CROSS JOIN UNNEST(st_dump(diff)) AS part
    |> WHERE st_area(part.geom) >= min_piece_area
    |> LEFT JOIN avenger.previous.qix AS q ON st_contains(part.geom, st_point(q.pos.x, q.pos.y))
    |> AGGREGATE
        count(q.id) AS qix_inside,
        any_value(st_area(part.geom)) AS piece_area,
        any_value(u.shape) AS old_shape,
       GROUP BY part.geom
    |> AGGREGATE
        any_value(geom HAVING MAX if(qix_inside > 0, 1e12 + piece_area, piece_area)) AS raw_kept,
        any_value(old_shape) AS old_shape,
    |> WHERE raw_kept IS NOT NULL
    |> EXTEND st_simplify(raw_kept, 0.4) AS simple
    |> EXTEND if(simple IS NOT NULL AND st_isvalid(simple), simple, raw_kept) AS kept
    |> EXTEND st_difference(old_shape, kept) AS claimed
    |> LEFT JOIN avenger.previous.qix AS q ON TRUE
    |> AGGREGATE
        countif(
            q.id IS NOT NULL AND NOT st_contains(kept, st_point(q.pos.x, q.pos.y)),
        ) AS outside_qix,
        countif(q.id IS NOT NULL AND st_contains(kept, st_point(q.pos.x, q.pos.y))) AS inside_qix,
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

-- Territory capture flashes consume `slice_result` directly (single-producer Bevy intermediate).

-- ============================================================================
-- 4. Entity Systems (Unscheduled Archetype Tables)
-- ============================================================================

CREATE TABLE unclaimed (shape GEOMETRY) AS (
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

CREATE TABLE player (pos types.Vec2, trail GEOMETRY, safe FLOAT64) AS (
    FROM move_step AS ms
    |> WHERE NOT load_level
    |> JOIN avenger.previous.player AS old ON TRUE
    |> CROSS JOIN unclaimed AS u
    |> EXTEND st_closestpoint(st_exteriorring(u.shape), st_point(ms.pos.x, ms.pos.y)) AS rim_snap
    |> SELECT
        if(
            ms.hit OR ms.did_slice,
            NEW types.Vec2 { x: st_x(rim_snap), y: st_y(rim_snap) },
            ms.pos,
        ) AS pos,
        if(ms.hit OR ms.did_slice, CAST(NULL AS GEOMETRY), ms.trail) AS trail,
        if(ms.hit, safe_time, greatest(old.safe - tick.dt, 0.0)) AS safe,
    |> UNION ALL (
        FROM one_row
        |> WHERE load_level
        |> SELECT
            NEW types.Vec2 { x: (arena_left + arena_right) / 2.0, y: arena_bottom } AS pos,
            CAST(NULL AS GEOMETRY) AS trail,
            safe_time AS safe,
       )
);

CREATE TABLE qix (id INT64, pos types.Pose, vel types.Vec2, spin FLOAT64) AS (
    FROM avenger.previous.qix AS q
    |> WHERE NOT load_level
    |> CROSS JOIN unclaimed AS u
    |> EXTEND
        st_point(q.pos.x, q.pos.y) AS cur_pt,
        st_contains(u.shape, st_point(q.pos.x, q.pos.y)) AS cur_inside,
    |> EXTEND countif(cur_inside) OVER () AS any_inside
    |> WHERE cur_inside OR any_inside = 0
    |> EXTEND
        st_boundary(u.shape) AS wall,
        if(cur_inside, cur_pt, st_pointonsurface(u.shape)) AS safe_pt,
    |> EXTEND
        if(cur_inside, q.pos.x, st_x(safe_pt)) AS bx,
        if(cur_inside, q.pos.y, st_y(safe_pt)) AS by_pos,
    |> EXTEND
        if(avenger.previous.game.phase IS PhasePlaying, (rand() - 0.5) * 1.1 * tick.dt, 0.0) AS steer,
    |> EXTEND
        q.vel.x * cos(steer) - q.vel.y * sin(steer) AS wvx,
        q.vel.x * sin(steer) + q.vel.y * cos(steer) AS wvy,
    |> EXTEND
        if(avenger.previous.game.phase IS PhasePlaying, bx + wvx * tick.dt, bx) AS aim_x,
        if(avenger.previous.game.phase IS PhasePlaying, by_pos + wvy * tick.dt, by_pos) AS aim_y,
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
        NEW types.Pose {
            x: if(hit_wall, bx, aim_x),
            y: if(hit_wall, by_pos, aim_y),
            angle: q.pos.angle,
        } AS pos,
        NEW types.Vec2 {
            x: if(hit_wall AND dot < 0, wvx - 2.0 * dot * nx, wvx),
            y: if(hit_wall AND dot < 0, wvy - 2.0 * dot * ny, wvy),
        } AS vel,
        q.spin,
    |> CALL physics.integrate_angle(tick.dt)
    |> UNION ALL (
        FROM UNNEST(generate_array(1, if(next_level >= 3, 2, 1))) AS id
        |> WHERE load_level
        |> EXTEND
            qix_base_speed + (next_level - 1) * 14.0 AS spd,
            0.6 + id * 1.9 + rand() * 0.8 AS heading,
        |> SELECT
            id,
            NEW types.Pose {
                x: if(next_level >= 3, 180.0 + (id - 1) * 120.0, 240.0),
                y: 135.0,
                angle: 0.0,
            } AS pos,
            NEW types.Vec2 { x: spd * cos(heading), y: spd * sin(heading) } AS vel,
            if(mod(id, 2) = 0, -2.6, 2.6) AS spin,
       )
);

CREATE TABLE sparks (id INT64, frac FLOAT64, dir FLOAT64, speed FLOAT64) AS (
    FROM avenger.previous.sparks
    |> WHERE NOT load_level
    |> CALL advance_sparks(
        (
            FROM unclaimed
            |> SELECT st_length(st_exteriorring(shape))
        ),
        if(avenger.previous.game.phase IS PhasePlaying, tick.dt, 0.0),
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

CREATE TABLE flashes (shape GEOMETRY, age FLOAT64, kind FlashKind) AS (
    FROM avenger.previous.flashes
    |> WHERE NOT load_level
    |> CALL fx.age_and_prune(flash_life, tick.dt)
    |> UNION ALL (
        FROM slice_result
        |> WHERE NOT load_level AND claimed IS NOT NULL
        |> SELECT
            claimed AS shape,
            0.0 AS age,
            if(gained_pct >= 0.15 OR trapped_qix > 0, 'big', 'normal') AS kind,
       )
);

-- ============================================================================
-- 5. Game State (AppState Reducer)
-- ============================================================================

DECLARE game GameState DEFAULT NEW GameState {
    phase: NEW PhasePlaying {},
    score: 0,
    best: 0,
    level: 1,
    lives: 3,
    claimed_pct: 0.0,
    banner: '',
    banner_age: 2.0,
};
SET game = (
    FROM one_row
    |> EXTEND avenger.previous.game AS old
    |> EXTEND
        math.clamp(
            1.0
                - ifnull(
                    (
                        FROM unclaimed
                        |> SELECT st_area(shape) / arena_area
                    ),
                    1.0,
                ),
            0.0,
            1.0,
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
        NOT load_level AND old.phase IS PhasePlaying AND next_pct >= win_share AS just_cleared,
        if(restarted, starting_lives, greatest(old.lives - if(player_hit, 1, 0), 0)) AS next_lives,
    |> EXTEND
        if(
            restarted,
            0,
            old.score + slice_points + if(just_cleared, 250 * next_level, 0),
        ) AS next_score,
    |> SELECT replace_fields(
        old,
        CASE
            WHEN load_level THEN NEW PhasePlaying {}
            WHEN just_cleared THEN NEW PhaseCleared { rest: tick.dt }
            WHEN old.phase IS PhasePlaying AND next_lives <= 0 THEN NEW PhaseOver {}
            WHEN old.phase IS PhaseCleared THEN NEW PhaseCleared {
                rest: old.phase.rest + tick.dt,
            }
            ELSE old.phase
        END AS phase,
        next_level AS level,
        next_score AS score,
        greatest(old.best, next_score) AS best,
        next_lives AS lives,
        if(load_level, 0.0, next_pct) AS claimed_pct,
        CASE
            WHEN load_level THEN ''
            WHEN player_hit THEN 'TRAIL CUT!'
            WHEN slice_callout != '' THEN slice_callout
            ELSE old.banner
        END AS banner,
        CASE
            WHEN load_level THEN 2.0
            WHEN player_hit OR slice_callout != '' THEN 0.0
            ELSE old.banner_age + tick.dt
        END AS banner_age,
       )
);

-- ============================================================================
-- 6. Extract & Render (Pure View)
-- ============================================================================

FROM (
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
    FROM flashes
    |> AGGREGATE mark_canvas_shape(
        geometry => shape,
        fill => value(if(kind = 'big', '#fde047', '#7dd3fc')),
        opacity => value(greatest(0.55 * (1.0 - age / flash_life), 0.0)),
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS pulse
) CROSS JOIN (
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
    FROM (
        FROM qix
        |> CROSS JOIN world
        |> CROSS JOIN UNNEST([1, 2]) AS ring_id
        |> SELECT
            if(
                ring_id = 1,
                math.placed(world.qix_outer, qix.pos),
                math.placed(
                    world.qix_inner,
                    replace_fields(qix.pos, -qix.pos.angle * 1.5 AS angle),
                ),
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
                math.placed(
                    world.spark,
                    NEW types.Pose { x: st_x(sp), y: st_y(sp), angle: clock * 7.0 * sparks.dir },
                ) AS geom,
                '#fb923c' AS fill,
                '#fef08a' AS stroke,
                1.0 AS opacity,
           )
        |> UNION ALL (
            FROM player
            |> CROSS JOIN world
            |> SELECT
                math.placed(
                    world.marker,
                    NEW types.Pose {
                        x: player.pos.x,
                        y: player.pos.y,
                        angle: if(player.trail IS NOT NULL, clock * 4.0, 0.0),
                    },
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
    FROM one_row
    |> SELECT
        ui.hud_strip(
            concat(
                'Lvl ',
                CAST(game.level AS STRING),
                '   ',
                CAST(CAST(round(game.claimed_pct * 100.0) AS INT64) AS STRING),
                '% / ',
                CAST(CAST(round(win_share * 100.0) AS INT64) AS STRING),
                '%',
            ),
            if(
                game.phase IS PhasePlaying AND game.banner != '' AND game.banner_age < 1.1,
                game.banner,
                NULL,
            ),
            concat(
                'Score ',
                CAST(game.score AS STRING),
                if(game.best > 0, concat('  ·  Best ', CAST(game.best AS STRING)), ''),
                '   ',
                repeat('● ', game.lives),
            ),
            field_width,
            field_height,
            16.0,
            18.0,
            11.0,
            12.0,
            '#e2e8f0',
            if(game.banner = 'TRAIL CUT!', '#fb7185', '#fde047'),
        ) AS hud,
        ui.render_overlay(
            CASE
                WHEN game.phase IS PhaseCleared THEN NEW ui.OverlayBanner {
                    title: concat('Level ', CAST(game.level AS STRING), ' Cleared!'),
                    subtitle: concat(
                        'Claimed ',
                        CAST(CAST(round(game.claimed_pct * 100.0) AS INT64) AS STRING),
                        '%  ·  +',
                        CAST(250 * game.level AS STRING),
                        ' bonus  ·  Next level...',
                    ),
                    backdrop: FALSE,
                }
                WHEN game.phase IS PhaseOver THEN NEW ui.OverlayBanner {
                    title: 'Game Over',
                    subtitle: concat(
                        'Score ',
                        CAST(game.score AS STRING),
                        '  ·  Best ',
                        CAST(game.best AS STRING),
                        '  ·  Click to play again',
                    ),
                    backdrop: FALSE,
                }
                ELSE NEW ui.OverlayHidden {}
            END,
            field_width,
            field_height,
            title_size => 22.0,
            sub_size => 11.0,
            title_fill => '#ffffff',
            sub_fill => '#cbd5e1',
        ) AS overlay,
)
|> SELECT layer(
    board,
    void_zone,
    pulse,
    cut_line,
    sprites,
    hud,
    overlay,
    width => 960,
    height => 540,
   ) AS chart;
