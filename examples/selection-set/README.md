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

Drag the blue band to move it, drag an edge to resize it, or start outside the band to replace it. Escape cancels the current drag. A click clears that plot's range.

See [Drag a range](component-writers.md#drag-a-range) for a four-row check and [the filters module](modules/filters.av.sql) for the component and tool definitions.

## Repeat a brush by island

```sh
avenger view reports/panels.av.qmd
```

Drag from 3,300 to 4,200 grams on Biscoe. Dream shows bird 2. Drag from 3,800 to 5,100 grams on Dream. Biscoe shows bird 3. The detail chart shows bird 2, which passes both filters. Each plot uses `exclude_partition` to skip only its own brush. Click Biscoe to clear its brush. Dream now shows both of its birds.

[Filter by price and origin](reports/filters.av.qmd) combines a fitted range slider and a checkbox list. Turn either filter off to keep editing its value without changing the rows.
