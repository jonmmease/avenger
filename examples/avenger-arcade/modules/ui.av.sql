MODULE ui;

-- Discriminated union for game state overlays (eliminates parallel `CASE game.phase` switches
-- and dummy `''` strings when hidden).
CREATE PUBLIC TYPE OverlayHidden AS STRUCT<kind 'hidden'>;
CREATE PUBLIC TYPE OverlayCard AS STRUCT<
    kind 'card',
    title STRING,
    subtitle STRING,
    hint STRING,
    accent STRING,
>;
CREATE PUBLIC TYPE OverlayBanner AS STRUCT<
    kind 'banner',
    title STRING,
    subtitle STRING,
    backdrop BOOL,
>;
CREATE PUBLIC TYPE Overlay AS OverlayHidden | OverlayCard | OverlayBanner;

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

-- Unified overlay renderer accepting an `Overlay` discriminated union (`OverlayHidden`,
-- `OverlayCard`, or `OverlayBanner`) using pipe CASE narrowing.
CREATE PUBLIC FUNCTION render_overlay(
    overlay Overlay,
    width FLOAT64,
    height FLOAT64,
    card_w FLOAT64 DEFAULT 280.0,
    card_h FLOAT64 DEFAULT 116.0,
    backdrop_opacity FLOAT64 DEFAULT 0.55,
    title_size FLOAT64 DEFAULT 22.0,
    sub_size FLOAT64 DEFAULT 11.0,
    title_fill STRING DEFAULT '#d9fff6',
    sub_fill STRING DEFAULT '#d9fff6',
) AS ((
    FROM one_row
    |> CASE
        WHEN overlay IS OverlayCard THEN (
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
                        stroke => ifnull(overlay.accent, '#38bdf8'),
                        stroke_width => 2.0,
                        interactive => FALSE,
                    ),
                    mark_canvas_text(
                        x => width / 2.0,
                        y => height / 2.0 - 24.0,
                        text => ifnull(overlay.title, ''),
                        size => 22.0,
                        fill => ifnull(overlay.accent, '#38bdf8'),
                        font_weight => 'bold',
                        align => 'center',
                        interactive => FALSE,
                    ),
                    mark_canvas_text(
                        x => width / 2.0,
                        y => height / 2.0 + 4.0,
                        text => ifnull(overlay.subtitle, ''),
                        size => 12.0,
                        fill => '#e2e8f0',
                        align => 'center',
                        interactive => FALSE,
                    ),
                    mark_canvas_text(
                        x => width / 2.0,
                        y => height / 2.0 + 28.0,
                        text => ifnull(overlay.hint, ''),
                        size => 10.5,
                        fill => '#94a3b8',
                        align => 'center',
                        interactive => FALSE,
                    ),
                ) AS _plot
        )
        WHEN overlay IS OverlayBanner THEN (
            |> AGGREGATE
                layer(
                    mark_canvas_rect(
                        x => 0.0,
                        y => 0.0,
                        width => if(ifnull(overlay.backdrop, FALSE), width, 0.0),
                        height => if(ifnull(overlay.backdrop, FALSE), height, 0.0),
                        fill => '#000000',
                        opacity => if(ifnull(overlay.backdrop, FALSE), 0.45, 0.0),
                        interactive => FALSE,
                        coord => canvas(view_box => [width, height]),
                    ),
                    mark_canvas_text(
                        x => width / 2.0,
                        y => height / 2.0 - 10.0,
                        text => ifnull(overlay.title, ''),
                        size => title_size,
                        fill => title_fill,
                        font_weight => 'bold',
                        align => 'center',
                        interactive => FALSE,
                    ),
                    mark_canvas_text(
                        x => width / 2.0,
                        y => height / 2.0 + 14.0,
                        text => ifnull(overlay.subtitle, ''),
                        size => sub_size,
                        fill => sub_fill,
                        align => 'center',
                        interactive => FALSE,
                    ),
                ) AS _plot
        )
        ELSE (
            |> WHERE FALSE
            |> AGGREGATE
                mark_canvas_rect(
                    x => 0.0,
                    y => 0.0,
                    width => 0.0,
                    height => 0.0,
                    interactive => FALSE,
                    coord => canvas(view_box => [width, height]),
                ) AS _plot,
                count(*) AS _n,
            |> WHERE _n > 0
            |> SELECT _plot
        )
    END
    |> SELECT _plot
));
