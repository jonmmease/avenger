MODULE avenger.raster OPTIONS (description = 'Types and interactive Datashader mark for 1D and 2D pixel rasters produced by rasterize().');

IMPORT MODULE avenger.distribution.SymbolShape;

CREATE PUBLIC TYPE RasterScale AS STRUCT<
  type     STRING,
  base     FLOAT64,
  exponent FLOAT64,
  constant FLOAT64
>;

CREATE PUBLIC TYPE DatashadeScatter AS STRUCT<
  size         FLOAT64 DEFAULT NULL OPTIONS (description = 'Symbol area in square pixels.'),
  shape        SymbolShape DEFAULT NULL OPTIONS (description = 'Symbol shape name, such as `circle` or `square`.'),
  stroke       STRING DEFAULT NULL OPTIONS (description = 'CSS color string for the symbol stroke.'),
  stroke_width FLOAT64 DEFAULT NULL OPTIONS (description = 'Stroke width in pixels.'),
  filled       BOOL DEFAULT NULL OPTIONS (description = 'Whether the symbol interior is filled.'),
  opacity      FLOAT64 DEFAULT NULL OPTIONS (description = 'Multiplicative symbol opacity in `[0, 1]` when top-level `opacity` is omitted.')
> OPTIONS (description = 'Styling overrides for the zoomed-in `mark_symbol` scatter layer of `mark_datashade`. Omitted or `NULL` fields fall back to stylesheet defaults.');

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

CREATE PRIVATE FUNCTION _snap_axis(
  step FLOAT64,
  prev_step FLOAT64,
  prev_dom ARRAY<STRING>,
  prev_bins INT64,
  vp ARRAY<STRING>,
  full_dom ARRAY<STRING>,
  max_bins INT64,
  raw_bins INT64,
  prev_in_scatter BOOL
) RETURNS STRUCT<dom ARRAY<STRING>, bins INT64> AS (
  (
    FROM one_row
    |> EXTEND
         IF(vp IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp[OFFSET(0)] AS FLOAT64)) AS v0,
         IF(vp IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(vp[OFFSET(1)] AS FLOAT64)) AS v1,
         IF(full_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(full_dom[OFFSET(0)] AS FLOAT64)) AS f0,
         IF(full_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(full_dom[OFFSET(1)] AS FLOAT64)) AS f1,
         IF(prev_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(prev_dom[OFFSET(0)] AS FLOAT64)) AS p0,
         IF(prev_dom IS NULL, CAST(NULL AS FLOAT64), SAFE_CAST(prev_dom[OFFSET(1)] AS FLOAT64)) AS p1
    |> EXTEND v1 - v0 AS span, GREATEST(v0, f0) AS vis_lo, LEAST(v1, f1) AS vis_hi, v0 > f0 OR v1 < f1 AS is_zoomed
    |> EXTEND
         IF(is_zoomed, 0.15 * span, 0.0) AS pad,
         IF(
           is_zoomed AND step > 0.0 AND span * 1.35 / step <= CAST(max_bins - 2 AS FLOAT64),
           0.05 * span,
           0.0
         ) AS refill_margin
    |> EXTEND GREATEST(v0 - refill_margin, f0) AS need_lo, LEAST(v1 + refill_margin, f1) AS need_hi
    |> EXTEND
         ((step > 0.0 AND prev_step > 0.0 AND step = prev_step) OR COALESCE(prev_in_scatter, FALSE))
           AND prev_bins IS NOT NULL AND prev_bins >= 1 AND prev_bins <= max_bins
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
    |> EXTEND n_pad IS NOT NULL AND n_pad >= 1 AND n_pad <= max_bins AS use_pad
    |> EXTEND
         IF(use_pad, s0_pad, s0_tight) AS s0,
         IF(use_pad, s1_pad, s1_tight) AS s1,
         IF(use_pad, n_pad, n_tight) AS n
    |> SELECT IF(
         can_reuse,
         STRUCT(prev_dom AS dom, prev_bins AS bins),
         IF(
           step > 0.0 AND vis_lo < vis_hi AND n IS NOT NULL AND n >= 1 AND n <= max_bins
             AND NOT (v0 > 0.0 AND f0 > 0.0 AND s0 <= 0.0)
             AND (is_zoomed OR (s0 >= v0 AND s1 <= v1)),
           STRUCT([CAST(s0 AS STRING), CAST(s1 AS STRING)] AS dom, n AS bins),
           STRUCT(COALESCE(vp, full_dom) AS dom, raw_bins AS bins)
         )
       )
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
  fill MEASURE<F> DEFAULT COUNT(*)
    OPTIONS (excludes = ['color'], description = 'Per-pixel aggregate for continuous shading (defaults to `COUNT(*)` when `color` is omitted). Supports `fill(agg, scale => ..., legend => ...)` channel options.'),
  color ANY TYPE DEFAULT NULL
    OPTIONS (excludes = ['fill'], description = 'Categorical column; rows are grouped by `color` and blended per pixel in Oklab. Supports `color(col, scale => ..., legend => ...)` channel options.'),
  weight MEASURE<ANY TYPE> DEFAULT NULL
    OPTIONS (description = 'Per-pixel density aggregate for value-by-alpha shading or weighted categorical shading (defaults to `COUNT(*)` when `color` is set). Supports `weight(agg, scale => ...)` channel options.'),
  opacity FLOAT64 DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Multiplicative display opacity in `[0, 1]`, or a selection `CASE` / `IF` restyle (for example `CASE WHEN brush THEN value(1.0) ELSE value(0.2) END`) evaluated in memory without SQL re-queries. Defaults to `1.0` in raster mode and `0.75` in scatter mode.'),
  zero_transparent BOOL DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Whether zero-valued cells render transparent. Defaults to `TRUE` when `weight` is omitted, `FALSE` when `weight` is set.'),
  image_rendering 'auto' | 'smooth' | 'pixelated' DEFAULT 'pixelated' NOT AGGREGATE
    OPTIONS (description = "Canvas resampling mode: `'pixelated'`, `'smooth'`, or `'auto'`."),
  resolution FLOAT64 DEFAULT 1.0 NOT AGGREGATE
    OPTIONS (description = 'Pixel density multiplier relative to CSS plot pixels (`plot_area * resolution`).'),
  max_width INT64 DEFAULT 2048 NOT AGGREGATE
    OPTIONS (description = 'Maximum raster grid width in pixels.'),
  max_height INT64 DEFAULT 2048 NOT AGGREGATE
    OPTIONS (description = 'Maximum raster grid height in pixels.'),
  scatter_threshold INT64 DEFAULT 10000 NOT AGGREGATE
    OPTIONS (description = 'Switch to an interactive `mark_symbol` scatterplot when the number of points in the active region drops to or below this threshold (`<= 0` disables switching).'),
  scatter DatashadeScatter DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Styling overrides for the zoomed-in `mark_symbol` scatter layer (for example `{ size: 40 }`; omitted or `NULL` fields fall back to stylesheet defaults for `mark[roles~=datashade][role=scatter]`).'),
  detail COLUMNS DEFAULT []
    OPTIONS (description = 'Additional columns carried onto scatter points (for tooltips) when zoomed below `scatter_threshold`.'),
  tools TOOLS DEFAULT []
    OPTIONS (description = 'Plot and scatter-layer tools attached to this mark. Pass `navigate()` for interactive pan/zoom, `tooltip(...)` for hover tooltips when zoomed below `scatter_threshold`, or SQL `CREATE TOOL` overlays.')
)
OPTIONS (
  stylesheet = './raster/mark_datashade.css',
  description = 'Interactive Datashader mark that bins rows on a viewport-reactive pixel grid and updates automatically on pan, zoom, and resize.'
)
BEGIN
  DECLARE vp_state STRUCT<w FLOAT64, h FLOAT64, x ARRAY<STRING>, y ARRAY<STRING>>;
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
  DECLARE use_x_dom ARRAY<STRING>;
  DECLARE use_y_dom ARRAY<STRING>;
  DECLARE use_grid_w INT64;
  DECLARE use_grid_h INT64;
  DECLARE zt BOOL;
  DECLARE scatter_limit INT64;
  DECLARE probe_limit INT64;
  DECLARE probe_count INT64;
  DECLARE in_scatter BOOL DEFAULT FALSE;

  CREATE STREAM vp_raw AS (
    FROM avenger.events
    |> WHERE event.type = 'viewport' AND size.raster.plot_area.width IS NOT NULL
    |> EXTEND
         IF(
           ARRAY_LENGTH(domain.raster.x) >= 2,
           [
             CAST(LEAST(domain.raster.x[OFFSET(0)], domain.raster.x[OFFSET(1)]) AS STRING),
             CAST(GREATEST(domain.raster.x[OFFSET(0)], domain.raster.x[OFFSET(1)]) AS STRING)
           ],
           CAST(NULL AS ARRAY<STRING>)
         ) AS x_str,
         IF(
           ARRAY_LENGTH(domain.raster.y) >= 2,
           [
             CAST(LEAST(domain.raster.y[OFFSET(0)], domain.raster.y[OFFSET(1)]) AS STRING),
             CAST(GREATEST(domain.raster.y[OFFSET(0)], domain.raster.y[OFFSET(1)]) AS STRING)
           ],
           CAST(NULL AS ARRAY<STRING>)
         ) AS y_str
    |> SELECT
         size.raster.plot_area.width AS w,
         size.raster.plot_area.height AS h,
         x_str AS x,
         y_str AS y,
         IF(
           x_str IS NOT NULL,
           COALESCE(
             SAFE_CAST(x_str[OFFSET(1)] AS FLOAT64) - SAFE_CAST(x_str[OFFSET(0)] AS FLOAT64),
             CAST(
               UNIX_MICROS(SAFE_CAST(x_str[OFFSET(1)] AS TIMESTAMP))
                 - UNIX_MICROS(SAFE_CAST(x_str[OFFSET(0)] AS TIMESTAMP))
               AS FLOAT64
             )
           ),
           CAST(NULL AS FLOAT64)
         ) AS span_x,
         IF(
           y_str IS NOT NULL,
           COALESCE(
             SAFE_CAST(y_str[OFFSET(1)] AS FLOAT64) - SAFE_CAST(y_str[OFFSET(0)] AS FLOAT64),
             CAST(
               UNIX_MICROS(SAFE_CAST(y_str[OFFSET(1)] AS TIMESTAMP))
                 - UNIX_MICROS(SAFE_CAST(y_str[OFFSET(0)] AS TIMESTAMP))
               AS FLOAT64
             )
           ),
           CAST(NULL AS FLOAT64)
         ) AS span_y,
         event.settled AS settled
    |> MATCH_RECOGNIZE(
         MEASURES
           CLASSIFIER() = 'zoom' AS is_zoom
         ALL ROWS PER MATCH
         PATTERN (zoom | immediate)
         DEFINE
           zoom AS NOT COALESCE(settled, FALSE)
             AND (
               COALESCE(PREV(span_x) > 0.0 AND ABS(span_x - PREV(span_x)) > PREV(span_x) * 1e-4, FALSE)
               OR COALESCE(PREV(span_y) > 0.0 AND ABS(span_y - PREV(span_y)) > PREV(span_y) * 1e-4, FALSE)
             ),
           immediate AS COALESCE(settled, FALSE)
             OR (
               NOT COALESCE(PREV(span_x) > 0.0 AND ABS(span_x - PREV(span_x)) > PREV(span_x) * 1e-4, FALSE)
               AND NOT COALESCE(PREV(span_y) > 0.0 AND ABS(span_y - PREV(span_y)) > PREV(span_y) * 1e-4, FALSE)
             )
       )
  );
  SET vp_state = STREAM_REDUCE(
    STREAM_DEBOUNCE(
      vp_raw,
      200,
      max_wait => 200,
      flush => r -> NOT r.is_zoom
    ),
    avenger.previous.vp_state,
    (prev, r) -> STRUCT(
      COALESCE(r.w, prev.w) AS w,
      COALESCE(r.h, prev.h) AS h,
      COALESCE(r.x, prev.x) AS x,
      COALESCE(r.y, prev.y) AS y
    )
  );
  SET plot_w = COALESCE(vp_state.w, 600.0);
  SET plot_h = COALESCE(vp_state.h, 400.0);
  SET vp_x = vp_state.x;
  SET vp_y = vp_state.y;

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
         GREATEST(
           span_x / GREATEST(1.0, target_w),
           span_x / CAST(GREATEST(1, max_width - 2) AS FLOAT64)
         ) AS base_x,
         GREATEST(
           span_y / GREATEST(1.0, target_h),
           span_y / CAST(GREATEST(1, max_height - 2) AS FLOAT64)
         ) AS base_y,
         IF(res = prev_r AND prev_dx > 0.0, prev_dx, CAST(NULL AS FLOAT64)) AS valid_px,
         IF(res = prev_r AND prev_dy > 0.0, prev_dy, CAST(NULL AS FLOAT64)) AS valid_py
    |> SELECT STRUCT(
         IF(
           span_x > 0.0 AND base_x > 0.0,
           IF(
             valid_px IS NOT NULL
               AND ABS(base_x - valid_px) <= valid_px * 1e-4
               AND span_x / valid_px <= CAST(GREATEST(1, max_width - 2) AS FLOAT64),
             valid_px,
             base_x
           ),
           CAST(NULL AS FLOAT64)
         ) AS dx,
         IF(
           span_y > 0.0 AND base_y > 0.0,
           IF(
             valid_py IS NOT NULL
               AND ABS(base_y - valid_py) <= valid_py * 1e-4
               AND span_y / valid_py <= CAST(GREATEST(1, max_height - 2) AS FLOAT64),
             valid_py,
             base_y
           ),
           CAST(NULL AS FLOAT64)
         ) AS dy
       )
  );
  SET snap_dx = snap_steps.dx;
  SET snap_dy = snap_steps.dy;
  SET snapped_x = _snap_axis(
    snap_dx, avenger.previous.snap_dx, avenger.previous.x_dom, avenger.previous.grid_w,
    vp_x, full_x, max_width, raw_w, avenger.previous.in_scatter
  );
  SET snapped_y = _snap_axis(
    snap_dy, avenger.previous.snap_dy, avenger.previous.y_dom, avenger.previous.grid_h,
    vp_y, full_y, max_height, raw_h, avenger.previous.in_scatter
  );
  SET prev_res = COALESCE(resolution, 1.0);
  SET x_dom = snapped_x.dom;
  SET y_dom = snapped_y.dom;
  SET grid_w = snapped_x.bins;
  SET grid_h = snapped_y.bins;
  SET use_x_dom = COALESCE(x_dom, full_x);
  SET use_y_dom = COALESCE(y_dom, full_y);
  SET use_grid_w = COALESCE(grid_w, raw_w);
  SET use_grid_h = COALESCE(grid_h, raw_h);
  SET zt = COALESCE(zero_transparent, weight IS NULL);
  SET scatter_limit = IF(
    COALESCE(scatter_threshold, 10000) > 0
      AND full_x IS NOT NULL
      AND full_y IS NOT NULL
      AND weight IS NULL,
    IF(
      COALESCE(avenger.previous.in_scatter, FALSE),
      CAST(ROUND(COALESCE(scatter_threshold, 10000) * 1.2) AS INT64),
      COALESCE(scatter_threshold, 10000)
    ),
    0
  );
  SET probe_limit = COALESCE(scatter_limit, 0) + 1;
  SET probe_count = (
    FROM GROUP ROWS
    |> CASE
         WHEN scatter_limit > 0 THEN (
           |> WHERE
                x >= _parse_domain(use_x_dom, x)[OFFSET(0)]
                AND x <= _parse_domain(use_x_dom, x)[OFFSET(1)]
                AND y >= _parse_domain(use_y_dom, y)[OFFSET(0)]
                AND y <= _parse_domain(use_y_dom, y)[OFFSET(1)]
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
              |> SELECT (
                   FROM (
                     FROM GROUP ROWS
                     |> WHERE
                          x >= _parse_domain(use_x_dom, CAST(NULL AS X))[OFFSET(0)]
                          AND x <= _parse_domain(use_x_dom, CAST(NULL AS X))[OFFSET(1)]
                          AND y >= _parse_domain(use_y_dom, CAST(NULL AS Y))[OFFSET(0)]
                          AND y <= _parse_domain(use_y_dom, CAST(NULL AS Y))[OFFSET(1)]
                     |> LIMIT probe_limit
                     |> AGGREGATE mark_symbol(
                          x => x(x, scale => scale(zero => FALSE)),
                          y => y(y, scale => scale(zero => FALSE)),
                          color => color,
                          detail => detail,
                          tools => layer_tools(tools),
                          size => scatter.size,
                          shape => scatter.shape,
                          stroke => scatter.stroke,
                          stroke_width => scatter.stroke_width,
                          filled => scatter.filled,
                          opacity => COALESCE(opacity, scatter.opacity),
                          role => 'scatter'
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
            ELSE (
              |> SELECT (
                   FROM GROUP ROWS
                   |> IF weight IS NOT NULL THEN (
                        |> AGGREGATE
                             rasterize(
                               AGG(weight),
                               x => x, width => use_grid_w, x_domain => _parse_domain(use_x_dom, CAST(NULL AS X)),
                               y => y, height => use_grid_h, y_domain => _parse_domain(use_y_dom, CAST(NULL AS Y))
                             ) AS r,
                             MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                           GROUP BY color
                      ) ELSE (
                        |> AGGREGATE
                             rasterize(
                               COUNT(*),
                               x => x, width => use_grid_w, x_domain => _parse_domain(use_x_dom, CAST(NULL AS X)),
                               y => y, height => use_grid_h, y_domain => _parse_domain(use_y_dom, CAST(NULL AS Y))
                             ) AS r,
                             MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                           GROUP BY color
                      )
                   |> WHERE x0 IS NOT NULL
                   |> EXTEND r.x_domain AS x, r.y_domain AS y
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
                          weight => weight(r, scale => scale(type => 'symlog')),
                          opacity => opacity,
                          image_rendering => image_rendering
                        )
                      )
                 ) AS chart
            )
          END
     ) ELSEIF weight IS NOT NULL THEN (
       |> SELECT (
            FROM GROUP ROWS
            |> AGGREGATE
                 rasterize(
                   AGG(fill),
                   x => x, width => use_grid_w, x_domain => _parse_domain(use_x_dom, CAST(NULL AS X)),
                   y => y, height => use_grid_h, y_domain => _parse_domain(use_y_dom, CAST(NULL AS Y))
                 ) AS r,
                 rasterize(
                   AGG(weight),
                   x => x, width => use_grid_w, x_domain => _parse_domain(use_x_dom, CAST(NULL AS X)),
                   y => y, height => use_grid_h, y_domain => _parse_domain(use_y_dom, CAST(NULL AS Y))
                 ) AS w,
                 MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
            |> WHERE x0 IS NOT NULL
            |> EXTEND r.x_domain AS x, r.y_domain AS y
            |> IF F IS STRING OR F IS BOOL THEN (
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
                        weight => weight(w, scale => scale(type => 'symlog')),
                        opacity => opacity,
                        zero_transparent => zt,
                        image_rendering => image_rendering
                      )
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
                        weight => weight(w, scale => scale(type => 'symlog')),
                        opacity => opacity,
                        zero_transparent => zt,
                        image_rendering => image_rendering
                      )
                    )
               )
          ) AS chart
     ) ELSEIF F IS STRING OR F IS BOOL THEN (
       |> SELECT (
            FROM GROUP ROWS
            |> AGGREGATE
                 rasterize(
                   AGG(fill),
                   x => x, width => use_grid_w, x_domain => _parse_domain(use_x_dom, CAST(NULL AS X)),
                   y => y, height => use_grid_h, y_domain => _parse_domain(use_y_dom, CAST(NULL AS Y))
                 ) AS r,
                 MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
            |> WHERE x0 IS NOT NULL
            |> EXTEND r.x_domain AS x, r.y_domain AS y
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
                   opacity => opacity,
                   zero_transparent => zt,
                   image_rendering => image_rendering
                 )
               )
          ) AS chart
     ) ELSE (
       |> CASE
            WHEN in_scatter THEN (
              |> SELECT (
                   FROM (
                     FROM GROUP ROWS
                     |> LIMIT 1
                     |> AGGREGATE AGG(fill) AS _fill_ref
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
                          x >= _parse_domain(use_x_dom, CAST(NULL AS X))[OFFSET(0)]
                          AND x <= _parse_domain(use_x_dom, CAST(NULL AS X))[OFFSET(1)]
                          AND y >= _parse_domain(use_y_dom, CAST(NULL AS Y))[OFFSET(0)]
                          AND y <= _parse_domain(use_y_dom, CAST(NULL AS Y))[OFFSET(1)]
                     |> LIMIT probe_limit
                     |> AGGREGATE mark_symbol(
                          x => x(x, scale => scale(zero => FALSE)),
                          y => y(y, scale => scale(zero => FALSE)),
                          fill => fill(datum(1.0), scale => scale(type => 'linear', domain => [1.0, 2.0]), legend => FALSE),
                          detail => detail,
                          tools => layer_tools(tools),
                          size => scatter.size,
                          shape => scatter.shape,
                          stroke => scatter.stroke,
                          stroke_width => scatter.stroke_width,
                          filled => scatter.filled,
                          opacity => COALESCE(opacity, scatter.opacity),
                          role => 'scatter'
                        ) AS pts
                   )
                   |> SELECT layer(anchor, pts)
                 ) AS chart
            )
            ELSE (
              |> SELECT (
                   FROM GROUP ROWS
                   |> AGGREGATE
                        rasterize(
                          AGG(fill),
                          x => x, width => use_grid_w, x_domain => _parse_domain(use_x_dom, CAST(NULL AS X)),
                          y => y, height => use_grid_h, y_domain => _parse_domain(use_y_dom, CAST(NULL AS Y))
                        ) AS r,
                        MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
                   |> WHERE x0 IS NOT NULL
                   |> EXTEND r.x_domain AS x, r.y_domain AS y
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
                          opacity => opacity,
                          zero_transparent => zt,
                          image_rendering => image_rendering
                        )
                      )
                 ) AS chart
            )
          END
     )
  |> SELECT IF(chart IS NULL, chart, layer(chart, tools => plot_tools(tools), role => 'datashade')) AS chart;
END;
