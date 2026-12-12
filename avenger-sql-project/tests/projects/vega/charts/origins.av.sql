-- The heavy cars of each region.
IMPORT MODULE summaries.heavy_by_origin;
IMPORT MODULE vega_datasets;
FROM heavy_by_origin
|> JOIN vega_datasets.regions USING (Origin)
|> AGGREGATE mark_bar(x => region, y => cars ORDER BY region) AS chart
