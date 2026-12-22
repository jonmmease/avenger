# Avenger SQL Games

Interactive 120 fps games written in pure Avenger SQL, serving as style references for the **MVI + ECS** architecture, PostGIS geometry functions, composable `COLUMN(k)` table-function systems, and live `MATCH_RECOGNIZE` intent streams.

Run any game with:

```sh
avenger view examples/games/<name>/<name>.av.sql
```

## Games

| Game | Controls | Highlights |
| --- | --- | --- |
| [bird](bird/bird.av.sql) | Click or `Space` / `↑` / `W` to flap & retry | Compact MVI + ECS Flappy Bird showcasing `apply_gravity`, `integrate_y`, and `scroll_left` (`SET COLUMN`), distance-based pipe spawning, parallax sky/hills/clouds, and pitch-tilting `ST_Affine` bird sprites. |
| [blocks](blocks/blocks.av.sql) | `←`/`→` move (DAS/ARR), `↓` soft drop, `Space` hard drop, `↑`/`X`/`Z` rotate, `C`/`Tab` hold, `P` pause | Guideline Tetris modeled as pure relational algebra: `board` cell anti-join collision, 5-attempt SRS wall kicks via `any_value(... HAVING MIN attempt)`, single-query overhang-safe ghost drop, `GROUP BY` row compaction, 7-bag `queue` with Next preview, and prebuilt `static_bg` layers. |
| [bricks](bricks/bricks.av.sql) | Mouse or `←`/`→` (`A`/`D`) move, click/`Space` launch, `P`/`Esc` pause, `R`/`Enter` restart | Arcade Breakout with hybrid pointer/keyboard paddle control, closest-point-on-AABB brick bounces, 3 looping layouts (standard, armored 2 HP, indestructible bumpers), falling power-ups (`W` expand, `M` multi-ball, `F` fireball), burst shards, and prebuilt `static_bg` layers. |
| [turbo](turbo/turbo.av.sql) | `←`/`→` steer, `↑` gas, `↓` brake, `Space` start/nitro boost, `P`/`Esc` pause, `R`/`Enter` restart | Atari / Out Run pseudo-3D highway racer with a single seamless curved `ST_MakePolygon` asphalt deck, true `1 / z` gliding perspective lane dashes & stage-matched roadside silhouettes, jagged `ST_Translate` mountain ridges, 4 rotating stage palettes (Daylight, Sunset, Synthwave, Dawn), depth-sorted traffic, near-miss nitro bonuses, and checkpoint timer. |
| [pool](pool/pool.av.sql) | Drag to aim & shoot, checkbox for cut-angle guide | 9-ball pool with continuous ball-ball collisions, swept cushion bounces (`ST_Intersection`), clear-spot respotting, and live `MATCH_RECOGNIZE` drag intents (`FIRST`, `LAST`, `MATCH_NUMBER()`). |
| [drift](drift/drift.av.sql) | `←`/`→` or `A`/`D` turn, `↑`/`W` thrust, `Space` fire, `Enter` restart | Asteroids with momentum- and energy-conserving off-center rigid-body rock bounces (`ST_Boundary`, `ST_Centroid`, `ST_Affine`), torus-wrap ECS table functions (`SET COLUMN`), and escalating waves. |
| [crater](crater/crater.av.sql) | Drag slingshot to aim & fire, click to advance/restart | Destructible-terrain slingshot game with 3 rock sizes, buried subterranean targets, `ST_Difference` craters, falling detached chunks (`ST_Dump`, `ST_Union_Agg`, `ST_Simplify`), and shared ballistic ECS table functions. |
| [slice](slice/slice.av.sql) | Drag across the screen to slice fruit, avoid bombs | Fruit Ninja with `ST_Split` polygon cutting, `ST_MakeLine_Agg` swept blades, 3×+ single-swipe combos, 3 lives, and `MATCH_NUMBER() AS stroke` swipe identity. |
| [hop](hop/hop.av.sql) | `←`/`→` run, `Space`/`↑` jump, `R` reset level, `Enter` new run | 3-level precision platformer with coyote time, jump buffering, variable jump height, spring pads, moving lifts, patrolling spinning saws (`ST_Affine`, `ST_DWithin`), and coin-unlocked flags. |
| [claim](claim/claim.av.sql) | Move pointer along the rim; dip inside to slice territory | Qix-style territory slicer using `ST_LineLocatePoint` / `ST_LineInterpolatePoint` for rim gliding and perimeter Sparks, `ST_Difference` + `ST_Dump` + `ST_Contains` for polygon capture, and `ST_LineSubstring` for self-trail detection. |

## Shared MVI + ECS Layout

Every game follows the same 6-section structure:

1. **Declarations:** Constants, persistent model state structs (`game`, `drag`/`pointer`/`controls`), and ephemeral per-frame signals.
2. **Static World & ECS Table Functions:** Prebuilt static geometries/templates (zero per-frame `ST_Buffer` on sprites) and reusable `CREATE TABLE FUNCTION` systems using `SET COLUMN(...)` / `DROP COLUMN(...)`.
3. **Intents (MVI):** `CREATE EVENT STREAM` lifting raw pointer/keyboard events into self-contained domain intents.
4. **Model Reducer:** `dt` clock, thin intent fold, and atomic `SET game = (...)` state transitions.
5. **ECS Systems:** Scheduled `CREATE TABLE ... OPTIONS (every = 'frame')` entity pipelines composing `|> CALL ...` systems.
6. **Pure View:** Stateless canvas mark layers (with a focusable `CREATE COMPONENT` for keyboard games).
