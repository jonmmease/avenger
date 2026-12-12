MODULE sliders;

-- A slider component over a FLOAT64 target that behaves like the built-in slider: a press or drag
-- sets the value at the pointer (snapping to `step` when given), Escape or a canceled press during
-- a drag restores the value from before it, and arrow keys, Page Up/Down, Home, and End step it
-- while it has the keyboard focus.
CREATE PUBLIC COMPONENT value_slider(
    INOUT v FLOAT64,
    col FLOAT64,
    step FLOAT64 DEFAULT NULL NOT AGGREGATE,
    domain ARRAY<FLOAT64> DEFAULT NULL NOT AGGREGATE,
    title STRING DEFAULT NULL NOT AGGREGATE,
    readout BOOL DEFAULT FALSE NOT AGGREGATE,
    width FLOAT64 DEFAULT 200 NOT AGGREGATE
)
OPTIONS (focusable = TRUE, focus_ring = FALSE)
BEGIN
    DECLARE dragging BOOL DEFAULT FALSE;
    DECLARE hovered BOOL DEFAULT FALSE;
    DECLARE ring BOOL DEFAULT FALSE;
    SET (v, dragging) = (
        FROM one_row
        |> WITH RECURSIVE
            gestures AS (
                FROM avenger.events AS e
                |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel', 'key_press')
                |> EXTEND
                    IFNULL(domain[SAFE_OFFSET(0)], e.domain.track.x[SAFE_OFFSET(0)]) AS low,
                    IFNULL(domain[SAFE_OFFSET(1)], e.domain.track.x[SAFE_OFFSET(1)]) AS high
                |> MATCH_RECOGNIZE(
                    ORDER BY seq
                    MEASURES
                        MIN(seq) AS began,
                        COUNT(press.seq) AS presses,
                        COUNT(abort.seq) + COUNT(esc.seq) AS cancels,
                        COUNT(release.seq) + COUNT(other_down.seq) AS releases,
                        COALESCE(last(move.inverted.track.x), any_value(press.inverted.track.x)) AS pointed,
                        any_value(moving.key) AS pressed,
                        MAX(low) AS low,
                        MAX(high) AS high
                    PATTERN (press (move | other)* (abort | esc (move | other)* release? | release | other_down)? | moving)
                    DEFINE
                        press AS type = 'mouse_down' AND button = 'left'
                            AND mark_id IN ('track', 'fill', 'thumb'),
                        move AS type = 'cursor_moved',
                        release AS type = 'mouse_up',
                        abort AS type = 'mouse_cancel',
                        other_down AS type = 'mouse_down' AND NOT IFNULL(
                            button = 'left' AND mark_id IN ('track', 'fill', 'thumb'), FALSE),
                        esc AS key = 'Escape',
                        other AS type = 'key_press' AND IFNULL(key != 'Escape', TRUE),
                        moving AS key IN (
                            'ArrowRight', 'ArrowUp', 'ArrowLeft', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End')
                )
                |> EXTEND MAX(began) OVER () AS latest
                |> WHERE (presses > 0 AND cancels = 0) OR pressed IS NOT NULL
            ),
            bounds AS (
                FROM gestures
                |> WHERE low IS NOT NULL
                |> ORDER BY began DESC
                |> LIMIT 1
                |> SELECT low, high
            ),
            anchor AS (
                FROM gestures
                |> WHERE presses > 0 OR pressed IN ('Home', 'End')
                |> ORDER BY began DESC
                |> LIMIT 1
                |> SELECT began, pointed, pressed, presses > 0 AND releases = 0 AND began = latest AS holds
            ),
            runs AS (
                FROM gestures
                |> WHERE pressed NOT IN ('Home', 'End') AND began > IFNULL((FROM anchor |> SELECT began), 0)
                |> EXTEND CASE pressed
                    WHEN 'PageUp' THEN 10 WHEN 'PageDown' THEN -10
                    WHEN 'ArrowRight' THEN 1 WHEN 'ArrowUp' THEN 1 ELSE -1 END AS delta
                |> EXTEND IFNULL(SIGN(delta) != LAG(SIGN(delta)) OVER (ORDER BY began), TRUE) AS turns
                |> EXTEND SUM(IF(turns, 1, 0)) OVER (ORDER BY began) AS n
                |> AGGREGATE SUM(delta) AS delta GROUP BY n
            ),
            start AS (
                FROM one_row
                |> LEFT JOIN bounds ON TRUE
                |> LEFT JOIN anchor ON TRUE
                |> EXTEND
                    IFNULL(step > 0, FALSE) AS stepped,
                    IF(IFNULL(step > 0, FALSE), step, IF(high > low, (high - low) / 100, 1.0)) AS unit,
                    COALESCE(CASE pressed WHEN 'Home' THEN low WHEN 'End' THEN high END, pointed, v) AS x0,
                    anchor.began IS NOT NULL OR (FROM runs |> AGGREGATE COUNT(*)) > 0 AS moved,
                    IFNULL(holds, FALSE) AS held
                |> EXTEND FLOOR(GREATEST(0.0, high - low) / unit) AS whole, GREATEST(low, LEAST(high, x0)) AS clamped
                |> EXTEND
                    IF(stepped, whole + IF(low + whole * unit < high - unit * 1e-9, 1, 0), 100) AS last,
                    low + FLOOR((clamped - low) / unit) * unit AS lower
                |> EXTEND IF(
                    stepped AND clamped - lower >= LEAST(lower + unit, high) - clamped,
                    LEAST(lower + unit, high),
                    IF(stepped, lower, clamped)) AS snapped
                |> EXTEND IF(
                    stepped AND snapped >= high, last, IF(stepped, ROUND((snapped - low) / unit), (snapped - low) / unit)) AS p0
            ),
            walk AS (
                FROM start
                |> SELECT 0 AS n, p0 AS p
                |> UNION ALL (
                    FROM walk
                    |> JOIN runs ON runs.n = walk.n + 1
                    |> CROSS JOIN start
                    |> SELECT walk.n + 1 AS n, GREATEST(0, LEAST(start.last, walk.p + runs.delta)) AS p
                )
            )
        |> CROSS JOIN start
        |> CROSS JOIN (FROM walk |> ORDER BY n DESC |> LIMIT 1 |> SELECT p)
        |> SELECT AS STRUCT
            CASE
                WHEN NOT moved THEN v
                WHEN low IS NULL THEN x0
                WHEN high <= low THEN low
                WHEN stepped AND p > whole THEN high
                ELSE low + p * unit
            END,
            held
    );
    SET hovered = IFNULL((
        FROM avenger.events
        |> WHERE type IN ('cursor_moved', 'cursor_left')
        |> ORDER BY seq DESC
        |> LIMIT 1
        |> SELECT type = 'cursor_moved' AND IFNULL(mark_id = 'thumb', FALSE)
    ), FALSE);
    SET ring = IFNULL((
        FROM avenger.events
        |> WHERE type IN ('focus', 'blur', 'key_press', 'mouse_down')
        |> AGGREGATE
            MAX(IF(type = 'focus', seq, NULL)) AS focused_at,
            MAX(IF(type = 'blur', seq, NULL)) AS blurred_at,
            MAX(IF(type = 'focus' AND key = 'Tab', seq, NULL)) AS tabbed_at,
            MAX(IF(type = 'key_press' AND key NOT IN ('Alt', 'CapsLock', 'Control', 'Shift', 'Super'), seq, NULL)) AS pressed_at,
            MAX(IF(type = 'mouse_down', seq, NULL)) AS downed_at
        |> SELECT focused_at > IFNULL(blurred_at, 0)
            AND GREATEST(IF(tabbed_at = focused_at, focused_at, 0), IFNULL(pressed_at, 0)) > IFNULL(downed_at, 0)
    ), FALSE);
    FROM GROUP ROWS
    |> AGGREGATE MIN(col) AS lo, MAX(col) AS hi
    |> EXTEND IFNULL(domain[SAFE_OFFSET(0)], lo) AS low, IFNULL(domain[SAFE_OFFSET(1)], hi) AS high
    |> EXTEND
        GREATEST(low, LEAST(high, IFNULL(v, low))) AS thumb_at,
        IFNULL(step, IF(high > low, (high - low) / 100, 1.0)) AS unit,
        IF(title IS NULL AND NOT readout, 0.5, 0.3) AS rail
    |> EXTEND
        CASE WHEN dragging THEN '#dbdee6' WHEN hovered THEN '#ebedf2' ELSE '#f7f7fa' END AS shade,
        IF(ring, 1.0, 0.0) AS ring_opacity,
        IF(readout, FORMAT('%.*f', CASE
            WHEN ABS(unit - ROUND(unit)) < 1e-9 THEN 0
            WHEN ABS(unit * 10 - ROUND(unit * 10)) < 1e-9 THEN 1
            WHEN ABS(unit * 100 - ROUND(unit * 100)) < 1e-9 THEN 2
            ELSE 3 END, thumb_at), '') AS readout_text
    |> AGGREGATE layer(
        mark_symbol(
            x => x(low, scale => scale(zero => FALSE, nice => FALSE)), y => value(rail), size => 400,
            opacity => 0, interactive => FALSE, id => 'start'),
        mark_symbol(
            x => high, y => value(rail), size => 400, opacity => 0, interactive => FALSE, id => 'end'),
        mark_rule(
            x => low, x2 => high, y => value(rail),
            stroke => '#999ea8', stroke_width => 4, id => 'track'),
        mark_rule(
            x => low, x2 => thumb_at, y => value(rail),
            stroke => '#296bd9', stroke_width => 4, id => 'fill'),
        mark_symbol(
            x => thumb_at, y => value(rail), size => 400, fill_opacity => 0, stroke => '#296bd9',
            stroke_width => 2, opacity => value(ring_opacity), interactive => FALSE, id => 'ring'),
        mark_symbol(
            x => thumb_at, y => value(rail), size => 196, fill => value(shade), fill_opacity => 1,
            stroke => '#999ea8', stroke_width => 1, id => 'thumb'),
        mark_text(
            text => IFNULL(title, ''), x => value(0), y => value(1), align => 'left', baseline => 'top',
            size => 13, interactive => FALSE, id => 'title'),
        mark_text(
            text => readout_text, x => value(1), y => value(1), align => 'right', baseline => 'top',
            size => 13, interactive => FALSE, id => 'readout'),
        width => width,
        height => IF(title IS NULL AND NOT readout, 24, 44),
    ) AS chart;
END;
