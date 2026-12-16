# Simulate a partition of balls with Rapier

This example uses the WebAssembly payload in `@dimforge/rapier2d-compat`. The lock pins the jsDelivr build. Review the package before enabling both execution grants.

From this directory, prepare an offline copy and run the query.

```sh
avenger vendor
avenger query --limit all --locked --offline --allow-js --allow-wasm -f physics.av.sql
```

Each input row gives the initial center of one ball. The call site orders the rows by `id`. The JavaScript window function creates one physics world per partition and advances it by 60 steps. It returns the final center, vertical velocity and collision query count in the same order. To run separate simulations in one query, add a simulation identifier to the input and use `PARTITION BY` before `ORDER BY`.

Each ball has radius 1. The two centers in each pair start 1.9 units apart. This slight overlap lets the balls push apart as they fall. Pairs begin every 6 units across a row, and rows are 3 units apart. The function queries the colliders at each final position. Inside that JavaScript callback, it reads each collider’s center through a nested call to the same Wasm instance. The expected result for this grid is one hit per body.

The package calls `console.warn` during initialization. In a host without a console, the example supplies that method for the duration of setup and removes it in `finally`. The package contains its own Wasm bytes. Execution requires no network requests.

Compilation and simulation share the five-second native JavaScript operation budget. Materialize the result in a table before using it in a chart if interactions only change the view.

## What to expect

The query returns 64 rows. For the first ball, expect approximately `x = -0.0495`, `y = 5.0796`, `vy = -9.8` and `hits = 1`.

On an Apple silicon Mac, five fresh release CLI processes took 2.82 to 3.52 seconds each to run the offline query. With the module initialized, 20 calls through the native Arrow bridge took a median of 258 ms per 64-body partition. Each timing includes all 60 steps and the final collision queries. Concurrent builds caused some cold starts to exceed the deadline. The published module took 1,861,943 bytes, or 688,895 bytes with gzip compression.
