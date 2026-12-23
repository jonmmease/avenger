-- 7GUIs Task 3: Flight Booker (MVI / TEA).
-- Demonstrates declarative constraints: conditional enable/disable, per-field date validation,
-- cross-field ordering (return >= start), and confirmation feedback on booking.

IMPORT MODULE avenger.controls.dropdown;

-- ============================================================================
-- 1. Pure Validation Helper
-- ============================================================================

CREATE FUNCTION parse_flight_date(text STRING) RETURNS DATE AS (if(
    regexp_contains(trim(text), r'^\d{2}\.\d{2}\.\d{4}$'),
    SAFE.parse_date('%d.%m.%Y', trim(text)),
    CAST(NULL AS DATE),
));

-- ============================================================================
-- 2. Model
-- ============================================================================

CREATE TYPE Model AS STRUCT<flight_kind STRING, start_text STRING, return_text STRING, booked_message STRING,>;

DECLARE model Model DEFAULT NEW Model {
    flight_kind: 'one-way flight',
    start_text: '27.03.2014',
    return_text: '27.03.2014',
    booked_message: '',
};

-- ============================================================================
-- 3. Intent (Dropdown Output Stream + Text Fields + Book Button)
-- ============================================================================

CREATE STREAM flight_kind_changes (value STRING);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM flight_kind_changes
            |> SELECT 'set_kind' AS action, value AS text
        ),
        (
            FROM avenger.events
            |> WHERE (type = 'input' AND mark_id IN ('start_date', 'return_date'))
                OR (type = 'activate' AND mark_id = 'book')
            |> SELECT
                CASE
                    WHEN type = 'activate' THEN 'book'
                    WHEN mark_id = 'start_date' THEN 'set_start'
                    ELSE 'set_return'
                END AS action,
                CASE mark_id
                    WHEN 'start_date' THEN keys.start_date.text
                    WHEN 'return_date' THEN keys.return_date.text
                    ELSE CAST(NULL AS STRING)
                END AS text,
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
        CASE e.action
            WHEN 'set_kind' THEN replace_fields(
                s,
                coalesce(e.text, s.flight_kind) AS flight_kind,
                '' AS booked_message,
            )
            WHEN 'set_start' THEN replace_fields(s, e.text AS start_text, '' AS booked_message)
            WHEN 'set_return' THEN replace_fields(s, e.text AS return_text, '' AS booked_message)
            WHEN 'book' THEN if(
                parse_flight_date(s.start_text) IS NOT NULL
                    AND (s.flight_kind != 'return flight'
                        OR (parse_flight_date(s.return_text) IS NOT NULL
                            AND parse_flight_date(s.return_text)
                                >= parse_flight_date(s.start_text))),
                replace_fields(
                    s,
                    if(
                        s.flight_kind = 'return flight',
                        format(
                            'You have booked a return flight\nfrom %s to %s.',
                            trim(s.start_text),
                            trim(s.return_text),
                        ),
                        format('You have booked a one-way flight\non %s.', trim(s.start_text)),
                    ) AS booked_message,
                ),
                s,
            )
            ELSE s
        END,
);

-- ============================================================================
-- 5. View (Pure Derived Constraints)
-- ============================================================================

FROM one_row
|> AGGREGATE
    dropdown(
        model.flight_kind,
        &flight_kind_changes,
        domain => ['one-way flight', 'return flight'],
        title => '',
        id => 'flight_kind',
    ) AS kind_select,
|> EXTEND
    model.flight_kind = 'return flight' AS is_return,
    parse_flight_date(model.start_text) AS start_date,
    parse_flight_date(model.return_text) AS return_date,
|> EXTEND
    start_date IS NULL AS start_invalid,
    is_return AND return_date IS NULL AS return_invalid,
    is_return
        AND start_date IS NOT NULL
        AND return_date IS NOT NULL
        AND return_date < start_date AS order_invalid,
    text_field(model.start_text, id => 'start_date') AS start_field,
    text_field(model.return_text, id => 'return_date', disabled => NOT is_return) AS return_field,
|> EXTEND
    NOT start_invalid AND NOT return_invalid AND NOT order_invalid AS can_book,
|> SELECT layout(
    text_box('Flight Booker', classes => ['window-title']),
    layout(
        kind_select,
        if(
            start_invalid,
            layout(start_field, classes => ['invalid']),
            layout(start_field),
        ),
        if(
            return_invalid,
            layout(return_field, classes => ['invalid']),
            layout(return_field),
        ),
        button(
            text_box('Book', text_align => 'center', min_width => 196),
            id => 'book',
            disabled => NOT can_book,
        ),
        CASE
            WHEN model.booked_message != '' THEN layout(
                text_box(
                    model.booked_message,
                    syntax => 'plain_lines',
                    font_size => 12,
                    id => 'confirmation',
                ),
                classes => ['confirmation'],
            )
            WHEN start_invalid OR return_invalid THEN layout(
                text_box(
                    'Invalid date.\nUse DD.MM.YYYY format.',
                    syntax => 'plain_lines',
                    font_size => 12,
                ),
                classes => ['status-error'],
            )
            WHEN order_invalid THEN layout(
                text_box(
                    'Return date must be on or\nafter departure date.',
                    syntax => 'plain_lines',
                    font_size => 12,
                ),
                classes => ['status-error'],
            )
            ELSE layout(
                text_box(' \n ', syntax => 'plain_lines', font_size => 12),
                classes => ['status-hint'],
            )
        END,
        flex_direction => 'column',
        gap => 8,
        classes => ['flight-col'],
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 10,
    classes => ['window'],
   ) AS chart;
