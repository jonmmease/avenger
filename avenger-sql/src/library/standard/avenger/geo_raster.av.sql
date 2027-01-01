MODULE avenger.geo_raster OPTIONS (description = 'Types for 2D geographic pixel rasters produced by geo_rasterize().');

CREATE PUBLIC TYPE GeoRasterCoord AS STRUCT<
  kind       STRING,
  projection STRING,
  crs        STRING
> OPTIONS (description = 'Coordinate system descriptor carried by a GeoRaster value.');

CREATE PUBLIC TYPE GeoRaster<T = FLOAT64> AS STRUCT<
  width            INT64,
  height           INT64,
  coord            GeoRasterCoord,
  longitude_domain ARRAY<FLOAT64>,
  latitude_domain  ARRAY<FLOAT64>,
  values           ARRAY<T>
> OPTIONS (description = 'A 2D geographic pixel raster produced by geo_rasterize().');
