MODULE avenger.tools OPTIONS (description = 'Interactive tools that draw over a plot through `tools => [...]`, such as crosshairs.');

CREATE PRIVATE TYPE CrosshairPoint AS STRUCT<
  x FLOAT64,
  y FLOAT64,
  x_lo FLOAT64,
  x_hi FLOAT64,
  y_lo FLOAT64,
  y_hi FLOAT64
>;

CREATE PRIVATE TYPE PinState AS
  STRUCT<kind 'unpinned'>
  | STRUCT<kind 'pinned', point CrosshairPoint>;

CREATE PUBLIC TOOL crosshair(
  OUT x STREAM (value FLOAT64) DEFAULT NULL
    OPTIONS (description = 'Stream receiving the active x coordinate in data units: the pinned coordinate while pinned, otherwise the hovered coordinate, or `NULL` when inactive.'),
  OUT y STREAM (value FLOAT64) DEFAULT NULL
    OPTIONS (description = 'Stream receiving the active y coordinate in data units: the pinned coordinate while pinned, otherwise the hovered coordinate, or `NULL` when inactive.'),
  axes 'xy' | 'x' | 'y' DEFAULT 'xy' NOT AGGREGATE
    OPTIONS (
      description = "Which hairlines to draw: `'xy'` for both, `'x'` for a vertical hairline only, or `'y'` for a horizontal hairline only."),
  pin BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Whether a left click toggles pinning the crosshair in place.'),
  readout BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Whether to draw coordinate readout labels at the plot edges.'),
  format STRING DEFAULT '%.2f' NOT AGGREGATE
    OPTIONS (description = 'The `FORMAT` pattern of the coordinate readouts.'),
  stroke STRING DEFAULT '#7b8494' NOT AGGREGATE
    OPTIONS (description = 'The stroke color of the hover hairlines.'),
  pinned_stroke STRING DEFAULT '#3b82f6' NOT AGGREGATE
    OPTIONS (description = 'The stroke color of the pinned hairlines.'),
  stroke_width FLOAT64 DEFAULT 1.0 NOT AGGREGATE
    OPTIONS (description = 'The width of the hairlines in pixels.'),
  stroke_dasharray STRING DEFAULT '4 4' NOT AGGREGATE
    OPTIONS (description = 'The dash pattern of the hover hairlines, as space-separated lengths in pixels. Pinned hairlines draw solid.')
)
OPTIONS (
  stylesheet = './tools/crosshair.css',
  description = 'Draws hover and click-to-pin hairlines across a plot and writes the active data coordinates to `x` and `y`.'
)
BEGIN
  DECLARE pin_state PinState DEFAULT { kind: 'unpinned' };
  DECLARE hover_point CrosshairPoint;
  DECLARE pinned BOOL DEFAULT FALSE;
  DECLARE cur_x FLOAT64;
  DECLARE cur_y FLOAT64;
  DECLARE x_lo FLOAT64;
  DECLARE x_hi FLOAT64;
  DECLARE y_lo FLOAT64;
  DECLARE y_hi FLOAT64;

  CREATE STREAM taps AS (
    FROM avenger.events
    |> MATCH event
      WHEN { type: 'click', button: 'left', ... } WHERE inverted.probe.x IS NOT NULL AND inverted.probe.y IS NOT NULL THEN (
        |> SELECT STRUCT(
          inverted.probe.x AS x, inverted.probe.y AS y,
          domain.probe.x[SAFE_OFFSET(0)] AS x_lo, domain.probe.x[SAFE_OFFSET(1)] AS x_hi,
          domain.probe.y[SAFE_OFFSET(0)] AS y_lo, domain.probe.y[SAFE_OFFSET(1)] AS y_hi
        ) AS point
      )
    END
  );
  SET pin_state = STREAM_REDUCE(
    taps,
    IF(pin, avenger.previous.pin_state, NEW PinState { kind: 'unpinned' }),
    (s, e) -> IF(pin, MATCH s
      WHEN { kind: 'unpinned' } THEN NEW PinState { kind: 'pinned', point: e.point }
      WHEN { kind: 'pinned', ... } THEN NEW PinState { kind: 'unpinned' }
    END, s)
  );

  -- Track hover while pinned, so unpinning reveals the current pointer.
  CREATE STREAM moves AS (
    FROM avenger.events
    |> MATCH event
      WHEN { type: 'cursor_moved', ... } THEN (
        |> SELECT STRUCT(
          IF(inverted.probe.x IS NOT NULL AND inverted.probe.y IS NOT NULL, inverted.probe.x, NULL) AS x,
          IF(inverted.probe.x IS NOT NULL AND inverted.probe.y IS NOT NULL, inverted.probe.y, NULL) AS y,
          domain.probe.x[SAFE_OFFSET(0)] AS x_lo, domain.probe.x[SAFE_OFFSET(1)] AS x_hi,
          domain.probe.y[SAFE_OFFSET(0)] AS y_lo, domain.probe.y[SAFE_OFFSET(1)] AS y_hi
        ) AS point
      )
      WHEN { type: 'cursor_left' } | { type: 'reload' } THEN (
        |> SELECT STRUCT(
          CAST(NULL AS FLOAT64) AS x, CAST(NULL AS FLOAT64) AS y,
          domain.probe.x[SAFE_OFFSET(0)] AS x_lo, domain.probe.x[SAFE_OFFSET(1)] AS x_hi,
          domain.probe.y[SAFE_OFFSET(0)] AS y_lo, domain.probe.y[SAFE_OFFSET(1)] AS y_hi
        ) AS point
      )
    END
  );
  SET hover_point = STREAM_REDUCE(
    moves,
    avenger.previous.hover_point,
    (_, e) -> e.point
  );
  SET (pinned, cur_x, cur_y, x_lo, x_hi, y_lo, y_hi) = MATCH pin_state
    WHEN { kind: 'pinned', point } THEN STRUCT(
      TRUE,
      point.x,
      point.y,
      COALESCE(point.x_lo, hover_point.x_lo),
      COALESCE(point.x_hi, hover_point.x_hi),
      COALESCE(point.y_lo, hover_point.y_lo),
      COALESCE(point.y_hi, hover_point.y_hi)
    )
    WHEN { kind: 'unpinned' } THEN STRUCT(
      FALSE,
      hover_point.x,
      hover_point.y,
      hover_point.x_lo,
      hover_point.x_hi,
      hover_point.y_lo,
      hover_point.y_hi
    )
  END;

  INSERT INTO x
  FROM STREAM_NEW(STREAM_CHANGES(cur_x))
  |> SELECT value;

  INSERT INTO y
  FROM STREAM_NEW(STREAM_CHANGES(cur_y))
  |> SELECT value;

  FROM (
    -- A hidden zero-row anchor layer that binds `inverted.probe` to the host plot's scales.
    FROM one_row
    |> WHERE FALSE
    |> AGGREGATE mark_symbol(
      x => 0.0,
      y => 0.0,
      opacity => 0,
      interactive => FALSE,
      id => 'probe',
    ) AS probe
  ) CROSS JOIN (
    FROM one_row
    |> WHERE cur_x IS NOT NULL AND axes IN ('xy', 'x')
    |> AGGREGATE mark_rule(
      x => cur_x,
      stroke => value(IF(pinned, pinned_stroke, stroke)),
      stroke_width => value(stroke_width),
      stroke_dasharray => value(IF(pinned, '', stroke_dasharray)),
      interactive => FALSE,
      id => 'vline',
    ) AS vline
  ) CROSS JOIN (
    FROM one_row
    |> WHERE cur_y IS NOT NULL AND axes IN ('xy', 'y')
    |> AGGREGATE mark_rule(
      y => cur_y,
      stroke => value(IF(pinned, pinned_stroke, stroke)),
      stroke_width => value(stroke_width),
      stroke_dasharray => value(IF(pinned, '', stroke_dasharray)),
      interactive => FALSE,
      id => 'hline',
    ) AS hline
  ) CROSS JOIN (
    FROM one_row
    |> WHERE cur_x IS NOT NULL AND cur_y IS NOT NULL AND axes = 'xy' AND NOT pinned
    |> AGGREGATE mark_symbol(
      x => cur_x,
      y => cur_y,
      size => 36,
      fill_opacity => 1,
      stroke => value(stroke),
      stroke_width => value(GREATEST(1.5, stroke_width)),
      interactive => FALSE,
      id => 'dot',
      role => 'crosshair_dot',
    ) AS dot
  ) CROSS JOIN (
    FROM one_row
    |> WHERE cur_x IS NOT NULL AND cur_y IS NOT NULL AND axes = 'xy' AND pinned
    |> AGGREGATE mark_symbol(
      x => cur_x,
      y => cur_y,
      size => 36,
      fill => value(pinned_stroke),
      fill_opacity => 1,
      stroke => value(pinned_stroke),
      stroke_width => value(GREATEST(1.5, stroke_width)),
      interactive => FALSE,
      id => 'dot_pinned',
    ) AS dot_pinned
  ) CROSS JOIN (
    FROM one_row
    |> WHERE readout AND cur_x IS NOT NULL AND axes IN ('xy', 'x')
      AND NOT (CASE WHEN x_hi != x_lo THEN (cur_x - x_lo) / (x_hi - x_lo) > 0.85 ELSE FALSE END)
    |> SELECT
      cur_x + IF(IFNULL(x_hi != x_lo, FALSE), (x_hi - x_lo) * 0.012, 0.0) AS lx,
      FORMAT(format, cur_x) AS label
    |> AGGREGATE mark_text(
      x => lx,
      y => value(0.02),
      text => label,
      fill => value(IF(pinned, pinned_stroke, stroke)),
      align => 'left',
      baseline => 'bottom',
      size => 11,
      interactive => FALSE,
      id => 'x_label',
    ) AS x_label
  ) CROSS JOIN (
    FROM one_row
    |> WHERE readout AND cur_x IS NOT NULL AND axes IN ('xy', 'x')
      AND (CASE WHEN x_hi != x_lo THEN (cur_x - x_lo) / (x_hi - x_lo) > 0.85 ELSE FALSE END)
    |> SELECT
      cur_x - (x_hi - x_lo) * 0.012 AS lx,
      FORMAT(format, cur_x) AS label
    |> AGGREGATE mark_text(
      x => lx,
      y => value(0.02),
      text => label,
      fill => value(IF(pinned, pinned_stroke, stroke)),
      align => 'right',
      baseline => 'bottom',
      size => 11,
      interactive => FALSE,
      id => 'x_label_flip',
    ) AS x_label_flip
  ) CROSS JOIN (
    FROM one_row
    |> WHERE readout AND cur_y IS NOT NULL AND axes IN ('xy', 'y')
      AND NOT (CASE WHEN y_hi != y_lo THEN (cur_y - y_lo) / (y_hi - y_lo) > 0.90 ELSE FALSE END)
    |> SELECT
      cur_y + IF(IFNULL(y_hi != y_lo, FALSE), (y_hi - y_lo) * 0.015, 0.0) AS ly,
      FORMAT(format, cur_y) AS label
    |> AGGREGATE mark_text(
      x => value(0.015),
      y => ly,
      text => label,
      fill => value(IF(pinned, pinned_stroke, stroke)),
      align => 'left',
      baseline => 'bottom',
      size => 11,
      interactive => FALSE,
      id => 'y_label',
    ) AS y_label
  ) CROSS JOIN (
    FROM one_row
    |> WHERE readout AND cur_y IS NOT NULL AND axes IN ('xy', 'y')
      AND (CASE WHEN y_hi != y_lo THEN (cur_y - y_lo) / (y_hi - y_lo) > 0.90 ELSE FALSE END)
    |> SELECT
      cur_y - (y_hi - y_lo) * 0.015 AS ly,
      FORMAT(format, cur_y) AS label
    |> AGGREGATE mark_text(
      x => value(0.015),
      y => ly,
      text => label,
      fill => value(IF(pinned, pinned_stroke, stroke)),
      align => 'left',
      baseline => 'top',
      size => 11,
      interactive => FALSE,
      id => 'y_label_flip',
    ) AS y_label_flip
  )
  |> SELECT layer(probe, vline, hline, dot, dot_pinned, x_label, x_label_flip, y_label, y_label_flip);
END;
