MODULE tables;

CREATE PRIVATE EXTERNAL TABLE movies_source
OPTIONS (format = 'CSV', uris = ['movies.csv']);

CREATE PUBLIC TABLE movies AS (
  FROM movies_source
  |> WHERE genre IS NOT NULL AND genre != ''
);
