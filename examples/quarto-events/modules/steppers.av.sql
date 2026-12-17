MODULE steppers;

-- A value that a click on the minus or the plus button steps from `start`, held between `low`
-- and `high` at every step. The arrow keys step it while the instance that holds it has the focus
-- and the last click inside the instance was on this knob, or before any click inside it when
-- `active`. A click on a sibling part arrives while the instance has the focus with `mark_id` NULL,
-- whereas clicks outside the instance carry another `focused` id or NULL. The public components of
-- the module call it, and the script calls none.
CREATE PRIVATE COMPONENT knob(
    OUT v FLOAT64,
    start FLOAT64 NOT AGGREGATE,
    step FLOAT64 NOT AGGREGATE,
    low FLOAT64 NOT AGGREGATE,
    high FLOAT64 NOT AGGREGATE,
    label STRING NOT AGGREGATE,
    active BOOL DEFAULT TRUE NOT AGGREGATE,
    shared BOOL DEFAULT FALSE NOT AGGREGATE
)
OPTIONS (focusable = TRUE)
BEGIN
    DECLARE amount FLOAT64;
    DECLARE current_knob BOOL;
    DECLARE host_id STRING;
    CREATE EVENT STREAM actions AS (
        FROM avenger.events
        |> WHERE type IN ('click', 'focus')
          OR (type = 'key_press' AND key IN ('ArrowLeft', 'ArrowDown', 'ArrowRight', 'ArrowUp'))
        |> SELECT type AS kind, mark_id AS mark, focused AS who,
            CASE
              WHEN type = 'click' AND mark_id = 'up' THEN 1
              WHEN type = 'click' AND mark_id = 'down' THEN -1
              WHEN type = 'key_press' AND key IN ('ArrowRight', 'ArrowUp') THEN 1
              WHEN type = 'key_press' THEN -1
              ELSE 0
            END AS delta
    );
    SET (amount, current_knob, host_id) = ARRAY(
        FROM NEW_EVENTS(actions) |> ORDER BY seq |> SELECT STRUCT(kind, mark, who, delta)
    ).ARRAY_REDUCE(
        STRUCT(GREATEST(low, LEAST(high, IFNULL(amount, start))) AS pos,
            IFNULL(current_knob, active) AS chosen, host_id AS host),
        (s, e) -> STRUCT(
            IF((e.kind = 'click' AND e.mark IS NOT NULL) OR (e.kind = 'key_press' AND s.chosen),
                GREATEST(low, LEAST(high, s.pos + e.delta * step)), s.pos),
            CASE WHEN e.kind = 'click' AND e.mark IS NOT NULL THEN TRUE
                 WHEN shared AND e.kind = 'click' AND e.who = s.host THEN FALSE
                 ELSE s.chosen END,
            IF(e.kind IN ('key_press', 'focus'), e.who, s.host))
    );
    SET v = amount;
    FROM one_row
    |> SELECT FORMAT('%s %.0f', label, v) AS shown
    |> AGGREGATE layer(
        mark_rect(
            x => value(0), x2 => value(1), y => value(0), y2 => value(1),
            fill_opacity => 0, id => 'body'),
        mark_rect(
            x => value(0), x2 => value(0.15), y => value(0), y2 => value(1),
            fill => '#f7f7fa', stroke => '#999ea8', id => 'down'),
        mark_text(x => value(0.075), y => value(0.5), text => '−', size => 16, interactive => FALSE),
        mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(shown), size => 13, interactive => FALSE),
        mark_rect(
            x => value(0.85), x2 => value(1), y => value(0), y2 => value(1),
            fill => '#f7f7fa', stroke => '#999ea8', id => 'up'),
        mark_text(x => value(0.925), y => value(0.5), text => '+', size => 16, interactive => FALSE),
        width => 240,
        height => 32,
    ) AS chart;
END;

-- One value, as one knob.
CREATE PUBLIC COMPONENT stepper(
    OUT v FLOAT64,
    start FLOAT64 NOT AGGREGATE,
    step FLOAT64 NOT AGGREGATE,
    low FLOAT64 NOT AGGREGATE,
    high FLOAT64 NOT AGGREGATE,
    label STRING NOT AGGREGATE
)
OPTIONS (focusable = TRUE)
BEGIN
    FROM one_row |> SELECT knob(&v, start, step, low, high, label) AS chart;
END;

-- A range, as two knobs: the arrow keys step the knob that the reader clicked last, and the lower
-- one before any click, which `active` gives it.
CREATE PUBLIC COMPONENT range_stepper(
    OUT lo FLOAT64,
    OUT hi FLOAT64,
    step FLOAT64 NOT AGGREGATE,
    low FLOAT64 NOT AGGREGATE,
    high FLOAT64 NOT AGGREGATE,
    lo_label STRING NOT AGGREGATE,
    hi_label STRING NOT AGGREGATE
)
OPTIONS (focusable = TRUE)
BEGIN
    FROM one_row
    |> SELECT vconcat(
        knob(&lo, low, step, low, high, lo_label, TRUE, TRUE, id => 'lo'),
        knob(&hi, high, step, low, high, hi_label, FALSE, TRUE, id => 'hi'),
    ) AS chart;
END;
