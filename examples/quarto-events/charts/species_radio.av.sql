-- Move the mass cutoff to change the available species. Click a label,
-- then use the arrow keys to move through the visible list.
DECLARE max_mass INT64 DEFAULT 6000 WITH STREAM;
DECLARE chosen STRING DEFAULT 'Adelie' WITH STREAM;

IMPORT MODULE tables.penguins;
IMPORT MODULE avenger.controls.*;

FROM (
    FROM one_row
    |> AGGREGATE slider(max_mass, &max_mass, domain => [2500, 6500], step => 100,
                        title => 'Maximum mass (g)') AS control
) CROSS JOIN (
    FROM penguins
    |> WHERE body_mass_g <= max_mass
    |> AGGREGATE radio(chosen, &chosen, species, title => 'Species', id => 'picker') AS radio
) CROSS JOIN (
    FROM penguins
    |> WHERE body_mass_g <= max_mass AND species = chosen
    |> AGGREGATE mark_symbol(
        x => x(bill_length_mm, title => 'Bill length (mm)', scale => scale(zero => FALSE)),
        y => y(flipper_length_mm, title => 'Flipper length (mm)', scale => scale(zero => FALSE)),
        color => species,
        opacity => 0.75,
    ) AS points
)
|> SELECT layout(
    layout(control, radio, flex_direction => 'column', gap => 16),
    points, align_items => 'start', gap => 20
) AS chart;
