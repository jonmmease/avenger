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

CREATE TYPE HistoryEntry AS STRUCT<kind STRING, id INT64, x FLOAT64, y FLOAT64, old_d FLOAT64, new_d FLOAT64,>;

CREATE TYPE Model AS STRUCT<circles ARRAY<Circle>, history ARRAY<HistoryEntry>, cursor INT64, next_id INT64, hovered_id INT64, menu_id INT64, adjust_id INT64, adjust_start_d FLOAT64, adjust_d FLOAT64,>;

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

CREATE FUNCTION commit_dialog(s Model) RETURNS Model AS (if(
    s.adjust_id IS NULL,
    s,
    if(
        abs(s.adjust_d - s.adjust_start_d) > 1e-6,
        replace_fields(
            s,
            array_concat(
                array_first_n(s.history, s.cursor),
                [
                    NEW HistoryEntry {
                        kind: 'resize',
                        id: s.adjust_id,
                        x: 0.0,
                        y: 0.0,
                        old_d: s.adjust_start_d,
                        new_d: s.adjust_d,
                    },
                ],
            ) AS history,
            s.cursor + 1 AS cursor,
            CAST(NULL AS INT64) AS adjust_id,
        ),
        replace_fields(s, CAST(NULL AS INT64) AS adjust_id),
    ),
));

DECLARE model Model DEFAULT NEW Model {
    circles: ARRAY<Circle>[],
    history: ARRAY<HistoryEntry>[],
    cursor: 0,
    next_id: 1,
    hovered_id: CAST(NULL AS INT64),
    menu_id: CAST(NULL AS INT64),
    adjust_id: CAST(NULL AS INT64),
    adjust_start_d: default_d,
    adjust_d: default_d,
};

-- ============================================================================
-- 2. Intent (Component OUT Streams + Canvas Events)
-- ============================================================================

CREATE STREAM diameter_changes (value FLOAT64);
CREATE STREAM button_actions (value STRING);

CREATE STREAM intents AS (
    FROM stream_merge(
        (
            FROM diameter_changes
            |> SELECT
                'set_diameter' AS action,
                CAST(NULL AS FLOAT64) AS px,
                CAST(NULL AS FLOAT64) AS py,
                value AS d,
        ),
        (
            FROM button_actions
            |> SELECT
                value AS action,
                CAST(NULL AS FLOAT64) AS px,
                CAST(NULL AS FLOAT64) AS py,
                CAST(NULL AS FLOAT64) AS d,
        ),
        (
            FROM avenger.events
            |> WHERE (type = 'mouse_down' AND mark_id = 'canvas' AND button IN ('left', 'right'))
                OR (type = 'cursor_moved' AND mark_id = 'canvas')
                OR type = 'cursor_left'
                OR (type = 'key_press' AND key = 'Escape')
            |> SELECT
                CASE
                    WHEN type = 'mouse_down'
                        AND (button = 'right' OR (button = 'left' AND ctrl)) THEN 'right_click'
                    WHEN type = 'mouse_down' AND button = 'left' THEN 'left_click'
                    WHEN type = 'cursor_moved' THEN 'hover'
                    WHEN type = 'cursor_left' THEN 'leave'
                    ELSE 'escape'
                END AS action,
                inverted.canvas.x AS px,
                inverted.canvas.y AS py,
                CAST(NULL AS FLOAT64) AS d,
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
        CASE e.action
            WHEN 'hover' THEN replace_fields(s, hit_circle(s.circles, e.px, e.py) AS hovered_id)
            WHEN 'leave' THEN replace_fields(s, CAST(NULL AS INT64) AS hovered_id)
            WHEN 'escape' THEN replace_fields(commit_dialog(s), CAST(NULL AS INT64) AS menu_id)
            WHEN 'close_dialog' THEN commit_dialog(s)
            WHEN 'open_adjust' THEN if(
                s.menu_id IS NOT NULL,
                apply(
                    array_find(s.circles, c -> c.id = s.menu_id),
                    found ->
                        if(
                            found IS NOT NULL,
                            replace_fields(
                                s,
                                CAST(NULL AS INT64) AS menu_id,
                                found.id AS adjust_id,
                                found.d AS adjust_start_d,
                                found.d AS adjust_d,
                            ),
                            replace_fields(s, CAST(NULL AS INT64) AS menu_id),
                        ),
                ),
                s,
            )
            WHEN 'set_diameter' THEN if(
                s.adjust_id IS NOT NULL AND e.d IS NOT NULL,
                replace_fields(
                    s,
                    set_circle_d(s.circles, s.adjust_id, e.d) AS circles,
                    e.d AS adjust_d,
                ),
                s,
            )
            WHEN 'left_click' THEN CASE
                WHEN s.menu_id IS NOT NULL THEN replace_fields(s, CAST(NULL AS INT64) AS menu_id)
                WHEN s.adjust_id IS NOT NULL THEN commit_dialog(s)
                WHEN e.px IS NULL OR e.py IS NULL THEN s
                WHEN hit_circle(s.circles, e.px, e.py) IS NOT NULL THEN replace_fields(
                    s,
                    hit_circle(s.circles, e.px, e.py) AS hovered_id,
                )
                ELSE replace_fields(
                    s,
                    array_concat(
                        s.circles,
                        [
                            NEW Circle {
                                id: s.next_id,
                                x: e.px,
                                y: e.py,
                                d: default_d,
                            },
                        ],
                    ) AS circles,
                    array_concat(
                        array_first_n(s.history, s.cursor),
                        [
                            NEW HistoryEntry {
                                kind: 'add',
                                id: s.next_id,
                                x: e.px,
                                y: e.py,
                                old_d: 0.0,
                                new_d: default_d,
                            },
                        ],
                    ) AS history,
                    s.cursor + 1 AS cursor,
                    s.next_id + 1 AS next_id,
                    s.next_id AS hovered_id,
                )
            END
            WHEN 'right_click' THEN apply(
                commit_dialog(s),
                s0 ->
                    apply(
                        hit_circle(s0.circles, e.px, e.py),
                        hit -> replace_fields(s0, hit AS hovered_id, hit AS menu_id),
                    ),
            )
            WHEN 'undo' THEN if(
                s.adjust_id IS NULL AND s.cursor > 0,
                apply(
                    s.history[safe_offset(s.cursor - 1)],
                    entry ->
                        replace_fields(
                            s,
                            if(
                                entry.kind = 'add',
                                array_filter(s.circles, c -> c.id != entry.id),
                                set_circle_d(s.circles, entry.id, entry.old_d),
                            ) AS circles,
                            s.cursor - 1 AS cursor,
                            CAST(NULL AS INT64) AS hovered_id,
                            CAST(NULL AS INT64) AS menu_id,
                        ),
                ),
                s,
            )
            WHEN 'redo' THEN if(
                s.adjust_id IS NULL AND s.cursor < array_length(s.history),
                apply(
                    s.history[safe_offset(s.cursor)],
                    entry ->
                        replace_fields(
                            s,
                            if(
                                entry.kind = 'add',
                                array_concat(
                                    s.circles,
                                    [
                                        NEW Circle {
                                            id: entry.id,
                                            x: entry.x,
                                            y: entry.y,
                                            d: entry.new_d,
                                        },
                                    ],
                                ),
                                set_circle_d(s.circles, entry.id, entry.new_d),
                            ) AS circles,
                            s.cursor + 1 AS cursor,
                            CAST(NULL AS INT64) AS menu_id,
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
SET can_undo = model.adjust_id IS NULL AND model.cursor > 0;

DECLARE can_redo BOOL DEFAULT FALSE;
SET can_redo = model.adjust_id IS NULL AND model.cursor < array_length(model.history);

FROM (
    FROM one_row
    |> AGGREGATE slider(
        model.adjust_d,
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
    |> EXTEND coalesce(model.adjust_id, model.menu_id, model.hovered_id) AS active_id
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
|> EXTEND array_find(model.circles, c -> c.id = model.adjust_id) AS adjust_circle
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
                model.menu_id IS NOT NULL,
                layout(
                    button('Adjust diameter…', &button_actions, value => 'open_adjust', id => 'open_adjust'),
                    classes => ['floating-card'],
                ),
                NULL,
            ),
            position => 'absolute',
            position_area => 'center',
        ),
        item(
            if(
                model.adjust_id IS NOT NULL AND adjust_circle IS NOT NULL,
                layout(
                    text_box(
                        format(
                            'Adjust diameter of circle at (%d, %d): %.0f px',
                            CAST(round(adjust_circle.x) AS INT64),
                            CAST(round(adjust_circle.y) AS INT64),
                            model.adjust_d,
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
