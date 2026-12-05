-- The data of the examples: the sales of made-up cities, and the penguins of the Palmer
-- Archipelago.
LOAD DATA OVERWRITE sales
FROM FILES (format = 'CSV', uris = ['data/files/sales.csv']);

LOAD DATA OVERWRITE penguins FROM FILES (format = 'CSV', uris = ['data/files/penguins.csv']);
