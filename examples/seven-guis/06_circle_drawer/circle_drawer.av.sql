-- 7GUIs Task 6: Circle Drawer (MVI with canvas events and typed OUT-stream sources).
-- Demonstrates interactive canvas creation, closest-circle hover hit-testing,
-- right-click context menu, live diameter adjustment dialog, and command-log Undo/Redo.
-- All state (circles + undo/redo history + UI overlay state) lives in one unified Model struct.

IMPORT MODULE avenger.controls.button;
IMPORT MODULE avenger.controls.slider;

DECLARE canvas_w FLOAT64 DEFAULT 440.0;
DECLARE canvas_h FLOAT64 DEFAULT 300.0;
DECLARE default_d FLOAT64 DEFAULT 34.0;

-- ============================================================================
-- 1. Model Types & Pure Helpers
-- ============================================================================

CREATE TYPE Circle AS STRUCT<id INT64, x FLOAT64, y FLOAT64, d FLOAT64>;

CREATE TYPE HistoryAdd AS STRUCT<kind 'add', id INT64, x FLOAT64, y FLOAT64, d FLOAT64>;
CREATE TYPE HistoryResize AS STRUCT<kind 'resize', id INT64, old_d FLOAT64, new_d FLOAT64>;
CREATE TYPE HistoryEntry AS HistoryAdd | HistoryResize;

CREATE TYPE OverlayNone AS STRUCT<kind 'none'>;
CREATE TYPE OverlayMenu AS STRUCT<kind 'menu', id INT64>;
CREATE TYPE OverlayAdjust AS STRUCT<kind 'adjust', id INT64, start_d FLOAT64, d FLOAT64>;
CREATE TYPE Overlay AS OverlayNone | OverlayMenu | OverlayAdjust;

CREATE TYPE Model AS STRUCT<circles ARRAY<Circle>, history ARRAY<HistoryEntry>, cursor INT64, next_id INT64, hovered_id INT64, overlay Overlay,>;

CREATE FUNCTION hit_circle(circles ARRAY<Circle>, px FLOAT64, py FLOAT64) RETURNS INT64 AS (if(
    px IS NULL OR py IS NULL OR array_length(circles) = 0,
    CAST(NULL AS INT64),
    (circles)
        .array_reduce(
            STRUCT(CAST(NULL AS INT64) AS id, 1e18 AS best_d2),
            (acc, c) ->
                apply(
                    (c.x - px) * (c.x - px) + (c.y - py) * (c.y - py),
                    d2 ->
                        if(
                            d2 <= (c.d * 0.5) * (c.d * 0.5) AND d2 < acc.best_d2,
                            STRUCT(c.id AS id, d2 AS best_d2),
                            acc,
                        ),
                ),
        ).id,
));

CREATE FUNCTION set_circle_d(
    circles ARRAY<Circle>,
    cid INT64,
    new_d FLOAT64,
) RETURNS ARRAY<Circle> AS (array_transform(
    circles,
    c -> if(c.id = cid, replace_fields(c, new_d AS d), c),
));

CREATE FUNCTION commit_dialog(s Model) RETURNS Model AS (CASE
    WHEN s.overlay IS OverlayAdjust THEN if(
        abs(s.overlay.d - s.overlay.start_d) > 1e-6,
        replace_fields(
            s,
            array_concat(
                array_first_n(s.history, s.cursor),
                ARRAY<HistoryEntry>[
                    NEW HistoryResize {
                        id: s.overlay.id,
                        old_d: s.overlay.start_d,
                        new_d: s.overlay.d,
                    },
                ],
            ) AS history,
            s.cursor + 1 AS cursor,
            NEW OverlayNone {} AS overlay,
        ),
        replace_fields(s, NEW OverlayNone {} AS overlay),
    )
    ELSE s
END);

DECLARE model Model DEFAULT NEW Model {
    circles: ARRAY<Circle>[],
    history: ARRAY<HistoryEntry>[],
    cursor: 0,
    next_id: 1,
    hovered_id: CAST(NULL AS INT64),
    overlay: NEW OverlayNone {},
};

-- ============================================================================
-- 2. Intent (Component OUT Streams + Canvas Events -> Typed Union `STREAM_MERGE`)
-- ============================================================================

CREATE TYPE ButtonAction AS 'undo' | 'redo' | 'open_adjust' | 'close_dialog';

CREATE TYPE HoverIntent AS STRUCT<kind 'hover', px FLOAT64, py FLOAT64>;
CREATE TYPE LeaveIntent AS STRUCT<kind 'leave'>;
CREATE TYPE LeftClickIntent AS STRUCT<kind 'left_click', px FLOAT64, py FLOAT64>;
CREATE TYPE RightClickIntent AS STRUCT<kind 'right_click', px FLOAT64, py FLOAT64>;
CREATE TYPE SetDiameterIntent AS STRUCT<kind 'set_diameter', d FLOAT64>;
CREATE TYPE OpenAdjustIntent AS STRUCT<kind 'open_adjust'>;
CREATE TYPE CloseDialogIntent AS STRUCT<kind 'close_dialog'>;
CREATE TYPE EscapeIntent AS STRUCT<kind 'escape'>;
CREATE TYPE UndoIntent AS STRUCT<kind 'undo'>;
CREATE TYPE RedoIntent AS STRUCT<kind 'redo'>;
CREATE TYPE Intent AS HoverIntent | LeaveIntent | LeftClickIntent | RightClickIntent | SetDiameterIntent | OpenAdjustIntent | CloseDialogIntent | EscapeIntent | UndoIntent | RedoIntent;

CREATE STREAM diameter_changes (value FLOAT64);
CREATE STREAM button_actions (value ButtonAction);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM diameter_changes
            |> SELECT CAST(NEW SetDiameterIntent { d: value } AS Intent) AS intent
        ),
        (
            FROM button_actions
            |> SELECT CASE value
                WHEN 'undo' THEN CAST(NEW UndoIntent {} AS Intent)
                WHEN 'redo' THEN CAST(NEW RedoIntent {} AS Intent)
                WHEN 'open_adjust' THEN CAST(NEW OpenAdjustIntent {} AS Intent)
                ELSE CAST(NEW CloseDialogIntent {} AS Intent)
               END AS intent
        ),
        (
            FROM avenger.events
            |> WHERE (type = 'mouse_down' AND mark_id = 'canvas' AND button IN ('left', 'right'))
                OR (type = 'cursor_moved' AND mark_id = 'canvas')
                OR type = 'cursor_left'
                OR (type = 'key_press' AND key = 'Escape')
            |> SELECT CASE
                WHEN type = 'mouse_down'
                    AND (button = 'right' OR (button = 'left' AND ctrl)) THEN CAST(
                    NEW RightClickIntent { px: inverted.canvas.x, py: inverted.canvas.y } AS Intent
                )
                WHEN type = 'mouse_down' AND button = 'left' THEN CAST(
                    NEW LeftClickIntent { px: inverted.canvas.x, py: inverted.canvas.y } AS Intent
                )
                WHEN type = 'cursor_moved' THEN CAST(
                    NEW HoverIntent { px: inverted.canvas.x, py: inverted.canvas.y } AS Intent
                )
                WHEN type = 'cursor_left' THEN CAST(NEW LeaveIntent {} AS Intent)
                ELSE CAST(NEW EscapeIntent {} AS Intent)
               END AS intent
        ),
    )
);

-- ============================================================================
-- 3. Update (Single Atomic Reducer)
-- ============================================================================

SET model = stream_reduce(
    intents,
    avenger.previous.model,
    (s, e) ->
        CASE
            WHEN e.intent IS HoverIntent THEN replace_fields(
                s,
                hit_circle(s.circles, e.intent.px, e.intent.py) AS hovered_id,
            )
            WHEN e.intent IS LeaveIntent THEN replace_fields(s, CAST(NULL AS INT64) AS hovered_id)
            WHEN e.intent IS EscapeIntent THEN replace_fields(
                commit_dialog(s),
                NEW OverlayNone {} AS overlay,
            )
            WHEN e.intent IS CloseDialogIntent THEN commit_dialog(s)
            WHEN e.intent IS OpenAdjustIntent THEN CASE
                WHEN s.overlay IS OverlayMenu THEN apply(
                    array_find(s.circles, c -> c.id = s.overlay.id),
                    found ->
                        if(
                            found IS NOT NULL,
                            replace_fields(
                                s,
                                NEW OverlayAdjust {
                                    id: found.id,
                                    start_d: found.d,
                                    d: found.d,
                                } AS overlay,
                            ),
                            replace_fields(s, NEW OverlayNone {} AS overlay),
                        ),
                )
                ELSE s
            END
            WHEN e.intent IS SetDiameterIntent THEN CASE
                WHEN s.overlay IS OverlayAdjust AND e.intent.d IS NOT NULL THEN replace_fields(
                    s,
                    set_circle_d(s.circles, s.overlay.id, e.intent.d) AS circles,
                    replace_fields(s.overlay, e.intent.d AS d) AS overlay,
                )
                ELSE s
            END
            WHEN e.intent IS LeftClickIntent THEN CASE
                WHEN s.overlay IS OverlayMenu THEN replace_fields(
                    s,
                    NEW OverlayNone {} AS overlay,
                )
                WHEN s.overlay IS OverlayAdjust THEN commit_dialog(s)
                WHEN e.intent.px IS NULL OR e.intent.py IS NULL THEN s
                WHEN hit_circle(s.circles, e.intent.px, e.intent.py) IS NOT NULL THEN replace_fields(
                    s,
                    hit_circle(s.circles, e.intent.px, e.intent.py) AS hovered_id,
                )
                ELSE replace_fields(
                    s,
                    array_concat(
                        s.circles,
                        [
                            NEW Circle {
                                id: s.next_id,
                                x: e.intent.px,
                                y: e.intent.py,
                                d: default_d,
                            },
                        ],
                    ) AS circles,
                    array_concat(
                        array_first_n(s.history, s.cursor),
                        ARRAY<HistoryEntry>[
                            NEW HistoryAdd {
                                id: s.next_id,
                                x: e.intent.px,
                                y: e.intent.py,
                                d: default_d,
                            },
                        ],
                    ) AS history,
                    s.cursor + 1 AS cursor,
                    s.next_id + 1 AS next_id,
                    s.next_id AS hovered_id,
                )
            END
            WHEN e.intent IS RightClickIntent THEN apply(
                commit_dialog(s),
                s0 ->
                    apply(
                        hit_circle(s0.circles, e.intent.px, e.intent.py),
                        hit ->
                            replace_fields(
                                s0,
                                hit AS hovered_id,
                                if(
                                    hit IS NOT NULL,
                                    NEW OverlayMenu { id: hit },
                                    NEW OverlayNone {},
                                ) AS overlay,
                            ),
                    ),
            )
            WHEN e.intent IS UndoIntent THEN if(
                NOT (s.overlay IS OverlayAdjust) AND s.cursor > 0,
                apply(
                    s.history[safe_offset(s.cursor - 1)],
                    entry ->
                        replace_fields(
                            s,
                            CASE
                                WHEN entry IS HistoryAdd THEN array_filter(
                                    s.circles,
                                    c -> c.id != entry.id,
                                )
                                WHEN entry IS HistoryResize THEN set_circle_d(
                                    s.circles,
                                    entry.id,
                                    entry.old_d,
                                )
                                ELSE s.circles
                            END AS circles,
                            s.cursor - 1 AS cursor,
                            CAST(NULL AS INT64) AS hovered_id,
                            NEW OverlayNone {} AS overlay,
                        ),
                ),
                s,
            )
            WHEN e.intent IS RedoIntent THEN if(
                NOT (s.overlay IS OverlayAdjust) AND s.cursor < array_length(s.history),
                apply(
                    s.history[safe_offset(s.cursor)],
                    entry ->
                        replace_fields(
                            s,
                            CASE
                                WHEN entry IS HistoryAdd THEN array_concat(
                                    s.circles,
                                    [
                                        NEW Circle {
                                            id: entry.id,
                                            x: entry.x,
                                            y: entry.y,
                                            d: entry.d,
                                        },
                                    ],
                                )
                                WHEN entry IS HistoryResize THEN set_circle_d(
                                    s.circles,
                                    entry.id,
                                    entry.new_d,
                                )
                                ELSE s.circles
                            END AS circles,
                            s.cursor + 1 AS cursor,
                            NEW OverlayNone {} AS overlay,
                        ),
                ),
                s,
            )
            ELSE s
        END,
);

-- ============================================================================
-- 4. View
-- ============================================================================

DECLARE can_undo BOOL DEFAULT FALSE;
SET can_undo = NOT (model.overlay IS OverlayAdjust) AND model.cursor > 0;

DECLARE can_redo BOOL DEFAULT FALSE;
SET can_redo = NOT (model.overlay IS OverlayAdjust) AND model.cursor < array_length(model.history);

FROM (
    FROM one_row
    |> AGGREGATE slider(
        CASE WHEN model.overlay IS OverlayAdjust THEN model.overlay.d ELSE default_d END,
        &diameter_changes,
        domain => [10.0, 120.0],
        step => 1.0,
        title => '',
        readout => FALSE,
        id => 'diameter',
       ) AS d_slider
) CROSS JOIN (
    FROM one_row
    |> LEFT JOIN UNNEST(model.circles) AS c ON TRUE
    |> EXTEND CASE
        WHEN model.overlay IS OverlayMenu | OverlayAdjust THEN model.overlay.id
        ELSE model.hovered_id
       END AS active_id
    |> AGGREGATE layer(
        mark_canvas_rect(
            x => 0,
            y => 0,
            width => canvas_w,
            height => canvas_h,
            fill => 'transparent',
            id => 'canvas',
            interactive => TRUE,
            coord => canvas(view_box => [canvas_w, canvas_h]),
        ),
        mark_canvas_shape(
            geometry => st_buffer(st_point(c.x, c.y), c.d * 0.5, 24),
            fill => value(
                if(c.id = active_id, 'rgba(148, 163, 184, 0.45)', 'transparent'),
            ),
            stroke => value(if(c.id = active_id, '#2563eb', '#64748b')),
            stroke_width => 1.6,
            interactive => FALSE,
            WHERE c IS NOT NULL
        ),
       ) AS surface
)
|> EXTEND CASE
    WHEN model.overlay IS OverlayAdjust THEN array_find(
        model.circles,
        c -> c.id = model.overlay.id,
    )
    ELSE CAST(NULL AS Circle)
   END AS adjust_circle
|> SELECT layout(
    text_box('Circle Drawer', classes => ['window-title']),
    layout(
        button('Undo', &button_actions, value => 'undo', id => 'undo', disabled => NOT can_undo),
        button('Redo', &button_actions, value => 'redo', id => 'redo', disabled => NOT can_redo),
        text_box(
            if(
                array_length(model.circles) = 0,
                'Left-click to add circles · Right-click a circle to resize',
                format(
                    '%d circle%s · Right-click a circle to adjust diameter',
                    array_length(model.circles),
                    if(array_length(model.circles) = 1, '', 's'),
                ),
            ),
            font_size => 12,
            classes => ['field-label'],
        ),
        align_items => 'center',
        gap => 8,
    ),
    layout(
        surface,
        item(
            if(
                model.overlay IS OverlayMenu,
                layout(
                    button(
                        'Adjust diameter…',
                        &button_actions,
                        value => 'open_adjust',
                        id => 'open_adjust',
                    ),
                    classes => ['floating-card'],
                ),
                NULL,
            ),
            position => 'absolute',
            position_area => 'center',
        ),
        item(
            if(
                model.overlay IS OverlayAdjust AND adjust_circle IS NOT NULL,
                layout(
                    text_box(
                        format(
                            'Adjust diameter of circle at (%d, %d): %.0f px',
                            CAST(round(adjust_circle.x) AS INT64),
                            CAST(round(adjust_circle.y) AS INT64),
                            model.overlay.d,
                        ),
                        font_size => 12,
                        classes => ['field-label'],
                    ),
                    layout(
                        d_slider,
                        button('Done', &button_actions, value => 'close_dialog', id => 'close_dialog'),
                        align_items => 'center',
                        gap => 10,
                    ),
                    flex_direction => 'column',
                    gap => 8,
                    classes => ['floating-card'],
                ),
                NULL,
            ),
            position => 'absolute',
            bottom => 12,
            left => 64,
        ),
        classes => ['canvas-frame'],
    ),
    flex_direction => 'column',
    align_items => 'start',
    gap => 10,
    classes => ['window'],
   ) AS chart;
