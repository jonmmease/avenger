MODULE steppers;

-- Each knob handles its own buttons and receives arrow keys while focused.
CREATE PRIVATE COMPONENT knob(
    v FLOAT64 NOT AGGREGATE,
    OUT on_change STREAM (value FLOAT64),
    start FLOAT64 NOT AGGREGATE,
    step FLOAT64 NOT AGGREGATE,
    low FLOAT64 NOT AGGREGATE,
    high FLOAT64 NOT AGGREGATE,
    label STRING NOT AGGREGATE
)
OPTIONS (focusable = TRUE, activation_keys = ['ArrowUp', 'ArrowRight', 'ArrowDown', 'ArrowLeft'])
BEGIN
    CREATE STREAM actions AS (
        FROM avenger.events
        |> WHERE (event.type = 'click' AND event.mark_id IN ('up', 'down'))
          OR (event.type = 'key_press' AND event.key IN ('ArrowLeft', 'ArrowDown', 'ArrowRight', 'ArrowUp'))
        |> SELECT CASE
            WHEN event.type = 'click' THEN IF(event.mark_id = 'up', 1, -1)
            WHEN event.type = 'key_press' AND event.key IN ('ArrowRight', 'ArrowUp') THEN 1
            ELSE -1
        END AS delta
    );
    INSERT INTO on_change
    FROM STREAM_NEW(actions)
    |> AGGREGATE ARRAY_AGG(delta ORDER BY seq) AS batch
    |> WHERE ARRAY_LENGTH(batch) > 0
    |> SELECT (batch).ARRAY_REDUCE(
        GREATEST(low, LEAST(high, IFNULL(avenger.previous.v, start))),
        (pos, delta) -> GREATEST(low, LEAST(high, pos + delta * step))
    ) AS value;

    FROM one_row
    |> SELECT FORMAT('%s %.0f', label, GREATEST(low, LEAST(high, IFNULL(v, start)))) AS shown
    |> AGGREGATE layer(
        mark_rect(
            x => value(0), x2 => value(1), y => value(0), y2 => value(1),
            fill_opacity => 0, id => 'body'),
        mark_rect(
            x => value(0), x2 => value(0.15), y => value(0), y2 => value(1),
            role => 'step', stroke => '#999ea8', id => 'down'),
        mark_text(x => value(0.075), y => value(0.5), text => '−', size => 16, interactive => FALSE),
        mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(shown), size => 13, interactive => FALSE),
        mark_rect(
            x => value(0.85), x2 => value(1), y => value(0), y2 => value(1),
            role => 'step', stroke => '#999ea8', id => 'up'),
        mark_text(x => value(0.925), y => value(0.5), text => '+', size => 16, interactive => FALSE),
        width => 240,
        height => 32,
    ) AS chart;
END;

-- One value, as one knob.
CREATE PUBLIC COMPONENT stepper(
    v FLOAT64 NOT AGGREGATE,
    OUT on_change STREAM (value FLOAT64),
    start FLOAT64 NOT AGGREGATE,
    step FLOAT64 NOT AGGREGATE,
    low FLOAT64 NOT AGGREGATE,
    high FLOAT64 NOT AGGREGATE,
    label STRING NOT AGGREGATE
)
BEGIN
    FROM one_row |> SELECT knob(v, &on_change, start, step, low, high, label) AS chart;
END;

-- Tab visits each end of the range.
CREATE PUBLIC COMPONENT range_stepper(
    lo FLOAT64 NOT AGGREGATE,
    OUT on_lo STREAM (value FLOAT64),
    hi FLOAT64 NOT AGGREGATE,
    OUT on_hi STREAM (value FLOAT64),
    step FLOAT64 NOT AGGREGATE,
    low FLOAT64 NOT AGGREGATE,
    high FLOAT64 NOT AGGREGATE,
    lo_label STRING NOT AGGREGATE,
    hi_label STRING NOT AGGREGATE
)
BEGIN
    FROM one_row
    |> SELECT layout(
        knob(lo, &on_lo, low, step, low, high, lo_label, id => 'lo'),
        knob(hi, &on_hi, high, step, low, high, hi_label, id => 'hi'),
        flex_direction => 'column', align_items => 'start', gap => 10,
    ) AS chart;
END;
