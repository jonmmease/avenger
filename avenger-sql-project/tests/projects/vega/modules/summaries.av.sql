MODULE summaries;
IMPORT MODULE vega_datasets;

-- Summaries of the datasets, through a step that the charts do not see.
CREATE PRIVATE TABLE heavy AS (
    FROM vega_datasets.cars
    |> WHERE Weight_in_lbs > 3000
);

CREATE PUBLIC TABLE heavy_by_origin AS (
    FROM heavy
    |> AGGREGATE COUNT(*) AS cars GROUP BY Origin
);

CREATE PUBLIC VIEW wet_days AS (
    FROM vega_datasets.seattle_weather
    |> WHERE precipitation > 0
);
