-- 7GUIs Task 2 (Streams variant): Temperature Converter (MVI / TEA).
-- Same bidirectional Celsius <-> Fahrenheit converter as temperature_converter.av.sql,
-- but using `avenger.controls.text_input` with explicit `&on_input` streams merged via
-- `STREAM_MERGE` instead of reading `avenger.events` / `keys.<id>.text` directly.

IMPORT MODULE avenger.controls.text_input;

-- ============================================================================
-- 1. Pure Conversion Helpers
-- ============================================================================

CREATE FUNCTION parse_temp(text STRING) RETURNS FLOAT64 AS (if(
    regexp_contains(trim(text), r'^[+-]?(\d+(\.\d*)?|\.\d+)$'),
    SAFE_CAST(trim(text) AS FLOAT64),
    CAST(NULL AS FLOAT64),
));

CREATE FUNCTION format_temp(v FLOAT64) RETURNS STRING AS (if(
    v IS NULL,
    CAST(NULL AS STRING),
    regexp_replace(
        format('%.2f', if(abs(round(v, 2)) = 0.0, 0.0, round(v, 2))),
        r'\.?0+$',
        '',
    ),
));

-- ============================================================================
-- 2. Model
-- ============================================================================

CREATE TYPE Model AS STRUCT<celsius STRING, fahrenheit STRING>;

DECLARE model Model DEFAULT NEW Model { celsius: '', fahrenheit: '' };

-- ============================================================================
-- 3. Intent (Component Output Streams -> Tagged `STREAM_MERGE`)
-- ============================================================================

CREATE STREAM celsius_edits (value STRING);
CREATE STREAM fahrenheit_edits (value STRING);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM celsius_edits
            |> SELECT 'celsius' AS field, value AS text
        ),
        (
            FROM fahrenheit_edits
            |> SELECT 'fahrenheit' AS field, value AS text
        ),
    )
);

-- ============================================================================
-- 4. Update (Reducer)
-- ============================================================================

SET model = stream_reduce(
    intents,
    avenger.previous.model,
    (s, e) ->
        CASE e.field
            WHEN 'celsius' THEN NEW Model {
                celsius: e.text,
                fahrenheit: coalesce(
                    format_temp(parse_temp(e.text) * 9.0 / 5.0 + 32.0),
                    s.fahrenheit,
                ),
            }
            WHEN 'fahrenheit' THEN NEW Model {
                celsius: coalesce(
                    format_temp((parse_temp(e.text) - 32.0) * 5.0 / 9.0),
                    s.celsius,
                ),
                fahrenheit: e.text,
            }
            ELSE s
        END,
);

-- ============================================================================
-- 5. View
-- ============================================================================

FROM one_row
|> EXTEND
    trim(model.celsius) != '' AND parse_temp(model.celsius) IS NULL AS c_invalid,
    trim(model.fahrenheit) != '' AND parse_temp(model.fahrenheit) IS NULL AS f_invalid,
    text_input(model.celsius, on_input => &celsius_edits, title => '', id => 'celsius') AS c_input,
    text_input(
        model.fahrenheit,
        on_input => &fahrenheit_edits,
        title => '',
        id => 'fahrenheit',
    ) AS f_input,
|> SELECT layout(
    text_box('Temperature Converter (Streams)', classes => ['window-title']),
    layout(
        if(
            c_invalid,
            layout(c_input, classes => ['temp-field', 'invalid']),
            layout(c_input, classes => ['temp-field']),
        ),
        text_box('Celsius  =', font_size => 14),
        if(
            f_invalid,
            layout(f_input, classes => ['temp-field', 'invalid']),
            layout(f_input, classes => ['temp-field']),
        ),
        text_box('Fahrenheit', font_size => 14),
        align_items => 'center',
        gap => 8,
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 10,
    classes => ['window'],
   ) AS chart;
