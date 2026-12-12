MODULE vega_datasets OPTIONS (description = 'The datasets of the Vega examples');

CREATE PUBLIC EXTERNAL TABLE cars
OPTIONS (format = 'JSON', uris = ['vega_datasets/cars.json']);

CREATE PRIVATE EXTERNAL TABLE seattle_weather_source
OPTIONS (format = 'CSV', uris = ['vega_datasets/seattle-weather.csv']);

CREATE PUBLIC TABLE seattle_weather AS (FROM seattle_weather_source);

CREATE PRIVATE EXTERNAL TABLE regions_source
OPTIONS (format = 'CSV', uris = ['regions.csv']);

CREATE PUBLIC TABLE regions AS (FROM regions_source);
