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

  -- Left clicks on the plot toggle pinning on and off.
  SET (px, py, pinned, px_lo, px_hi, py_lo, py_hi) = (
    FROM one_row
    |> LEFT JOIN (
      FROM avenger.events
      |> WHERE pin AND type = 'click' AND button = 'left'
        AND inverted.probe.x IS NOT NULL AND inverted.probe.y IS NOT NULL
      |> MATCH_RECOGNIZE(
        ORDER BY seq
        MEASURES
          MIN(seq) AS began,
          LAST(tap.inverted.probe.x) AS px,
          LAST(tap.inverted.probe.y) AS py,
          MOD(COUNT(tap.seq), 2) = 1 AS is_pinned,
          LAST(tap.domain.probe.x[SAFE_OFFSET(0)]) AS px_lo,
          LAST(tap.domain.probe.x[SAFE_OFFSET(1)]) AS px_hi,
          LAST(tap.domain.probe.y[SAFE_OFFSET(0)]) AS py_lo,
          LAST(tap.domain.probe.y[SAFE_OFFSET(1)]) AS py_hi
        PATTERN (tap+)
        DEFINE
          tap AS TRUE
      )
      |> ORDER BY began DESC
      |> LIMIT 1
      |> WHERE is_pinned
      |> SELECT px, py, is_pinned, px_lo, px_hi, py_lo, py_hi
    ) AS p ON TRUE
    |> SELECT AS STRUCT
      px,
      py,
      IFNULL(is_pinned, FALSE),
      px_lo,
      px_hi,
      py_lo,
      py_hi
  );

  -- The latest pointer move over the plot, cleared when the pointer leaves.
  SET (x, y, x_lo, x_hi, y_lo, y_hi) = (
    FROM one_row
    |> LEFT JOIN (
      FROM avenger.events
      |> WHERE type IN ('cursor_moved', 'cursor_left')
      |> ORDER BY seq DESC
      |> LIMIT 1
      |> WHERE type = 'cursor_moved'
        AND inverted.probe.x IS NOT NULL AND inverted.probe.y IS NOT NULL
      |> SELECT
        inverted.probe.x AS hx,
        inverted.probe.y AS hy,
        domain.probe.x[SAFE_OFFSET(0)] AS hx_lo,
        domain.probe.x[SAFE_OFFSET(1)] AS hx_hi,
        domain.probe.y[SAFE_OFFSET(0)] AS hy_lo,
        domain.probe.y[SAFE_OFFSET(1)] AS hy_hi
    ) AS h ON TRUE
    |> SELECT AS STRUCT
      IF(pinned, px, hx),
      IF(pinned, py, hy),
      IF(pinned, COALESCE(px_lo, hx_lo), hx_lo),
      IF(pinned, COALESCE(px_hi, hx_hi), hx_hi),
      IF(pinned, COALESCE(py_lo, hy_lo), hy_lo),
      IF(pinned, COALESCE(py_hi, hy_hi), hy_hi)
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
