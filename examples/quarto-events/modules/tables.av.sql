MODULE tables;

CREATE PRIVATE EXTERNAL TABLE sales_source
OPTIONS (format = 'CSV', uris = ['sales.csv']);

CREATE PUBLIC TABLE sales AS (FROM sales_source);

CREATE PRIVATE EXTERNAL TABLE penguins_source
OPTIONS (format = 'CSV', uris = ['penguins.csv']);

CREATE PUBLIC TABLE penguins AS (FROM penguins_source);
