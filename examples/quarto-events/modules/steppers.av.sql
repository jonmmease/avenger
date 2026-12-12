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
    SET v = (
        FROM one_row
        |> WITH RECURSIVE
            gestures AS (
                FROM avenger.events
                |> WHERE (type = 'click' AND (mark_id IS NOT NULL OR (shared AND focused IS NOT NULL)))
                    OR (type = 'key_press' AND key IN ('ArrowLeft', 'ArrowDown', 'ArrowRight', 'ArrowUp'))
                    OR (shared AND type = 'focus')
                |> EXTEND
                    CASE
                        WHEN type = 'click' AND mark_id = 'up' THEN 1
                        WHEN type = 'click' AND mark_id = 'down' THEN -1
                        WHEN type = 'key_press' AND key IN ('ArrowRight', 'ArrowUp') THEN 1
                        WHEN type = 'key_press' THEN -1
                        ELSE 0
                    END AS delta
                |> MATCH_RECOGNIZE(
                    ORDER BY seq
                    MEASURES
                        MIN(seq) AS began,
                        ANY_VALUE(type) AS kind,
                        ANY_VALUE(mark_id) AS mark,
                        ANY_VALUE(focused) AS who,
                        SUM(delta) AS delta
                    PATTERN (up_key+ | down_key+ | other)
                    DEFINE
                        up_key AS type = 'key_press' AND delta > 0,
                        down_key AS type = 'key_press' AND delta < 0,
                        other AS TRUE
                )
            ),
            host AS (
                FROM gestures
                |> WHERE kind IN ('focus', 'key_press')
                |> AGGREGATE MIN(who) AS id
            ),
            actions AS (
                FROM gestures
                |> CROSS JOIN host
                |> WHERE (kind = 'click' AND mark IS NOT NULL)
                    OR (shared AND kind = 'click' AND mark IS NULL AND who = host.id)
                    OR kind = 'key_press'
                |> EXTEND
                    CASE
                        WHEN kind = 'click' AND mark IS NOT NULL THEN 'own'
                        WHEN kind = 'click' THEN 'sibling'
                        ELSE 'key'
                    END AS owner
                |> EXTEND SUM(IF(owner != 'key', 1, 0)) OVER (ORDER BY began) AS grp
                |> EXTEND FIRST_VALUE(IF(owner != 'key', owner, NULL)) OVER (PARTITION BY grp ORDER BY began) AS last_click
                |> WHERE (owner = 'own' AND delta != 0)
                    OR (owner = 'key' AND (last_click = 'own' OR (last_click IS NULL AND active)))
            ),
            runs AS (
                FROM actions
                |> EXTEND IFNULL(SIGN(delta) != LAG(SIGN(delta)) OVER (ORDER BY began), TRUE) AS turns
                |> EXTEND SUM(IF(turns, 1, 0)) OVER (ORDER BY began) AS n
                |> AGGREGATE SUM(delta) AS delta GROUP BY n
            ),
            walk AS (
                FROM one_row
                |> SELECT 0 AS n, GREATEST(low, LEAST(high, start)) AS v
                |> UNION ALL (
                    FROM walk
                    |> JOIN runs ON runs.n = walk.n + 1
                    |> SELECT walk.n + 1 AS n, GREATEST(low, LEAST(high, walk.v + runs.delta * step)) AS v
                )
            )
        |> CROSS JOIN (FROM walk |> ORDER BY n DESC |> LIMIT 1 |> SELECT v)
        |> SELECT v
    );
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
