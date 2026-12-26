# 7GUIs in Avenger SQL

Implementations of the [7GUIs](https://eugenkiss.github.io/7guis/tasks) GUI programming benchmark in Avenger SQL.

Each task follows MVI with closed discriminated unions and string-literal enums: controls emit typed `OUT` event streams (or bind typed actions directly via generic `button<T>` / `dropdown<T>`), while canvas/grid marks and frame clocks feed `avenger.events` or timer streams into a typed `Intent` union `STREAM_MERGE` → `STREAM_REDUCE` loop.

## Tasks

1. **Counter** ([01_counter/counter.av.sql](01_counter/counter.av.sql)) — button click counter with singleton `'increment'` intent stream
2. **Temperature Converter** ([02_temperature_converter/temperature_converter.av.sql](02_temperature_converter/temperature_converter.av.sql)) — bidirectional Celsius and Fahrenheit conversion with closed `SetCelsius | SetFahrenheit` intent union
3. **Flight Booker** ([03_flight_booker/flight_booker.av.sql](03_flight_booker/flight_booker.av.sql)) — end-to-end typed `FlightKind` enum through `dropdown<FlightKind>`, date validation, and closed `Intent` union
4. **Timer** ([04_timer/timer.av.sql](04_timer/timer.av.sql)) — elapsed time gauge, duration slider, and reset over `TickIntent | SetDuration | ResetIntent`
5. **CRUD** ([05_crud/crud.av.sql](05_crud/crud.av.sql)) — prefix-filtered list with closed `Intent` union (`JOIN ON` narrowing), `CrudAction` enum, and tagged `PendingOp` mutations
6. **Circle Drawer** ([06_circle_drawer/circle_drawer.av.sql](06_circle_drawer/circle_drawer.av.sql)) — interactive canvas with closed `Overlay` (`OverlayNone | OverlayMenu | OverlayAdjust`), tagged `HistoryEntry` (`HistoryAdd | HistoryResize`) undo/redo log, and typed `Intent` union
7. **Cells** ([07_cells/cells.av.sql](07_cells/cells.av.sql)) — reactive spreadsheet grid with pure-SQL `parse_formulas` / `eval_formulas` over closed `NodeState`, `OpFrame`, `ParseState`, `EditState`, and `Intent` unions plus `CellErr` / `BinaryOp` / `AggOp` enum narrowing

## Running

From this directory:

```sh
avenger check
avenger view 07_cells/cells.av.sql
avenger interact 07_cells/cells.av.sql --script 07_cells/cells.txt
```
