MODULE flights;

-- One million flights in the United States, from the on-time performance data of the Bureau of
-- Transportation Statistics, as the examples of Mosaic and Falcon read them.
CREATE PRIVATE EXTERNAL TABLE flights_source
OPTIONS (format = 'PARQUET', uris = ['flights/flights-1m.parquet']);

CREATE PUBLIC TABLE flights AS (FROM flights_source);
