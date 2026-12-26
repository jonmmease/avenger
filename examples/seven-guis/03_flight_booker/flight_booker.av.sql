-- 7GUIs Task 3: Flight Booker (MVI with typed OUT-stream sources).
-- Demonstrates declarative constraints: conditional enable/disable, per-field date validation,
-- cross-field ordering (return >= start), and confirmation feedback on booking.

IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.dropdown;
IMPORT MODULE avenger.controls.text_input;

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

CREATE TYPE FlightKind AS 'one-way flight' | 'return flight';

CREATE TYPE Model AS STRUCT<flight_kind FlightKind, start_text STRING, return_text STRING, booked_message STRING,>;

DECLARE model Model DEFAULT NEW Model {
    flight_kind: 'one-way flight',
    start_text: '27.03.2014',
    return_text: '27.03.2014',
    booked_message: '',
};

-- ============================================================================
-- 3. Intent (Component Output Streams -> Typed Union `STREAM_MERGE`)
-- ============================================================================

CREATE TYPE SetKind AS STRUCT<kind 'set_kind', flight_kind FlightKind>;
CREATE TYPE SetStart AS STRUCT<kind 'set_start', text STRING>;
CREATE TYPE SetReturn AS STRUCT<kind 'set_return', text STRING>;
CREATE TYPE Book AS STRUCT<kind 'book'>;
CREATE TYPE Intent AS SetKind | SetStart | SetReturn | Book;

CREATE STREAM flight_kind_changes (value FlightKind);
CREATE STREAM start_edits (value STRING);
CREATE STREAM return_edits (value STRING);
CREATE STREAM book_clicks (value BOOL);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM flight_kind_changes
            |> SELECT CAST(NEW SetKind { flight_kind: value } AS Intent) AS intent
        ),
        (
            FROM start_edits
            |> SELECT CAST(NEW SetStart { text: value } AS Intent) AS intent
        ),
        (
            FROM return_edits
            |> SELECT CAST(NEW SetReturn { text: value } AS Intent) AS intent
        ),
        (
            FROM book_clicks
            |> SELECT CAST(NEW Book {} AS Intent) AS intent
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
            WHEN e.intent IS SetKind THEN replace_fields(
                s,
                coalesce(e.intent.flight_kind, s.flight_kind) AS flight_kind,
                '' AS booked_message,
            )
            WHEN e.intent IS SetStart THEN replace_fields(
                s,
                e.intent.text AS start_text,
                '' AS booked_message,
            )
            WHEN e.intent IS SetReturn THEN replace_fields(
                s,
                e.intent.text AS return_text,
                '' AS booked_message,
            )
            WHEN e.intent IS Book THEN if(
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

DECLARE is_return BOOL DEFAULT FALSE;
SET is_return = model.flight_kind = 'return flight';

DECLARE start_date DATE;
SET start_date = parse_flight_date(model.start_text);

DECLARE return_date DATE;
SET return_date = parse_flight_date(model.return_text);

DECLARE start_invalid BOOL DEFAULT FALSE;
SET start_invalid = start_date IS NULL;

DECLARE return_invalid BOOL DEFAULT FALSE;
SET return_invalid = is_return AND return_date IS NULL;

DECLARE order_invalid BOOL DEFAULT FALSE;
SET order_invalid = is_return
    AND start_date IS NOT NULL
    AND return_date IS NOT NULL
    AND return_date < start_date;

DECLARE can_book BOOL DEFAULT FALSE;
SET can_book = NOT start_invalid AND NOT return_invalid AND NOT order_invalid;

FROM one_row
|> AGGREGATE
    dropdown(
        model.flight_kind,
        &flight_kind_changes,
        domain => ARRAY<FlightKind>['one-way flight', 'return flight'],
        title => '',
        id => 'flight_kind',
    ) AS kind_select,
|> EXTEND
    text_input(
        model.start_text,
        on_input => &start_edits,
        title => '',
        id => 'start_date',
    ) AS start_field,
    text_input(
        model.return_text,
        on_input => &return_edits,
        title => '',
        id => 'return_date',
        disabled => NOT is_return,
    ) AS return_field,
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
        button('Book', &book_clicks, id => 'book', disabled => NOT can_book),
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
