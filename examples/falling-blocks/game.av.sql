-- Kiln. Track held keys even before the first tick and between rounds.
DECLARE request INT64 DEFAULT 0;
DECLARE held ARRAY<STRING> DEFAULT [];
DECLARE commands ARRAY<STRUCT<k STRING, seq INT64>> DEFAULT [];

SET (request, held, commands) = (
    FROM one_row
    |> WITH
        keys AS (
            FROM UNNEST(avenger.previous.held) AS k
            |> SELECT k, 0 AS seq, TRUE AS down
            |> UNION ALL (
                FROM avenger.new_events
                |> WHERE (focused = 'kiln' AND type IN ('key_press', 'key_release'))
                    OR type = 'blur'
                |> CROSS JOIN UNNEST(
                    ['Enter', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Space'],
                   ) AS k
                |> WHERE key = k OR type = 'blur'
                |> SELECT k, seq, type = 'key_press' AS down
               )
            |> EXTEND
                lag(down) OVER (PARTITION BY k ORDER BY seq) AS was_down,
                row_number() OVER (PARTITION BY k ORDER BY seq DESC) AS recency,
        ),
        taps AS (
            FROM keys
            |> WHERE seq > 0 AND down AND NOT ifnull(was_down, FALSE)
        ),
    |> LEFT JOIN avenger.previous.round_state ON TRUE
    |> SELECT AS STRUCT
        if(
            playing,
            avenger.previous.request,
            ifnull(
                (
                    FROM taps
                    |> WHERE k = 'Enter'
                    |> AGGREGATE max(seq)
                ),
                avenger.previous.request,
            ),
        ),
        ARRAY(
            FROM keys
            |> WHERE recency = 1 AND down
            |> SELECT k
            |> ORDER BY k
        ),
        -- One action for this tick and up to four more. Ignore commands outside a round.
        ARRAY(
            FROM UNNEST(avenger.previous.commands) AS cmd
            |> SELECT cmd.k, cmd.seq
            |> UNION ALL (
                FROM taps
                |> WHERE k != 'Enter'
                |> SELECT k, seq
               )
            |> CROSS JOIN avenger.previous.round_state AS r
            |> WHERE r.playing AND seq > r.consumed
            |> ORDER BY seq
            |> LIMIT 5
            |> SELECT AS STRUCT k, seq
        ),
);

-- Each cell is 10 * row + column in its local square. Turn it around the square's center.
CREATE TABLE shapes AS (
    FROM UNNEST(
        [
            STRUCT('I' AS kind, 4 AS size, [10, 11, 12, 13] AS cells, '#49c7ce' AS tint),
            ('J', 3, [0, 10, 11, 12], '#729dff'),
            ('L', 3, [2, 10, 11, 12], '#ff9657'),
            ('O', 2, [0, 1, 10, 11], '#ffcf62'),
            ('S', 3, [1, 2, 10, 11], '#9ed76b'),
            ('T', 3, [1, 10, 11, 12], '#bd96ff'),
            ('Z', 3, [0, 1, 11, 12], '#fa7481'),
        ],
    )
    |> CROSS JOIN UNNEST(cells) AS cell
    |> CROSS JOIN UNNEST([0, 1, 2, 3]) AS rotation
    |> EXTEND mod(cell, 10) AS x, div(cell, 10) AS y
    |> SELECT
        kind,
        rotation,
        tint,
        CASE rotation
            WHEN 0 THEN x
            WHEN 1 THEN size - 1 - y
            WHEN 2 THEN size - 1 - x
            ELSE y
        END AS dx,
        CASE rotation
            WHEN 0 THEN y
            WHEN 1 THEN x
            WHEN 2 THEN size - 1 - y
            ELSE size - 1 - x
        END AS dy,
);

-- Center the spawn pose with its top row visible. The bar occupies row 1 of its square.
CREATE FUNCTION spawn_x(piece STRING) AS (if(piece = 'O', 4, 3));
CREATE FUNCTION spawn_y(piece STRING) AS (if(piece = 'I', -1, 0));

CREATE FUNCTION new_bag() AS (ARRAY(
    FROM shapes
    |> SELECT DISTINCT kind
    |> ORDER BY rand()
));

-- One scheduled row owns the whole round. A completed game keeps its last row.
CREATE TABLE round_state (
    seen INT64,
    playing BOOL,
    board ARRAY<STRUCT<x INT64, y INT64, kind STRING>>,
    kind STRING,
    rotation INT64,
    ox INT64,
    oy INT64,
    bag ARRAY<STRING>,
    next_idx INT64,
    score INT64,
    lines INT64,
    fall_at INT64,
    lock_at INT64,
    consumed INT64,
)
OPTIONS (
    every = 50,
    immediate = TRUE,
    enabled = (
        FROM round_state
        |> AGGREGATE ifnull(logical_or(playing OR seen < request), request > 0)
    ),
) AS (
    FROM one_row
    |> WITH
        initial AS (
            FROM one_row
            |> LEFT JOIN avenger.previous.round_state AS prev ON TRUE
            |> EXTEND
                NOT ifnull(playing, FALSE) AS fresh,
                unix_millis(current_timestamp()) AS now_ms,
            |> EXTEND
                if(fresh, new_bag(), bag) AS queue,
                (
                    FROM UNNEST(commands) AS cmd
                    |> CROSS JOIN avenger.previous.round_state AS r
                    |> WHERE cmd.seq > r.consumed AND r.playing
                    |> ORDER BY cmd.seq
                    |> LIMIT 1
                    |> SELECT cmd
                ) AS tap,
            |> SELECT
                now_ms,
                if(fresh, request, ifnull(tap.seq, consumed)) AS last_seq,
                tap.k AS action,
                if(fresh, ARRAY<STRUCT<x INT64, y INT64, kind STRING>>[], board) AS tiles,
                if(fresh, queue[safe_offset(0)], kind) AS active,
                if(fresh, 0, rotation) AS turn,
                if(fresh, spawn_x(queue[safe_offset(0)]), ox) AS px,
                if(fresh, spawn_y(queue[safe_offset(0)]), oy) AS py,
                queue,
                if(fresh, 1, next_idx) AS idx,
                if(fresh, 0, score) AS points,
                if(fresh, 0, lines) AS total,
                if(fresh, now_ms + 800, fall_at) AS gravity,
                if(fresh, NULL, lock_at) AS deadline,
        ),
        fixed AS (
            FROM initial
            |> CROSS JOIN UNNEST(tiles) AS cell
            |> SELECT cell.x AS bx, cell.y AS by_row
        ),
    |> CROSS JOIN initial
    -- Try a move, a turn in place or a shifted turn. The old pose is always the last choice.
    |> CROSS JOIN UNNEST(
        CASE action
            WHEN 'ArrowLeft' THEN [-1, 0]
            WHEN 'ArrowRight' THEN [1, 0]
            WHEN 'ArrowUp' THEN [0, -1, 1, 0]
            ELSE [0]
        END,
       ) AS shift_x WITH OFFSET AS attempt
    |> EXTEND
        px + shift_x AS trial_x,
        if(action = 'ArrowUp' AND attempt < 3, mod(turn + 1, 4), turn) AS trial_turn,
    |> JOIN shapes ON active = kind AND trial_turn = rotation
    |> EXTEND trial_x + dx AS tx, py + dy AS ty
    -- The smallest gap to a settled tile or the floor is the safe drop distance.
    |> LEFT JOIN fixed ON tx = bx AND by_row >= ty
    |> EXTEND
        logical_or(tx < 0 OR tx >= 10 OR ty < -2 OR ty >= 20 OR ifnull(ty = by_row, FALSE)) OVER (
            PARTITION BY attempt
        ) AS blocked,
        min(ifnull(by_row, 20) - ty - 1) OVER (PARTITION BY attempt) AS room,
    |> WHERE NOT blocked
    |> ORDER BY attempt
    |> LIMIT 1
    |> EXTEND CASE
        WHEN action = 'Space' THEN room
        WHEN action = 'ArrowDown' OR now_ms >= gravity THEN least(room, 1)
        ELSE 0
       END AS fall
    |> EXTEND if(
        room = fall,
        if(room > 0 OR deadline IS NULL, now_ms + 300, deadline),
        NULL,
       ) AS contact
    |> EXTEND ifnull(action = 'Space', FALSE) OR ifnull(now_ms >= contact, FALSE) AS locking
    |> SELECT
        tiles,
        STRUCT(
            active,
            trial_turn AS rotation,
            trial_x AS ox,
            py + fall AS oy,
            locking,
            last_seq,
            points,
            total,
            queue,
            idx,
            queue[safe_offset(idx)] AS upcoming,
            if(now_ms >= gravity OR locking, now_ms + 800, gravity) AS fall_at,
            contact,
        ) AS step,
    -- Attach four tiles only on lock. On movement the board passes through unchanged.
    |> JOIN shapes ON step.active = kind AND step.rotation = rotation
    |> AGGREGATE
        any_value(step) AS move,
        any_value(tiles) AS old_board,
        array_agg(STRUCT(step.ox + dx AS x, step.oy + dy AS y, kind)) AS piece,
    |> CROSS JOIN UNNEST(if(move.locking, array_concat(old_board, piece), piece)) AS tile
    |> EXTEND count(*) OVER (PARTITION BY tile.y) = 10 AS full_row
    -- Count one tile per complete row, starting at the floor. Gaps between rows survive.
    |> EXTEND if(full_row AND tile.x = 0, 1, 0) AS cleared
    |> EXTEND
        tile.y + sum(cleared) OVER (ORDER BY tile.y DESC ROWS UNBOUNDED PRECEDING) AS dest,
    -- The next piece must fit after the rows have dropped.
    |> LEFT JOIN shapes ON move.upcoming = kind
        AND rotation = 0
        AND tile.x = spawn_x(move.upcoming) + dx
        AND dest = spawn_y(move.upcoming) + dy
    |> AGGREGATE
        any_value(move) AS m,
        any_value(old_board) AS prior,
        sum(cleared) AS n,
        logical_or(NOT full_row AND (dest < 0 OR kind IS NOT NULL)) AS overflow,
        array_agg(
            if(full_row, NULL, STRUCT(tile.x AS x, dest AS y, tile.kind AS kind)),
            IGNORE NULLS
            ORDER BY dest, tile.x
        ) AS compacted,
    |> EXTEND m.locking AND NOT overflow AS spawn
    -- Consume the displayed piece before refilling the bag.
    |> EXTEND spawn AND m.idx + 1 = array_length(m.queue) AS refill
    |> SELECT
        request,
        NOT (m.locking AND overflow),
        if(m.locking, ifnull(compacted, ARRAY<STRUCT<x INT64, y INT64, kind STRING>>[]), prior),
        if(spawn, m.upcoming, m.active),
        if(spawn, 0, m.rotation),
        if(spawn, spawn_x(m.upcoming), m.ox),
        if(spawn, spawn_y(m.upcoming), m.oy),
        if(refill, new_bag(), m.queue),
        if(refill, 0, m.idx + if(spawn, 1, 0)),
        m.points + 50 * n * (n + 1),
        m.total + n,
        m.fall_at,
        if(m.locking, NULL, m.contact),
        -- A lock consumes the whole queue so no action carries into the next piece.
        if(
            m.locking,
            ifnull(commands[safe_offset(array_length(commands) - 1)].seq, m.last_seq),
            m.last_seq,
        ),
);
-- Render the same grid coordinates that the collision tests use.
CREATE VIEW settled AS (
    FROM round_state
    |> CROSS JOIN UNNEST(board) AS tile
    |> SELECT tile.x AS x, tile.y AS y, tile.kind AS kind
);

CREATE VIEW falling AS (
    FROM round_state AS r
    |> WHERE playing
    |> JOIN shapes AS s ON r.kind = s.kind AND r.rotation = s.rotation
    |> SELECT ox + dx AS x, oy + dy AS y, s.kind
);

CREATE VIEW status AS (
    FROM one_row
    |> LEFT JOIN round_state ON TRUE
    |> SELECT
        playing,
        ifnull(score, 0) AS points,
        ifnull(lines, 0) AS cleared,
        bag[safe_offset(next_idx)] AS next_kind,
);

-- Give the board and sidebar one keyboard focus stop. Tab leaves the game.
CREATE COMPONENT kiln() OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    FROM (
        FROM one_row
        |> AGGREGATE
            mark_canvas_rect(classes => ['tray'], corner_radius => 6, interactive => FALSE) AS tray,
            mark_canvas_rect(classes => ['card'], corner_radius => 9, interactive => FALSE) AS card,
    ) CROSS JOIN (
        FROM shapes
        |> WHERE kind IN ('L', 'O', 'S', 'I')
        |> SELECT DISTINCT kind, tint
        |> EXTEND row_number() OVER (ORDER BY kind) - 1 AS i
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => 17 * i,
                y => 0,
                width => 14,
                height => 14,
                fill => value(tint),
                corner_radius => 3,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => 17 * i + 2,
                y => 2,
                width => 10,
                height => 2,
                classes => ['glaze'],
                interactive => FALSE,
            ),
            width => 65,
            height => 14,
           ) AS swatches
    ) CROSS JOIN (
        FROM UNNEST(generate_array(0, 199)) AS pos
        |> EXTEND mod(pos, 10) AS col, div(pos, 10) AS row_y
        |> LEFT JOIN (
            FROM settled
            |> UNION ALL (FROM falling)
           ) AS cell ON col = cell.x AND row_y = cell.y
        |> LEFT JOIN (
            FROM shapes
            |> SELECT DISTINCT kind, tint
           ) AS palette ON cell.kind = palette.kind
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => 24 * col + 1,
                y => 24 * row_y + 1,
                width => 22,
                height => 22,
                fill => value(ifnull(tint, '#2c2931')),
                corner_radius => 3,
                interactive => FALSE,
                coord => canvas(view_box => [240, 480]),
            ),
            mark_canvas_rect(
                x => 24 * col + 3,
                y => 24 * row_y + 3,
                width => 18,
                height => 3,
                fill => value(if(tint IS NULL, 'transparent', '#ffffff66')),
                corner_radius => 1,
                interactive => FALSE,
            ),
           ) AS grid_tiles
    ) CROSS JOIN (
        FROM status
        |> JOIN shapes ON next_kind = kind AND rotation = 0
        |> EXTEND
            60 + 20 * (dx - (max(dx) OVER () + 1) / 2) AS x0,
            34 + 20 * (dy - (max(dy) OVER () + min(dy) OVER () + 1) / 2) AS y0,
        |> AGGREGATE layer(
            mark_canvas_rect(
                x => x0 + 1,
                y => y0 + 1,
                width => 18,
                height => 18,
                fill => value(tint),
                corner_radius => 3,
                interactive => FALSE,
            ),
            mark_canvas_rect(
                x => x0 + 3,
                y => y0 + 3,
                width => 14,
                height => 2,
                classes => ['glaze'],
                corner_radius => 1,
                interactive => FALSE,
            ),
           ) AS preview
    )
    |> CROSS JOIN status
    |> EXTEND overlay(
        layer(tray, grid_tiles),
        if(
            ifnull(playing, FALSE),
            NULL,
            overlay(
                layer(card, width => 152, height => 130),
                flex_column(
                    swatches,
                    text_box('Click or Tab to focus', classes => ['caption']),
                    text_box(
                        if(playing IS NULL, 'Ready?', 'Game over'),
                        font_size => 22,
                        font_weight => 800,
                    ),
                    text_box(
                        if(playing IS NULL, 'Enter to start', 'Enter to play again'),
                        classes => ['keys'],
                    ),
                    gap => 8,
                    align_items => 'center',
                ),
            ),
        ),
        relative_to => 'plot',
        clip => FALSE,
       ) AS field
    |> SELECT flex_row(
        flex(layer(NULL, NULL), grow => 1),
        flex(field, grow => 3, basis => 240, max => 300),
        flex(
            -- Center the sidebar vertically while the board stretches to fit.
            flex_row(
                flex_column(
                    text_box('K I L N', font_size => 23, font_weight => 900, color => '#ffbe77'),
                    flex_column(
                        text_box('NEXT', classes => ['caption']),
                        overlay(
                            layer(tray, preview, width => 120, height => 68),
                            if(
                                playing IS NULL,
                                text_box('?', font_size => 24, color => '#978d9d'),
                                NULL,
                            ),
                        ),
                    ),
                    flex_column(
                        text_box('SCORE', classes => ['caption']),
                        text_box(points, font_size => 24, font_weight => 700),
                        gap => 1,
                    ),
                    flex_column(
                        text_box('LINES', classes => ['caption']),
                        text_box(cleared, font_size => 20, font_weight => 700),
                        gap => 1,
                    ),
                    flex_column(
                        text_box('CONTROLS', classes => ['caption']),
                        text_box('←  →   Move', classes => ['keys']),
                        text_box('↑   Turn', classes => ['keys']),
                        text_box('↓   Step', classes => ['keys']),
                        text_box('Space   Drop', classes => ['keys']),
                        gap => 7,
                    ),
                    gap => 20,
                ),
            ),
            length => 120,
        ),
        flex(layer(NULL, NULL), grow => 1),
        gap => 10,
        align_items => 'stretch',
       ) AS chart;
END;
FROM one_row
|> SELECT kiln(id => 'kiln') AS chart;
