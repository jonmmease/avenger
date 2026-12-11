IMPORT MODULE avenger.tools.*;
FROM penguins
|> AGGREGATE AVG(body_mass_g) AS `AVG(body_mass_g)` GROUP BY island, species
|> SELECT `island`, `species`, `AVG(body_mass_g)`
|> AGGREGATE mark_symbol(
    x => x(`species`, title => 'Species', axis => axis(grid => FALSE)),
    y => y(
        `AVG(body_mass_g)`,
        title => 'Average of body_mass_g',
        scale => scale(zero => FALSE),
        axis => axis(
            labels => labels(angle => -45),
            title => title('Mean body mass (g)', font_size => 14),
        ),
    ),
    color => `species`,
    tools => [navigate(), tooltip(nearest => TRUE, max_radius => 20)],
    ORDER BY `species`
   ) AS `chart`
   GROUP BY `island`
