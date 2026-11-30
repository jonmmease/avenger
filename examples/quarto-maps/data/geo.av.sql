-- The data of the maps: the earthquakes of magnitude 6 and larger from 2000 through 2024, from
-- the USGS earthquake catalog, and the countries of Natural Earth.
CREATE SCHEMA geo
OPTIONS (description = 'The data of the maps');

CREATE EXTERNAL TABLE geo.earthquakes
OPTIONS (format = 'ARROW', uris = ['data/files/geo/earthquakes.arrows']);

CREATE EXTERNAL TABLE geo.countries
OPTIONS (format = 'ARROW', uris = ['data/files/geo/countries.arrows']);
