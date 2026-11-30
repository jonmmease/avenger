# Maps in a Quarto page

An avenger-sql project whose charts are maps: earthquakes as symbols on a projection, countries as shapes, earthquakes over raster tiles, and a map that a slider filters. A Quarto 2 page draws each map in a canvas, where a drag pans it and Ctrl or Cmd with the wheel zooms it.

## Files

- `avenger.toml`: the project's manifest.
- `data/geo.av.sql`: the tables `geo.earthquakes` and `geo.countries`, from the Arrow files of `data/files/geo/`. Git LFS stores those files, so run `git lfs pull` when they are pointer files.
- `charts/earthquakes.av.sql`: one map as a chart script.
- `reports/maps.av.qmd`: a document of four maps.
- `styles/main.css`: the project's stylesheet, which imports the base stylesheet.

## Run it

From this folder, with `avenger` and q2 on the `PATH`:

```bash
avenger check
```

```bash
avenger view charts/earthquakes.av.sql
```

```bash
avenger quarto2-init
```

```bash
q2 preview reports/maps.av.qmd
```

`avenger quarto2-init` installs the engine extension, the grammar, and a `_quarto.yml`, which this folder's `.gitignore` leaves out of the repository. A page needs a server, as `q2 preview` gives, and a browser with WebGPU.

## Data

| Table | Rows | Source | License |
| --- | --- | --- | --- |
| `geo.earthquakes` | 3,729 | The [USGS earthquake catalog](https://earthquake.usgs.gov/fdsnws/event/1/), magnitude 6 and larger, 2000 through 2024 | Public domain |
| `geo.countries` | 177 | [Natural Earth](https://www.naturalearthdata.com/) 1:110m admin 0 countries | Public domain |

The files are copies of those of `avenger-guides-geo/examples/data/`, whose README tells how to rebuild them.

The third map of the document draws the raster tiles of OpenStreetMap, which the page fetches as the map moves, under the [tile usage policy](https://operations.osmfoundation.org/policies/tiles/) of the OpenStreetMap Foundation. The map credits © OpenStreetMap contributors.
