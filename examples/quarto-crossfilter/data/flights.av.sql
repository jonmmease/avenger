-- One million flights in the United States, from the on-time performance data of the Bureau of
-- Transportation Statistics, as the examples of Mosaic and Falcon read them.
LOAD DATA OVERWRITE flights
FROM FILES (format = 'PARQUET', uris = ['data/files/flights/flights-1m.parquet']);
