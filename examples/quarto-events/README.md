# Charts that read their events in a Quarto page

An avenger-sql project of one document whose charts read `avenger.events`, the table of the events of the pointer and of the keyboard on the charts of a script. Each query reduces the events to what its chart needs, so the charts follow a click or a drag in a window of `avenger view`, and in a Quarto 2 page, which runs the queries in the browser without a server.

The document has three examples:

- A drill-down with a breadcrumb. One chart of sales goes from continents to countries to cities, and a row of crumbs above it goes back to any level. A temporary table holds one row for each place of each level, with its path and the path of its parent, so no query of the charts knows the levels. Each bar and each crumb names the path that a click on it leads to in its key, so the place of the document is the key of the latest click on either mark. The bar of a city names the path of its country, so a click on it stays at its level.
- The rows of a clicked bar. A second chart shows the penguins of the species of the bar that the reader clicked last. The query of a temporary table keeps the latest click and joins its one row to the penguins.
- The extent of a drag. A pattern over the presses, the moves, and the releases in the plot of the points finds each drag, with the least and the greatest body mass under the pointer. The release is optional in the pattern, so the bars of the second chart follow the pointer during a drag.

Each query of the events keeps the latest click or the latest drag with `ORDER BY ... DESC |> LIMIT 1`, so it runs incrementally: a frame of events costs it the new events, at any length of the session. `avenger check` gives a warning for a read of the events that does not.

## Files

- `avenger.toml`: the project's manifest.
- `data/tables.av.sql`: the tables `sales` and `penguins`, from the CSV files of `data/files/`.
- `reports/events.av.qmd`: the document of the three examples.
- `styles/main.css`: the project's stylesheet, which imports the base stylesheet.

## Run it

From this folder, with `avenger` and q2 on the `PATH`:

```bash
avenger check
```

```bash
avenger view reports/events.av.qmd
```

```bash
avenger quarto2-init
```

```bash
q2 preview reports/events.av.qmd
```

`avenger view` shows the charts of the document as a column, which follow the events of each chart. `avenger quarto2-init` installs the engine extension, the grammar, and a `_quarto.yml`, which this folder's `.gitignore` leaves out of the repository. A page needs a server, as `q2 preview` gives, and a browser with WebGPU. An image of the document, as `avenger render` draws it, shows each chart before any event.

## Data

| Table | Rows | Source | License |
| --- | --- | --- | --- |
| `sales` | 26 | Made-up sales of cities, for this example | Public domain |
| `penguins` | 344 | The [Palmer penguins](https://allisonhorst.github.io/palmerpenguins/), from Dr. Kristen Gorman and the Palmer Station, Antarctica LTER | CC0 |
