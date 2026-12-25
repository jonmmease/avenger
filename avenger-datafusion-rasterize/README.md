# avenger-datafusion-rasterize

Pixel rasters of a DataFusion `LogicalPlan`'s or `DataFrame`'s rows, such as point density
heatmaps and M4 line decimation, with any DataFusion aggregate for each pixel cell.

## Query

`RasterAxis::new(values, scale, size)` bins rows by `values` through an `avenger-scales` scale
into `size` pixels. `RasterAxis::from_scale(values, &configured, size)` initializes an axis from
an existing `ConfiguredScale`. Call `with_domain(expr)` for an explicit domain list expression
(such as a literal or placeholder); when omitted, the query auto-fits the domain to the input
rows through `avenger-scales`'s `summary_expr` and `fit_expr`.

`Rasterize::new(x_axis)` bins rows into a raster one row high. `with_y(y_axis)` bins rows into
a 2D grid. `aggregate(expr)` adds an aggregate expression, whose results fill the raster's next
plane, and `group_by(expr)` makes one raster for each value of `expr`.

`Rasterize::plan(input)` returns a `LogicalPlan` (and `plan_dataframe(df)` wraps it for a
`DataFrame`) that aggregates rows by the group-by expressions, with one `List<T>` column for
each aggregate preserving its native Arrow element type and outer `Expr::Alias` name.

Each aggregate runs as a raster aggregate that wraps it: each row's pixels give its cell, and
the cell is the row's group in the inner aggregate's own DataFusion groups accumulator, so no
hash table groups the rows. Each partition holds a dense grid of the inner aggregate's state for
each group, and the final aggregation merges the partitions' grids through the inner aggregate's
own merge. So any aggregate works, such as `count`, `avg`, a `first_value` ordered by another
column, or a percentile, and its `FILTER`, `ORDER BY`, and null treatment apply within each cell.
DISTINCT aggregates, and aggregates that need their rows in order other than WITHIN GROUP
aggregates such as percentiles, aren't supported. An aggregate without a groups accumulator works
through DataFusion's adapter, which keeps an accumulator for each cell.

The grids are dense, so a query holds a grid for each partition and group, whatever the rows
reach. So group-by expressions take few values, such as facets. A query whose groups are nearly
as many as its rows fails, since DataFusion then passes rows to the final aggregation as their
own groups, which a raster can't do.

## Dimensions

`width` and `height` are runtime `Int64` expressions (literals, `Expr::Placeholder` values bound
via `LogicalPlan::with_param_values`, or computed expressions over them) and must not depend on
input columns.

- When `width` or `height` is `0`, each group emits an empty list `[]`.
- When either is `NULL`, each group emits a `NULL` list.
- Negative dimensions fail, and grids exceeding `max_cells` (defaulting to
  `DEFAULT_MAX_CELLS` = 16,777,216, configurable via `with_max_cells`) fail with an execution
  error.

## Cells

- The query sets each scale's range to the grid's pixels: x from 0 at the left to `width`, and
  y from `height` at the bottom to 0 at the top. The scales keep their domains and their other
  options, so a log scale bins equal ratios into equal widths.
- The query turns each scale's `clamp` option off, so rows outside the scales' domains, and rows
  without values, count nowhere.
- A row's cell is its floored pixels. A row at the grid's far edge, a domain's upper end for x or
  its lower end for y, counts in the last cell.

## Packing

`Rasterize::pack(batches, width, height)` turns the collected batches into one `Raster` for each
group, ordered by the groups' values, or one `Raster` when the query has no group-by expressions.
A raster holds its group's values, its size, and one `Float64Array` plane for each aggregate, in
the query's order. Row 0 is the top, and the cell at column `c` and row `r` is at
`r * width + c`. A cell that no row reached holds the aggregate's value over no rows: 0 for
`count`, and no value for aggregates such as `avg` and `first_value`.
