# avenger-streaming

Queries over the events of a chart, which run frame by frame. Each query's result equals its batch plan over every event so far, after every frame.

An `EventLog` holds a chart's events in the order of arrival. It numbers them in the column `seq` from 1, so the order of the events is a column that queries read and that has no ties, and it is the table of events of a catalog. The log merges the small batches that frames append into larger ones, since a plan reads many small batches slowly.

`split` splits the plan of a query over the table of events: for each read of the events, the stateless stages over it and a front that reduces their rows, and the rest of the query over the fronts' outputs, which joins or unions the outputs of several fronts, such as the drags, the double clicks and the clicks that a selection of boxes reads, each from a `MATCH_RECOGNIZE`. The split reads only DataFusion's plans and the node of `MATCH_RECOGNIZE` of avenger-datafusion-transforms, so the crate needs no parser. The fronts are:

- An `AGGREGATE`, grouped or ungrouped, or a `DISTINCT`, which keeps DataFusion's accumulators of each group.
- An `ORDER BY ... LIMIT` whose last key is `seq`, which keeps the first rows of its order.
- A `MATCH_RECOGNIZE` ordered by `seq`, which keeps each partition's rows after its settled frontier, the first row whose match more rows can still change. Each frame, it evaluates the conditions of that tail, matches it again, and computes the measures of its matches: a match before the new frontier is final, and its measures stay, while the measures of the open matches change with each frame.

None needs a retraction, since events only grow and a final match never changes. A read of the events in a subquery of an expression that reads no row around it, as `(FROM events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT target)` in the value of a variable, has its stages and its front in the subquery, and the rest reads the front's output there. A query of another shape, such as a join of the events themselves or a correlated subquery that reads them, is a `Rejection` that names the operator, as is a query that reads a function whose value changes on its own, such as `CURRENT_TIMESTAMP()`.

`Fronts` runs the fronts of one plan and leaves the rest of the plan to its caller, which runs it where it runs its other plans. `tables` are the tables that the rest reads, the output of each front, and `rest` is the plan over them, with the plan's parameters as placeholders. `apply` passes the log's new events through the stages of each read once, updates each front with the rows that they keep, and returns the tables whose rows changed, so a caller runs the rest only then. When the rest of a plan of one `MATCH_RECOGNIZE` starts with row-wise stages and an `ORDER BY ... LIMIT`, as a query of the latest drag does, the fronts keep the first final rows of that order and the one table holds the limit's rows, so the cost of a frame doesn't grow with the number of matches. `set_params` takes the values of the parameters that the fronts read: a front that reads a changed parameter, in its stages or in itself, rebuilds from the log. A plan that doesn't split is its own rest, its one table is the log's, and `mode` gives the reason. `reads_events` tells whether a plan scans the table of a log.

```rust
let log = EventLog::new(pointer_event_schema)?;
let catalog = MemoryCatalog::new().with_table(&["events"], log.table());
let plan = avenger_sql::analyze(&syntax, &catalog, &library, &options).plan.unwrap();

let mut fronts = Fronts::new(ctx, log.clone(), &plan, &params).await?;
let rest = fronts.rest().clone();

// Each frame: the frame's events, without `seq`.
log.append(frame_events).await?;
if !fronts.apply().await?.is_empty() {
    // Run `rest`, which reads `fronts.tables()`.
}
```

`EventQueries` holds the queries over one log and runs the rest of each itself: `register` adds a plan and returns how it runs, `push` appends a frame's events and returns the queries whose result changed, and `result` gives a query's rows. A query needs a value for each parameter that it reads before it registers, and a query registered after events catches up on the log.

`EventQueries::set_params` sets parameter values by name, and a query that reads a changed parameter only after its fronts runs the rest of its plan again.

A query that reads the clock, such as `CURRENT_TIMESTAMP()`, runs as its batch plan, which reads the time when it runs. It runs on frames with events only, so its result doesn't follow the clock between them.

A known difference: DataFusion's grouped `MIN` and `MAX` over `NaN` differ from its ungrouped ones, and the streaming front keeps the ungrouped accumulators, so a grouped `MIN` or `MAX` over `NaN` differs from the batch plan.

## Tests

`tests/split.rs` tests the fronts that `split` accepts and the shapes that it rejects, and `tests/fronts.rs` the tables of the fronts of one plan and the frames that change them. `tests/equivalence.rs` runs a corpus of queries of one front and of several over seeded sessions of pointer events, with `NULL`, `NaN`, the infinities and zeros of either sign, split into frames at random, and compares each result with the batch plan's after every frame. `tests/registry.rs` tests the log's numbering and merging, the batch plans of queries that don't split, a query registered after events, and the queries that a frame reports. The ignored test `tests/benchmark.rs` pushes each frame of a session, as a chart does, times each query as a streaming query and as its batch plan over the log at sessions of 1,000 to 100,000 events, and writes its table to `tests/output/benchmark.md`:

```bash
cargo test --release -p avenger-streaming --test benchmark -- --ignored --nocapture
```
