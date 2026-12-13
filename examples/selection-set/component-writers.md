# Two histograms that filter each other

Each histogram shows the birds that pass the other histogram's filter. The detail view shows the birds that pass both. The four birds below cover all four combinations, so a swapped field or a filter applied to its own histogram changes the result.

## Check the rows with script-level filters

Save this query as `charts/birds.av.sql` in an Avenger project and run `avenger query -f charts/birds.av.sql` from the project directory. Each result column tells you whether the bird contributes to that view before aggregation.

```sql
DECLARE picked SELECTION OPTIONS (resolution = 'intersect');
DECLARE mass_on BOOL DEFAULT TRUE;
DECLARE fin_on BOOL DEFAULT TRUE;
DECLARE mass_hi INT64 DEFAULT 4500;

CREATE VIEW birds AS (
  FROM UNNEST([1, 2, 3, 4]) AS bird
  |> SELECT bird, IF(bird <= 2, 4000, 5000) AS grams, IF(bird IN (1, 3), 200, 215) AS mm
);

SET picked = IF(mass_on, grams BETWEEN 3500 AND mass_hi, NULL) OPTIONS (id = 'mass');
SET picked = IF(fin_on, mm BETWEEN 190 AND 205, NULL) OPTIONS (id = 'fin');

FROM birds
|> SELECT bird,
     selected(picked, exclude => 'mass') AS mass_input,
     selected(picked, exclude => 'fin') AS fin_input,
     selected(picked) AS detail
|> ORDER BY bird
```

Reset the defaults before each run. The table lists the birds for which each column is true.

| Change | Mass input | Flipper input | Detail |
|---|---|---|---|
| Both filters active | 1, 3 | 1, 2 | 1 |
| Set `mass_on` to `FALSE` | 1, 3 | 1, 2, 3, 4 | 1, 3 |
| Set `mass_hi` to 3300 | 1, 3 | None | None |
| Set both switches to `FALSE` | 1, 2, 3, 4 | 1, 2, 3, 4 | 1, 2, 3, 4 |

The reversed mass range still filters out every bird. Turning off the mass filter removes its clause. Only the original `SET` can clear that clause.

## Put the filter in a component

Keep the declarations and the `birds` view above. Replace the two `SET` statements and the final query with the following code.

```sql
CREATE COMPONENT range_histogram(
  INOUT sel SELECTION,
  v INT64 COLUMN,
  lo INT64 NOT AGGREGATE,
  hi INT64 NOT AGGREGATE,
  enabled BOOL DEFAULT TRUE NOT AGGREGATE
) BEGIN
  SET sel = IF(enabled, v BETWEEN lo AND hi, NULL) OPTIONS (id = 'range');

  FROM GROUP ROWS
  |> AGGREGATE mark_bar(x => bin(v), y => COUNT(*)) AS chart;
END;

FROM birds
|> WHERE selected(picked, exclude => 'mass')
|> AGGREGATE range_histogram(&picked, grams, 3500, mass_hi, mass_on, id => 'mass') AS chart;

FROM birds
|> WHERE selected(picked, exclude => 'fin')
|> AGGREGATE range_histogram(&picked, mm, 190, 205, fin_on, id => 'fin') AS chart;

FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird
```

In the first call, `v` names the field `grams` in the predicate. In the second, it names `mm`. The component keeps its filter even when the other filter leaves the histogram empty. The view uses the values of `v` from `GROUP ROWS` to draw the bars.

The calls write `mass.range` and `fin.range` to the same selection. A caller can skip just the first clause with `exclude => 'mass.range'` or all clauses from that instance with `exclude => 'mass'`. Inside the component, the local name is `range`. Reusing an instance ID in another cell shares that instance's state and requires the same target, field and scalar arguments.

## Drag a range

Open [the range report](reports/ranges.av.qmd) with `avenger view reports/ranges.av.qmd`.
Drag across 3,300 to 4,200 grams. The second plot and the labels below it keep birds 1 and 2.
Now drag from 205 to 195 mm in the second plot. The first plot shows birds 1 and 3, and the label below the plots shows bird 1.
Drag the middle of the mass band 1,000 grams to the right. The band now spans 4,300 to 5,200 grams and only bird 3 passes both filters.
Drag its left edge back to 3,300 grams. Birds 1 and 3 pass again. Try another drag and press Escape before releasing to restore that range.
Click the first plot to clear the mass range. The flipper filter still holds, so the labels show birds 1 and 3.

The [range tool](modules/filters.av.sql) reads the pointer in data units through `inverted.probe.x`.
The band itself is the probe. It shares the host's linear x scale even before the first drag, when the band has no rows. Each plot sets its own domain, so the tool keeps working when a filter removes every point.

The band and both edge targets carry the bounds as mark keys. A press inside the band saves those bounds. Moving the band shifts both ends by the same amount and stops at the domain boundary. A press within five pixels of an edge fixes the farther end, so the dragged edge can cross it. Starting elsewhere draws a new range.
The tool treats up to four pixels of horizontal travel as a click. It uses exact data values for the inclusive range.

Numeric pointer positions have type `FLOAT64`. For an integer column, project `CAST(grams AS FLOAT64) AS weight` in a shared view.
Pass `tools => [range_brush(&picked, weight, id => 'mass')]` in the host's `AGGREGATE` and keep `weight` in every reader that applies the mass filter.
Passing `grams / 1000` directly would leave readers without a column name. Give the expression an alias first.

## Toggle categories

Open [the category chart](charts/categories.av.sql) with `avenger view charts/categories.av.sql`.
Click Adelie, then Dream. Only the Adelie point on Dream stays at full opacity. Click Gentoo to add it, then click Dream again to clear the island filter.

The [picker](modules/filters.av.sql) declares `category STRING COLUMN`. Pass `species` to one instance and `island` to the other.
In both instances, `FROM GROUP ROWS` has just one column, named `category`. The aggregation groups by that name, so `keys => ['category']` records the clicked bar's value.
For a computed category, give the expression a name in a shared view, as in `|> EXTEND LOWER(species) AS species_key`. Pass `species_key` to the picker and keep that column in the detail query.

Each picker counts clicks on its own `bars` mark by `keys.bars.category`. An odd count keeps the key in that picker's array.
The species picker tests `species` and the island picker tests `island`.
The bars show the private choices because each bar has just one of those fields.
The points carry both fields and can use `picked` directly to show the intersection.
