IMPORT MODULE filters.*;
DECLARE picked SELECTION OPTIONS (resolution = 'intersect');

FROM birds |> WHERE selected(picked, exclude => 'species')
|> AGGREGATE category_picker(&picked, species, id => 'species') AS chart;

FROM birds |> WHERE selected(picked, exclude => 'island')
|> AGGREGATE category_picker(&picked, island, id => 'island') AS chart;

FROM birds
|> AGGREGATE mark_symbol(
     x => species, y => island, size => 160,
     opacity => IF(picked, value(1.0), value(0.15)), height => 130
   ) AS chart
