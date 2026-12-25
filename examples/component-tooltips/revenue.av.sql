IMPORT MODULE avenger.tools.*;

CREATE TABLE monthly AS (
  FROM UNNEST([
    STRUCT('Atlas' AS product, [24, 32, 26, 34, 35, 41, 40, 48, 45, 52, 56, 60] AS sales),
    STRUCT('Cedar', [38, 42, 39, 41, 42, 44, 41, 35, 32, 40, 53, 57]),
    STRUCT('Grove', [26, 31, 23, 19, 26, 32, 37, 42, 39, 30, 38, 42]),
    STRUCT('Harbor', [55, 60, 58, 52, 50, 52, 46, 55, 61, 64, 63, 72]),
    STRUCT('Iris', [18, 20, 21, 33, 39, 44, 53, 50, 45, 42, 43, 41]),
    STRUCT('Reed', [62, 48, 51, 43, 39, 32, 38, 47, 42, 45, 52, 52])
  ]) AS series
  CROSS JOIN UNNEST(series.sales) AS amount WITH OFFSET AS m
  |> SELECT product, m + 1 AS month_no, amount * 1000 AS revenue
);

CREATE COMPONENT product_details(sku STRING NOT AGGREGATE)
BEGIN
  FROM monthly
  |> WHERE product = sku
  |> AGGREGATE
       SUM(revenue) AS total,
       MAX(revenue) AS peak,
       mark_line(
         x => x(month_no, axis => FALSE, scale => scale(zero => FALSE, nice => FALSE)),
         y => y(revenue, axis => FALSE, scale => scale(zero => FALSE)),
         stroke => '#0c887d',
         stroke_width => 2.5,
         width => 180,
         height => 48
         ORDER BY month_no
       ) AS sparkline
  |> SELECT layout(
       layout(
         layout(
           (FROM one_row |> AGGREGATE mark_image(
             image => CONCAT('products/', LOWER(sku), '.svg'),
             x => x(0, scale => scale(domain => [0, 1]), axis => FALSE),
             x2 => 1,
             y => y(0, scale => scale(domain => [0, 1]), axis => FALSE),
             y2 => 1
           )),
           classes => ['tip-badge']
         ),
         layout(
           text_box(sku, classes => ['tip-name']),
           text_box(FORMAT('$%d,000', DIV(total, 1000)), classes => ['tip-total']),
           text_box(FORMAT('Peak $%dK / mo', DIV(peak, 1000)), classes => ['tip-sub']),
           classes => ['tip-meta']
         ),
         classes => ['tip-header']
       ),
       layout(sparkline, classes => ['tip-sparkline']),
       layout(
         text_box('Jan', classes => ['tip-axis']),
         text_box('Dec', classes => ['tip-axis']),
         classes => ['tip-months']
       ),
       classes => ['tip-card']
     ) AS chart;
END;

FROM monthly
|> AGGREGATE SUM(revenue) AS total GROUP BY product
|> AGGREGATE mark_bar(
     x => x(product, title => ''),
     y => y(total / 1000, title => 'USD (thousands)'),
     fill => value('#4873ab'),
     width => 740,
     height => 340,
     tools => [tooltip(content => hit -> product_details(hit.data.product))]
   ) AS chart;
