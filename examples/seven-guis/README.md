# 7GUIs in Avenger SQL

Implementations of the [7GUIs](https://eugenkiss.github.io/7guis/tasks) GUI programming benchmark in Avenger SQL.

Each task follows MVI: controls emit typed `OUT` event streams (or bind actions directly via `button(..., value => ...)`), while canvas/grid marks and frame clocks feed `avenger.events` or timer streams into the same `STREAM_MERGE` → `STREAM_REDUCE` loop.

## Tasks

1. **Counter** ([01_counter/counter.av.sql](01_counter/counter.av.sql)) — button click counter
2. **Temperature Converter** ([02_temperature_converter/temperature_converter.av.sql](02_temperature_converter/temperature_converter.av.sql)) — bidirectional Celsius and Fahrenheit conversion using `OUT` stream `text_input` controls
3. **Flight Booker** ([03_flight_booker/flight_booker.av.sql](03_flight_booker/flight_booker.av.sql)) — flight type selector, date validation, and conditional booking
4. **Timer** ([04_timer/timer.av.sql](04_timer/timer.av.sql)) — elapsed time gauge, duration slider, and reset
5. **CRUD** ([05_crud/crud.av.sql](05_crud/crud.av.sql)) — prefix-filtered list with create, update, and delete
6. **Circle Drawer** ([06_circle_drawer/circle_drawer.av.sql](06_circle_drawer/circle_drawer.av.sql)) — interactive canvas with circle creation, diameter adjustment, and undo/redo
7. **Cells** ([07_cells/cells.av.sql](07_cells/cells.av.sql)) — reactive spreadsheet grid with pure-SQL `parse_formulas` shunting-yard AST parser and `eval_formulas` fixpoint evaluator

## Running

From this directory:

```sh
avenger check
avenger view 07_cells/cells.av.sql
avenger interact 07_cells/cells.av.sql --script 07_cells/cells.txt
```
