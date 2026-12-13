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

## Proposed component syntax

The current analyzer accepts selection `SET` only at script scope. The following proposal moves both predicates into one component.

Keep the declarations and the `birds` view above. Replace the two `SET` statements and the final query with the following code.

```sql
CREATE COMPONENT range_histogram(
  INOUT sel SELECTION,
  v INT64,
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

In the first call, `v` names the field `grams` in the predicate. In the second, it names `mm`. The component would keep its filter even when the other filter leaves the histogram empty. The view uses the values of `v` from `GROUP ROWS` to draw the bars.

The proposed calls write `mass.range` and `fin.range` to the same selection. A caller can skip just the first clause with `exclude => 'mass.range'` or all clauses from that instance with `exclude => 'mass'`. Inside the component, the local name is `range`. Reusing an instance ID in another cell shares that instance's state and requires the same target, field and scalar arguments.

## Proposed range tool

A plot could use the same filter in a tool attached to a mark in `AGGREGATE`. The host plot would set a fixed scale domain so the axis stays in place when the other filter removes rows.

A numeric drag returns floating-point bounds. For a tool that uses these bounds directly, project `CAST(grams AS FLOAT64) AS weight` in the shared view. Pass `tools => [range_brush(&picked, weight, id => 'mass')]` to the mark and keep `weight` in each reader that uses the mass filter.

A drag would set private bounds, and a double-click would clear that instance's clause. The tool could draw its overlay from those bounds alone. It would only need the name and type of `weight` to write the filter, even if the plot had no visible marks.
