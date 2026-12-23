MODULE ui;

-- Shared top 3-column HUD strip plot (composes directly inside `layer(...)`).
CREATE PUBLIC FUNCTION hud_strip(
    left_text STRING,
    center_text STRING,
    right_text STRING,
    width FLOAT64,
    height FLOAT64,
    y FLOAT64 DEFAULT 14.0,
    pad FLOAT64 DEFAULT 10.0,
    side_size FLOAT64 DEFAULT 12.0,
    center_size FLOAT64 DEFAULT 11.0,
    side_fill STRING DEFAULT '#d9fff6',
    center_fill STRING DEFAULT '#aab6d6',
) AS ((
    FROM one_row
    |> AGGREGATE layer(
        mark_canvas_text(
            x => pad,
            y => y,
            text => ifnull(left_text, ''),
            size => side_size,
            fill => side_fill,
            align => 'left',
            interactive => FALSE,
            coord => canvas(view_box => [width, height]),
        ),
        mark_canvas_text(
            x => width / 2,
            y => y,
            text => ifnull(center_text, ''),
            size => center_size,
            fill => center_fill,
            align => 'center',
            interactive => FALSE,
        ),
        mark_canvas_text(
            x => width - pad,
            y => y,
            text => ifnull(right_text, ''),
            size => side_size,
            fill => side_fill,
            align => 'right',
            interactive => FALSE,
        ),
       )
));

-- Shared centered state overlay plot (ready, paused, game over, victory).
CREATE PUBLIC FUNCTION state_overlay(
    shown BOOL,
    title STRING,
    subtitle STRING,
    width FLOAT64,
    height FLOAT64,
    title_size FLOAT64 DEFAULT 22.0,
    sub_size FLOAT64 DEFAULT 11.0,
    title_fill STRING DEFAULT '#d9fff6',
    sub_fill STRING DEFAULT '#d9fff6',
    backdrop BOOL DEFAULT FALSE,
) AS ((
    FROM one_row
    |> WHERE shown
    |> AGGREGATE
        layer(
            mark_canvas_rect(
                x => 0,
                y => 0,
                width => if(backdrop, width, 0.0),
                height => if(backdrop, height, 0.0),
                fill => '#000000',
                opacity => if(backdrop, 0.45, 0.0),
                interactive => FALSE,
                coord => canvas(view_box => [width, height]),
            ),
            mark_canvas_text(
                x => width / 2,
                y => height / 2 - 10,
                text => title,
                size => title_size,
                fill => title_fill,
                font_weight => 'bold',
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => width / 2,
                y => height / 2 + 14,
                text => subtitle,
                size => sub_size,
                fill => sub_fill,
                align => 'center',
                interactive => FALSE,
            ),
        ) AS _plot,
        count(*) AS _n,
    |> WHERE _n > 0
    |> SELECT _plot
));

-- Shared centered modal overlay card (dimmed backdrop, dark rounded card, accent border).
CREATE PUBLIC FUNCTION overlay_card(
    shown BOOL,
    title STRING,
    subtitle STRING,
    hint STRING,
    width FLOAT64,
    height FLOAT64,
    accent STRING DEFAULT '#38bdf8',
    card_w FLOAT64 DEFAULT 280.0,
    card_h FLOAT64 DEFAULT 116.0,
    backdrop_opacity FLOAT64 DEFAULT 0.55,
) AS ((
    FROM one_row
    |> WHERE shown
    |> AGGREGATE
        layer(
            mark_canvas_rect(
                x => 0.0,
                y => 0.0,
                width => width,
                height => height,
                fill => '#050814',
                opacity => backdrop_opacity,
                interactive => FALSE,
                coord => canvas(view_box => [width, height]),
            ),
            mark_canvas_rect(
                x => (width - card_w) / 2.0,
                y => (height - card_h) / 2.0,
                width => card_w,
                height => card_h,
                corner_radius => 10.0,
                fill => '#0f172a',
                stroke => accent,
                stroke_width => 2.0,
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => width / 2.0,
                y => height / 2.0 - 24.0,
                text => title,
                size => 22.0,
                fill => accent,
                font_weight => 'bold',
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => width / 2.0,
                y => height / 2.0 + 4.0,
                text => subtitle,
                size => 12.0,
                fill => '#e2e8f0',
                align => 'center',
                interactive => FALSE,
            ),
            mark_canvas_text(
                x => width / 2.0,
                y => height / 2.0 + 28.0,
                text => hint,
                size => 10.5,
                fill => '#94a3b8',
                align => 'center',
                interactive => FALSE,
            ),
        ) AS _plot,
        count(*) AS _n,
    |> WHERE _n > 0
    |> SELECT _plot
));
