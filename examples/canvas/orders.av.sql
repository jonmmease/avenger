-- Zoom or pan either card. Both show the same days, even at different widths.
IMPORT MODULE avenger.tools.*;

CREATE COMPONENT trend(day_number INT64, amount INT64, caption STRING NOT AGGREGATE)
BEGIN
  FROM GROUP ROWS
  |> AGGREGATE mark_line(
       x => x(day_number, title => 'Day of March', scale => scale(zero => FALSE, nice => FALSE)),
       y => y(amount, title => caption, scale => scale(zero => FALSE)),
       tools => [navigate()]
       ORDER BY day_number
     ) AS chart;
END;

FROM UNNEST([
  STRUCT(1 AS day_number, 32 AS orders, 78050 AS revenue),
  STRUCT(2, 46, 92000), STRUCT(3, 38, 96500), STRUCT(4, 51, 110000),
  STRUCT(5, 65, 116000), STRUCT(6, 52, 125300), STRUCT(7, 34, 84000),
  STRUCT(8, 40, 89500), STRUCT(9, 54, 106000), STRUCT(10, 62, 99000),
  STRUCT(11, 70, 134000), STRUCT(12, 47, 103500), STRUCT(13, 55, 101000),
  STRUCT(14, 68, 140200)
])
|> AGGREGATE vconcat(
     trend(day_number, orders, 'Orders', id => 'orders'),
     trend(day_number, revenue, 'Revenue (USD)', id => 'revenue'),
     resolve => resolve(x => 'shared')
   ) AS chart;
