-- 7GUIs Task 1: Counter (MVI with direct button intent).
-- A read-only numeric display initialized to 0 and a Count button that increments it by 1.

IMPORT MODULE avenger.controls.button;

-- ============================================================================
-- 1. Model
-- ============================================================================

CREATE TYPE Model AS STRUCT<count INT64>;

DECLARE model Model DEFAULT NEW Model { count: 0 };

-- ============================================================================
-- 2. Intent
-- ============================================================================

CREATE TYPE Intent AS 'increment';

CREATE STREAM intents (value Intent);

-- ============================================================================
-- 3. Update (Reducer)
-- ============================================================================

SET model = stream_reduce(
    intents,
    avenger.previous.model,
    (s, e) ->
        CASE e.value WHEN 'increment' THEN replace_fields(s, s.count + 1 AS count) ELSE s END,
);

-- ============================================================================
-- 4. View
-- ============================================================================

FROM one_row
|> SELECT layout(
    text_box('Counter', classes => ['window-title']),
    layout(
        layout(
            text_box(
                model.count,
                min_width => 84,
                text_align => 'end',
                font_size => 14,
                id => 'value',
            ),
            classes => ['readout'],
        ),
        button('Count', &intents, value => 'increment', id => 'count'),
        align_items => 'center',
        gap => 10,
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 10,
    classes => ['window'],
   ) AS chart;
