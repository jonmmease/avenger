-- Claim: three sides hold land on a field. Your marker goes to the pointer. Outside your land
-- it draws a trail, and when it comes back to your land, the land takes the trail and all
-- that the trail and the land close in, also the land of another side. Two other sides go
-- out from their land in circles. A marker that crosses the trail of another side removes the
-- trail and sends its marker home. A side that holds half of the field wins.

-- The field, in drawing units.
DECLARE field_width FLOAT64 DEFAULT 480.0;
DECLARE field_height FLOAT64 DEFAULT 270.0;

-- The markers: the units per second of yours and of the others, and the radius of the circle
-- in which another side goes out.
DECLARE speed FLOAT64 DEFAULT 95.0;
DECLARE bot_speed FLOAT64 DEFAULT 60.0;
DECLARE bot_radius FLOAT64 DEFAULT 38.0;

-- The trail: the least distance between two of its points, and half of its width when the
-- land takes it. The radius of the land of a side at the start, and the least area of land
-- with which a side stays in the game.
DECLARE trail_step FLOAT64 DEFAULT 4.0;
DECLARE trail_width FLOAT64 DEFAULT 1.5;
DECLARE start_radius FLOAT64 DEFAULT 24.0;
DECLARE least_land FLOAT64 DEFAULT 60.0;

-- The share of the field with which a side wins, and the seconds between the end of a game
-- and the next one.
DECLARE win_share FLOAT64 DEFAULT 0.5;
DECLARE rest_time FLOAT64 DEFAULT 2.5;

-- The place of the pointer on the field.
DECLARE pointer STRUCT<x FLOAT64, y FLOAT64> DEFAULT (70.0, 135.0);

-- Whether the game is over, the seconds since it ended, and whether a new game starts in
-- this frame.
DECLARE ended BOOL DEFAULT FALSE;
DECLARE rest FLOAT64 DEFAULT 0.0;
DECLARE new_game BOOL DEFAULT FALSE;

-- The seconds since the frame before. A long pause counts as a twentieth of a second.
DECLARE now TIMESTAMP DEFAULT current_timestamp();
DECLARE dt FLOAT64 DEFAULT 0.0;
SET now = current_timestamp() OPTIONS (every = 'frame');
SET dt = least(timestamp_diff(now, avenger.previous.now, MICROSECOND) / 1e6, 0.05) OPTIONS (
    every = 'frame',
);

-- The sides: yours is 0. Each has the place where it starts, the direction in which its
-- marker turns outside its land, and its colors.
CREATE TABLE sides (
    id INT64,
    name STRING,
    bot BOOL,
    turn FLOAT64,
    x FLOAT64,
    y FLOAT64,
    fill STRING,
    line STRING,
) AS (
    FROM UNNEST(
        [
            STRUCT(
                0 AS id,
                'You' AS name,
                FALSE AS bot,
                0.0 AS turn,
                70.0 AS x,
                135.0 AS y,
                '#1f6f8b' AS fill,
                '#7fdbff' AS line,
            ),
            STRUCT(1, 'Rose', TRUE, 1.0, 390.0, 70.0, '#8b1f55', '#ff7eb6'),
            STRUCT(2, 'Gold', TRUE, -1.0, 390.0, 200.0, '#8b6d1f', '#ffd166'),
        ],
    )
    |> SELECT id, name, bot, turn, x, y, fill, line
);

SET pointer = (
    FROM new_events(avenger.events)
    |> AGGREGATE
        max(if(inverted.field.x IS NOT NULL, seq, NULL)) AS placed,
        any_value(
            STRUCT(inverted.field.x AS x, inverted.field.y AS y),
            HAVING MAX if(inverted.field.x IS NOT NULL, seq, -1)
        ) AS place,
    |> SELECT AS STRUCT
        if(placed IS NULL, avenger.previous.pointer.x, place.x) AS x,
        if(placed IS NULL, avenger.previous.pointer.y, place.y) AS y,
) OPTIONS (every = 'frame');

-- A game is over when your side has no land, when one side is left, or when a side holds
-- its share of the field. A new game starts a time after that, and in the first frame.
SET ended = 0
    = (
        FROM avenger.previous.lands
        |> WHERE id = 0
        |> AGGREGATE count(*)
    )
    OR 2
        > (
            FROM avenger.previous.lands
            |> AGGREGATE count(*)
        )
    OR ifnull(
        (
            FROM avenger.previous.lands
            |> AGGREGATE max(st_area(shape))
        ),
        0.0,
    )
        >= win_share * field_width * field_height OPTIONS (every = 'frame');
SET rest = if(ended, avenger.previous.rest + dt, 0.0) OPTIONS (every = 'frame');
SET new_game = rest >= rest_time
    OR 0
        = (
            FROM avenger.previous.lands
            |> AGGREGATE count(*)
        ) OPTIONS (every = 'frame');

-- The step of each marker in the frame: where it was, where it is, and its direction. Yours
-- goes toward the pointer. Another marker wanders inside its land. Outside, it turns in a
-- circle until its trail is most of the circle, and then goes to the nearest point of its
-- land, from ST_ClosestPoint. At an edge of the field inside its land, it turns to the middle.
CREATE TABLE steps (id INT64, px FLOAT64, py FLOAT64, x FLOAT64, y FLOAT64, ux FLOAT64, uy FLOAT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.walkers AS w
    |> JOIN avenger.previous.lands AS land ON land.id = w.id
    |> WHERE NOT ended AND NOT new_game
    |> EXTEND pointer.x - w.x AS to_x, pointer.y - w.y AS to_y
    |> EXTEND sqrt(to_x * to_x + to_y * to_y) AS reach
    |> EXTEND st_closestpoint(land.shape, st_point(w.x, w.y)) AS home
    |> EXTEND st_x(home) - w.x AS home_x, st_y(home) - w.y AS home_y
    |> EXTEND
        greatest(sqrt(home_x * home_x + home_y * home_y), 1e-6) AS home_far,
        if(w.trail IS NULL, (rand() - 0.5) * 6 * dt, w.turn * bot_speed / bot_radius * dt) AS angle,
    |> EXTEND
        CASE
            WHEN NOT w.bot THEN if(reach > 1, to_x / reach, 0.0)
            WHEN w.trail IS NULL OR st_length(w.trail) < 5.5 * bot_radius THEN w.ux * cos(angle)
                - w.uy * sin(angle)
            ELSE home_x / home_far
        END AS dir_x,
        CASE
            WHEN NOT w.bot THEN if(reach > 1, to_y / reach, 0.0)
            WHEN w.trail IS NULL OR st_length(w.trail) < 5.5 * bot_radius THEN w.ux * sin(angle)
                + w.uy * cos(angle)
            ELSE home_y / home_far
        END AS dir_y,
        if(w.bot, bot_speed * dt, least(speed * dt, reach)) AS pace,
    |> EXTEND
        least(greatest(w.x + dir_x * pace, 4.0), field_width - 4) AS next_x,
        least(greatest(w.y + dir_y * pace, 4.0), field_height - 4) AS next_y,
    |> EXTEND
        w.bot
            AND w.trail IS NULL
            AND (next_x != w.x + dir_x * pace OR next_y != w.y + dir_y * pace) AS at_edge,
        field_width / 2 - next_x AS mid_x,
        field_height / 2 - next_y AS mid_y,
    |> EXTEND greatest(sqrt(mid_x * mid_x + mid_y * mid_y), 1e-6) AS mid_far
    |> SELECT
        w.id,
        w.x AS px,
        w.y AS py,
        next_x AS x,
        next_y AS y,
        if(at_edge, mid_x / mid_far, dir_x) AS ux,
        if(at_edge, mid_y / mid_far, dir_y) AS uy,
);

-- The sides whose trail a marker of another side crossed in the frame, by ST_Intersects of
-- the line of the step and the trail.
CREATE TABLE cuts (id INT64)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.walkers AS victim
    |> WHERE victim.trail IS NOT NULL
    |> JOIN steps AS mover ON mover.id != victim.id
        AND abs(mover.x - mover.px) + abs(mover.y - mover.py) > 1e-9
        AND st_intersects(
            st_makeline(st_point(mover.px, mover.py), st_point(mover.x, mover.y)),
            victim.trail,
        )
    |> AGGREGATE count(*) AS crossings GROUP BY victim.id AS id
    |> SELECT id
);

-- The land of each side whose marker came back to its land with a trail in the frame. The
-- trail gets a width with ST_Buffer and joins the land with ST_Union. What they close in is
-- a hole of the result, so the new land is the outer ring of each part of it, from ST_Dump,
-- ST_ExteriorRing and ST_MakePolygon, together by ST_Union_Agg. ST_Simplify removes the
-- points that the land does not need. It can make the two sides of a thin part cross, and
-- then the land is not valid by ST_IsValid and keeps all of its points.
CREATE TABLE claims (id INT64, shape GEOMETRY)
OPTIONS (every = 'frame') AS (
    FROM avenger.previous.walkers AS w
    |> WHERE w.trail IS NOT NULL
    |> JOIN steps ON steps.id = w.id
    |> JOIN avenger.previous.lands AS land ON land.id = w.id
    |> WHERE st_intersects(land.shape, st_point(steps.x, steps.y))
    |> WHERE NOT EXISTS (
        FROM cuts
        |> WHERE cuts.id = w.id
       )
    |> EXTEND st_union(
        land.shape,
        st_buffer(st_addpoint(w.trail, st_point(steps.x, steps.y)), trail_width, 2),
       ) AS joined
    |> CROSS JOIN UNNEST(st_dump(joined)) AS part
    |> AGGREGATE st_union_agg(st_makepolygon(st_exteriorring(part.geom))) AS filled
       GROUP BY w.id AS id
    |> WHERE filled IS NOT NULL
    |> EXTEND st_simplify(filled, 0.3) AS simple
    |> SELECT id, if(st_isvalid(simple), simple, filled) AS shape
);

-- The land of each side. A side with a claim has the land of the claim. ST_Difference
-- removes the claims of the other sides from the land of a side, and a side with less than
-- the least land leaves the game. Each side starts with a circle.
CREATE TABLE lands (id INT64, shape GEOMETRY)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.lands AS old
    |> WHERE NOT new_game
    |> LEFT JOIN claims ON claims.id = old.id
    |> LEFT JOIN (
        FROM avenger.previous.lands AS mine
        |> JOIN claims AS theirs ON theirs.id != mine.id
        |> AGGREGATE st_union_agg(theirs.shape) AS shape GROUP BY mine.id AS id
       ) AS lost ON lost.id = old.id
    |> EXTEND if(claims.shape IS NULL, old.shape, claims.shape) AS held
    |> EXTEND if(lost.shape IS NULL, held, st_difference(held, lost.shape)) AS kept
    |> WHERE st_area(kept) >= least_land
    |> SELECT old.id, kept AS shape
    |> UNION ALL (
        FROM sides
        |> WHERE new_game
        |> SELECT id, st_buffer(st_point(x, y), start_radius, 6) AS shape
       )
);

-- The markers, each with its trail while it is outside its land. A trail starts at the last
-- place inside the land and gets a point with ST_AddPoint after each distance. A marker
-- whose trail was crossed goes to a point of its land, from ST_PointOnSurface. A side
-- without land has no marker.
CREATE TABLE walkers (
    id INT64,
    bot BOOL,
    turn FLOAT64,
    x FLOAT64,
    y FLOAT64,
    ux FLOAT64,
    uy FLOAT64,
    trail GEOMETRY,
)
OPTIONS (every = 'frame', immediate = TRUE) AS (
    FROM avenger.previous.walkers AS old
    |> WHERE NOT new_game
    |> JOIN lands AS land ON land.id = old.id
    |> LEFT JOIN steps ON steps.id = old.id
    |> LEFT JOIN cuts ON cuts.id = old.id
    |> LEFT JOIN claims ON claims.id = old.id
    |> EXTEND ifnull(steps.x, old.x) AS next_x, ifnull(steps.y, old.y) AS next_y
    |> EXTEND st_point(next_x, next_y) AS place
    |> EXTEND st_intersects(land.shape, place) AS inside
    |> SELECT
        old.id,
        old.bot,
        old.turn,
        if(cuts.id IS NULL, next_x, st_x(st_pointonsurface(land.shape))) AS x,
        if(cuts.id IS NULL, next_y, st_y(st_pointonsurface(land.shape))) AS y,
        ifnull(steps.ux, old.ux) AS ux,
        ifnull(steps.uy, old.uy) AS uy,
        CASE
            WHEN cuts.id IS NOT NULL OR claims.id IS NOT NULL OR inside THEN CAST(NULL AS GEOMETRY)
            WHEN old.trail IS NULL AND (next_x != old.x OR next_y != old.y) THEN st_makeline(
                st_point(old.x, old.y),
                place,
            )
            WHEN old.trail IS NULL THEN CAST(NULL AS GEOMETRY)
            WHEN st_distance(st_endpoint(old.trail), place) >= trail_step THEN st_addpoint(
                old.trail,
                place,
            )
            ELSE old.trail
        END AS trail,
    |> UNION ALL (
        FROM sides
        |> WHERE new_game
        |> SELECT id, bot, turn, x, y, -1.0 AS ux, 0.0 AS uy, CAST(NULL AS GEOMETRY) AS trail
       )
);

FROM (
    FROM one_row
    |> AGGREGATE mark_canvas_rect(
        id => 'field',
        x => 0,
        y => 0,
        width => field_width,
        height => field_height,
        fill => '#10151c',
        coord => canvas(view_box => [field_width, field_height]),
       ) AS board
) CROSS JOIN (
    FROM lands
    |> JOIN sides ON sides.id = lands.id
    |> AGGREGATE mark_canvas_shape(
        geometry => lands.shape,
        fill => value(sides.fill),
        stroke => value(sides.line),
        stroke_width => 1,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS land
) CROSS JOIN (
    FROM walkers
    |> WHERE trail IS NOT NULL
    |> JOIN sides ON sides.id = walkers.id
    |> AGGREGATE mark_canvas_shape(
        geometry => walkers.trail,
        stroke => value(sides.line),
        stroke_width => 2,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS path
) CROSS JOIN (
    FROM walkers
    |> JOIN sides ON sides.id = walkers.id
    |> AGGREGATE mark_canvas_shape(
        geometry => st_buffer(st_point(walkers.x, walkers.y), 4, 3),
        fill => value(sides.line),
        stroke => '#ffffff',
        stroke_width => 1,
        interactive => FALSE,
        coord => canvas(view_box => [field_width, field_height]),
       ) AS marker
) CROSS JOIN (
    -- The share of the field of each side, and the side that holds the most when the game
    -- is over.
    FROM lands
    |> JOIN sides ON sides.id = lands.id
    |> EXTEND st_area(lands.shape) / (field_width * field_height) AS share
    |> AGGREGATE
        string_agg(
            concat(sides.name, ' ', CAST(CAST(round(share * 100) AS INT64) AS STRING), '%'),
            '    ',
            ORDER BY sides.id
        ) AS shares,
        any_value(sides.name HAVING MAX share) AS leader,
    |> CROSS JOIN UNNEST(
        [
            STRUCT('shares' AS kind, shares AS label),
            STRUCT(
                'end',
                CASE
                    WHEN NOT ended OR new_game OR leader IS NULL THEN ''
                    WHEN leader = 'You' THEN 'You hold the field'
                    ELSE concat(leader, ' holds the field')
                END,
            ),
        ],
       ) AS line
    |> AGGREGATE layer(
        mark_canvas_text(
            x => 10,
            y => 14,
            text => if(line.kind = 'shares', line.label, NULL),
            size => 12,
            fill => '#f4f1ff',
            align => 'left',
            interactive => FALSE,
            coord => canvas(view_box => [field_width, field_height]),
        ),
        mark_canvas_text(
            x => field_width / 2,
            y => field_height / 2,
            text => if(line.kind = 'end', line.label, NULL),
            size => 20,
            fill => '#ffffff',
            align => 'center',
            interactive => FALSE,
        ),
       ) AS words
)
|> SELECT layer(board, land, path, marker, words, width => 960, height => 540) AS chart
