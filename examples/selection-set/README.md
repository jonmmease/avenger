# Write filters in SQL

## Filter by score

Move **Minimum score** to 5. Only the point at 5 stays at full opacity.
At 6 no point qualifies. At 0 the slider clears its filter and all five points return to full opacity.

Run the chart from this directory.

```sh
avenger view charts/threshold.av.sql
```

The report puts the slider in its own cell. The same selection fades points in one chart and filters rows in another.
Open all three cells together in the native viewer.

```sh
avenger view reports/threshold.av.qmd
```

For a browser with WebGPU, install the extension with Quarto 2 and preview the report.

```sh
avenger quarto2-init
q2 preview reports/threshold.av.qmd
```

## Share a selection between two controls

Click a species and an island in the first example, or drag across the two axes in the second. Each plot applies the other plot's filter. The detail view applies both.

```sh
avenger view charts/categories.av.sql
avenger view reports/ranges.av.qmd
```

See [two histograms that filter each other](component-writers.md) for a four-row check and [the filters module](modules/filters.av.sql) for the component and tool definitions.
