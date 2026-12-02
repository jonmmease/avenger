# A cross-filter of one million flights in a Quarto page

An avenger-sql project of three histograms of one million flights that filter each other: the arrival delay, the departure time, and the distance of each flight. A box in one histogram filters the other two, in a window of `avenger view` and in a Quarto 2 page, which runs the queries in the browser without a server.

Each histogram reads the selection without its own clause, `selected(brush, exclude => 'delay')`, so its own bars stay while its box moves. The box of a histogram tests the column that its bins divide, which `selection_field` names.

A box selects the flights in the pixels that it covers. When the pointer rests or presses on a histogram, the window or the page counts the flights of the other two histograms by those pixels once. Each move of the box then reads those counts and not the million flights, so the histograms follow a drag. `interval(cell => 0)` in place of `interval()` selects the flights between the edges of the box, and each move then filters the flights again.

## Files

- `avenger.toml`: the project's manifest.
- `data/flights.av.sql`: the table `flights`, from the Parquet file of `data/files/flights/`. Git LFS stores that file, so run `git lfs pull` when it is a pointer file.
- `charts/flights.av.sql`: the three histograms as a chart script.
- `reports/flights.av.qmd`: the three histograms as a document.
- `styles/main.css`: the project's stylesheet, which imports the base stylesheet.

## Run it

From this folder, with `avenger` and q2 on the `PATH`:

```bash
avenger check
```

```bash
avenger view charts/flights.av.sql
```

```bash
avenger quarto2-init
```

```bash
q2 preview reports/flights.av.qmd
```

`avenger quarto2-init` installs the engine extension, the grammar, and a `_quarto.yml`, which this folder's `.gitignore` leaves out of the repository. A page needs a server, as `q2 preview` gives, and a browser with WebGPU. The page loads the flights that its histograms read with its graph, a file of 25 MB.

## Data

| Table | Rows | Source | License |
| --- | --- | --- | --- |
| `flights` | 1,000,000 | The [on-time performance data](https://www.transtats.bts.gov/DL_SelectFields.asp?Table_ID=236) of the Bureau of Transportation Statistics, as `flights-1m.parquet` of the [Flights Parquet](https://gist.github.com/domoritz/fd517a3a3a210c24a488e61870e2cf2c) files, which hold the flights of the Mosaic and Falcon examples in several sizes | Public domain, as a work of the United States government |

The table has the date of each flight, `FL_DATE`, its departure and arrival delays in minutes, `DEP_DELAY` and `ARR_DELAY`, its time in the air in minutes, `AIR_TIME`, its distance in miles, `DISTANCE`, and its departure and arrival times in hours of the day, `DEP_TIME` and `ARR_TIME`.
