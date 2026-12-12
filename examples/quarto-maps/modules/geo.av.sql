-- The data of the maps: the earthquakes of magnitude 6 and larger from 2000 through 2024, from
-- the USGS earthquake catalog, and the countries of Natural Earth.
MODULE geo
OPTIONS (description = 'The data of the maps');

CREATE PUBLIC EXTERNAL TABLE earthquakes
OPTIONS (format = 'ARROW', uris = ['geo/earthquakes.arrows']);

CREATE PUBLIC EXTERNAL TABLE countries
OPTIONS (format = 'ARROW', uris = ['geo/countries.arrows']);
