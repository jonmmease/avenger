-- Move the mass cutoff to change the available species. Click a label,
-- then use the left and right arrow keys to move through the visible list.
DECLARE max_mass INT64 DEFAULT 6000;
DECLARE chosen STRING DEFAULT 'Adelie';

IMPORT MODULE tables.penguins;
IMPORT MODULE avenger.controls.*;

CREATE COMPONENT species_radio(INOUT picked STRING, category STRING)
OPTIONS (focusable = TRUE)
BEGIN
    DECLARE choices ARRAY<STRING>;
    SET choices = ARRAY(
        FROM GROUP ROWS
        |> WHERE category IS NOT NULL
        |> SELECT DISTINCT category
        |> ORDER BY category
    );

    CREATE EVENT STREAM actions AS (
        FROM avenger.events
        |> WHERE (type = 'click' AND mark_id = 'option')
            OR (type = 'key_press' AND key IN ('ArrowLeft', 'ArrowRight'))
        |> SELECT type, key, keys.option.category AS clicked
    );

    -- Keep the last choice when it disappears. The next arrow starts
    -- at the first or last visible species.
    SET picked = ARRAY(
        FROM NEW_EVENTS(actions)
        |> ORDER BY seq
        |> SELECT STRUCT(type, key, clicked)
    ).ARRAY_REDUCE(picked, (held, action) -> CASE
        WHEN ARRAY_LENGTH(choices) = 0 THEN held
        WHEN action.type = 'click' THEN
            IF(ARRAY_OFFSET(choices, action.clicked) IS NULL, held, action.clicked)
        WHEN action.key = 'ArrowRight' THEN
            choices[OFFSET(MOD(IFNULL(ARRAY_OFFSET(choices, held), -1) + 1,
                               ARRAY_LENGTH(choices)))]
        ELSE
            choices[OFFSET(MOD(IFNULL(ARRAY_OFFSET(choices, held), 0)
                               + ARRAY_LENGTH(choices) - 1, ARRAY_LENGTH(choices)))]
    END);

    FROM UNNEST(choices) AS category WITH OFFSET AS pos
    |> AGGREGATE layer(
        mark_text(
            id => 'option',
            keys => ['category'],
            x => value(0.05),
            y => value(0.83 - pos * 0.33),
            align => 'left',
            text => CONCAT(IF(category = picked, '●  ', '○  '), category),
            fill => value(IF(category = picked, '#006b6e', '#53616f')),
            size => 16,
        ),
        width => 180,
        height => 108,
    ) AS chart;
END;

FROM (
    FROM one_row
    |> AGGREGATE slider(&max_mass, domain => [2500, 6500], step => 100,
                        title => 'Maximum mass (g)') AS control
) CROSS JOIN (
    FROM penguins
    |> WHERE body_mass_g <= max_mass
    |> AGGREGATE species_radio(&chosen, species, id => 'picker') AS radio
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
|> SELECT hconcat(vconcat(control, radio), points) AS chart;
