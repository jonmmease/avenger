-- Resize across 600 pixels. The filter moves above the plot and keeps its selection.
IMPORT MODULE avenger.controls.*;
DECLARE origins ARRAY<STRING> WITH STREAM;
DECLARE enabled BOOL DEFAULT TRUE WITH STREAM;

-- A small sample of the Vega cars dataset, with weight in pounds.
FROM UNNEST([
  STRUCT('USA' AS origin, 3504 AS weight, 18.0 AS mpg),
  STRUCT('USA', 4154, 14.0), STRUCT('USA', 3988, 13.0),
  STRUCT('USA', 2451, 26.0), STRUCT('USA', 2572, 25.0),
  STRUCT('USA', 3525, 18.5), STRUCT('USA', 3245, 21.5),
  STRUCT('USA', 2635, 26.6), STRUCT('Europe', 1835, 26.0),
  STRUCT('Europe', 1834, 27.0), STRUCT('Europe', 2158, 24.0),
  STRUCT('Europe', 2000, 31.0), STRUCT('Europe', 2202, 27.0),
  STRUCT('Europe', 2190, 30.5), STRUCT('Europe', 3530, 25.4),
  STRUCT('Europe', 1835, 40.9), STRUCT('Japan', 2372, 24.0),
  STRUCT('Japan', 2506, 23.0), STRUCT('Japan', 2489, 24.0),
  STRUCT('Japan', 2045, 31.5), STRUCT('Japan', 2300, 27.2),
  STRUCT('Japan', 2434, 37.0), STRUCT('Japan', 1760, 35.1),
  STRUCT('Japan', 2930, 24.2)
])
|> AGGREGATE layout(
     layout(
       checkbox(enabled, &enabled, label => 'Filter by origin'),
       checkboxes(origins, &origins, origin, title => 'Origin'),
       flex_direction => 'column', gap => 10
     ),
     mark_symbol(
       title => 'Fuel economy',
       x => x(weight, title => 'Weight (lb)', scale => scale(zero => FALSE)),
       y => y(mpg, title => 'Miles per gallon', scale => scale(zero => FALSE)),
       color => color(origin, legend => legend(orient => 'bottom')),
       size => 72,
       opacity => value(IF(enabled AND origins IS NOT NULL AND origin NOT IN UNNEST(origins),
                           0.12, 1.0))
     ),
     classes => ['dashboard']
   ) AS chart;
