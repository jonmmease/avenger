-- Interactive demo of the standard library `avenger.tools.crosshair` and
-- `avenger.controls.playback` modules on the Palmer penguins dataset.
--
-- Run with:
--   avenger view examples/quarto-events/charts/stdlib_demo.av.sql
--
-- Try:
--   - Hover over the scatter plot for live crosshair hairlines and edge readouts.
--   - Left-click the plot to pin the crosshair in place; click again or press Escape to unpin.
--   - Click Play (or focus the playback control and press Space) to sweep `max_mass`.
--   - Click |◀ / ▶|, press Left/Right/PageUp/PageDown/Home/End, or drag the scrubber rail.

DECLARE max_mass FLOAT64 DEFAULT 4500.0 WITH STREAM;
DECLARE cx FLOAT64 WITH STREAM;
DECLARE cy FLOAT64 WITH STREAM;

IMPORT MODULE tables.penguins;
IMPORT MODULE avenger.tools.crosshair;
IMPORT MODULE avenger.controls.playback;

FROM penguins
|> WHERE body_mass_g IS NOT NULL AND bill_length_mm IS NOT NULL AND flipper_length_mm IS NOT NULL
|> EXTEND
    COUNTIF(body_mass_g <= max_mass) OVER () AS shown,
    COUNT(*) OVER () AS total,
    ROW_NUMBER() OVER () AS rn
|> AGGREGATE layer(
    mark_symbol(
        x => x(bill_length_mm, title => 'Bill length (mm)', scale => scale(zero => FALSE)),
        y => y(flipper_length_mm, title => 'Flipper length (mm)', scale => scale(zero => FALSE)),
        color => species,
        opacity => value(IF(body_mass_g <= max_mass, 0.9, 0.12)),
        size => 55,
    ),
    mark_text(
        x => value(0.03),
        y => value(0.96),
        text => IF(
            rn = 1,
            FORMAT(
                '%d / %d ≤ %.0f g · %s',
                shown,
                total,
                max_mass,
                IF(cx IS NOT NULL AND cy IS NOT NULL, FORMAT('bill %.1f, flipper %.1f mm', cx, cy), 'click plot to pin')
            ),
            ''
        ),
        align => 'left',
        baseline => 'top',
        size => 11,
        interactive => FALSE,
    ),
    title => 'Palmer Penguins',
    tools => [crosshair(&cx, &cy, format => '%.1f')],
    controls => [
        playback(
            max_mass,
            &max_mass,
            body_mass_g,
            step => 200,
            domain => [2700.0, 6300.0],
            every => 250,
            title => 'Max body mass (g)',
        ),
    ],
   ) AS chart
