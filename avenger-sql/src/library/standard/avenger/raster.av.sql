MODULE avenger.raster OPTIONS (description = 'Types and interactive Datashader mark for 1D and 2D pixel rasters produced by rasterize().');

IMPORT MODULE avenger.tools.navigate;

CREATE PUBLIC TYPE RasterScale AS STRUCT<
  type     STRING,
  base     FLOAT64,
  exponent FLOAT64,
  constant FLOAT64
>;

CREATE PUBLIC TYPE Raster1D<T = FLOAT64, X = FLOAT64> AS STRUCT<
  width    INT64,
  x_domain ARRAY<X>,
  x_scale  RasterScale,
  values   ARRAY<T>
>;

CREATE PUBLIC TYPE Raster2D<T = FLOAT64, X = FLOAT64, Y = FLOAT64> AS STRUCT<
  width    INT64,
  height   INT64,
  x_domain ARRAY<X>,
  x_scale  RasterScale,
  y_domain ARRAY<Y>,
  y_scale  RasterScale,
  values   ARRAY<T>
>;

CREATE PRIVATE FUNCTION _parse_domain<T: FLOAT64 | DATETIME | TIMESTAMP>(
  d ARRAY<STRING>,
  witness T
) AS (
  IF(
    d IS NULL,
    CAST(NULL AS ARRAY<T>),
    [CAST(d[OFFSET(0)] AS T), CAST(d[OFFSET(1)] AS T)]
  )
);

CREATE PUBLIC MARK mark_datashade<
  X: FLOAT64 | DATETIME | TIMESTAMP,
  Y: FLOAT64 | DATETIME | TIMESTAMP,
  F
>(
  x X
    OPTIONS (description = 'Horizontal data coordinate of each row. Supports `x(col, scale => ..., axis => ...)` channel options.'),
  y Y
    OPTIONS (description = 'Vertical data coordinate of each row. Supports `y(col, scale => ..., axis => ...)` channel options.'),
  fill AGGREGATE<F> DEFAULT COUNT(*)
    OPTIONS (excludes = ['color'], description = 'Per-pixel aggregate for continuous shading (defaults to `COUNT(*)` when `color` is omitted). Supports `fill(agg, scale => ..., legend => ...)` channel options.'),
  color ANY TYPE DEFAULT NULL
    OPTIONS (excludes = ['fill'], description = 'Categorical column; rows are grouped by `color` and blended per pixel in Oklab. Supports `color(col, scale => ..., legend => ...)` channel options.'),
  opacity AGGREGATE<ANY TYPE> DEFAULT NULL
    OPTIONS (description = 'Per-pixel density aggregate for value-by-alpha shading or weighted categorical shading (defaults to `COUNT(*)` when `color` is set). Supports `opacity(agg, scale => ...)` channel options.'),
  zero_transparent BOOL DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Whether zero-valued cells render transparent. Defaults to `TRUE` when `opacity` is omitted, `FALSE` when `opacity` is set.'),
  image_rendering STRING DEFAULT 'pixelated' NOT AGGREGATE
    OPTIONS (description = "Canvas resampling mode: `'pixelated'`, `'smooth'`, or `'auto'`.", values = ['auto', 'smooth', 'pixelated']),
  resolution FLOAT64 DEFAULT 1.0 NOT AGGREGATE
    OPTIONS (description = 'Pixel density multiplier relative to CSS plot pixels (`plot_area * resolution`).'),
  max_width INT64 DEFAULT 2048 NOT AGGREGATE
    OPTIONS (description = 'Maximum raster grid width in pixels.'),
  max_height INT64 DEFAULT 2048 NOT AGGREGATE
    OPTIONS (description = 'Maximum raster grid height in pixels.'),
  navigate BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Enable interactive pan, zoom, and double-click reset.'),
  scatter_threshold INT64 DEFAULT 10000 NOT AGGREGATE
    OPTIONS (description = 'Switch to an interactive `mark_symbol` scatterplot when the number of points in the active region drops to or below this threshold (`<= 0` disables switching).')
)
OPTIONS (
  description = 'Interactive Datashader mark that bins rows on a viewport-reactive pixel grid and updates automatically on pan, zoom, and resize.'
)
BEGIN
  DECLARE plot_w FLOAT64 DEFAULT 600.0;
  DECLARE plot_h FLOAT64 DEFAULT 400.0;
  DECLARE vp_x ARRAY<STRING>;
  DECLARE vp_y ARRAY<STRING>;
  DECLARE full_x ARRAY<STRING>;
  DECLARE full_y ARRAY<STRING>;
  DECLARE x_dom ARRAY<STRING>;
  DECLARE y_dom ARRAY<STRING>;
  DECLARE raw_w INT64;
  DECLARE raw_h INT64;
  DECLARE snap_steps STRUCT<dx FLOAT64, dy FLOAT64>;
  DECLARE snap_dx FLOAT64;
  DECLARE snap_dy FLOAT64;
  DECLARE prev_res FLOAT64;
  DECLARE snapped_x STRUCT<dom ARRAY<STRING>, bins INT64>;
  DECLARE snapped_y STRUCT<dom ARRAY<STRING>, bins INT64>;
  DECLARE grid_w INT64;
  DECLARE grid_h INT64;
  DECLARE zt BOOL;
  DECLARE scatter_limit INT64;
  DECLARE probe_limit INT64;
  DECLARE probe_count INT64;
  DECLARE in_scatter BOOL DEFAULT FALSE;

  SET plot_w = IFNULL((
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'viewport' AND size.raster.plot_area.width IS NOT NULL
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT size.raster.plot_area.width
  ), avenger.previous.plot_w);

  SET plot_h = IFNULL((
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'viewport' AND size.raster.plot_area.height IS NOT NULL
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT size.raster.plot_area.height
  ), avenger.previous.plot_h);

  SET vp_x = IFNULL((
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'viewport' AND size.raster.plot_area.width IS NOT NULL
      AND ARRAY_LENGTH(domain.raster.x) >= 2
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT [
         CAST(LEAST(domain.raster.x[OFFSET(0)], domain.raster.x[OFFSET(1)]) AS STRING),
         CAST(GREATEST(domain.raster.x[OFFSET(0)], domain.raster.x[OFFSET(1)]) AS STRING)
       ]
  ), avenger.previous.vp_x);

  SET vp_y = IFNULL((
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'viewport' AND size.raster.plot_area.width IS NOT NULL
      AND ARRAY_LENGTH(domain.raster.y) >= 2
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT [
         CAST(LEAST(domain.raster.y[OFFSET(0)], domain.raster.y[OFFSET(1)]) AS STRING),
         CAST(GREATEST(domain.raster.y[OFFSET(0)], domain.raster.y[OFFSET(1)]) AS STRING)
       ]
  ), avenger.previous.vp_y);

  SET full_x = (
    FROM GROUP ROWS
    |> AGGREGATE IF(MIN(x) IS NULL, NULL, [CAST(MIN(x) AS STRING), CAST(MAX(x) AS STRING)])
  );

  SET full_y = (
    FROM GROUP ROWS
    |> AGGREGATE IF(MIN(y) IS NULL, NULL, [CAST(MIN(y) AS STRING), CAST(MAX(y) AS STRING)])
  );

  SET raw_w = GREATEST(1, LEAST(max_width, CAST(CEIL(plot_w * COALESCE(resolution, 1.0)) AS INT64)));
  SET raw_h = GREATEST(1, LEAST(max_height, CAST(CEIL(plot_h * COALESCE(resolution, 1.0)) AS INT64)));
  SET snap_steps = (
    FROM one_row
    |> EXTEND
         COALESCE(resolution, 1.0) AS res,
         avenger.previous.prev_res AS prev_r,
         avenger.previous.snap_dx AS prev_dx,
         avenger.previous.snap_dy AS prev_dy,
         IF(vp_x IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_x[OFFSET(0)] AS FLOAT64)) AS vx0,
         IF(vp_x IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_x[OFFSET(1)] AS FLOAT64)) AS vx1,
         IF(vp_y IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_y[OFFSET(0)] AS FLOAT64)) AS vy0,
         IF(vp_y IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_y[OFFSET(1)] AS FLOAT64)) AS vy1,
         plot_w * COALESCE(resolution, 1.0) AS target_w,
         plot_h * COALESCE(resolution, 1.0) AS target_h
    |> EXTEND vx1 - vx0 AS span_x, vy1 - vy0 AS span_y
    |> EXTEND
         span_x / GREATEST(1.0, target_w) AS raw_x,
         span_y / GREATEST(1.0, target_h) AS raw_y,
         span_x / CAST(GREATEST(1, max_width - 2) AS FLOAT64) AS min_x,
         span_y / CAST(GREATEST(1, max_height - 2) AS FLOAT64) AS min_y
    |> EXTEND
         GREATEST(raw_x, min_x) AS base_x,
         GREATEST(raw_y, min_y) AS base_y,
         IF(res = prev_r AND prev_dx > 0.0, prev_dx, CAST(NULL AS FLOAT64)) AS valid_px,
         IF(res = prev_r AND prev_dy > 0.0, prev_dy, CAST(NULL AS FLOAT64)) AS valid_py
    |> EXTEND
         span_x > 0.0 AND base_x > 0.0 AS ok_x,
         span_y > 0.0 AND base_y > 0.0 AS ok_y,
         IF(valid_px IS NOT NULL AND span_x > 0.0 AND base_x > 0.0, LN(base_x / valid_px) / LN(2.0), CAST(NULL AS FLOAT64)) AS err_x,
         IF(valid_py IS NOT NULL AND span_y > 0.0 AND base_y > 0.0, LN(base_y / valid_py) / LN(2.0), CAST(NULL AS FLOAT64)) AS err_y
    |> EXTEND
         0.5 * (err_x + err_y) AS avg_err,
         valid_px IS NOT NULL AND valid_py IS NOT NULL AND ABS(err_y - err_x) <= 0.015 AS aspect_ok,
         IF(
           valid_px IS NOT NULL AND valid_py IS NOT NULL AND ok_x AND ok_y,
           GREATEST(CEIL(LN(min_x / valid_px) / LN(2.0)), CEIL(LN(min_y / valid_py) / LN(2.0))),
           CAST(NULL AS FLOAT64)
         ) AS min_dk
    |> EXTEND
         aspect_ok AND valid_px >= min_x AND valid_py >= min_y AND ABS(avg_err) <= 0.55 AS keep_both,
         IF(aspect_ok, GREATEST(min_dk, ROUND(avg_err)), CAST(NULL AS FLOAT64)) AS delta_k
    |> SELECT CASE
         WHEN ok_x AND ok_y THEN CASE
           WHEN keep_both THEN STRUCT(valid_px AS dx, valid_py AS dy)
           WHEN aspect_ok THEN STRUCT(valid_px * POW(2.0, delta_k) AS dx, valid_py * POW(2.0, delta_k) AS dy)
           ELSE STRUCT(base_x AS dx, base_y AS dy)
         END
         WHEN ok_x OR ok_y THEN STRUCT(
           IF(ok_x, IF(valid_px IS NOT NULL AND valid_px >= min_x AND ABS(err_x) <= 0.55, valid_px, IF(valid_px IS NOT NULL, valid_px * POW(2.0, GREATEST(CEIL(LN(min_x / valid_px) / LN(2.0)), ROUND(err_x))), base_x)), CAST(NULL AS FLOAT64)) AS dx,
           IF(ok_y, IF(valid_py IS NOT NULL AND valid_py >= min_y AND ABS(err_y) <= 0.55, valid_py, IF(valid_py IS NOT NULL, valid_py * POW(2.0, GREATEST(CEIL(LN(min_y / valid_py) / LN(2.0)), ROUND(err_y))), base_y)), CAST(NULL AS FLOAT64)) AS dy
         )
         ELSE STRUCT(CAST(NULL AS FLOAT64) AS dx, CAST(NULL AS FLOAT64) AS dy)
       END
  );
  SET snap_dx = snap_steps.dx;
  SET snap_dy = snap_steps.dy;
  SET snapped_x = (
    FROM one_row
    |> EXTEND
         snap_dx AS step,
         avenger.previous.snap_dx AS prev_step,
         avenger.previous.x_dom AS prev_dom,
         avenger.previous.grid_w AS prev_bins,
         IF(vp_x IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_x[OFFSET(0)] AS FLOAT64)) AS v0,
         IF(vp_x IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_x[OFFSET(1)] AS FLOAT64)) AS v1,
         IF(full_x IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(full_x[OFFSET(0)] AS FLOAT64)) AS f0,
         IF(full_x IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(full_x[OFFSET(1)] AS FLOAT64)) AS f1,
         IF(avenger.previous.x_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(avenger.previous.x_dom[OFFSET(0)] AS FLOAT64)) AS p0,
         IF(avenger.previous.x_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(avenger.previous.x_dom[OFFSET(1)] AS FLOAT64)) AS p1
    |> EXTEND v1 - v0 AS span, GREATEST(v0, f0) AS vis_lo, LEAST(v1, f1) AS vis_hi, v0 > f0 OR v1 < f1 AS is_zoomed, COALESCE(navigate, TRUE) AS nav_on
    |> EXTEND
         IF(nav_on AND is_zoomed, 0.15 * span, 0.0) AS pad,
         IF(
           nav_on AND is_zoomed AND step > 0.0 AND span * 1.35 / step <= CAST(max_width - 2 AS FLOAT64),
           0.05 * span,
           0.0
         ) AS refill_margin
    |> EXTEND GREATEST(v0 - refill_margin, f0) AS need_lo, LEAST(v1 + refill_margin, f1) AS need_hi
    |> EXTEND
         ((step > 0.0 AND prev_step > 0.0 AND step = prev_step) OR COALESCE(avenger.previous.in_scatter, FALSE))
           AND prev_bins IS NOT NULL AND prev_bins >= 1 AND prev_bins <= max_width
           AND p0 IS NOT NULL AND p1 IS NOT NULL AND vis_lo < vis_hi
           AND p0 <= need_lo + COALESCE(step, 0.0) * 1e-6 AND p1 >= need_hi - COALESCE(step, 0.0) * 1e-6
           AND NOT (v0 > 0.0 AND f0 > 0.0 AND p0 <= 0.0)
           AND (is_zoomed OR (p0 >= v0 AND p1 <= v1)) AS can_reuse
    |> EXTEND
         IF(step > 0.0, FLOOR(GREATEST(v0 - pad, f0) / step) * step, CAST(NULL AS FLOAT64)) AS s0_pad,
         IF(step > 0.0, CEIL(LEAST(v1 + pad, f1) / step) * step, CAST(NULL AS FLOAT64)) AS s1_pad_raw,
         IF(step > 0.0, FLOOR(vis_lo / step) * step, CAST(NULL AS FLOAT64)) AS s0_tight,
         IF(step > 0.0, CEIL(vis_hi / step) * step, CAST(NULL AS FLOAT64)) AS s1_tight_raw
    |> EXTEND
         IF(s1_pad_raw <= s0_pad, s0_pad + step, s1_pad_raw) AS s1_pad,
         IF(s1_tight_raw <= s0_tight, s0_tight + step, s1_tight_raw) AS s1_tight
    |> EXTEND
         IF(step > 0.0, CAST(ROUND((s1_pad - s0_pad) / step) AS INT64), CAST(NULL AS INT64)) AS n_pad,
         IF(step > 0.0, CAST(ROUND((s1_tight - s0_tight) / step) AS INT64), CAST(NULL AS INT64)) AS n_tight
    |> EXTEND n_pad IS NOT NULL AND n_pad >= 1 AND n_pad <= max_width AS use_pad
    |> EXTEND
         IF(use_pad, s0_pad, s0_tight) AS s0,
         IF(use_pad, s1_pad, s1_tight) AS s1,
         IF(use_pad, n_pad, n_tight) AS n
    |> SELECT IF(
         can_reuse,
         STRUCT(prev_dom AS dom, prev_bins AS bins),
         IF(
           step > 0.0 AND vis_lo < vis_hi AND n IS NOT NULL AND n >= 1 AND n <= max_width
             AND NOT (v0 > 0.0 AND f0 > 0.0 AND s0 <= 0.0)
             AND (is_zoomed OR (s0 >= v0 AND s1 <= v1)),
           STRUCT([CAST(s0 AS STRING), CAST(s1 AS STRING)] AS dom, n AS bins),
           STRUCT(COALESCE(vp_x, full_x) AS dom, raw_w AS bins)
         )
       )
  );
  SET snapped_y = (
    FROM one_row
    |> EXTEND
         snap_dy AS step,
         avenger.previous.snap_dy AS prev_step,
         avenger.previous.y_dom AS prev_dom,
         avenger.previous.grid_h AS prev_bins,
         IF(vp_y IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_y[OFFSET(0)] AS FLOAT64)) AS v0,
         IF(vp_y IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp_y[OFFSET(1)] AS FLOAT64)) AS v1,
         IF(full_y IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(full_y[OFFSET(0)] AS FLOAT64)) AS f0,
         IF(full_y IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(full_y[OFFSET(1)] AS FLOAT64)) AS f1,
         IF(avenger.previous.y_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(avenger.previous.y_dom[OFFSET(0)] AS FLOAT64)) AS p0,
         IF(avenger.previous.y_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(avenger.previous.y_dom[OFFSET(1)] AS FLOAT64)) AS p1
    |> EXTEND v1 - v0 AS span, GREATEST(v0, f0) AS vis_lo, LEAST(v1, f1) AS vis_hi, v0 > f0 OR v1 < f1 AS is_zoomed, COALESCE(navigate, TRUE) AS nav_on
    |> EXTEND
         IF(nav_on AND is_zoomed, 0.15 * span, 0.0) AS pad,
         IF(
           nav_on AND is_zoomed AND step > 0.0 AND span * 1.35 / step <= CAST(max_height - 2 AS FLOAT64),
           0.05 * span,
           0.0
         ) AS refill_margin
    |> EXTEND GREATEST(v0 - refill_margin, f0) AS need_lo, LEAST(v1 + refill_margin, f1) AS need_hi
    |> EXTEND
         ((step > 0.0 AND prev_step > 0.0 AND step = prev_step) OR COALESCE(avenger.previous.in_scatter, FALSE))
           AND prev_bins IS NOT NULL AND prev_bins >= 1 AND prev_bins <= max_height
           AND p0 IS NOT NULL AND p1 IS NOT NULL AND vis_lo < vis_hi
           AND p0 <= need_lo + COALESCE(step, 0.0) * 1e-6 AND p1 >= need_hi - COALESCE(step, 0.0) * 1e-6
           AND NOT (v0 > 0.0 AND f0 > 0.0 AND p0 <= 0.0)
           AND (is_zoomed OR (p0 >= v0 AND p1 <= v1)) AS can_reuse
    |> EXTEND
         IF(step > 0.0, FLOOR(GREATEST(v0 - pad, f0) / step) * step, CAST(NULL AS FLOAT64)) AS s0_pad,
         IF(step > 0.0, CEIL(LEAST(v1 + pad, f1) / step) * step, CAST(NULL AS FLOAT64)) AS s1_pad_raw,
         IF(step > 0.0, FLOOR(vis_lo / step) * step, CAST(NULL AS FLOAT64)) AS s0_tight,
         IF(step > 0.0, CEIL(vis_hi / step) * step, CAST(NULL AS FLOAT64)) AS s1_tight_raw
    |> EXTEND
         IF(s1_pad_raw <= s0_pad, s0_pad + step, s1_pad_raw) AS s1_pad,
         IF(s1_tight_raw <= s0_tight, s0_tight + step, s1_tight_raw) AS s1_tight
    |> EXTEND
         IF(step > 0.0, CAST(ROUND((s1_pad - s0_pad) / step) AS INT64), CAST(NULL AS INT64)) AS n_pad,
         IF(step > 0.0, CAST(ROUND((s1_tight - s0_tight) / step) AS INT64), CAST(NULL AS INT64)) AS n_tight
    |> EXTEND n_pad IS NOT NULL AND n_pad >= 1 AND n_pad <= max_height AS use_pad
    |> EXTEND
         IF(use_pad, s0_pad, s0_tight) AS s0,
         IF(use_pad, s1_pad, s1_tight) AS s1,
         IF(use_pad, n_pad, n_tight) AS n
    |> SELECT IF(
         can_reuse,
         STRUCT(prev_dom AS dom, prev_bins AS bins),
         IF(
           step > 0.0 AND vis_lo < vis_hi AND n IS NOT NULL AND n >= 1 AND n <= max_height
             AND NOT (v0 > 0.0 AND f0 > 0.0 AND s0 <= 0.0)
             AND (is_zoomed OR (s0 >= v0 AND s1 <= v1)),
           STRUCT([CAST(s0 AS STRING), CAST(s1 AS STRING)] AS dom, n AS bins),
           STRUCT(COALESCE(vp_y, full_y) AS dom, raw_h AS bins)
         )
       )
  );
  SET prev_res = COALESCE(resolution, 1.0);
  SET x_dom = snapped_x.dom;
  SET y_dom = snapped_y.dom;
  SET grid_w = snapped_x.bins;
  SET grid_h = snapped_y.bins;
  SET zt = COALESCE(zero_transparent, opacity IS NULL);
  SET scatter_limit = IF(
    COALESCE(scatter_threshold, 10000) > 0 AND full_x IS NOT NULL AND full_y IS NOT NULL,
    IF(
      COALESCE(avenger.previous.in_scatter, FALSE),
      CAST(ROUND(COALESCE(scatter_threshold, 10000) * 1.2) AS INT64),
      COALESCE(scatter_threshold, 10000)
    ),
    0
  );
  SET probe_limit = scatter_limit + 1;
  SET probe_count = (
    FROM GROUP ROWS
    |> CASE
         WHEN scatter_limit > 0 THEN (
           |> WHERE
                x >= _parse_domain(x_dom, x)[OFFSET(0)]
                AND x <= _parse_domain(x_dom, x)[OFFSET(1)]
                AND y >= _parse_domain(y_dom, y)[OFFSET(0)]
                AND y <= _parse_domain(y_dom, y)[OFFSET(1)]
           |> LIMIT probe_limit
           |> AGGREGATE COUNT(*)
         )
         ELSE (
           |> LIMIT 0
           |> AGGREGATE COUNT(*)
         )
       END
  );
  SET in_scatter = scatter_limit > 0 AND probe_count IS NOT NULL AND probe_count <= scatter_limit;

  FROM one_row
  |> IF color IS NOT NULL THEN (
       |> CASE
            WHEN in_scatter THEN (
              |> IF navigate THEN (
                   |> SELECT (
                        FROM (
                          FROM GROUP ROWS
                          |> WHERE
                               x >= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(0)]
                               AND x <= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(1)]
                               AND y >= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(0)]
                               AND y <= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(1)]
                          |> LIMIT probe_limit
                          |> AGGREGATE mark_symbol(
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               color => color,
                               size => value(20),
                               opacity => value(0.75)
                             ) AS pts
                        ) CROSS JOIN (
                          FROM GROUP ROWS
                          |> AGGREGATE
                               MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                             GROUP BY color
                          |> WHERE x0 IS NOT NULL
                          |> AGGREGATE mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               color => color,
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ) AS anchor
                        )
                        |> SELECT layer(pts, anchor, tools => [navigate()])
                      ) AS chart
                 ) ELSE (
                   |> SELECT (
                        FROM (
                          FROM GROUP ROWS
                          |> WHERE
                               x >= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(0)]
                               AND x <= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(1)]
                               AND y >= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(0)]
                               AND y <= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(1)]
                          |> LIMIT probe_limit
                          |> AGGREGATE mark_symbol(
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               color => color,
                               size => value(20),
                               opacity => value(0.75)
                             ) AS pts
                        ) CROSS JOIN (
                          FROM GROUP ROWS
                          |> AGGREGATE
                               MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                             GROUP BY color
                          |> WHERE x0 IS NOT NULL
                          |> AGGREGATE mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               color => color,
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ) AS anchor
                        )
                        |> SELECT layer(pts, anchor)
                      ) AS chart
                 )
            )
            ELSE (
              |> SELECT (
                   FROM GROUP ROWS
                   |> IF opacity IS NOT NULL THEN (
                        |> AGGREGATE
                             rasterize(
                               opacity,
                               x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
                               y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
                             ) AS r,
                             MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                           GROUP BY color
                      ) ELSE (
                        |> AGGREGATE
                             rasterize(
                               COUNT(*),
                               x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
                               y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
                             ) AS r,
                             MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                           GROUP BY color
                      )
                   |> WHERE x0 IS NOT NULL
                   |> EXTEND r.x_domain AS x, r.y_domain AS y
                   |> IF navigate THEN (
                        |> AGGREGATE layer(
                             mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               fill => value('transparent'),
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ),
                             mark_raster(
                               r,
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               color => color,
                               opacity => opacity(r, scale => scale(type => 'symlog')),
                               image_rendering => image_rendering
                             ),
                             tools => [navigate()]
                           )
                      ) ELSE (
                        |> AGGREGATE layer(
                             mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               fill => value('transparent'),
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ),
                             mark_raster(
                               r,
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               color => color,
                               opacity => opacity(r, scale => scale(type => 'symlog')),
                               image_rendering => image_rendering
                             )
                           )
                      )
                 ) AS chart
            )
          END
     ) ELSEIF opacity IS NOT NULL THEN (
       |> SELECT (
            FROM GROUP ROWS
            |> AGGREGATE
                 rasterize(
                   fill,
                   x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
                   y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
                 ) AS r,
                 rasterize(
                   opacity,
                   x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
                   y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
                 ) AS op,
                 MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
            |> WHERE x0 IS NOT NULL
            |> EXTEND r.x_domain AS x, r.y_domain AS y
            |> IF F IS STRING OR F IS BOOL THEN (
                 |> IF navigate THEN (
                      |> AGGREGATE layer(
                           mark_rect(
                             x => x(x0, title => '', scale => scale(zero => FALSE)),
                             x2 => x1,
                             y => y(y0, title => '', scale => scale(zero => FALSE)),
                             y2 => y1,
                             fill => value('transparent'),
                             opacity => value(0),
                             interactive => FALSE,
                             id => 'raster'
                           ),
                           mark_raster(
                             r,
                             x => x(x, scale => scale(zero => FALSE)),
                             y => y(y, scale => scale(zero => FALSE)),
                             fill => r,
                             opacity => opacity(op, scale => scale(type => 'symlog')),
                             zero_transparent => zt,
                             image_rendering => image_rendering
                           ),
                           tools => [navigate()]
                         )
                    ) ELSE (
                      |> AGGREGATE layer(
                           mark_rect(
                             x => x(x0, title => '', scale => scale(zero => FALSE)),
                             x2 => x1,
                             y => y(y0, title => '', scale => scale(zero => FALSE)),
                             y2 => y1,
                             fill => value('transparent'),
                             opacity => value(0),
                             interactive => FALSE,
                             id => 'raster'
                           ),
                           mark_raster(
                             r,
                             x => x(x, scale => scale(zero => FALSE)),
                             y => y(y, scale => scale(zero => FALSE)),
                             fill => r,
                             opacity => opacity(op, scale => scale(type => 'symlog')),
                             zero_transparent => zt,
                             image_rendering => image_rendering
                           )
                         )
                    )
               ) ELSE (
                 |> IF navigate THEN (
                      |> AGGREGATE layer(
                           mark_rect(
                             x => x(x0, title => '', scale => scale(zero => FALSE)),
                             x2 => x1,
                             y => y(y0, title => '', scale => scale(zero => FALSE)),
                             y2 => y1,
                             fill => value('transparent'),
                             opacity => value(0),
                             interactive => FALSE,
                             id => 'raster'
                           ),
                           mark_raster(
                             r,
                             x => x(x, scale => scale(zero => FALSE)),
                             y => y(y, scale => scale(zero => FALSE)),
                             fill => fill(r, scale => scale(type => 'symlog')),
                             opacity => opacity(op, scale => scale(type => 'symlog')),
                             zero_transparent => zt,
                             image_rendering => image_rendering
                           ),
                           tools => [navigate()]
                         )
                    ) ELSE (
                      |> AGGREGATE layer(
                           mark_rect(
                             x => x(x0, title => '', scale => scale(zero => FALSE)),
                             x2 => x1,
                             y => y(y0, title => '', scale => scale(zero => FALSE)),
                             y2 => y1,
                             fill => value('transparent'),
                             opacity => value(0),
                             interactive => FALSE,
                             id => 'raster'
                           ),
                           mark_raster(
                             r,
                             x => x(x, scale => scale(zero => FALSE)),
                             y => y(y, scale => scale(zero => FALSE)),
                             fill => fill(r, scale => scale(type => 'symlog')),
                             opacity => opacity(op, scale => scale(type => 'symlog')),
                             zero_transparent => zt,
                             image_rendering => image_rendering
                           )
                         )
                    )
               )
          ) AS chart
     ) ELSEIF F IS STRING OR F IS BOOL THEN (
       |> SELECT (
            FROM GROUP ROWS
            |> AGGREGATE
                 rasterize(
                   fill,
                   x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
                   y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
                 ) AS r,
                 MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
            |> WHERE x0 IS NOT NULL
            |> EXTEND r.x_domain AS x, r.y_domain AS y
            |> IF navigate THEN (
                 |> AGGREGATE layer(
                      mark_rect(
                        x => x(x0, title => '', scale => scale(zero => FALSE)),
                        x2 => x1,
                        y => y(y0, title => '', scale => scale(zero => FALSE)),
                        y2 => y1,
                        fill => value('transparent'),
                        opacity => value(0),
                        interactive => FALSE,
                        id => 'raster'
                      ),
                      mark_raster(
                        r,
                        x => x(x, scale => scale(zero => FALSE)),
                        y => y(y, scale => scale(zero => FALSE)),
                        fill => r,
                        zero_transparent => zt,
                        image_rendering => image_rendering
                      ),
                      tools => [navigate()]
                    )
               ) ELSE (
                 |> AGGREGATE layer(
                      mark_rect(
                        x => x(x0, title => '', scale => scale(zero => FALSE)),
                        x2 => x1,
                        y => y(y0, title => '', scale => scale(zero => FALSE)),
                        y2 => y1,
                        fill => value('transparent'),
                        opacity => value(0),
                        interactive => FALSE,
                        id => 'raster'
                      ),
                      mark_raster(
                        r,
                        x => x(x, scale => scale(zero => FALSE)),
                        y => y(y, scale => scale(zero => FALSE)),
                        fill => r,
                        zero_transparent => zt,
                        image_rendering => image_rendering
                      )
                    )
               )
          ) AS chart
     ) ELSE (
       |> CASE
            WHEN in_scatter THEN (
              |> IF navigate THEN (
                   |> SELECT (
                        FROM (
                          FROM GROUP ROWS
                          |> LIMIT 1
                          |> AGGREGATE fill AS _fill_ref
                          |> EXTEND
                               _parse_domain(full_x, CAST(NULL AS X))[OFFSET(0)] AS x0,
                               _parse_domain(full_x, CAST(NULL AS X))[OFFSET(1)] AS x1,
                               _parse_domain(full_y, CAST(NULL AS Y))[OFFSET(0)] AS y0,
                               _parse_domain(full_y, CAST(NULL AS Y))[OFFSET(1)] AS y1
                          |> WHERE x0 IS NOT NULL
                          |> AGGREGATE mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               fill => fill(CAST(_fill_ref AS FLOAT64), scale => scale(type => 'linear', domain => [1.0, 2.0]), legend => FALSE),
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ) AS anchor
                        ) CROSS JOIN (
                          FROM GROUP ROWS
                          |> WHERE
                               x >= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(0)]
                               AND x <= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(1)]
                               AND y >= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(0)]
                               AND y <= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(1)]
                          |> LIMIT probe_limit
                          |> AGGREGATE mark_symbol(
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               fill => fill(datum(1.0), scale => scale(type => 'linear', domain => [1.0, 2.0]), legend => FALSE),
                               size => value(20),
                               opacity => value(0.75)
                             ) AS pts
                        )
                        |> SELECT layer(anchor, pts, tools => [navigate()])
                      ) AS chart
                 ) ELSE (
                   |> SELECT (
                        FROM (
                          FROM GROUP ROWS
                          |> LIMIT 1
                          |> AGGREGATE fill AS _fill_ref
                          |> EXTEND
                               _parse_domain(full_x, CAST(NULL AS X))[OFFSET(0)] AS x0,
                               _parse_domain(full_x, CAST(NULL AS X))[OFFSET(1)] AS x1,
                               _parse_domain(full_y, CAST(NULL AS Y))[OFFSET(0)] AS y0,
                               _parse_domain(full_y, CAST(NULL AS Y))[OFFSET(1)] AS y1
                          |> WHERE x0 IS NOT NULL
                          |> AGGREGATE mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               fill => fill(CAST(_fill_ref AS FLOAT64), scale => scale(type => 'linear', domain => [1.0, 2.0]), legend => FALSE),
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ) AS anchor
                        ) CROSS JOIN (
                          FROM GROUP ROWS
                          |> WHERE
                               x >= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(0)]
                               AND x <= _parse_domain(x_dom, CAST(NULL AS X))[OFFSET(1)]
                               AND y >= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(0)]
                               AND y <= _parse_domain(y_dom, CAST(NULL AS Y))[OFFSET(1)]
                          |> LIMIT probe_limit
                          |> AGGREGATE mark_symbol(
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               fill => fill(datum(1.0), scale => scale(type => 'linear', domain => [1.0, 2.0]), legend => FALSE),
                               size => value(20),
                               opacity => value(0.75)
                             ) AS pts
                        )
                        |> SELECT layer(anchor, pts)
                      ) AS chart
                 )
            )
            ELSE (
              |> SELECT (
                   FROM GROUP ROWS
                   |> AGGREGATE
                        rasterize(
                          fill,
                          x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
                          y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
                        ) AS r,
                        MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                   |> WHERE x0 IS NOT NULL
                   |> EXTEND r.x_domain AS x, r.y_domain AS y
                   |> IF navigate THEN (
                        |> AGGREGATE layer(
                             mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               fill => value('transparent'),
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ),
                             mark_raster(
                               r,
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               fill => fill(r, scale => scale(type => 'symlog')),
                               zero_transparent => zt,
                               image_rendering => image_rendering
                             ),
                             tools => [navigate()]
                           )
                      ) ELSE (
                        |> AGGREGATE layer(
                             mark_rect(
                               x => x(x0, title => '', scale => scale(zero => FALSE)),
                               x2 => x1,
                               y => y(y0, title => '', scale => scale(zero => FALSE)),
                               y2 => y1,
                               fill => value('transparent'),
                               opacity => value(0),
                               interactive => FALSE,
                               id => 'raster'
                             ),
                             mark_raster(
                               r,
                               x => x(x, scale => scale(zero => FALSE)),
                               y => y(y, scale => scale(zero => FALSE)),
                               fill => fill(r, scale => scale(type => 'symlog')),
                               zero_transparent => zt,
                               image_rendering => image_rendering
                             )
                           )
                      )
                 ) AS chart
            )
          END
     );
END;
