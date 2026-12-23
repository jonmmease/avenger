MODULE activity;

-- The caller chooses a key field. The list must match that field's type.
CREATE PUBLIC TABLE FUNCTION for_keys<K>(
    src ANY TABLE,
    field COLUMN<K> OF src,
    keys ARRAY<K>,
) RETURNS TABLE<src.*> AS (
    FROM src
    |> WHERE field IN UNNEST(keys)
);

CREATE PUBLIC TABLE FUNCTION daily_counts<T: DATE | TIMESTAMP>(
    src ANY TABLE,
    event_time COLUMN<T> OF src,
) AS (
    FROM src
    |> IF T IS TIMESTAMP THEN (|> SELECT date(event_time) AS day) ELSE (|> SELECT event_time AS day)
    |> AGGREGATE count(*) AS n GROUP BY day
);

-- The state stream determines which values can be written to it.
CREATE PUBLIC COMPONENT preset<T>(
    current_value T NOT AGGREGATE,
    OUT on_change STREAM (value T),
    initial T NOT AGGREGATE
)
BEGIN
    INSERT INTO on_change VALUES (initial);
    FROM UNNEST([CAST(current_value AS STRING)]) AS label
    |> AGGREGATE mark_text(x => label, text => label) AS chart;
END;
