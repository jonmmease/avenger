MODULE avenger.raster OPTIONS (description = 'Types for 1D and 2D pixel rasters produced by rasterize().');

CREATE PUBLIC TYPE RasterScale AS STRUCT<
  type     STRING,
  base     FLOAT64,
  exponent FLOAT64,
  constant FLOAT64
>;

CREATE PUBLIC TYPE Raster1D<T = FLOAT64, X = FLOAT64> AS STRUCT<
  width    INT64,
  x_domain ARRAY<X>,
  x_scale  RasterScale,
  values   ARRAY<T>
>;

CREATE PUBLIC TYPE Raster2D<T = FLOAT64, X = FLOAT64, Y = FLOAT64> AS STRUCT<
  width    INT64,
  height   INT64,
  x_domain ARRAY<X>,
  x_scale  RasterScale,
  y_domain ARRAY<Y>,
  y_scale  RasterScale,
  values   ARRAY<T>
>;
