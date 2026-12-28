IMPORT STYLESHEET 'main.css';
IMPORT MODULE avenger.controls.dropdown;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.navigate;
IMPORT MODULE avenger.tools.tooltip;

DECLARE res_scale FLOAT64 DEFAULT 0.5 WITH STREAM;

-- Multi-scale 10M-point Gaussian mixture plus a sharp ring to make pan, zoom, and resolution clear.
CREATE TABLE points AS (
  FROM UNNEST(GENERATE_ARRAY(1, 4000)) AS a
  CROSS JOIN UNNEST(GENERATE_ARRAY(1, 2500)) AS b
  |> SELECT
       GREATEST(1e-12, RAND()) AS u1,
       RAND() AS u2,
       RAND() AS pick,
       RAND() * 2.0 * ACOS(-1.0) AS theta
  |> EXTEND
       SQRT(-2.0 * LN(u1)) * COS(2.0 * ACOS(-1.0) * u2) AS z1,
       SQRT(-2.0 * LN(u1)) * SIN(2.0 * ACOS(-1.0) * u2) AS z2
  |> SELECT
       CASE
         WHEN pick < 0.24 THEN -2.2 + z1 * 0.9
         WHEN pick < 0.46 THEN  2.0 + z1 * 0.7
         WHEN pick < 0.62 THEN  1.6 + z1 * 0.35
         WHEN pick < 0.76 THEN -1.8 + z1 * 0.5
         WHEN pick < 0.84 THEN  0.0 + z1 * 0.18
         ELSE COS(theta) * (3.2 + z1 * 0.08)
       END AS x,
       CASE
         WHEN pick < 0.24 THEN  1.8 + z2 * 0.65
         WHEN pick < 0.46 THEN -1.4 + z2 * 1.0
         WHEN pick < 0.62 THEN  2.1 + z2 * 0.35
         WHEN pick < 0.76 THEN -2.2 + z2 * 0.4
         WHEN pick < 0.84 THEN  0.0 + z2 * 0.18
         ELSE SIN(theta) * (3.2 + z1 * 0.08)
       END AS y
);

FROM points
|> AGGREGATE layout(
     layout(
       dropdown(res_scale, &res_scale, domain => [0.25, 0.5, 1.0, 2.0], title => 'Scale', id => 'res'),
       id => 'toolbar'
     ),
     layout(
       mark_datashade(
         x => x,
         y => y,
         fill => fill(COUNT(*), scale => scale(range => 'viridis')),
         resolution => res_scale,
         tools => [navigate(), tooltip(nearest => TRUE, max_radius => 15)]
       ),
       id => 'plot_slot'
     ),
     id => 'app'
   ) AS chart;
