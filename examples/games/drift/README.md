# Drift

A small game written in avenger-sql. For now it has a ship that flies and fires among drifting rocks, around a field that wraps at its edges. A bullet breaks a rock, rocks bounce off each other, and a rock that touches the ship costs one of three ships.

The ship is a row of a table that steps at each frame. Its outline is a geometry: the script builds it from well-known text, turns it with `ST_Rotate`, moves it with `ST_Translate`, and draws it with `mark_canvas_shape`.

## Play

```sh
avenger view drift.av.sql
```

Click the field once to give the game the keyboard. The view is a component that takes the keyboard focus, so the window sends it the arrow keys instead of moving its own focus.

| Key | Effect |
| --- | --- |
| Left arrow, right arrow | Turn the ship while held |
| Up arrow | Thrust along the nose while held |
| Space | Fire a bullet from the nose, while fewer than four fly |
| Enter | Start a new game when the game is over |

The ship keeps its speed when the thrust stops and slows by half in two seconds. The values at the top of `drift.av.sql` set the turn rate, the thrust, the drag and the top speed.

## Check without a window

`flight.txt` turns the ship, thrusts, and coasts, and prints the ship's row after each part:

```sh
avenger interact drift.av.sql --script flight.txt
```

`fire.txt` fires six times, of which at most four bullets fly at once, and counts them until they end:

```sh
avenger interact drift.av.sql --script fire.txt
```

A bullet is the line that it crossed in the last frame, built with `ST_MakeLine`, so a later test of what it hits cannot skip a thin target.

`rocks.txt` lists the rocks of the first wave with their distance from the ship, and again five seconds later:

```sh
avenger interact drift.av.sql --script rocks.txt
```

A wave of five rocks starts when no rock is left, no nearer to the ship than 90 units. Each rock is one of three outlines scaled with `ST_Scale`. The places and speeds come from `RAND()`, so each run differs.

`hits.txt` turns the ship while it fires, and prints the score and the rocks by size:

```sh
avenger interact drift.av.sql --script hits.txt
```

A hit is a row of a join of the bullets and the rocks on `ST_Intersects`. A hit rock splits into two smaller ones, and the smallest is removed. A rock scores 20, 50, or 100, more for a smaller one. A rock near an edge is also tested where it shows on the opposite side.

`bounces.txt` lets the rocks drift for thirty seconds and prints their velocities, their spins and the sums of their momentum and energy before and after:

```sh
avenger interact drift.av.sql --script bounces.txt
```

A bounce is a row of a join of the rocks with themselves on `ST_Intersects`. The two rocks touch at the center of the part that they share, from `ST_Centroid` of `ST_Intersection`. Their outlines cross at two points, from `ST_Intersection` of the `ST_Boundary` of each, read with `ST_GeometryN`, and the rocks push each other across the line between those points. The push also turns each rock, by the distance of the place where they touch from the rock's center. The mass of a rock is its area, from `ST_Area`, and its moment of inertia comes from the points of its outline, read with `ST_PointN` of `ST_ExteriorRing`. So the velocities and the spins of the rocks change and the sums stay the same, where the energy is that of motion and of spin.

`crash.txt` flies the ship in a curve until the rocks take the three ships, and then starts a new game:

```sh
avenger interact drift.av.sql --script crash.txt
```

A crash is `ST_Intersects` of the ship's outline and a rock's. It costs a ship and puts a new one at the middle, which blinks and is safe from the rocks for two and a half seconds.

Speeds are in drawing units per second, so a run with `--fps 60` and a run with `--fps 120` end close to the same place.
