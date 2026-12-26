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

CREATE PUBLIC COMPONENT mark_datashade<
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
  opacity MEASURE<ANY TYPE> DEFAULT NULL
    OPTIONS (description = 'Per-pixel density aggregate for value-by-alpha shading or weighted categorical shading (defaults to `COUNT(*)` when `color` is set). Supports `opacity(agg, scale => ...)` channel options.'),
  zero_transparent BOOL DEFAULT NULL NOT AGGREGATE
    OPTIONS (description = 'Whether zero-valued cells render transparent. Defaults to `TRUE` when `opacity` is omitted, `FALSE` when `opacity` is set.'),
  image_rendering STRING DEFAULT 'pixelated' NOT AGGREGATE
    OPTIONS (description = "Canvas resampling mode: `'pixelated'`, `'smooth'`, or `'auto'`.", values = ['auto', 'smooth', 'pixelated']),
  resolution FLOAT64 DEFAULT 1.0 NOT AGGREGATE
    OPTIONS (description = 'Pixel density multiplier relative to physical plot pixels (`plot_area * pixel_ratio * resolution`).'),
  max_width INT64 DEFAULT 2048 NOT AGGREGATE
    OPTIONS (description = 'Maximum raster grid width in pixels.'),
  max_height INT64 DEFAULT 2048 NOT AGGREGATE
    OPTIONS (description = 'Maximum raster grid height in pixels.'),
  navigate BOOL DEFAULT TRUE NOT AGGREGATE
    OPTIONS (description = 'Enable interactive pan, zoom, and double-click reset.')
)
OPTIONS (
  description = 'Interactive Datashader mark that bins rows on a viewport-reactive pixel grid and updates automatically on pan, zoom, and resize.'
)
BEGIN
  DECLARE plot_w FLOAT64 DEFAULT 600.0;
  DECLARE plot_h FLOAT64 DEFAULT 400.0;
  DECLARE dpr FLOAT64 DEFAULT 1.0;
  DECLARE vp_x ARRAY<STRING>;
  DECLARE vp_y ARRAY<STRING>;
  DECLARE full_x ARRAY<STRING>;
  DECLARE full_y ARRAY<STRING>;
  DECLARE x_dom ARRAY<STRING>;
  DECLARE y_dom ARRAY<STRING>;
  DECLARE grid_w INT64;
  DECLARE grid_h INT64;
  DECLARE zt BOOL;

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

  SET dpr = IFNULL((
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'viewport' AND size.raster.pixel_ratio IS NOT NULL
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT size.raster.pixel_ratio
  ), avenger.previous.dpr);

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

  SET x_dom = COALESCE(vp_x, full_x);
  SET y_dom = COALESCE(vp_y, full_y);
  SET grid_w = GREATEST(1, LEAST(max_width, CAST(CEIL(plot_w * dpr * COALESCE(resolution, 1.0)) AS INT64)));
  SET grid_h = GREATEST(1, LEAST(max_height, CAST(CEIL(plot_h * dpr * COALESCE(resolution, 1.0)) AS INT64)));
  SET zt = COALESCE(zero_transparent, opacity IS NULL);

  FROM GROUP ROWS
  |> IF color IS NOT NULL THEN (
       |> IF opacity IS NOT NULL THEN (
            |> AGGREGATE
                 rasterize(
                   AGG(opacity),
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
       |> IF navigate THEN (
            |> AGGREGATE layer(
                 mark_rect(
                   x => x(x0, title => '', scale => scale(zero => FALSE)),
                   x2 => x1,
                   y => y(y0, title => '', scale => scale(zero => FALSE)),
                   y2 => y1,
                   fill => value('transparent'),
                   opacity => value(0),
                   interactive => FALSE
                 ),
                 mark_raster(
                   r,
                   x => x(r.x_domain, scale => scale(zero => FALSE)),
                   y => y(r.y_domain, scale => scale(zero => FALSE)),
                   color => color,
                   opacity => opacity(r, scale => scale(type => 'symlog')),
                   image_rendering => image_rendering,
                   id => 'raster'
                 ),
                 tools => [navigate()]
               ) AS chart
          ) ELSE (
            |> AGGREGATE layer(
                 mark_rect(
                   x => x(x0, title => '', scale => scale(zero => FALSE)),
                   x2 => x1,
                   y => y(y0, title => '', scale => scale(zero => FALSE)),
                   y2 => y1,
                   fill => value('transparent'),
                   opacity => value(0),
                   interactive => FALSE
                 ),
                 mark_raster(
                   r,
                   x => x(r.x_domain, scale => scale(zero => FALSE)),
                   y => y(r.y_domain, scale => scale(zero => FALSE)),
                   color => color,
                   opacity => opacity(r, scale => scale(type => 'symlog')),
                   image_rendering => image_rendering,
                   id => 'raster'
                 )
               ) AS chart
          )
     ) ELSEIF opacity IS NOT NULL THEN (
       |> AGGREGATE
            rasterize(
              AGG(fill),
              x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
              y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
            ) AS r,
            rasterize(
              AGG(opacity),
              x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
              y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
            ) AS op,
            MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
       |> WHERE x0 IS NOT NULL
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
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => r,
                        opacity => opacity(op, scale => scale(type => 'symlog')),
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      ),
                      tools => [navigate()]
                    ) AS chart
               ) ELSE (
                 |> AGGREGATE layer(
                      mark_rect(
                        x => x(x0, title => '', scale => scale(zero => FALSE)),
                        x2 => x1,
                        y => y(y0, title => '', scale => scale(zero => FALSE)),
                        y2 => y1,
                        fill => value('transparent'),
                        opacity => value(0),
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => r,
                        opacity => opacity(op, scale => scale(type => 'symlog')),
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      )
                    ) AS chart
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
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => fill(r, scale => scale(type => 'symlog')),
                        opacity => opacity(op, scale => scale(type => 'symlog')),
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      ),
                      tools => [navigate()]
                    ) AS chart
               ) ELSE (
                 |> AGGREGATE layer(
                      mark_rect(
                        x => x(x0, title => '', scale => scale(zero => FALSE)),
                        x2 => x1,
                        y => y(y0, title => '', scale => scale(zero => FALSE)),
                        y2 => y1,
                        fill => value('transparent'),
                        opacity => value(0),
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => fill(r, scale => scale(type => 'symlog')),
                        opacity => opacity(op, scale => scale(type => 'symlog')),
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      )
                    ) AS chart
               )
          )
     ) ELSE (
       |> AGGREGATE
            rasterize(
              AGG(fill),
              x => x, width => grid_w, x_domain => _parse_domain(x_dom, CAST(NULL AS X)),
              y => y, height => grid_h, y_domain => _parse_domain(y_dom, CAST(NULL AS Y))
            ) AS r,
            MIN(x) AS x0, MAX(x) AS x1, MIN(y) AS y0, MAX(y) AS y1
       |> WHERE x0 IS NOT NULL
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
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => r,
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      ),
                      tools => [navigate()]
                    ) AS chart
               ) ELSE (
                 |> AGGREGATE layer(
                      mark_rect(
                        x => x(x0, title => '', scale => scale(zero => FALSE)),
                        x2 => x1,
                        y => y(y0, title => '', scale => scale(zero => FALSE)),
                        y2 => y1,
                        fill => value('transparent'),
                        opacity => value(0),
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => r,
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      )
                    ) AS chart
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
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => fill(r, scale => scale(type => 'symlog')),
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      ),
                      tools => [navigate()]
                    ) AS chart
               ) ELSE (
                 |> AGGREGATE layer(
                      mark_rect(
                        x => x(x0, title => '', scale => scale(zero => FALSE)),
                        x2 => x1,
                        y => y(y0, title => '', scale => scale(zero => FALSE)),
                        y2 => y1,
                        fill => value('transparent'),
                        opacity => value(0),
                        interactive => FALSE
                      ),
                      mark_raster(
                        r,
                        x => x(r.x_domain, scale => scale(zero => FALSE)),
                        y => y(r.y_domain, scale => scale(zero => FALSE)),
                        fill => fill(r, scale => scale(type => 'symlog')),
                        zero_transparent => zt,
                        image_rendering => image_rendering,
                        id => 'raster'
                      )
                    ) AS chart
               )
          )
     );
END;
