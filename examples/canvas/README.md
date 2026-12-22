# Canvas and controls

Run these commands from this directory with `avenger` on your path.

```sh
avenger view player.av.sql
avenger view hosted-player.av.sql
avenger view toolbar.av.sql
avenger view choices.av.sql
avenger view dashboard.av.sql
avenger view playfield.av.sql
avenger view regions.av.sql
avenger view orders.av.sql
```

Drag the rail to choose a frame. Click Reset or press Home while the player has focus to return to zero. End jumps to 100. Both player scripts import [the same component](modules/transport.av.sql). The first uses it as a chart. The second passes its call to `controls`. The `transport` class floats the player inside the axes at widths of 600 CSS pixels and up. Resize the chart to move the same controls below the plot. The component keeps the button at a fixed size, gives the rail the spare width, and reserves space for a three-digit value.

In the [inline toolbar](toolbar.av.sql), drag the slider to change the bar and its readout. Resize the window to see the slider take the extra width. The swatch keeps its own 14 by 14 canvas. A single `layout` call in `controls` groups all three items below the bar.

The [playfield](playfield.av.sql) pins its FPS meter eight pixels from the fitted canvas corner. Remove `position_area => 'center'` to use the outer corner, including the gutters. In [regions](regions.av.sql), each badge shows its own peak while both panels share the sales scale.

In the choices example, click a square, its label or the gap between them. Each row has a single target. Its `item_id` key identifies the choice even after the items wrap. Resize the playfield to see the difference between canvas units in a view box and CSS pixels in the surrounding layout.

In the [dashboard](dashboard.av.sql), click an origin and resize the window. Tab to the list, move between origins with the arrow keys and press Space to toggle one. The [stylesheet](styles/main.css) selects the container with `layout.dashboard` and places the checkboxes beside the plot in a two-column grid. Its direct children match `layout.dashboard > layout` and `layout.dashboard > plot`. The inner layout contains the `checkbox` and `checkboxes` SQL components. Below 600 CSS pixels it switches to a flex column and puts the checkboxes above the plot. The selection stays in place. The SQL call leaves `display` unset so the stylesheet can choose the layout. Add `display => 'grid'` to `layout()` to keep the grid at both widths.

In [orders and revenue](orders.av.sql), pan or zoom either card. Both cards show the same days. Each card fits that interval to its own drawing width. The [stylesheet](styles/main.css) gives revenue more padding. Remove `resolve => resolve(x => 'shared')` to navigate each plot independently.

## Follow a signal in Quarto 2

```sh
avenger quarto2-init
q2 render reports/signal.av.qmd
```

Open the rendered page through a local web server. The [report](reports/signal.av.qmd) has two independent players. Drag either rail and watch the points and readouts change. Hide a layer with the checkboxes under the first plot. Narrow the page to wrap the controls and check that the same layer stays hidden.

To export the first chart at twice the pixel density, run `avenger render 'reports/signal.av.qmd#1' --scale 2 -o signal.png`.
