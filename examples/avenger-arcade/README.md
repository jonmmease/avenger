# Avenger Arcade

Interactive 120 fps games written in pure Avenger SQL inside one shared project (`avenger-arcade`), combining **MVI** on the outer boundary with **Bevy-style ECS** inside the simulation world, powered by shared [modules/](modules/), closed union & string-literal enum types with narrowing, reactive DAG scheduling, `STREAM_REDUCE` intent folding, writable domain streams, open-bound `COLUMN(k)` table-function systems, and PostGIS geometry.

Run any game with:

```sh
avenger view examples/avenger-arcade/games/<name>/<name>.av.sql
```

Replay any test script offscreen with:

```sh
avenger interact examples/avenger-arcade/games/<name>/<name>.av.sql --script examples/avenger-arcade/games/<name>/<script>.txt
```

## Shared Modules ([modules/](modules/))

| Module | Purpose |
| --- | --- |
| [types.av.sql](modules/types.av.sql) | Pure spatial/lifecycle ECS structs composed via `Alias.*` (`Vec2<T>`, `Size2<T>`, `Box2D`, `Body`, `Pose`, `Particle`, `Callout`, `RingBurst`, `FrameTick`), closed discriminated union `DragState` (`DragIdle \| DragPulling \| DragReleased`), and parameterized `GameBase<Phase>`. No CSS/rendering style fields in core types, and collider `radius` is decoupled from `Pose`. |
| [math.av.sql](modules/math.av.sql) | Scalar bounds/wrapping (`clamp`, `wrap`) and open-bound vector/affine helpers (`wrap_pos`, `shift_pos`, `dist_sq`, `pull_length`, `placed`, `placed_scaled`, `placed_ring`). |
| [physics.av.sql](modules/physics.av.sql) | Composable ECS `CREATE TABLE FUNCTION` systems using open struct bounds, default `COLUMN` selectors, and dotted `|> SET` (`integrate_pos`, `integrate_torus`, `integrate_y`, `apply_gravity`, `integrate_angle`, `apply_drag`, `apply_friction`, `scroll_left`). |
| [fx.av.sql](modules/fx.av.sql) | Shared lifetime/FX systems (`age_and_prune`, `age_and_prune_each`, `step_particles`, `step_callouts`) and plot-returning `CREATE PUBLIC AGGREGATE FUNCTION` renderers (`render_particles`, `render_callouts`, `render_rings` using a private precomputed `unit_ring` table). |
| [ui.av.sql](modules/ui.av.sql) | Lightweight plot-returning HUD & overlay helpers (`hud_strip` and `render_overlay` over the closed `Overlay` discriminated union `OverlayHidden \| OverlayCard \| OverlayBanner` narrowed via pipe `CASE`). No FPS badge by default; games with bespoke UI keep their custom chrome. |

## Games

| Game | Controls | Highlights |
| --- | --- | --- |
| [bird](games/bird/bird.av.sql) | Click or `Space` / `↑` / `W` to flap & retry | Flappy Bird using tagged `BirdPhase` (`PhaseReady \| PhasePlaying { spawn_dist } \| PhaseOver { crash_age }`), `WingState` enum, `physics.apply_gravity`, `physics.integrate_y`, `physics.scroll_left`, `math.placed`, `math.placed_scaled`, `ui.render_overlay`, distance-based pipe spawning, and parallax scenery. |
| [blocks](games/blocks/blocks.av.sql) | `←`/`→` move (DAS/ARR), `↓` soft drop, `Space` hard drop, `↑`/`X`/`Z` rotate, `C`/`Tab` hold, `P` pause | Guideline Tetris with `BlocksPhase` & `PieceKind` (`'I' \| 'O' \| 'T' \| 'S' \| 'Z' \| 'J' \| 'L'`) string enums, `ActivePiece.*` struct expansion across hold/move/rotate/drop steps, relational `board` anti-join collision, 5-attempt SRS kicks, overhang-safe ghost drop, 7-bag `queue`, writable FX streams, and `fx.render_*` / `ui.render_overlay`. |
| [bricks](games/bricks/bricks.av.sql) | Mouse or `←`/`→` (`A`/`D`) move, click/`Space` launch, `P`/`Esc` pause, `R`/`Enter` restart | Arcade Breakout with `BricksPhase` & `PowerupKind` (`'W' \| 'F' \| 'M'`) enums, hybrid pointer/keyboard control, closest-point-on-AABB bounces, 3 looping layouts, writable `spawn_particles` / `spawn_callouts` streams, and `fx.render_*` / `ui.render_overlay`. |
| [turbo](games/turbo/turbo.av.sql) | `←`/`→` steer, `↑` gas, `↓` brake, `Space` start/nitro boost, `P`/`Esc` pause, `R`/`Enter` restart | 4-Stage *Out Run* rally racer (`Daylight → Sunset → Synthwave → Dawn → Finish`) with `TurboPhase` & `VehicleKind` enums, curved `ST_MakePolygon` highway, `1 / z` perspective dashes & props, checkpoint/finish arches, 2-lane packs, near-miss streaks, writable FX streams, and flat unscheduled Extract tables for fast 120 fps rendering. |
| [pool](games/pool/pool.av.sql) | Drag to aim & shoot, checkbox for cut-angle guide | 9-ball pool with closed tagged unions (`types.DragState`, `ShotCmd`, `TurnState`, `Foul`), `PoolPhase` enum, continuous ball-ball collisions, swept cushion bounces (`ST_Intersection`), `physics.apply_friction`, `MATCH_RECOGNIZE` drag intents, and hoisted `show_cut_guide` control (`DECLARE ... WITH STREAM`). |
| [drift](games/drift/drift.av.sql) | `←`/`→` or `A`/`D` turn, `↑`/`W` thrust, `Space` fire, `Enter` restart | Asteroids with `DriftPhase` & `BurstKind` enums, momentum- and energy-conserving rigid-body bounces, decoupled `pos types.Pose` + `radius`, multi-consumer `rock_destroyed` / `ship_crashed` domain streams (`STREAM_MERGE`), local `steer_and_thrust` system, and `fx.render_rings` / `ui.render_overlay`. |
| [crater](games/crater/crater.av.sql) | Drag slingshot to aim & fire, click to advance/restart | Destructible-terrain artillery with tagged `CraterPhase` (`PhasePlaying \| PhaseCleared { rest, bonus } \| PhaseLost`), `types.DragState`, `LaunchCmd`, `RockKind` enum, buried subterranean targets, `ST_Difference` craters, falling detached chunks, writable `shell_exploded` stream, and `fx.render_rings` / `ui.render_overlay`. |
| [slice](games/slice/slice.av.sql) | Drag across the screen to slice fruit, avoid bombs | Fruit Ninja with tagged `SlicePhase` (`PhasePlaying \| PhaseOver { reason }`), `PieceKind` enum, `ST_Split` polygon cutting, `ST_MakeLine_Agg` swept blades, 3×+ single-swipe combos, writable `slice_bursts` domain stream, `physics.*`, `fx.render_rings`, and `ui.render_overlay`. |
| [hop](games/hop/hop.av.sql) | `←`/`→` run, `Space`/`↑` jump, `R` reset level, `Enter` new run | 3-level precision platformer with tagged `HopPhase` (`PhasePlaying \| PhaseCleared { rest } \| PhaseWon`), `PieceKind` enum, coyote time, jump buffering (`tick_runner_timers` dotted `SET`), variable jump height, springs, moving lifts, patrolling saws (`step_patrol`), and `ui.render_overlay`. |
| [claim](games/claim/claim.av.sql) | Move pointer along the rim; dip inside to slice territory | Qix-style territory slicer with tagged `ClaimPhase` (`PhasePlaying \| PhaseCleared { rest } \| PhaseOver`), `FlashKind` enum, `ST_LineLocatePoint` / `ST_LineInterpolatePoint` rim gliding & Sparks, `ST_Difference` + `ST_Dump` + `ST_Contains` capture, `ST_LineSubstring` self-crossing check, `physics.integrate_angle`, and `ui.render_overlay`. |

## MVI + Bevy-ECS + Streams Architecture

Every game follows the same 6-section layout and uses **exactly 2 `OPTIONS (every = 'frame')` timers** (`tick` + frame-coalesced `STREAM_REDUCE` input fold — down from 172 timers across the 10 games):

| Concept | Bevy-ECS | MVI (Cycle.js / Compose) | Avenger Arcade |
| --- | --- | --- | --- |
| Frame Clock | `Res<Time>` | `animationFrame$` | `DECLARE tick types.FrameTick` (`{ now, dt }`, `OPTIONS (every = 'frame')`) |
| Intent Stream | Input events | `intent(sources)` / `sealed Intent` | `CREATE STREAM intents` (`MATCH_RECOGNIZE`) |
| Input State | `Res<ButtonInput>` (`PreUpdate`) | Frame-sampled `scan` / `ActionState` | `SET controls/drag/pointer = STREAM_REDUCE(intents, ...) OPTIONS (every = 'frame')` |
| Contacts / Scratch | `Res<Collisions>` | Intermediate projection | Unscheduled schema-inferred `CREATE TABLE` (no column list, no timer) |
| Domain / FX Events | `EventWriter<T>` / `EventReader<T>` | `SideEffect` channel | Writable `CREATE STREAM` + reactive `INSERT INTO` / `STREAM_NEW` / `STREAM_MERGE` |
| App State | `ResMut<AppState>` + `OnEnter(S)` | `StateFlow<UiState>` (`.copy()`) | `DECLARE game GameState` with closed union/enum `phase` + `replace_fields(old, ...)` |
| Archetypes & Systems | Archetype tables + `Query` systems | World update | Unscheduled `CREATE TABLE` entities + `|> CALL physics.* / fx.*` |
| Extract & View | `Extract` + render world | Dumb `@Composable` + State Hoisting | Optional Extract tables (`turbo`), read-only `CREATE COMPONENT` view, `ui.render_overlay`, hoisted controls (`pool`) |

### Sections Inside Each Game

1. **Types, Constants & Static World Config** — `IMPORT MODULE ...`, `CREATE TYPE` closed unions, string enums, and aliases composed via `Alias.*`, constants, and prebuilt static geometry/palettes/backgrounds.
2. **Time & MVI Intents** — Single `tick types.FrameTick` clock + `CREATE STREAM intents` + frame-coalesced `STREAM_REDUCE`.
3. **Collisions & Domain Events** — Unscheduled schema-inferred contact tables, transition signals, and writable domain/FX streams (`INSERT INTO`).
4. **Game State (`AppState` Reducer)** — Atomic `SET game = replace_fields(old, ...)` with narrowed union state transitions.
5. **Entity Systems** — Local `verb_noun` table functions and unscheduled stateful archetype tables woken automatically by `tick.dt` / `tick.now`.
6. **Extract & Render (Pure View)** — Optional unscheduled Extract tables (`turbo`) + pure read-only view component (`fx.render_*`, `ui.render_overlay`).
