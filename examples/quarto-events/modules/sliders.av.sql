MODULE sliders;

-- A slider component over a FLOAT64 value that behaves like the built-in slider: a press or drag
-- sets the value at the pointer (snapping to `step` when given), Escape or a canceled press during
-- a drag restores the value from before it, and arrow keys, Page Up/Down, Home, and End step it
-- while it has the keyboard focus.
CREATE PUBLIC COMPONENT value_slider(
    v FLOAT64 NOT AGGREGATE,
    OUT on_change STREAM (value FLOAT64) DEFAULT NULL,
    col FLOAT64 DEFAULT NULL,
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
    DECLARE saved_value FLOAT64;
    DECLARE known_low FLOAT64;
    DECLARE known_high FLOAT64;

    CREATE STREAM scrub AS (
      FROM avenger.events AS e
      |> WHERE e.event.type IN ('mouse_down', 'mouse_up', 'mouse_cancel', 'cursor_moved')
        OR (e.event.type = 'key_press' AND e.event.key = 'Escape')
      |> EXTEND inverted.track.x AS pointed,
          e.domain.track.x[SAFE_OFFSET(0)] AS captured_low,
          e.domain.track.x[SAFE_OFFSET(1)] AS captured_high
      |> EXTEND IFNULL(e.event.type = 'mouse_down' AND e.event.button = 'left'
           AND e.event.mark_id IN ('track', 'fill', 'thumb'), FALSE) AS starts_here
      |> MATCH_RECOGNIZE(
        MEASURES CLASSIFIER() AS phase
        ALL ROWS PER MATCH
        PATTERN (press motion* (release | cancel | interrupted)?)
        DEFINE
          press AS starts_here,
          motion AS e.event.type = 'cursor_moved',
          release AS e.event.type = 'mouse_up',
          cancel AS e.event.type IN ('mouse_cancel', 'key_press'),
          interrupted AS e.event.type = 'mouse_down' AND NOT starts_here
      )
      |> SELECT phase AS action, pointed, captured_low, captured_high
    );

    CREATE STREAM buttons AS (
      FROM avenger.events AS e
      |> WHERE e.event.type = 'reload' OR (e.event.type = 'key_press' AND e.event.key IN (
          'ArrowRight', 'ArrowUp', 'ArrowLeft', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End'))
      |> SELECT IF(e.event.type = 'reload', 'interrupted', e.event.key) AS action,
        e.domain.track.x[SAFE_OFFSET(0)] AS captured_low,
        e.domain.track.x[SAFE_OFFSET(1)] AS captured_high
    );
    CREATE STREAM commands AS (FROM STREAM_MERGE(scrub, buttons));

    CREATE STREAM updates (
      pos FLOAT64,
      changed BOOL,
      dragging BOOL,
      saved_value FLOAT64,
      known_low FLOAT64,
      known_high FLOAT64
    );

    -- The fitted domain comes from each gesture. An explicit domain wins.
    INSERT INTO updates
    FROM STREAM_NEW(commands)
    |> EXTEND
      COALESCE(domain[SAFE_OFFSET(0)], captured_low, avenger.previous.known_low) AS lo,
      COALESCE(domain[SAFE_OFFSET(1)], captured_high, avenger.previous.known_high) AS hi,
      IFNULL(step > 0, FALSE) AS stepped
    |> EXTEND IF(stepped, step, IF(hi > lo, (hi - lo) / 100.0, 1.0)) AS unit,
      GREATEST(lo, LEAST(hi, pointed)) AS clamped
    |> EXTEND FLOOR(GREATEST(0.0, hi - lo) / unit) AS whole,
      lo + FLOOR((clamped - lo) / unit) * unit AS lower
    |> EXTEND IF(stepped, whole + IF(lo + whole * unit < hi - unit * 1e-9, 1.0, 0.0), 100.0) AS last_index,
      IF(stepped AND clamped - lower >= LEAST(lower + unit, hi) - clamped,
        LEAST(lower + unit, hi), IF(stepped, lower, clamped)) AS snapped
    |> AGGREGATE ARRAY_AGG(
      STRUCT(action, lo, hi, unit, last_index, snapped, stepped,
        CASE action WHEN 'PageUp' THEN 10 WHEN 'PageDown' THEN -10
          WHEN 'ArrowLeft' THEN -1 WHEN 'ArrowDown' THEN -1 WHEN 'prev' THEN -1 ELSE 1 END AS delta)
      ORDER BY seq
    ) AS batch
    |> WHERE ARRAY_LENGTH(batch) > 0
    |> EXTEND (batch).ARRAY_REDUCE(
      STRUCT(avenger.previous.v AS pos, FALSE AS changed, avenger.previous.dragging AS held, avenger.previous.saved_value AS undo),
      (s, e) -> CASE
        WHEN e.action = 'press' THEN STRUCT(IFNULL(e.snapped, s.pos), s.changed OR e.snapped IS NOT NULL, TRUE, s.pos)
        WHEN e.action = 'motion' THEN REPLACE_FIELDS(s, IFNULL(e.snapped, s.pos) AS pos, s.changed OR e.snapped IS NOT NULL AS changed)
        WHEN e.action = 'cancel' THEN REPLACE_FIELDS(s, s.undo AS pos, TRUE AS changed, FALSE AS held)
        WHEN e.action IN ('release', 'interrupted') THEN REPLACE_FIELDS(s, FALSE AS held)
        WHEN s.held THEN s
        WHEN e.action = 'Home' THEN REPLACE_FIELDS(s, e.lo AS pos, TRUE AS changed)
        WHEN e.action = 'End' THEN REPLACE_FIELDS(s, e.hi AS pos, TRUE AS changed)
        WHEN NOT e.stepped THEN REPLACE_FIELDS(s,
          GREATEST(e.lo, LEAST(e.hi, IFNULL(s.pos, e.lo) + e.unit * e.delta)) AS pos, TRUE AS changed)
        ELSE REPLACE_FIELDS(s,
          GREATEST(e.lo, LEAST(e.hi, e.lo + e.unit * (IF(s.pos >= e.hi, e.last_index, ROUND((IFNULL(s.pos, e.lo) - e.lo) / e.unit)) + e.delta))) AS pos, TRUE AS changed)
      END
    ) AS reduced
    |> EXTEND batch[SAFE_OFFSET(ARRAY_LENGTH(batch) - 1)] AS recent
    |> SELECT
      reduced.pos,
      reduced.changed,
      reduced.held AS dragging,
      reduced.undo AS saved_value,
      COALESCE(domain[SAFE_OFFSET(0)], recent.lo, avenger.previous.known_low) AS known_low,
      COALESCE(domain[SAFE_OFFSET(1)], recent.hi, avenger.previous.known_high) AS known_high;

    SET (dragging, saved_value, known_low, known_high) = STREAM_REDUCE(
      updates,
      STRUCT(avenger.previous.dragging, avenger.previous.saved_value, avenger.previous.known_low, avenger.previous.known_high),
      (_, u) -> STRUCT(u.dragging, u.saved_value, u.known_low, u.known_high)
    );

    INSERT INTO on_change
    FROM STREAM_NEW(updates)
    |> WHERE changed
    |> SELECT pos AS value;

    CREATE STREAM hover_changes AS (
      FROM avenger.events
      |> WHERE event.type IN ('cursor_moved', 'cursor_left', 'reload')
      |> SELECT event.type AS type, event.type = 'cursor_moved' AND IFNULL(event.mark_id = 'thumb', FALSE) AS target
      |> MATCH_RECOGNIZE(
        ALL ROWS PER MATCH PATTERN (changed)
        DEFINE changed AS type = 'reload' OR target != IFNULL(PREV(target), FALSE)
      )
    );
    SET hovered = STREAM_REDUCE(hover_changes, avenger.previous.hovered, (_, e) -> e.target);

    CREATE STREAM focus_changes AS (
      FROM avenger.events
      |> WHERE event.type IN ('focus', 'blur', 'key_press', 'mouse_down', 'reload')
        AND (event.type != 'key_press' OR event.key NOT IN ('Alt', 'CapsLock', 'Control', 'Shift', 'Super'))
      |> SELECT event.type = 'key_press' OR (event.type = 'focus' AND IFNULL(event.key = 'Tab', FALSE)) AS visible
    );
    SET ring = STREAM_REDUCE(focus_changes, avenger.previous.ring, (_, e) -> e.visible);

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
