MODULE avenger.distribution OPTIONS (description = 'The marks of the distributions of numbers, as box plots.');

CREATE PUBLIC TYPE SymbolShape AS
  'circle' | 'square' | 'cross' | 'diamond'
  | 'triangle-up' | 'triangle-down' | 'triangle-right' | 'triangle-left'
  | 'arrow' | 'wedge' | 'triangle' | 'star' | 'wye' | 'pentagon' | 'star-4';

CREATE PUBLIC AGGREGATE FUNCTION mark_boxplot(
  x ANY TYPE OPTIONS (description = 'The category of each row: one box for each value.'),
  y FLOAT64 OPTIONS (description = 'The number of each row.'),
  color ANY TYPE DEFAULT NULL
    OPTIONS (description = 'The color of each box and its parts, with one value for each `x`. A nested `x`, as `STRUCT(species, sex)`, puts the boxes of one category side by side.'),
  extent FLOAT64 DEFAULT 1.5 NOT AGGREGATE
    OPTIONS (description = 'The distance of each fence from its quartile, in multiples of the interquartile range.'),
  box_fill STRING DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The fill of the box, which wins over the stylesheet and `color`.'),
  box_stroke STRING DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The stroke of the box, which wins over the stylesheet and `color`.'),
  box_stroke_width FLOAT64 DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The width of the stroke of the box, in pixels, which wins over the stylesheet.'),
  median_stroke STRING DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The stroke of the median, which wins over the stylesheet.'),
  median_stroke_width FLOAT64 DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The width of the median, in pixels, which wins over the stylesheet.'),
  whiskers_stroke STRING DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The stroke of the whiskers, which wins over the stylesheet and `color`.'),
  whiskers_stroke_width FLOAT64 DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The width of the whiskers, in pixels, which wins over the stylesheet.'),
  outliers_shape SymbolShape DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The shape of the symbol of each outlier, as `circle` or `cross`, which wins over the stylesheet.'),
  outliers_size FLOAT64 DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The area of the symbol of each outlier, in square pixels, which wins over the stylesheet.'),
  outliers_fill STRING DEFAULT NULL NOT AGGREGATE OPTIONS (description = 'The fill of the symbol of each outlier, which wins over the stylesheet and `color`.')
)
AS ((
  FROM GROUP ROWS
  |> EXTEND
       PERCENTILE_CONT(y, 0.25) OVER (PARTITION BY x) AS q1,
       PERCENTILE_CONT(y, 0.75) OVER (PARTITION BY x) AS q3
  |> EXTEND
       -- Each `x` takes one color, which the lower fence checks, since the whiskers and the
       -- outliers read it.
       IF(
         COUNT(DISTINCT color) OVER (PARTITION BY x) > 1,
         ERROR('mark_boxplot: `color` takes one value for each `x`. To put the boxes of one category side by side, nest the color in `x`, as `x => STRUCT(species, sex), color => sex`.'),
         q1 - extent * (q3 - q1)
       ) AS low,
       q3 + extent * (q3 - q1) AS high
  |> AGGREGATE layer(
       mark_rule(x => x, y => MIN(y WHERE y >= low), y2 => MAX(y WHERE y <= high), color => color, stroke => whiskers_stroke, stroke_width => whiskers_stroke_width, role => 'whiskers'),
       mark_bar(x => x, y => ANY_VALUE(q1), y2 => ANY_VALUE(q3), color => color, fill => box_fill, stroke => box_stroke, stroke_width => box_stroke_width, role => 'box'),
       mark_rule(x => x, y => PERCENTILE_CONT(y, 0.5), color => color, stroke => median_stroke, stroke_width => median_stroke_width, role => 'median'),
       mark_symbol(x => x, y => y, color => color, shape => outliers_shape, size => outliers_size, fill => outliers_fill, role => 'outliers' WHERE y < low OR y > high),
       role => 'boxplot'
     )
))
OPTIONS (description = 'Draws a box plot of `y` for each value of `x`: a box from the first quartile to the third, a rule at the median, whiskers to the most extreme values inside the fences, and a symbol at each value outside them.');
