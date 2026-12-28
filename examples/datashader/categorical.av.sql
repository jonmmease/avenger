IMPORT STYLESHEET 'main.css';
IMPORT MODULE avenger.controls.dropdown;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.navigate;
IMPORT MODULE avenger.tools.tooltip;

DECLARE res_scale FLOAT64 DEFAULT 0.5 WITH STREAM;

-- Multi-category 10M-point Gaussian mixture plus an intersecting ring to show Oklab blending and the categorical legend.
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
         WHEN pick < 0.24 THEN 'Cluster A'
         WHEN pick < 0.48 THEN 'Cluster B'
         WHEN pick < 0.68 THEN 'Cluster C'
         WHEN pick < 0.86 THEN 'Cluster D'
         ELSE 'Ring'
       END AS category,
       CASE
         WHEN pick < 0.24 THEN -1.3 + z1 * 1.1
         WHEN pick < 0.48 THEN  1.3 + z1 * 1.0
         WHEN pick < 0.68 THEN  1.1 + z1 * 0.95
         WHEN pick < 0.86 THEN -1.2 + z1 * 0.9
         ELSE COS(theta) * (2.4 + z1 * 0.10)
       END AS x,
       CASE
         WHEN pick < 0.24 THEN  1.0 + z2 * 0.85
         WHEN pick < 0.48 THEN  0.9 + z2 * 1.0
         WHEN pick < 0.68 THEN -1.3 + z2 * 0.85
         WHEN pick < 0.86 THEN -1.2 + z2 * 0.9
         ELSE SIN(theta) * (2.4 + z1 * 0.10)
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
         color => color(category, scale => scale(range => 'category10'), legend => title('Category')),
         resolution => res_scale,
         tools => [navigate(), tooltip(nearest => TRUE, max_radius => 15)]
       ),
       id => 'plot_slot'
     ),
     id => 'app'
   ) AS chart;
