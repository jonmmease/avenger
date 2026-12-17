CREATE FUNCTION dot_layout(ids STRING, parents ARRAY<STRING>) OVER w
RETURNS STRUCT<x FLOAT64, y FLOAT64> LANGUAGE wasm OPTIONS (instance = 'fresh')
AS FILE 'functions/graphviz.wasm';

-- Node IDs only need to be unique within their own graph.
FROM UNNEST([
    STRUCT('publish' AS id, ['report', 'tests'] AS parents),
    STRUCT('report' AS id, ['build'] AS parents),
    STRUCT('build' AS id, ARRAY<STRING>[] AS parents),
    STRUCT('tests' AS id, ['build'] AS parents)
])
|> CROSS JOIN UNNEST([1, 2]) AS graph_id
|> EXTEND dot_layout(id, parents) OVER (PARTITION BY graph_id ORDER BY id) AS pos
|> SELECT graph_id, id, pos.x AS x, pos.y AS y
|> ORDER BY graph_id, id;
