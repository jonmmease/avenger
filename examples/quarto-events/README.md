# Charts that read their events in a Quarto page

An avenger-sql project of one document whose charts read `avenger.events`, the table of the events of the pointer and of the keyboard on the charts of a script. Each query reduces the events to what its chart needs, so the charts follow a click or a drag in a window of `avenger view`, and in a Quarto 2 page, which runs the queries in the browser without a server. The last two examples are games, which also run on schedules: a `SET` with `OPTIONS (every = ...)` runs again at each period.

The document has nine examples:

- A drill-down with a breadcrumb. One chart of sales goes from continents to countries to cities, and a row of crumbs above it goes back to any level. A temporary table holds one row for each place of each level, with its path and the path of its parent, so no query of the charts knows the levels. Each bar and each crumb names the path that a click on it leads to in its key, so the place of the document is the key of the latest click on either mark. The bar of a city names the path of its country, so a click on it stays at its level.
- The rows of a clicked bar. A second chart shows the penguins of the species of the bar that the reader clicked last. The query of a temporary table keeps the latest click and joins its one row to the penguins.
- The extent of a drag. A pattern over the presses, the moves, and the releases in the plot of the points finds each drag, with the least and the greatest body mass under the pointer. The release is optional in the pattern, so the bars of the second chart follow the pointer during a drag.
- A slider as a component. `value_slider` moves as the built-in slider does: a press sets the value at the pointer, Escape during a drag restores the value from before it, and the arrow keys, Page Up and Page Down, Home, and End move it while it has the focus. One pattern over the events of its instance finds each drag and each key press.
- Components that share a part. The module `steppers` holds a private component, `knob`, a value that a minus and a plus button step, and two public components that call it in their views: `stepper`, one knob, and `range_stepper`, two knobs for the ends of a range. Each instance holds knobs of its own. While the range has the focus, the arrow keys step the knob that the reader clicked last: a knob counts the keys pressed after a click on its own buttons, since a click on the other knob has no `mark_id` in its body, and the view of `range_stepper` gives the lower knob the keys before any click by an argument.
- The annotation of an image, as a tool. A reader draws rectangles on an image with a drag, selects one with a click, moves it by its body, resizes it by a handle, and removes it with the Delete or Backspace key. `box_annotator` is a `CREATE TOOL` attached to the image plot through `tools => [...]`, and its `INOUT` target holds the rectangles as an array of structs, which the count under the image reads. Its body reads the events of its instance: `mark_id` names one of its own marks, or is `NULL` on the image. One pattern finds each drag and tells what its press was on. The keys of a rectangle and of a handle hold the rectangle as it was at the press, so a move is that rectangle and how far the pointer went.
- A pen on an image. Each click adds a corner to a shape, and a double click closes it. One pattern cuts the clicks into shapes, one match for each. A closed shape leaves out the second click of its double click, which repeats its last corner, and a shape without a finish is in progress, so its outline grows with each click. A closed shape draws back to its first corner.
- A game of pairs. A click turns a card of sixteen face up, and a pattern over the clicks cuts them into turns of two cards. A turn of two cards with one symbol is a pair, which stays face up, and a click on a found card is no click of a turn. A clock on a schedule, ten times a second, sets one boolean: whether the latest turn is under a second old. Two cards that differ turn back when it changes, and the ticks between run nothing else. The backs of the cards and the faces of the cards that are up come from two queries in one plot, so a card that is face down has no text over it, and a click reaches the card.
- A game of a bird and pipes. A click or a press of the space bar starts the game and each later one throws the bird up, so its height is a sum over the times between its flaps, with no state between the frames. Three statements run on schedules. The time of each frame moves the bird and the pipes. A chance at the start of a game and every second and a half after has `events = TRUE`, so each of its values is a row of the events, and each row since the start is a pipe. The two are enabled only while a game is in progress, so outside a game neither runs. The crash is computed in each frame and has `events = TRUE` too, so the frame of the collision writes one row. One pattern over the clicks and that row finds the start, the flaps, the crash, and the click that returns to the start. The marks of the sky, the pipes, the bird, and the words come from four queries in one plot, and each names the domain of its scales, 0 to 100.

Each query of the events keeps the latest click or the latest drag with `ORDER BY ... DESC |> LIMIT 1`, so it runs incrementally: a frame of events costs it the new events, at any length of the session. `avenger check` gives a warning for a read of the events that does not.

## Files

- `avenger.toml`: the project's manifest.
- `modules/tables.av.sql`: the tables `sales` and `penguins`, from the CSV files of `data/`.
- `modules/sliders.av.sql`: the `value_slider` component.
- `modules/steppers.av.sql`: the steppers and their shared knob.
- `reports/events.av.qmd`: the document of the examples.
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

`avenger view` shows the charts of the document as a column, which follow the events of each chart. `avenger quarto2-init` installs the engine extension, the grammar, and a `_quarto.yml`, which this folder's `.gitignore` leaves out of the repository. A page needs a server, as `q2 preview` gives, and a browser with WebGPU. An image of the document, as `avenger render` draws it, shows each chart before any event. The schedules of the games run while the window or the page is open, at each frame for the bird.

The annotation and pen examples use an HTTPS image and need the network. To use a local copy, put it in `data/images/demo.png` and replace the two image URLs in `reports/events.av.qmd` with `'images/demo.png'`. Interactive pages publish all eligible images in `data/images/`, including images the current charts do not use.

The image is a PNG file: `avenger render` and `avenger view` draw no JPEG file. The example has no way to save its rectangles or its shapes: they are rows that the queries compute from the events of the session.

## Data

| Table | Rows | Source | License |
| --- | --- | --- | --- |
| `sales` | 26 | Made-up sales of cities, for this example | Public domain |
| `penguins` | 344 | The [Palmer penguins](https://allisonhorst.github.io/palmerpenguins/), from Dr. Kristen Gorman and the Palmer Station, Antarctica LTER | CC0 |
| The image of the annotation and of the pen | | [PNG transparency demonstration](https://commons.wikimedia.org/wiki/File:PNG_transparency_demonstration_1.png), by Daniel G., Ed g2s, and CyberShadow, which the charts load from Wikimedia Commons | CC BY-SA 3.0 |

The bird game shares the typed `latest_game` table across readers. The `game`, `bird` and `pipes` views expand at their uses. Check the streaming plan with `avenger check --events reports/events.av.qmd`. The latest match supplies the game state and the start time bounds the pipe aggregate.
