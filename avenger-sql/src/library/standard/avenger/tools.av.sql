MODULE avenger.tools OPTIONS (description = 'Interactive tools that draw over a plot through `tools => [...]`, such as crosshairs.');

CREATE PUBLIC TOOL crosshair(
  OUT x FLOAT64
    OPTIONS (description = 'The active x coordinate in data units: the pinned coordinate while pinned, otherwise the hovered coordinate, or `NULL` when inactive.'),
  OUT y FLOAT64
    OPTIONS (description = 'The active y coordinate in data units: the pinned coordinate while pinned, otherwise the hovered coordinate, or `NULL` when inactive.'),
  axes STRING DEFAULT 'xy' NOT AGGREGATE
    OPTIONS (
      description = "Which hairlines to draw: `'xy'` for both, `'x'` for a vertical hairline only, or `'y'` for a horizontal hairline only.",
      values = ['xy', 'x', 'y']),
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
  description = 'Draws hover and click-to-pin hairlines across a plot and writes the active data coordinates to `x` and `y`.'
)
BEGIN
  DECLARE px FLOAT64;
  DECLARE py FLOAT64;
  DECLARE pinned BOOL DEFAULT FALSE;
  DECLARE px_lo FLOAT64;
  DECLARE px_hi FLOAT64;
  DECLARE py_lo FLOAT64;
  DECLARE py_hi FLOAT64;
  DECLARE x_lo FLOAT64;
  DECLARE x_hi FLOAT64;
  DECLARE y_lo FLOAT64;
  DECLARE y_hi FLOAT64;

  DECLARE hover_point STRUCT<hx FLOAT64, hy FLOAT64, lx FLOAT64, ux FLOAT64, ly FLOAT64, uy FLOAT64>;

  CREATE EVENT STREAM taps AS (
    FROM avenger.events
    |> WHERE type = 'click' AND button = 'left'
      AND inverted.probe.x IS NOT NULL AND inverted.probe.y IS NOT NULL
    |> SELECT inverted.probe.x AS cx, inverted.probe.y AS cy,
      domain.probe.x[SAFE_OFFSET(0)] AS lx, domain.probe.x[SAFE_OFFSET(1)] AS ux,
      domain.probe.y[SAFE_OFFSET(0)] AS ly, domain.probe.y[SAFE_OFFSET(1)] AS uy
  );
  SET (px, py, pinned, px_lo, px_hi, py_lo, py_hi) = ARRAY(
    FROM NEW_EVENTS(taps) |> WHERE pin |> ORDER BY seq |> SELECT STRUCT(cx, cy, lx, ux, ly, uy)
  ).ARRAY_REDUCE(
    STRUCT(px, py, pin AND pinned AS locked, px_lo, px_hi, py_lo, py_hi),
    (s, e) -> STRUCT(e.cx, e.cy, NOT s.locked, e.lx, e.ux, e.ly, e.uy)
  );

  -- Track hover while pinned, so unpinning reveals the current pointer.
  CREATE EVENT STREAM moves AS (
    FROM avenger.events
    |> WHERE type IN ('cursor_moved', 'cursor_left', 'reload')
    |> EXTEND type = 'cursor_moved' AND inverted.probe.x IS NOT NULL AND inverted.probe.y IS NOT NULL AS inside
    |> SELECT IF(inside, inverted.probe.x, NULL) AS hx, IF(inside, inverted.probe.y, NULL) AS hy,
      domain.probe.x[SAFE_OFFSET(0)] AS lx, domain.probe.x[SAFE_OFFSET(1)] AS ux,
      domain.probe.y[SAFE_OFFSET(0)] AS ly, domain.probe.y[SAFE_OFFSET(1)] AS uy
  );
  SET hover_point = IFNULL((
    FROM NEW_EVENTS(moves) |> ORDER BY seq DESC |> LIMIT 1
    |> SELECT AS STRUCT hx, hy, lx, ux, ly, uy
  ), hover_point);
  SET (x, y, x_lo, x_hi, y_lo, y_hi) = STRUCT(
    IF(pinned, px, hover_point.hx), IF(pinned, py, hover_point.hy),
    IF(pinned, COALESCE(px_lo, hover_point.lx), hover_point.lx),
    IF(pinned, COALESCE(px_hi, hover_point.ux), hover_point.ux),
    IF(pinned, COALESCE(py_lo, hover_point.ly), hover_point.ly),
    IF(pinned, COALESCE(py_hi, hover_point.uy), hover_point.uy)
  );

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
    |> WHERE x IS NOT NULL AND axes IN ('xy', 'x')
    |> AGGREGATE mark_rule(
      x => x,
      stroke => value(IF(pinned, pinned_stroke, stroke)),
      stroke_width => value(stroke_width),
      stroke_dasharray => value(IF(pinned, '', stroke_dasharray)),
      interactive => FALSE,
      id => 'vline',
    ) AS vline
  ) CROSS JOIN (
    FROM one_row
    |> WHERE y IS NOT NULL AND axes IN ('xy', 'y')
    |> AGGREGATE mark_rule(
      y => y,
      stroke => value(IF(pinned, pinned_stroke, stroke)),
      stroke_width => value(stroke_width),
      stroke_dasharray => value(IF(pinned, '', stroke_dasharray)),
      interactive => FALSE,
      id => 'hline',
    ) AS hline
  ) CROSS JOIN (
    FROM one_row
    |> WHERE x IS NOT NULL AND y IS NOT NULL AND axes = 'xy' AND NOT pinned
    |> AGGREGATE mark_symbol(
      x => x,
      y => y,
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
    |> WHERE x IS NOT NULL AND y IS NOT NULL AND axes = 'xy' AND pinned
    |> AGGREGATE mark_symbol(
      x => x,
      y => y,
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
    |> WHERE readout AND x IS NOT NULL AND axes IN ('xy', 'x')
      AND NOT (CASE WHEN x_hi != x_lo THEN (x - x_lo) / (x_hi - x_lo) > 0.85 ELSE FALSE END)
    |> SELECT
      x + IF(IFNULL(x_hi != x_lo, FALSE), (x_hi - x_lo) * 0.012, 0.0) AS lx,
      FORMAT(format, x) AS label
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
    |> WHERE readout AND x IS NOT NULL AND axes IN ('xy', 'x')
      AND (CASE WHEN x_hi != x_lo THEN (x - x_lo) / (x_hi - x_lo) > 0.85 ELSE FALSE END)
    |> SELECT
      x - (x_hi - x_lo) * 0.012 AS lx,
      FORMAT(format, x) AS label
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
    |> WHERE readout AND y IS NOT NULL AND axes IN ('xy', 'y')
      AND NOT (CASE WHEN y_hi != y_lo THEN (y - y_lo) / (y_hi - y_lo) > 0.90 ELSE FALSE END)
    |> SELECT
      y + IF(IFNULL(y_hi != y_lo, FALSE), (y_hi - y_lo) * 0.015, 0.0) AS ly,
      FORMAT(format, y) AS label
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
    |> WHERE readout AND y IS NOT NULL AND axes IN ('xy', 'y')
      AND (CASE WHEN y_hi != y_lo THEN (y - y_lo) / (y_hi - y_lo) > 0.90 ELSE FALSE END)
    |> SELECT
      y - (y_hi - y_lo) * 0.015 AS ly,
      FORMAT(format, y) AS label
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
