MODULE avenger.stack OPTIONS (description = 'The stacks of numbers, as of stacked bars and areas.');

-- The size of a value's layer: 0 for NaN, which adds nothing to its stack.
CREATE PRIVATE FUNCTION magnitude(v FLOAT64) AS (IF(IS_NAN(v), 0, ABS(v)));

-- The sum of x over the rows of the window up to and including this one.
CREATE PRIVATE FUNCTION running_sum(x FLOAT64) OVER w
AS (SUM(x) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW));

-- The sum of x over the rows of the window before this one, 0 for the first row.
CREATE PRIVATE FUNCTION sum_before(x FLOAT64) OVER w
AS (COALESCE(SUM(x) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING), 0));

-- The sum of x over the whole window.
CREATE PRIVATE FUNCTION window_sum(x FLOAT64) OVER w
AS (SUM(x) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));

-- The start of a layer of the offset zero: positive values stack up from zero, and negative
-- values down from zero.
CREATE PRIVATE FUNCTION zero_start(v FLOAT64) OVER w AS (
  IF(v < 0,
    sum_before(IF(v < 0 AND NOT IS_NAN(v), v, 0)) OVER w,
    sum_before(IF(v >= 0 AND NOT IS_NAN(v), v, 0)) OVER w)
);

-- The end of a layer of the offset zero.
CREATE PRIVATE FUNCTION zero_end(v FLOAT64) OVER w AS (
  IF(v < 0,
    running_sum(IF(v < 0 AND NOT IS_NAN(v), v, 0)) OVER w,
    running_sum(IF(v >= 0 AND NOT IS_NAN(v), v, 0)) OVER w)
);

CREATE PUBLIC FUNCTION stack(
  value FLOAT64
    OPTIONS (description = 'The number of each row. A `NULL` or `NaN` value has no layer and adds nothing to its stack.'),
  offset STRING DEFAULT 'zero' NOT AGGREGATE
    OPTIONS (
      description = "Where each stack starts: `'zero'`, where positive values stack up from zero and negative values down from zero, `'normalize'`, where the absolute values stack from 0 to 1 as fractions of their stack's total, or `'center'`, where the absolute values stack centered on zero.",
      values = ['zero', 'normalize', 'center'])
) OVER w
RETURNS STRUCT<start FLOAT64, `end` FLOAT64>
AS (
  IF(value IS NULL OR IS_NAN(value), NULL,
    CASE offset
      WHEN 'zero' THEN STRUCT(
        zero_start(value) OVER w AS start,
        zero_end(value) OVER w AS `end`)
      WHEN 'center' THEN STRUCT(
        sum_before(magnitude(value)) OVER w - window_sum(magnitude(value)) OVER w / 2 AS start,
        running_sum(magnitude(value)) OVER w - window_sum(magnitude(value)) OVER w / 2 AS `end`)
      WHEN 'normalize' THEN STRUCT(
        COALESCE(SAFE_DIVIDE(sum_before(magnitude(value)) OVER w, window_sum(magnitude(value)) OVER w), 0) AS start,
        COALESCE(SAFE_DIVIDE(running_sum(magnitude(value)) OVER w, window_sum(magnitude(value)) OVER w), 0) AS `end`)
    END)
)
OPTIONS (
  description = 'Stacks numbers, and returns the bounds of the layer of each row, as for the segments of a stacked bar. `PARTITION BY` gives the stacks, and `ORDER BY` the order of the layers in each stack, from the bottom. The bounds are `NULL` for a value without a layer.',
  mark_window = 'position',
  order_by = 'required',
  mark_title = 'value',
  examples = [(
    """FROM UNNEST([STRUCT('east' AS region, 'a' AS product, 3 AS units), STRUCT('east', 'b', 5), STRUCT('west', 'a', 2), STRUCT('west', 'b', 4)]) |> SELECT *
|> EXTEND stack(units) OVER (PARTITION BY region ORDER BY product) AS s
|> ORDER BY region, product""",
    """region | product | units | s
'east' | 'a' | 3 | STRUCT(0.0 AS start, 3.0 AS end)
'east' | 'b' | 5 | STRUCT(3.0 AS start, 8.0 AS end)
'west' | 'a' | 2 | STRUCT(0.0 AS start, 2.0 AS end)
'west' | 'b' | 4 | STRUCT(2.0 AS start, 6.0 AS end)""")]
);
