MODULE tables;

CREATE PRIVATE EXTERNAL TABLE penguins
OPTIONS (format = 'CSV', uris = ['penguins.csv']);

-- Keep the feature order and the scales fixed across fits.
CREATE PUBLIC TABLE samples AS (
    FROM penguins
    |> WHERE sample_id IS NOT NULL AND bill_length_mm IS NOT NULL
        AND bill_depth_mm IS NOT NULL AND flipper_length_mm IS NOT NULL AND body_mass_g IS NOT NULL
    |> EXTEND [
        (bill_length_mm - 44.0) / 5.5, (bill_depth_mm - 17.0) / 2.0,
        (flipper_length_mm - 201.0) / 14.0, (body_mass_g - 4200.0) / 800.0
    ] AS features
);
