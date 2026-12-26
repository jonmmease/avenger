-- 7GUIs Task 4: Timer (MVI with frame clock and typed OUT-stream sources).
-- Demonstrates concurrent time ticks + live slider control + reset.
-- Uses conditional `OPTIONS (every = 'frame', enabled = ...)` so the frame clock
-- automatically sleeps once `elapsed >= duration` and resumes when duration increases or resets.

IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.slider;

-- ============================================================================
-- 1. Model
-- ============================================================================

CREATE TYPE Model AS STRUCT<elapsed FLOAT64, duration FLOAT64>;

DECLARE model Model DEFAULT NEW Model { elapsed: 0.0, duration: 15.0 };

-- ============================================================================
-- 2. Subscription (Conditional Frame Clock) & Intent
-- ============================================================================

CREATE TYPE Tick AS STRUCT<now TIMESTAMP, dt FLOAT64>;

DECLARE tick Tick DEFAULT NEW Tick { now: current_timestamp(), dt: 0.0 };
SET tick = (
    FROM one_row
    |> EXTEND current_timestamp() AS now
    |> EXTEND greatest(
        timestamp_diff(now, avenger.previous.tick.now, MICROSECOND) / 1e6,
        0.0,
       ) AS raw_dt
    |> SELECT NEW Tick {
        now: now,
        dt: if(raw_dt > 0.25, 0.0, least(raw_dt, 0.05)),
       }
) OPTIONS (
    every = 'frame',
    enabled = avenger.previous.model.elapsed < avenger.previous.model.duration,
);

CREATE STREAM ticks (dt FLOAT64);
INSERT INTO ticks
FROM one_row
|> WHERE tick.dt > 0.0
|> SELECT tick.dt AS dt;

CREATE TYPE TickIntent AS STRUCT<kind 'tick', dt FLOAT64>;
CREATE TYPE SetDuration AS STRUCT<kind 'set_duration', duration FLOAT64>;
CREATE TYPE ResetIntent AS STRUCT<kind 'reset'>;
CREATE TYPE Intent AS TickIntent | SetDuration | ResetIntent;

CREATE STREAM duration_changes (value FLOAT64);
CREATE STREAM resets (value BOOL);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM ticks
            |> SELECT CAST(NEW TickIntent { dt: dt } AS Intent) AS intent
        ),
        (
            FROM duration_changes
            |> SELECT CAST(NEW SetDuration { duration: value } AS Intent) AS intent
        ),
        (
            FROM resets
            |> SELECT CAST(NEW ResetIntent {} AS Intent) AS intent
        ),
    )
);

-- ============================================================================
-- 3. Update (Reducer)
-- ============================================================================

SET model = stream_reduce(
    intents,
    avenger.previous.model,
    (s, e) ->
        CASE
            WHEN e.intent IS TickIntent THEN replace_fields(
                s,
                if(
                    s.elapsed < s.duration,
                    least(s.elapsed + e.intent.dt, s.duration),
                    s.elapsed,
                ) AS elapsed,
            )
            WHEN e.intent IS SetDuration THEN replace_fields(
                s,
                greatest(0.0, e.intent.duration) AS duration,
            )
            WHEN e.intent IS ResetIntent THEN replace_fields(s, 0.0 AS elapsed)
            ELSE s
        END,
);

-- ============================================================================
-- 4. View
-- ============================================================================

CREATE TABLE gauge_track (shape GEOMETRY) AS (
    FROM one_row
    |> SELECT st_buffer(st_makeline(st_point(7.0, 7.0), st_point(193.0, 7.0)), 7.0, 16) AS shape
);

FROM gauge_track
|> EXTEND if(model.duration <= 0.0, 1.0, least(model.elapsed / model.duration, 1.0)) AS progress
|> AGGREGATE
    slider(
        model.duration,
        &duration_changes,
        domain => [0.0, 30.0],
        step => 0.1,
        title => '',
        readout => FALSE,
        id => 'duration',
    ) AS duration_slider,
    layer(
        mark_canvas_shape(
            geometry => shape,
            fill => 'rgba(148, 163, 184, 0.28)',
            interactive => FALSE,
            coord => canvas(view_box => [200, 14]),
        ),
        mark_canvas_shape(
            geometry => st_intersection(shape, st_makeenvelope(0.0, 0.0, 200.0 * progress, 14.0)),
            fill => value(if(progress >= 1.0, '#16a34a', '#2563eb')),
            interactive => FALSE,
            WHERE progress > 0.0
        ),
    ) AS gauge,
|> SELECT layout(
    text_box('Timer', classes => ['window-title']),
    layout(
        layout(
            text_box('Elapsed Time:', min_width => 104, classes => ['field-label']),
            gauge,
            align_items => 'center',
            gap => 10,
        ),
        layout(
            text_box('', min_width => 104),
            text_box(format('%.1fs', model.elapsed), font_size => 14, id => 'elapsed'),
            align_items => 'center',
            gap => 10,
        ),
        layout(
            text_box(
                format('Duration: %.1fs', model.duration),
                min_width => 104,
                classes => ['field-label'],
            ),
            duration_slider,
            align_items => 'center',
            gap => 10,
        ),
        button('Reset', &resets, id => 'reset'),
        flex_direction => 'column',
        gap => 10,
        classes => ['timer-col'],
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 10,
    classes => ['window'],
   ) AS chart;
