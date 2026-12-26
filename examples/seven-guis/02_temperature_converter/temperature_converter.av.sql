-- 7GUIs Task 2: Temperature Converter (MVI with typed OUT-stream sources).
-- Bidirectional Celsius <-> Fahrenheit conversion with raw-text Model so partial
-- or invalid input stays in the edited field without clobbering the peer field.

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
-- 3. Intent (Component Output Streams -> Typed Union `STREAM_MERGE`)
-- ============================================================================

CREATE TYPE SetCelsius AS STRUCT<kind 'celsius', text STRING>;
CREATE TYPE SetFahrenheit AS STRUCT<kind 'fahrenheit', text STRING>;
CREATE TYPE Intent AS SetCelsius | SetFahrenheit;

CREATE STREAM celsius_edits (value STRING);
CREATE STREAM fahrenheit_edits (value STRING);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM celsius_edits
            |> SELECT CAST(NEW SetCelsius { text: value } AS Intent) AS intent
        ),
        (
            FROM fahrenheit_edits
            |> SELECT CAST(NEW SetFahrenheit { text: value } AS Intent) AS intent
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
        CASE
            WHEN e.intent IS SetCelsius THEN NEW Model {
                celsius: e.intent.text,
                fahrenheit: coalesce(
                    format_temp(parse_temp(e.intent.text) * 9.0 / 5.0 + 32.0),
                    s.fahrenheit,
                ),
            }
            ELSE NEW Model {
                celsius: coalesce(
                    format_temp((parse_temp(e.intent.text) - 32.0) * 5.0 / 9.0),
                    s.celsius,
                ),
                fahrenheit: e.intent.text,
            }
        END,
);

-- ============================================================================
-- 5. View
-- ============================================================================

FROM one_row
|> EXTEND
    trim(model.celsius) != '' AND parse_temp(model.celsius) IS NULL AS c_invalid,
    trim(model.fahrenheit) != '' AND parse_temp(model.fahrenheit) IS NULL AS f_invalid,
    text_input(model.celsius, on_input => &celsius_edits, title => '', id => 'celsius') AS c_field,
    text_input(
        model.fahrenheit,
        on_input => &fahrenheit_edits,
        title => '',
        id => 'fahrenheit',
    ) AS f_field,
|> SELECT layout(
    text_box('Temperature Converter', classes => ['window-title']),
    layout(
        if(
            c_invalid,
            layout(c_field, classes => ['temp-field', 'invalid']),
            layout(c_field, classes => ['temp-field']),
        ),
        text_box('Celsius  =', font_size => 14),
        if(
            f_invalid,
            layout(f_field, classes => ['temp-field', 'invalid']),
            layout(f_field, classes => ['temp-field']),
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
